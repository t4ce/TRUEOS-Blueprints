mod sdl;
mod trace;
mod vertex_reference;

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use glow::HasContext;
use trace::{append_words, synthetic};

const WIDTH: i32 = 640;
const HEIGHT: i32 = 480;
const FRAME_TIME: Duration = Duration::from_nanos(1_000_000_000 / 60);

struct Options {
    frames: Option<usize>,
    unpaced: bool,
    hidden: bool,
    capture: Option<PathBuf>,
    self_test: bool,
    synthetic: bool,
    stage_frames: usize,
    timings: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            frames: None,
            unpaced: false,
            hidden: false,
            capture: None,
            self_test: false,
            synthetic: false,
            stage_frames: 600,
            timings: false,
        }
    }
}

fn options() -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    let mut stage_frames_given = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--frames" => {
                let count = args.next().ok_or("--frames requires a positive count")?;
                let count = count.parse().map_err(|_| "invalid --frames count")?;
                if count == 0 {
                    return Err("--frames must be positive".into());
                }
                options.frames = Some(count);
            }
            "--unpaced" => options.unpaced = true,
            "--hidden" => options.hidden = true,
            "--timings" => options.timings = true,
            "--synthetic" => options.synthetic = true,
            "--stage-frames" => {
                let count = args
                    .next()
                    .ok_or("--stage-frames requires a positive count")?;
                let count = count.parse().map_err(|_| "invalid --stage-frames count")?;
                if count == 0 {
                    return Err("--stage-frames must be positive".into());
                }
                options.stage_frames = count;
                stage_frames_given = true;
            }
            "--capture" => {
                options.capture = Some(args.next().ok_or("--capture requires a PPM path")?.into());
            }
            "--self-test" => options.self_test = true,
            "--help" => {
                println!(
                    "Usage: n64-edge-gl [--synthetic] [--stage-frames N] [--frames N] [--timings] [--unpaced] [--hidden] [--capture file.ppm] [--self-test]"
                );
                std::process::exit(0);
            }
            _ => return Err(format!("unknown argument: {arg}")),
        }
    }
    if options.capture.is_some() && options.frames.is_none() {
        return Err("--capture requires --frames".into());
    }
    if stage_frames_given && !options.synthetic {
        return Err("--stage-frames requires --synthetic".into());
    }
    Ok(options)
}

struct Renderer {
    gl: glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    buffer: glow::Buffer,
    query: glow::Query,
    framebuffer: glow::Framebuffer,
    target: glow::Texture,
    checker: glow::Texture,
    depth: glow::Renderbuffer,
    texture_uniform: glow::UniformLocation,
    depth_uniform: glow::UniformLocation,
    color_uniform: glow::UniformLocation,
    offset_uniform: glow::UniformLocation,
}

impl Renderer {
    fn new(sdl: &sdl::Sdl) -> Result<Self, String> {
        unsafe {
            let gl = glow::Context::from_loader_function(|name| sdl.gl_proc(name));
            let renderer = gl.get_parameter_string(glow::RENDERER);
            let vendor = gl.get_parameter_string(glow::VENDOR);
            let version = gl.get_parameter_string(glow::VERSION);
            println!("OpenGL vendor={vendor} renderer={renderer} version={version}");
            let name = renderer.to_ascii_lowercase();
            if !name.contains("intel") || name.contains("zink") || name.contains("llvmpipe") {
                return Err(
                    "expected native Intel OpenGL, not Vulkan/Zink or another GPU; see README"
                        .into(),
                );
            }
            let program = gl.create_program()?;
            for (kind, source) in [
                (glow::VERTEX_SHADER, include_str!("../edges.vert")),
                (glow::FRAGMENT_SHADER, include_str!("../edges.frag")),
            ] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(format!(
                        "shader compile failed: {}",
                        gl.get_shader_info_log(shader)
                    ));
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(format!(
                    "shader link failed: {}",
                    gl.get_program_info_log(program)
                ));
            }
            let vao = gl.create_vertex_array()?;
            let buffer = gl.create_buffer()?;
            let query = gl.create_query()?;
            let texture_uniform = gl
                .get_uniform_location(program, "synthetic_texture")
                .ok_or("missing synthetic_texture uniform")?;
            let depth_uniform = gl
                .get_uniform_location(program, "synthetic_depth")
                .ok_or("missing synthetic_depth uniform")?;
            let color_uniform = gl
                .get_uniform_location(program, "synthetic_color")
                .ok_or("missing synthetic_color uniform")?;
            let offset_uniform = gl
                .get_uniform_location(program, "texture_offset")
                .ok_or("missing texture_offset uniform")?;
            let target = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(target));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                WIDTH,
                HEIGHT,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            let framebuffer = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(target),
                0,
            );
            let depth = gl.create_renderbuffer()?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth));
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::DEPTH_COMPONENT24, WIDTH, HEIGHT);
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(depth),
            );
            if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                return Err("OpenGL offscreen framebuffer is incomplete".into());
            }
            let checker = gl.create_texture()?;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(checker));
            for parameter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, glow::NEAREST as i32);
            }
            for parameter in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, glow::REPEAT as i32);
            }
            let mut checker_pixels = Vec::with_capacity(64 * 64 * 4);
            for y in 0..64 {
                for x in 0..64 {
                    let value = if (x / 8 + y / 8) % 2 == 0 { 255 } else { 60 };
                    checker_pixels.extend_from_slice(&[value, value, value, 255]);
                }
            }
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                64,
                64,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&checker_pixels)),
            );
            gl.bind_vertex_array(Some(vao));
            gl.use_program(Some(program));
            gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 0, Some(buffer));
            gl.viewport(0, 0, WIDTH, HEIGHT);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            Ok(Self {
                gl,
                program,
                vao,
                buffer,
                query,
                framebuffer,
                target,
                checker,
                depth,
                texture_uniform,
                depth_uniform,
                color_uniform,
                offset_uniform,
            })
        }
    }

    fn draw(
        &self,
        words: &[u8],
        features: synthetic::Features,
        synthetic: bool,
        seconds: f32,
    ) -> Result<(f64, f64), String> {
        if words.len() % 32 != 0 {
            return Err("invalid triangle buffer length".into());
        }
        let count = i32::try_from(words.len() / 32).map_err(|_| "too many triangles")?;
        unsafe {
            let start = Instant::now();
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl
                .clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
            if features.scissor {
                self.gl.enable(glow::SCISSOR_TEST);
                self.gl.scissor(24, 24, WIDTH - 48, HEIGHT - 48);
            }
            if features.depth {
                self.gl.enable(glow::DEPTH_TEST);
                self.gl.depth_func(glow::LESS);
            } else {
                self.gl.disable(glow::DEPTH_TEST);
            }
            self.gl
                .uniform_1_i32(Some(&self.texture_uniform), i32::from(features.texture));
            self.gl
                .uniform_1_i32(Some(&self.depth_uniform), i32::from(features.depth));
            self.gl
                .uniform_1_i32(Some(&self.color_uniform), i32::from(synthetic));
            self.gl
                .uniform_1_f32(Some(&self.offset_uniform), seconds * 0.1);
            self.gl
                .bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.buffer));
            self.gl
                .buffer_data_u8_slice(glow::SHADER_STORAGE_BUFFER, words, glow::STREAM_DRAW);
            self.gl.begin_query(glow::TIME_ELAPSED, self.query);
            self.gl.draw_arrays_instanced(glow::TRIANGLES, 0, 12, count);
            self.gl.end_query(glow::TIME_ELAPSED);
            self.gl.finish();
            let completion_ms = start.elapsed().as_secs_f64() * 1000.0;
            let gpu_ms =
                self.gl
                    .get_query_parameter_u64(self.query, glow::QUERY_RESULT) as f64
                    / 1_000_000.0;
            let error = self.gl.get_error();
            if error != glow::NO_ERROR {
                return Err(format!("OpenGL drawing failed: 0x{error:x}"));
            }
            Ok((gpu_ms, completion_ms))
        }
    }

    fn pixels(&self) -> Result<Vec<u8>, String> {
        let mut pixels = vec![0; WIDTH as usize * HEIGHT as usize * 4];
        unsafe {
            self.gl.read_pixels(
                0,
                0,
                WIDTH,
                HEIGHT,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
            let error = self.gl.get_error();
            if error != glow::NO_ERROR {
                return Err(format!("OpenGL readback failed: 0x{error:x}"));
            }
        }
        Ok(pixels)
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_query(self.query);
            self.gl.delete_framebuffer(self.framebuffer);
            self.gl.delete_texture(self.target);
            self.gl.delete_texture(self.checker);
            self.gl.delete_renderbuffer(self.depth);
            self.gl.delete_buffer(self.buffer);
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_program(self.program);
        }
    }
}

fn self_test(renderer: &Renderer) -> Result<(), String> {
    let mut words = Vec::new();
    append_words(
        &mut words,
        &[
            200,
            120 << 16 | 40,
            30 << 16,
            1 << 16,
            10 << 16,
            0,
            10 << 16,
            1 << 16,
        ],
    );
    renderer.draw(&words, synthetic::TRACE_FEATURES, false, 0.0)?;
    let pixels = renderer.pixels()?;
    let red = |x: usize, y: usize| pixels[((HEIGHT as usize - 1 - y) * WIDTH as usize + x) * 4];
    if red(15, 25) < 40 || red(60, 25) != 0 {
        return Err(format!(
            "edge shader self-test failed: inside={} outside={}",
            red(15, 25),
            red(60, 25)
        ));
    }
    renderer.draw(
        &words,
        synthetic::Features {
            scissor: true,
            ..synthetic::TRACE_FEATURES
        },
        false,
        0.0,
    )?;
    let clipped = renderer.pixels()?;
    let clipped_red =
        |x: usize, y: usize| clipped[((HEIGHT as usize - 1 - y) * WIDTH as usize + x) * 4];
    if clipped_red(20, 30) != 0 || clipped_red(26, 30) < 40 {
        return Err("scissor self-test failed".into());
    }

    renderer.draw(
        &words,
        synthetic::Features {
            texture: true,
            ..synthetic::TRACE_FEATURES
        },
        false,
        0.0,
    )?;
    let textured = renderer.pixels()?;
    if textured[((HEIGHT as usize - 1 - 25) * WIDTH as usize + 15) * 4] == red(15, 25) {
        return Err("texture sampling self-test failed".into());
    }

    let duplicate = words.clone();
    words.extend_from_slice(&duplicate);
    renderer.draw(&words, synthetic::TRACE_FEATURES, false, 0.0)?;
    let unoccluded = renderer.pixels()?;
    renderer.draw(
        &words,
        synthetic::Features {
            depth: true,
            ..synthetic::TRACE_FEATURES
        },
        false,
        0.0,
    )?;
    let occluded = renderer.pixels()?;
    let index = ((HEIGHT as usize - 1 - 25) * WIDTH as usize + 15) * 4;
    if unoccluded[index] <= occluded[index] || occluded[index] != red(15, 25) {
        return Err("depth test self-test failed".into());
    }
    vertex_conformance(renderer)?;
    line_raster_conformance(renderer, &words[..32])?;
    println!(
        "self-test passed: edges, scissor, texture, depth, vertex conformance; inside={} outside={}",
        red(15, 25),
        red(60, 25)
    );
    Ok(())
}

fn line_raster_conformance(renderer: &Renderer, words: &[u8]) -> Result<(), String> {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let count = trace::edge_lines::build(words, &mut vertices, &mut indices)
        .map_err(|error| error.to_string())?;
    unsafe {
        let gl = &renderer.gl;
        let program = gl.create_program()?;
        let result = (|| {
            for (kind, source) in [
                (
                    glow::VERTEX_SHADER,
                    "#version 430 core\nlayout(location=0) in vec3 position; void main(){gl_Position=vec4(position,1.0);}",
                ),
                (
                    glow::FRAGMENT_SHADER,
                    "#version 430 core\nout vec4 color; void main(){color=vec4(1.0);}",
                ),
            ] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    let error = gl.get_shader_info_log(shader);
                    gl.delete_shader(shader);
                    return Err(format!("line shader compile: {error}"));
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(format!(
                    "line shader link: {}",
                    gl.get_program_info_log(program)
                ));
            }
            let vao = gl.create_vertex_array()?;
            let vertex_buffer = match gl.create_buffer() {
                Ok(buffer) => buffer,
                Err(error) => {
                    gl.delete_vertex_array(vao);
                    return Err(error);
                }
            };
            let index_buffer = match gl.create_buffer() {
                Ok(buffer) => buffer,
                Err(error) => {
                    gl.delete_buffer(vertex_buffer);
                    gl.delete_vertex_array(vao);
                    return Err(error);
                }
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(renderer.framebuffer));
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.use_program(Some(program));
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertex_buffer));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &vertices, glow::STREAM_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 12, 0);
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(index_buffer));
            gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, &indices, glow::STREAM_DRAW);
            gl.draw_elements(glow::LINES, count as i32, glow::UNSIGNED_INT, 12);
            let error = gl.get_error();
            gl.bind_vertex_array(Some(renderer.vao));
            gl.use_program(Some(renderer.program));
            gl.delete_buffer(index_buffer);
            gl.delete_buffer(vertex_buffer);
            gl.delete_vertex_array(vao);
            if error != glow::NO_ERROR {
                return Err(format!("line raster OpenGL error: 0x{error:x}"));
            }
            Ok(())
        })();
        gl.delete_program(program);
        result?;
    }
    let pixels = renderer.pixels()?;
    let red = |x: usize, y: usize| pixels[((HEIGHT as usize - 1 - y) * WIDTH as usize + x) * 4];
    if !(9..=11).any(|x| red(x, 20) != 0) || red(60, 25) != 0 {
        return Err("line raster self-test failed".into());
    }
    println!("line raster conformance: native Intel OpenGL drew the generated indexed segments");
    Ok(())
}

fn vertex_conformance(renderer: &Renderer) -> Result<(), String> {
    let mut trace = trace::embedded_trace().map_err(|error| error.to_string())?;
    let mut recorded = Vec::new();
    for _ in 0..120 {
        trace::next_looping_frame(&mut trace, &mut recorded).map_err(|error| error.to_string())?;
        if !recorded.is_empty() {
            break;
        }
    }
    if recorded.is_empty() {
        return Err("vertex conformance: trace contains no edges".into());
    }
    recorded.truncate(recorded.len().min(64 * 32));
    let mut generated = Vec::new();
    synthetic::generate(&mut generated, 64, 3.0);

    unsafe {
        let gl = &renderer.gl;
        let program = gl.create_program()?;
        let shader = match gl.create_shader(glow::VERTEX_SHADER) {
            Ok(shader) => shader,
            Err(error) => {
                gl.delete_program(program);
                return Err(error);
            }
        };
        gl.shader_source(shader, include_str!("../edges.vert"));
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let error = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            gl.delete_program(program);
            return Err(format!("vertex conformance shader compile: {error}"));
        }
        gl.attach_shader(program, shader);
        gl.delete_shader(shader);
        gl.transform_feedback_varyings(
            program,
            &["gl_Position", "shade", "tint"],
            glow::INTERLEAVED_ATTRIBS,
        );
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            let error = gl.get_program_info_log(program);
            gl.delete_program(program);
            return Err(format!("vertex conformance shader link: {error}"));
        }
        let output = match gl.create_buffer() {
            Ok(buffer) => buffer,
            Err(error) => {
                gl.delete_program(program);
                return Err(error);
            }
        };
        let result = (|| {
            let depth_uniform = gl
                .get_uniform_location(program, "synthetic_depth")
                .ok_or("vertex conformance: missing depth uniform")?;
            let color_uniform = gl
                .get_uniform_location(program, "synthetic_color")
                .ok_or("vertex conformance: missing color uniform")?;
            gl.use_program(Some(program));
            gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 0, Some(renderer.buffer));
            gl.bind_buffer(glow::TRANSFORM_FEEDBACK_BUFFER, Some(output));
            gl.bind_buffer_base(glow::TRANSFORM_FEEDBACK_BUFFER, 0, Some(output));
            for (name, words, depth, color) in [
                ("recorded", &recorded, false, false),
                ("synthetic", &generated, true, true),
            ] {
                let count = words.len() / 32;
                let mut actual = vec![0u8; count * 12 * 8 * 4];
                gl.buffer_data_size(
                    glow::TRANSFORM_FEEDBACK_BUFFER,
                    actual.len() as i32,
                    glow::STREAM_READ,
                );
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(renderer.buffer));
                gl.buffer_data_u8_slice(glow::SHADER_STORAGE_BUFFER, words, glow::STREAM_DRAW);
                gl.uniform_1_i32(Some(&depth_uniform), i32::from(depth));
                gl.uniform_1_i32(Some(&color_uniform), i32::from(color));
                gl.enable(glow::RASTERIZER_DISCARD);
                gl.begin_transform_feedback(glow::TRIANGLES);
                gl.draw_arrays_instanced(glow::TRIANGLES, 0, 12, count as i32);
                gl.end_transform_feedback();
                gl.disable(glow::RASTERIZER_DISCARD);
                gl.get_buffer_sub_data(glow::TRANSFORM_FEEDBACK_BUFFER, 0, &mut actual);
                let error = gl.get_error();
                if error != glow::NO_ERROR {
                    return Err(format!(
                        "vertex conformance {name}: OpenGL error 0x{error:x}"
                    ));
                }
                let mut line_vertices = Vec::new();
                let mut line_indices = Vec::new();
                trace::edge_lines::build(words, &mut line_vertices, &mut line_indices)
                    .map_err(|error| error.to_string())?;
                let shader_vertices = [0usize, 1, 2, 5, 7, 8, 11];
                for (instance, edge) in words.chunks_exact(32).enumerate() {
                    let mut edge_words = [0u32; 8];
                    for (dst, src) in edge_words.iter_mut().zip(edge.chunks_exact(4)) {
                        *dst = u32::from_ne_bytes(src.try_into().unwrap());
                    }
                    let expected =
                        vertex_reference::vertices(&edge_words, instance as u32, depth, color);
                    for (vertex, values) in expected.iter().enumerate() {
                        for (component, expected) in values.iter().enumerate() {
                            let offset = ((instance * 12 + vertex) * 8 + component) * 4;
                            let value =
                                f32::from_ne_bytes(actual[offset..offset + 4].try_into().unwrap());
                            if !value.is_finite() || (value - expected).abs() > 0.0001 {
                                return Err(format!(
                                    "vertex conformance {name}: instance={instance} vertex={vertex} component={component} expected={expected} actual={value}"
                                ));
                            }
                        }
                    }
                    for (point, shader_vertex) in shader_vertices.iter().enumerate() {
                        for component in 0..2 {
                            let line_offset = ((3 + instance * 7 + point) * 3 + component) * 4;
                            let actual_offset =
                                ((instance * 12 + shader_vertex) * 8 + component) * 4;
                            let line_value = f32::from_le_bytes(
                                line_vertices[line_offset..line_offset + 4]
                                    .try_into()
                                    .unwrap(),
                            );
                            let shader_value = f32::from_ne_bytes(
                                actual[actual_offset..actual_offset + 4].try_into().unwrap(),
                            );
                            if !line_value.is_finite() || (line_value - shader_value).abs() > 0.0001
                            {
                                return Err(format!(
                                    "line conformance {name}: instance={instance} point={point} component={component} shader={shader_value} line={line_value}"
                                ));
                            }
                        }
                    }
                }
                println!(
                    "vertex and line conformance: {name} instances={count} vertices={}",
                    count * 12
                );
            }
            Ok(())
        })();
        gl.bind_buffer_base(glow::TRANSFORM_FEEDBACK_BUFFER, 0, None);
        gl.bind_buffer(glow::TRANSFORM_FEEDBACK_BUFFER, None);
        gl.delete_buffer(output);
        gl.use_program(Some(renderer.program));
        gl.delete_program(program);
        result
    }
}

fn save_ppm(path: &std::path::Path, pixels: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut file = std::io::BufWriter::new(file);
    write!(file, "P6\n{WIDTH} {HEIGHT}\n255\n").map_err(|e| e.to_string())?;
    for row in pixels.chunks_exact(WIDTH as usize * 4).rev() {
        for pixel in row.chunks_exact(4) {
            file.write_all(&pixel[..3]).map_err(|e| e.to_string())?;
        }
    }
    file.flush().map_err(|e| e.to_string())
}

#[derive(Default)]
struct StageStats {
    frames: usize,
    prepare_ms: f64,
    gpu_ms: f64,
    total_ms: f64,
    max_total_ms: f64,
}

impl StageStats {
    fn record(&mut self, prepare_ms: f64, gpu_ms: f64, total_ms: f64) {
        self.frames += 1;
        self.prepare_ms += prepare_ms;
        self.gpu_ms += gpu_ms;
        self.total_ms += total_ms;
        self.max_total_ms = self.max_total_ms.max(total_ms);
    }

    fn report(&self, stage: synthetic::Stage) {
        if self.frames > 0 {
            let count = self.frames as f64;
            println!(
                "stage-summary: {} frames={} triangles_per_frame={} mean_prepare_ms={:.3} mean_gpu_ms={:.3} mean_end_to_end_ms={:.3} max_end_to_end_ms={:.3}",
                stage.name,
                self.frames,
                stage.triangles,
                self.prepare_ms / count,
                self.gpu_ms / count,
                self.total_ms / count,
                self.max_total_ms
            );
        }
    }
}

fn run() -> Result<(), String> {
    let opts = options()?;
    let sdl = sdl::Sdl::new(opts.hidden)?;
    let renderer = Renderer::new(&sdl)?;
    if opts.self_test {
        return self_test(&renderer);
    }
    let mut trace = if opts.synthetic {
        None
    } else {
        Some(trace::embedded_trace().map_err(|e| format!("trace header: {e}"))?)
    };
    let mut words = Vec::new();
    let mut shown = 0usize;
    let mut sum_gpu = 0.0;
    let mut sum_total = 0.0;
    let mut total_triangles = 0usize;
    let mut stage_index = None;
    let mut stage_stats = StageStats::default();
    let animation_start = Instant::now();
    if opts.synthetic {
        println!(
            "frame,stage,triangles,generate_ms,gpu_draw_ms,submit_wait_ms,readback_ms,present_ms,total_ms"
        );
    } else {
        println!(
            "frame,triangles,decode_ms,gpu_draw_ms,submit_wait_ms,readback_ms,present_ms,total_ms"
        );
    }
    loop {
        if sdl.should_close() {
            if opts.frames.is_some_and(|count| shown < count) {
                return Err(format!(
                    "window closed after {shown} frames before requested limit"
                ));
            }
            break;
        }
        let start = Instant::now();
        let seconds = animation_start.elapsed().as_secs_f32();
        let (stage, features) = if opts.synthetic {
            let index = (shown / opts.stage_frames) % synthetic::STAGES.len();
            if stage_index != Some(index) {
                if let Some(previous) = stage_index {
                    stage_stats.report(synthetic::STAGES[previous]);
                }
                stage_index = Some(index);
                stage_stats = StageStats::default();
            }
            let stage = synthetic::STAGES[index];
            synthetic::generate(&mut words, stage.triangles, seconds);
            (Some(stage), stage.features)
        } else {
            let reader = trace.as_mut().expect("trace mode has a reader");
            trace::next_looping_frame(reader, &mut words)
                .map_err(|e| format!("trace frame {}: {e}", shown + 1))?;
            (None, synthetic::TRACE_FEATURES)
        };
        let prepare_ms = start.elapsed().as_secs_f64() * 1000.0;
        let triangles = words.len() / 32;
        let (gpu_ms, submit_wait_ms) = renderer.draw(&words, features, opts.synthetic, seconds)?;
        let capture_frame = opts.frames == Some(shown + 1) && opts.capture.is_some();
        let readback_start = Instant::now();
        let pixels = if !opts.hidden || capture_frame {
            Some(renderer.pixels()?)
        } else {
            None
        };
        let readback_ms = readback_start.elapsed().as_secs_f64() * 1000.0;
        let present_start = Instant::now();
        if !opts.hidden {
            sdl.present(pixels.as_ref().expect("visible frames have readback"))?;
        }
        let present_ms = present_start.elapsed().as_secs_f64() * 1000.0;
        let total_ms = start.elapsed().as_secs_f64() * 1000.0;
        shown += 1;
        total_triangles += triangles;
        sum_gpu += gpu_ms;
        sum_total += total_ms;
        if let Some(stage) = stage {
            stage_stats.record(prepare_ms, gpu_ms, total_ms);
            if opts.timings || stage_stats.frames == 1 || stage_stats.frames.is_multiple_of(60) {
                println!(
                    "{shown},{},{triangles},{prepare_ms:.3},{gpu_ms:.3},{submit_wait_ms:.3},{readback_ms:.3},{present_ms:.3},{total_ms:.3}",
                    stage.name
                );
            }
        } else {
            println!(
                "{shown},{triangles},{prepare_ms:.3},{gpu_ms:.3},{submit_wait_ms:.3},{readback_ms:.3},{present_ms:.3},{total_ms:.3}"
            );
        }
        if capture_frame {
            save_ppm(
                opts.capture.as_ref().expect("capture path"),
                pixels.as_ref().expect("capture pixels"),
            )?;
        }
        if !opts.synthetic || stage_stats.frames == 1 || stage_stats.frames.is_multiple_of(60) {
            let label = stage.map_or("trace", |stage| stage.name);
            sdl.title(&format!(
                "N64 edge {label} | frame {shown} | {triangles} triangles | GPU {gpu_ms:.2} ms"
            ))?;
        }
        if opts.frames == Some(shown) {
            break;
        }
        if !opts.unpaced {
            std::thread::sleep(FRAME_TIME.saturating_sub(start.elapsed()));
        }
    }
    if let Some(index) = stage_index {
        stage_stats.report(synthetic::STAGES[index]);
    }
    if shown != 0 {
        println!(
            "summary: frames={shown} triangles={total_triangles} mean_gpu_ms={:.3} mean_end_to_end_ms={:.3} (excludes pacing)",
            sum_gpu / shown as f64,
            sum_total / shown as f64
        );
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("n64-edge-gl: {error}");
        std::process::exit(1);
    }
}
