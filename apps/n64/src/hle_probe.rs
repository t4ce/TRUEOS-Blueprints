//! Checks the high-level Fast3D triangles against the triangles the RDP really
//! receives. Needs a user-supplied ROM, so it is ignored by default:
//!
//! N64_ROM="/path/game.z64" cargo test --release --lib hle_probe -- --ignored --nocapture
use std::collections::HashMap;
use std::io;

use crate::edge_geometry::edge_points;
use n64_headless_core::f3d::Config;
use n64_headless_core::{ControllerState, EepromStorage, Machine, RdpCommand};

struct Memory;

impl EepromStorage for Memory {
    fn load(&mut self) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn save(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Shape {
    centroid: [f32; 2],
    area: f32,
    /// Whether any part of the triangle lies inside the 320x240 screen.
    visible: bool,
}

fn shape(points: [[f32; 2]; 3]) -> Shape {
    let [a, b, c] = points;
    let (min_x, max_x) = (a[0].min(b[0]).min(c[0]), a[0].max(b[0]).max(c[0]));
    let (min_y, max_y) = (a[1].min(b[1]).min(c[1]), a[1].max(b[1]).max(c[1]));
    Shape {
        visible: max_x > 0.0 && min_x < 320.0 && max_y > 0.0 && min_y < 240.0,
        centroid: [(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0],
        area: ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() / 2.0,
    }
}

fn cell(centroid: [f32; 2]) -> (i32, i32) {
    (
        centroid[0].floor() as i32 / 16,
        centroid[1].floor() as i32 / 16,
    )
}

fn close(r: &Shape, h: &Shape) -> bool {
    let tolerance = 1.0;
    (r.centroid[0] - h.centroid[0]).abs() < tolerance
        && (r.centroid[1] - h.centroid[1]).abs() < tolerance
        && (r.area - h.area).abs() <= tolerance + 0.1 * tolerance * r.area.max(h.area)
}

/// Triangles are compared per graphics task: the RDP triangles that arrive
/// between this task's start and the next one's.
fn run(clip_ratio: f32, frames: u32) -> (usize, usize, usize, usize, usize) {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        front_positive: Some(false),
        clip_to_scissor: false,
        clip_ratio,
        textures: false,
        count_opcodes: false,
    });
    let mut commands = Vec::new();
    let mut window: Option<(Vec<Shape>, Vec<Shape>)> = None;
    let (mut hle_total, mut rdp_total, mut matched, mut culled, mut rejected) = (0, 0, 0, 0, 0);
    let mut finish = |window: Option<(Vec<Shape>, Vec<Shape>)>| {
        let Some((hle, rdp)) = window else { return };
        let mut grid: HashMap<(i32, i32), Vec<Shape>> = HashMap::new();
        let rdp: Vec<Shape> = rdp.into_iter().filter(|r| r.visible).collect();
        for r in &rdp {
            grid.entry(cell(r.centroid)).or_default().push(*r);
        }
        for h in &hle {
            let (cx, cy) = cell(h.centroid);
            'search: for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(list) = grid.get_mut(&(cx + dx, cy + dy)) {
                        if let Some(i) = list.iter().position(|r| close(r, h)) {
                            list.swap_remove(i);
                            matched += 1;
                            break 'search;
                        }
                    }
                }
            }
        }
        hle_total += hle.len();
        rdp_total += rdp.len();
    };
    for frame in 0..frames {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        if f3d.tasks > 0 {
            finish(window.take());
            culled += f3d.culled as usize;
            rejected += f3d.rejected as usize;
            let hle = f3d
                .mesh
                .iter()
                .map(|t| shape(t.map(|v| [v.position[0], v.position[1]])))
                .collect();
            window = Some((hle, Vec::new()));
        }
        if let Some((_, rdp)) = window.as_mut() {
            for command in &commands {
                if let RdpCommand::Triangle { words, .. } = command {
                    let p = edge_points(words);
                    rdp.push(shape([p[0], p[3], p[5]]));
                }
            }
        }
    }
    finish(window.take());
    (hle_total, rdp_total, matched, culled, rejected)
}

#[test]
#[ignore]
fn hle_triangles_against_the_rdp() {
    let frames: u32 = std::env::var("N64_FRAMES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(3000);
    for front_positive in [1.0f32, 1.5, 2.0, f32::INFINITY] {
        let (hle, rdp, matched, culled, rejected) = run(front_positive, frames);
        println!(
            "front_positive={front_positive:?}: hle={hle} rdp={rdp} matched={matched} ({}% of hle, {}% of rdp) culled={culled} rejected={rejected}",
            matched * 100 / hle.max(1),
            matched * 100 / rdp.max(1),
        );
    }
}

fn draw_line(
    image: &mut [[u8; 3]],
    width: usize,
    a: [f32; 2],
    b: [f32; 2],
    color: [u8; 3],
    scale: f32,
) {
    let (ax, ay, bx, by) = (a[0] * scale, a[1] * scale, b[0] * scale, b[1] * scale);
    let steps = ((bx - ax).abs().max((by - ay).abs()) as usize)
        .min(4000)
        .max(1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let (x, y) = (ax + (bx - ax) * t, ay + (by - ay) * t);
        if x >= 0.0
            && y >= 0.0
            && (x as usize) < width
            && ((y as usize) * width + x as usize) < image.len()
        {
            let p = &mut image[y as usize * width + x as usize];
            for c in 0..3 {
                p[c] = p[c].max(color[c]);
            }
        }
    }
}

#[test]
#[ignore]
fn hle_overlay() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let from: u32 = std::env::var("N64_FROM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3500);
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        front_positive: Some(false),
        clip_to_scissor: false,
        clip_ratio: 1.0,
        textures: false,
        count_opcodes: false,
    });
    let mut commands = Vec::new();
    let mut hle = Vec::new();
    let mut rdp: Vec<[[f32; 2]; 3]> = Vec::new();
    let mut collecting = false;
    for frame in 0..from + 400 {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        if f3d.tasks > 0 && frame > from {
            if collecting {
                break;
            }
            collecting = true;
            hle = f3d
                .mesh
                .iter()
                .map(|t| t.map(|v| [v.position[0], v.position[1]]))
                .collect();
        }
        if collecting {
            for c in &commands {
                if let RdpCommand::Triangle { words, .. } = c {
                    let p = edge_points(words);
                    rdp.push([p[0], p[3], p[5]]);
                }
            }
        }
    }
    let scale = 3.0;
    let (w, h) = (960usize, 720usize);
    let mut image = vec![[0u8; 3]; w * h];
    for t in &rdp {
        for i in 0..3 {
            draw_line(&mut image, w, t[i], t[(i + 1) % 3], [255, 0, 0], scale);
        }
    }
    for t in &hle {
        for i in 0..3 {
            draw_line(&mut image, w, t[i], t[(i + 1) % 3], [0, 255, 0], scale);
        }
    }
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for p in image {
        out.extend_from_slice(&p);
    }
    std::fs::write("/tmp/hle_overlay.ppm", out).unwrap();
    println!("hle={} rdp={}", hle.len(), rdp.len());
}

fn coverage(triangles: &[[[f32; 2]; 3]]) -> Vec<bool> {
    let mut mask = vec![false; 320 * 240];
    for t in triangles {
        let min_x = t
            .iter()
            .map(|p| p[0])
            .fold(f32::MAX, f32::min)
            .floor()
            .max(0.0) as usize;
        let max_x = t
            .iter()
            .map(|p| p[0])
            .fold(f32::MIN, f32::max)
            .ceil()
            .min(319.0) as usize;
        let min_y = t
            .iter()
            .map(|p| p[1])
            .fold(f32::MAX, f32::min)
            .floor()
            .max(0.0) as usize;
        let max_y = t
            .iter()
            .map(|p| p[1])
            .fold(f32::MIN, f32::max)
            .ceil()
            .min(239.0) as usize;
        if min_x > max_x || min_y > max_y {
            continue;
        }
        let edge = |a: [f32; 2], b: [f32; 2], x: f32, y: f32| {
            (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0])
        };
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let e = [
                    edge(t[0], t[1], px, py),
                    edge(t[1], t[2], px, py),
                    edge(t[2], t[0], px, py),
                ];
                if e.iter().all(|v| *v >= 0.0) || e.iter().all(|v| *v <= 0.0) {
                    mask[y * 320 + x] = true;
                }
            }
        }
    }
    mask
}

#[test]
#[ignore]
fn hle_coverage() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let frames: u32 = std::env::var("N64_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4000);
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        front_positive: Some(false),
        clip_to_scissor: true,
        clip_ratio: 1.0,
        textures: false,
        count_opcodes: false,
    });
    let mut commands = Vec::new();
    let mut window: Option<(Vec<[[f32; 2]; 3]>, Vec<[[f32; 2]; 3]>)> = None;
    let mut scores: Vec<f32> = Vec::new();
    for frame in 0..frames {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        if f3d.tasks > 0 {
            if let Some((hle, rdp)) = window.take() {
                let (a, b) = (coverage(&hle), coverage(&rdp));
                let inter = a.iter().zip(&b).filter(|(x, y)| **x && **y).count();
                let union = a.iter().zip(&b).filter(|(x, y)| **x || **y).count();
                if union > 500 {
                    scores.push(inter as f32 / union as f32);
                }
            }
            let hle = f3d
                .mesh
                .iter()
                .map(|t| t.map(|v| [v.position[0], v.position[1]]))
                .collect();
            window = Some((hle, Vec::new()));
        }
        if let Some((_, rdp)) = window.as_mut() {
            for c in &commands {
                if let RdpCommand::Triangle { words, .. } = c {
                    let p = edge_points(words);
                    rdp.push([p[0], p[3], p[5]]);
                }
            }
        }
    }
    scores.sort_by(|a, b| a.total_cmp(b));
    let n = scores.len();
    println!(
        "coverage IoU over {n} windows: mean={:.3} p10={:.3} median={:.3} p90={:.3}",
        scores.iter().sum::<f32>() / n.max(1) as f32,
        scores[n / 10],
        scores[n / 2],
        scores[n * 9 / 10]
    );
}

#[test]
#[ignore]
fn hle_cost() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let rom = std::fs::read(path).unwrap();
    for observe in [false, true, false, true] {
        let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
        machine.boot_to_entry(50_000_000).unwrap();
        machine.observe_f3d(observe);
        let mut commands = Vec::new();
        let started = std::time::Instant::now();
        let mut triangles = 0;
        for frame in 0..3000u32 {
            let buttons = match frame % 80 {
                _ if frame < 300 => 0,
                0..5 => ControllerState::START,
                40..45 => ControllerState::A,
                _ => 0,
            };
            machine.set_player_one(ControllerState {
                buttons,
                ..Default::default()
            });
            machine.run_frame(10_000_000, &mut commands).unwrap();
            triangles += machine.take_f3d_frame().mesh.len();
        }
        println!(
            "observe={observe}: {:?} for 3000 frames, {triangles} triangles",
            started.elapsed()
        );
    }
}

#[test]
#[ignore]
fn hle_finite_output() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let frames: u32 = std::env::var("N64_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(9000);
    let idle_after: Option<u32> = std::env::var("N64_IDLE_AFTER")
        .ok()
        .and_then(|v| v.parse().ok());
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    let mut commands = Vec::new();
    let (mut bad_frames, mut max_tris, mut empty_after_busy, mut bad_index) = (0, 0, 0, 0);
    for frame in 0..frames {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            _ if idle_after.is_some_and(|after| frame > after) => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        max_tris = max_tris.max(f3d.mesh.len());
        bad_index += f3d.reasons[0];
        if f3d.tasks > 0 && f3d.mesh.is_empty() && frame > 400 {
            empty_after_busy += 1;
        }
        let bad = f3d.mesh.iter().flatten().find(|v| {
            !v.position.iter().all(|c| c.is_finite()) || v.position[2] < 0.0 || v.position[2] > 1.0
        });
        if let Some(v) = bad {
            bad_frames += 1;
            if bad_frames <= 5 {
                println!(
                    "frame {frame}: non-finite or out-of-range vertex {:?} (mesh {} tris)",
                    v.position,
                    f3d.mesh.len()
                );
            }
        }
    }
    println!(
        "bad_frames={bad_frames} max_tris={max_tris} empty_task_frames={empty_after_busy} bad_index_rejects={bad_index}"
    );
}

fn sample(texture: &n64_headless_core::f3d_texture::Texture, uv: [f32; 2]) -> [u8; 4] {
    let wrap = |coordinate: f32, size: u32, mode: u32| -> u32 {
        let texel = (coordinate * size as f32).floor() as i64;
        let size = i64::from(size);
        let folded = match mode & 2 {
            2 => texel.clamp(0, size - 1),
            _ => {
                let period = texel.rem_euclid(size * 2);
                if mode & 1 != 0 && period >= size {
                    size * 2 - 1 - period
                } else {
                    texel.rem_euclid(size)
                }
            }
        };
        folded as u32
    };
    let x = wrap(uv[0], texture.width, texture.cms);
    let y = wrap(uv[1], texture.height, texture.cmt);
    let at = ((y * texture.width + x) * 4) as usize;
    [
        texture.rgba[at],
        texture.rgba[at + 1],
        texture.rgba[at + 2],
        texture.rgba[at + 3],
    ]
}

fn render_mesh(frame: &n64_headless_core::f3d::Frame, textured: bool) -> Vec<u8> {
    let (w, h) = (320usize, 240usize);
    let mut color = vec![[0u8; 3]; w * h];
    let mut depth = vec![1.0f32; w * h];
    for (index, t) in frame.mesh.iter().enumerate() {
        let texture = (textured
            && frame.mesh_texture[index] != n64_headless_core::f3d_geometry::NO_TEXTURE)
            .then(|| &frame.textures[frame.mesh_texture[index] as usize]);
        let p = t.map(|v| v.position);
        let min_x = p
            .iter()
            .map(|q| q[0])
            .fold(f32::MAX, f32::min)
            .floor()
            .max(0.0) as usize;
        let max_x = p
            .iter()
            .map(|q| q[0])
            .fold(f32::MIN, f32::max)
            .ceil()
            .min(w as f32 - 1.0) as usize;
        let min_y = p
            .iter()
            .map(|q| q[1])
            .fold(f32::MAX, f32::min)
            .floor()
            .max(0.0) as usize;
        let max_y = p
            .iter()
            .map(|q| q[1])
            .fold(f32::MIN, f32::max)
            .ceil()
            .min(h as f32 - 1.0) as usize;
        let area =
            (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if area.abs() < 1e-6 || min_x > max_x || min_y > max_y {
            continue;
        }
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((p[1][0] - px) * (p[2][1] - py) - (p[2][0] - px) * (p[1][1] - py)) / area;
                let w1 = ((p[2][0] - px) * (p[0][1] - py) - (p[0][0] - px) * (p[2][1] - py)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let z = w0 * p[0][2] + w1 * p[1][2] + w2 * p[2][2];
                let i = y * w + x;
                if z >= depth[i] {
                    continue;
                }
                let shade: [f32; 3] = std::array::from_fn(|c| {
                    (w0 * f32::from(t[0].rgba[c])
                        + w1 * f32::from(t[1].rgba[c])
                        + w2 * f32::from(t[2].rgba[c]))
                        / 255.0
                });
                let mut rgb = shade.map(|v| v * 255.0);
                if let Some(texture) = texture {
                    let uv: [f32; 2] = std::array::from_fn(|c| {
                        w0 * t[0].uv[c] + w1 * t[1].uv[c] + w2 * t[2].uv[c]
                    });
                    let texel = sample(texture, uv);
                    if texel[3] < 128 {
                        continue;
                    }
                    rgb = match frame
                        .mesh_combiner
                        .get(index)
                        .and_then(|&at| frame.combiners.get(at as usize))
                    {
                        Some(combiner) => combiner
                            .eval(
                                [
                                    f32::from(texel[0]) / 255.0,
                                    f32::from(texel[1]) / 255.0,
                                    f32::from(texel[2]) / 255.0,
                                ],
                                shade,
                            )
                            .map(|v| v * 255.0),
                        None => std::array::from_fn(|c| f32::from(texel[c]) * shade[c]),
                    };
                }
                depth[i] = z;
                color[i] = rgb.map(|v| v.clamp(0.0, 255.0) as u8);
            }
        }
    }
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for c in color {
        out.extend_from_slice(&c);
    }
    out
}

#[test]
#[ignore]
fn hle_render() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let dump: Vec<u32> = std::env::var("N64_DUMP")
        .unwrap_or_default()
        .split(',')
        .filter_map(|v| v.parse().ok())
        .collect();
    let frames = dump.iter().copied().max().unwrap_or(0) + 1;
    let idle_after: Option<u32> = std::env::var("N64_IDLE_AFTER")
        .ok()
        .and_then(|v| v.parse().ok());
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        textures: true,
        ..Config::default()
    });
    let mut commands = Vec::new();
    let mut last: Option<n64_headless_core::f3d::Frame> = None;
    for frame in 0..frames {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            _ if idle_after.is_some_and(|after| frame > after) => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        if f3d.tasks > 0 {
            last = Some(f3d);
        }
        if let Some(last) = last.as_ref().filter(|_| dump.contains(&frame)) {
            let textured = std::env::var("N64_UNTEXTURED").is_err();
            std::fs::write(
                format!("/tmp/hle_frame_{frame}.ppm"),
                render_mesh(last, textured),
            )
            .unwrap();
            println!(
                "frame {frame}: {} triangles, {} textures",
                last.mesh.len(),
                last.textures.len()
            );
        }
    }
}

#[test]
#[ignore]
fn dma_trace_growth() {
    Machine::trace_rsp_dma(true);
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    let mut commands = Vec::new();
    for frame in 0..3000u32 {
        machine.run_frame(10_000_000, &mut commands).unwrap();
        if frame % 1000 == 999 {
            let trace = Machine::take_dma_trace();
            let bytes: usize = trace.iter().map(|(_, _, _, data)| data.len()).sum();
            println!(
                "after {} frames: {} blocks, {} KB retained over the last 1000 frames",
                frame + 1,
                trace.len(),
                bytes / 1024
            );
        }
    }
}

#[test]
#[ignore]
fn hle_opcode_histogram() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let frames: u32 = std::env::var("N64_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(9000);
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        textures: true,
        count_opcodes: true,
        ..Config::default()
    });
    let mut commands = Vec::new();
    let mut counts = [0u64; 256];
    let mut tasks = 0u64;
    for frame in 0..frames {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        tasks += u64::from(f3d.tasks);
        for (slot, count) in counts.iter_mut().zip(&f3d.opcode_counts) {
            *slot += u64::from(*count);
        }
    }
    let total: u64 = counts.iter().sum();
    println!("graphics tasks={tasks} commands={total}");
    let mut order: Vec<usize> = (0..256).filter(|&i| counts[i] > 0).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(counts[i]));
    for i in order {
        println!(
            "op 0x{i:02x} {:>10} {:>5.1}%",
            counts[i],
            counts[i] as f64 * 100.0 / total as f64
        );
    }
}

/// Rasterizes a packed atlas stream the way the GPU would: nearest-clamp
/// sampling, depth test, no vertex color.
fn render_packed(vertices: &[u8], indices: &[u8], atlas: &crate::atlas::Atlas) -> Vec<u8> {
    let (w, h) = (320usize, 240usize);
    let float = |bytes: &[u8]| f32::from_le_bytes(bytes.try_into().unwrap());
    let data = &vertices[crate::compositor::COLORED_CAMERA_BYTES..];
    let order: Vec<usize> = indices
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
        .collect();
    let vertex = |i: usize| -> ([f32; 3], [f32; 2]) {
        let at = i * 32;
        let f = |n: usize| float(&data[at + n * 4..at + n * 4 + 4]);
        (
            [
                (f(0) + 1.0) * 0.5 * w as f32,
                (1.0 - f(1)) * 0.5 * h as f32,
                f(2),
            ],
            [f(4), f(5)],
        )
    };
    let mut color = vec![[0u8; 3]; w * h];
    let mut depth = vec![1.0f32; w * h];
    for tri in order.chunks_exact(3) {
        let v = [vertex(tri[0]), vertex(tri[1]), vertex(tri[2])];
        let p = v.map(|(p, _)| p);
        let area =
            (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if area.abs() < 1e-6 {
            continue;
        }
        let min_x = p
            .iter()
            .map(|q| q[0])
            .fold(f32::MAX, f32::min)
            .floor()
            .max(0.0) as usize;
        let max_x = p
            .iter()
            .map(|q| q[0])
            .fold(f32::MIN, f32::max)
            .ceil()
            .min(w as f32 - 1.0) as usize;
        let min_y = p
            .iter()
            .map(|q| q[1])
            .fold(f32::MAX, f32::min)
            .floor()
            .max(0.0) as usize;
        let max_y = p
            .iter()
            .map(|q| q[1])
            .fold(f32::MIN, f32::max)
            .ceil()
            .min(h as f32 - 1.0) as usize;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((p[1][0] - px) * (p[2][1] - py) - (p[2][0] - px) * (p[1][1] - py)) / area;
                let w1 = ((p[2][0] - px) * (p[0][1] - py) - (p[0][0] - px) * (p[2][1] - py)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let z = w0 * p[0][2] + w1 * p[1][2] + w2 * p[2][2];
                if z > depth[y * w + x] {
                    continue;
                }
                let uv: [f32; 2] =
                    std::array::from_fn(|c| w0 * v[0].1[c] + w1 * v[1].1[c] + w2 * v[2].1[c]);
                let size = crate::atlas::ATLAS_SIZE as usize;
                let tx = ((uv[0] * size as f32) as usize).min(size - 1);
                let ty = ((uv[1] * size as f32) as usize).min(size - 1);
                let at = (ty * size + tx) * 4;
                depth[y * w + x] = z;
                color[y * w + x] = [atlas.pixels[at], atlas.pixels[at + 1], atlas.pixels[at + 2]];
            }
        }
    }
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for c in color {
        out.extend_from_slice(&c);
    }
    out
}

#[test]
#[ignore]
fn hle_atlas_render() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let dump: Vec<u32> = std::env::var("N64_DUMP")
        .unwrap_or_default()
        .split(',')
        .filter_map(|v| v.parse().ok())
        .collect();
    let frames = dump.iter().copied().max().unwrap_or(0) + 1;
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        textures: true,
        ..Config::default()
    });
    let mut commands = Vec::new();
    let mut atlas = crate::atlas::Atlas::default();
    let (mut vertices, mut indices) = (Vec::new(), Vec::new());
    let mut last: Option<n64_headless_core::f3d::Frame> = None;
    for frame in 0..frames {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        if f3d.tasks > 0 {
            last = Some(f3d);
        }
        let Some(current) = last.as_ref() else {
            continue;
        };
        // Pack every rendered frame, as the app would, so the atlas accumulates.
        let stats = crate::atlas::build_textured(
            current,
            &mut atlas,
            Some([320.0, 240.0]),
            [320, 240],
            &mut vertices,
            &mut indices,
        )
        .unwrap();
        let _ = atlas.take_upload();
        if dump.contains(&frame) {
            std::fs::write(
                format!("/tmp/hle_atlas_{frame}.ppm"),
                render_packed(&vertices, &indices, &atlas),
            )
            .unwrap();
            println!("frame {frame}: {stats:?} atlas_resets={}", atlas.resets);
            if std::env::var("N64_LIST_TEXTURES").is_ok() {
                let sizes: Vec<_> = current
                    .textures
                    .iter()
                    .map(|t| (t.width, t.height))
                    .collect();
                println!("  textures {sizes:?}");
            }
        }
    }
}

#[test]
#[ignore]
fn hle_texture_at() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let at: u32 = std::env::var("N64_AT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        textures: true,
        ..Config::default()
    });
    let mut commands = Vec::new();
    let mut last: Option<n64_headless_core::f3d::Frame> = None;
    for _ in 0..=at {
        machine.set_player_one(ControllerState::default());
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        if f3d.tasks > 0 {
            last = Some(f3d);
        }
    }
    let frame = last.unwrap();
    let mut shown = std::collections::BTreeSet::new();
    for (index, t) in frame.mesh.iter().enumerate() {
        let p = t.map(|v| v.position);
        let (cx, cy) = (
            (p[0][0] + p[1][0] + p[2][0]) / 3.0,
            (p[0][1] + p[1][1] + p[2][1]) / 3.0,
        );
        if !(120.0..200.0).contains(&cx) || !(60.0..180.0).contains(&cy) {
            continue;
        }
        let id = frame.mesh_texture[index];
        if !shown.insert(id) {
            continue;
        }
        if id == n64_headless_core::f3d_geometry::NO_TEXTURE {
            println!("tri {index}: untextured rgba={:?}", t[0].rgba);
            continue;
        }
        let texture = &frame.textures[id as usize];
        let mut sum = [0u64; 4];
        for texel in texture.rgba.chunks_exact(4) {
            for c in 0..4 {
                sum[c] += u64::from(texel[c]);
            }
        }
        let n = (texture.width * texture.height) as u64;
        println!(
            "tri {index}: texture {id} {}x{} avg rgba=[{}, {}, {}, {}] cms={} cmt={} shade={:?} uv0={:?} mode={:#010x}",
            texture.width,
            texture.height,
            sum[0] / n,
            sum[1] / n,
            sum[2] / n,
            sum[3] / n,
            texture.cms,
            texture.cmt,
            t[0].rgba,
            t[0].uv,
            frame.mesh_mode[index]
        );
    }
}
