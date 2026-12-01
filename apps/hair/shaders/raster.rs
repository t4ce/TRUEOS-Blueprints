use glam::{Quat, Vec2, Vec3, Vec4};
use hair::{HIGHLIGHT_BAND_HALF_WIDTH, HIGHLIGHT_PLATEAU_HALF_WIDTH, highlight_band_strength};

pub(crate) use crate::geometry::{HairVertex as Vertex, Texture};
use crate::hair_rope::MAX_ROOT_LINE_WIDTH;
use crate::obstacle::Ellipsoid;

#[path = "outline_geometry.rs"]
mod outline_geometry;
#[path = "outline_silhouette.rs"]
mod outline_silhouette;

pub(crate) use outline_geometry::{ContourCoverage, ContourEdges};

const BACKGROUND: [u8; 4] = [229, 235, 239, 255];
const NO_JOIN_PIXELS: [usize; MAX_ROOT_LINE_WIDTH as usize] =
    [usize::MAX; MAX_ROOT_LINE_WIDTH as usize];

#[derive(Clone, Copy)]
pub(crate) struct Camera {
    right: Vec3,
    up: Vec3,
    toward: Vec3,
    light: Vec3,
    pub(crate) center: Vec3,
    offset: Vec2,
    pub(crate) scale: f32,
}

impl Camera {
    pub(crate) fn view_direction(yaw: f32) -> Vec3 {
        let (sin, cos) = yaw.sin_cos();
        Vec3::new(sin, 0.12, -cos).normalize()
    }

    pub(crate) fn new(
        viewport: Vec2,
        yaw: f32,
        world_to_avatar: Quat,
        body_bounds: (Vec3, Vec3),
        reach_center: Vec3,
        reach_radius: f32,
        fixed_scale: Option<f32>,
    ) -> Self {
        let toward = Self::view_direction(yaw);
        let right = Vec3::Y.cross(toward).normalize();
        let up = toward.cross(right);
        let light = world_to_avatar * (toward + Vec3::new(-0.22, 0.68, 0.12)).normalize();
        // Project onto the fixed world camera from the avatar-local scene.
        let [right, up, toward] = [right, up, toward].map(|axis| world_to_avatar * axis);
        let view = |point: Vec3| Vec2::new(point.dot(right), point.dot(up));
        let (body_min, body_max) = body_bounds;
        let body_center = view((body_min + body_max) * 0.5);
        let body_half = (body_max - body_min) * 0.5;
        let body_span = Vec2::new(body_half.dot(right.abs()), body_half.dot(up.abs()));
        let reach = view(reach_center);
        let low = (body_center - body_span).min(reach - Vec2::splat(reach_radius));
        let high = (body_center + body_span).max(reach + Vec2::splat(reach_radius));
        let fit_center = (low + high) * 0.5;
        Self {
            right,
            up,
            toward,
            light,
            center: right * fit_center.x + up * fit_center.y + toward * reach_center.dot(toward),
            offset: viewport * 0.5,
            scale: fixed_scale.unwrap_or_else(|| 0.90 * (viewport / (high - low)).min_element()),
        }
    }

    fn project(self, world: Vec3) -> Vec3 {
        let p = world - self.center;
        Vec3::new(
            self.offset.x + p.dot(self.right) * self.scale,
            self.offset.y - p.dot(self.up) * self.scale,
            p.dot(self.toward),
        )
    }

    pub(crate) fn depth(self, world: Vec3) -> f32 {
        (world - self.center).dot(self.toward)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct HairWidths {
    pub(crate) start: f32,
    pub(crate) end: f32,
    pub(crate) cap: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct HairColors {
    colors: [[u8; 3]; 2],
    band_offsets: Option<[f32; 3]>,
    root: Option<([u8; 3], [f32; 3])>,
}

impl From<[u8; 3]> for HairColors {
    fn from(color: [u8; 3]) -> Self {
        Self::from([color; 2])
    }
}

impl From<[[u8; 3]; 2]> for HairColors {
    fn from(colors: [[u8; 3]; 2]) -> Self {
        Self {
            colors,
            band_offsets: None,
            root: None,
        }
    }
}

impl HairColors {
    const ROOT_FADE_WIDTH: f32 = 0.05;

    pub(crate) fn strand(
        dark: [u8; 3],
        base: [u8; 3],
        highlight: [u8; 3],
        root_offsets: [f32; 3],
        band_offsets: [f32; 3],
    ) -> Self {
        Self::highlight_band(base, highlight, band_offsets).with_root(dark, root_offsets)
    }

    pub(crate) fn highlight_band(base: [u8; 3], highlight: [u8; 3], offsets: [f32; 3]) -> Self {
        if base == highlight {
            return Self::from(base);
        }
        let [first, middle, last] = offsets;
        let minimum = first.min(middle).min(last);
        let maximum = first.max(middle).max(last);
        if maximum <= -HIGHLIGHT_BAND_HALF_WIDTH || minimum >= HIGHLIGHT_BAND_HALF_WIDTH {
            return Self::from(base);
        }
        if minimum >= -HIGHLIGHT_PLATEAU_HALF_WIDTH && maximum <= HIGHLIGHT_PLATEAU_HALF_WIDTH {
            return Self::from(highlight);
        }
        Self {
            colors: [base, highlight],
            band_offsets: Some(offsets),
            root: None,
        }
    }

    fn with_root(self, dark: [u8; 3], offsets: [f32; 3]) -> Self {
        let [first, middle, last] = offsets;
        if first.max(middle).max(last) <= 0.0 {
            return Self::from(dark);
        }
        if first.min(middle).min(last) >= Self::ROOT_FADE_WIDTH || self.flat_color() == Some(dark) {
            return self;
        }
        Self {
            root: Some((dark, offsets)),
            ..self
        }
    }

    fn flat_color(self) -> Option<[u8; 3]> {
        let [first, last] = self.colors;
        (first == last && self.root.is_none()).then_some(first)
    }

    fn split_offsets([first, middle, last]: [f32; 3]) -> [[f32; 3]; 2] {
        [
            [first, first.midpoint(middle), middle],
            [middle, middle.midpoint(last), last],
        ]
    }

    pub(crate) fn split(self) -> [Self; 2] {
        let [start, end] = self.colors;
        let [first, second] = if let Some(offsets) = self.band_offsets {
            Self::split_offsets(offsets).map(|offsets| Self::highlight_band(start, end, offsets))
        } else {
            let middle = std::array::from_fn(|channel| start[channel].midpoint(end[channel]));
            [Self::from([start, middle]), Self::from([middle, end])]
        };
        if let Some((dark, offsets)) = self.root {
            let [left, right] = Self::split_offsets(offsets);
            [first.with_root(dark, left), second.with_root(dark, right)]
        } else {
            [first, second]
        }
    }

    fn sample(self, normalized: bool) -> impl Fn(f32) -> Vec3 {
        let channels = |color: [u8; 3]| {
            let color = Vec3::from_array(color.map(f32::from));
            if normalized { color / 255.0 } else { color }
        };
        let [base, highlight] = self.colors.map(channels);
        let varying = base != highlight;
        let band = self.band_offsets;
        let root = self
            .root
            .map(|(dark, [start, _, end])| (channels(dark), start, end));
        move |progress| {
            let lit = if varying {
                let amount = match band {
                    Some([start, _, end]) => {
                        let offset = start + (end - start) * progress;
                        highlight_band_strength(offset)
                    }
                    None => progress,
                };
                base.lerp(highlight, amount)
            } else {
                base
            };
            if let Some((dark, start, end)) = root {
                let offset = start + (end - start) * progress;
                dark.lerp(lit, (offset / Self::ROOT_FADE_WIDTH).clamp(0.0, 1.0))
            } else {
                lit
            }
        }
    }
}

impl HairWidths {
    fn band(self, center: f32, progress: f32, extent: usize) -> std::ops::Range<usize> {
        // Clamp each sample so a taper can begin or end within the link.
        let width = (self.start + (self.end - self.start) * progress)
            .clamp(1.0, self.cap)
            .round();
        let left = (center - 0.5 * (width - 1.0)).floor();
        (left as usize)..((left + width) as usize).min(extent)
    }
}

impl Texture {
    fn sample(&self, uv: Vec2) -> Vec4 {
        let size = Vec2::new(self.width as f32, self.height as f32);
        let uv = (uv * size - Vec2::splat(0.5)).clamp(Vec2::ZERO, size - Vec2::ONE);
        let x = uv.x as usize;
        let y = uv.y as usize;
        let x_next = (x + 1).min(self.width as usize - 1);
        let y_next = (y + 1).min(self.height as usize - 1);
        let width = self.width as usize;
        let texel = |x: usize, y: usize| {
            Vec4::from_array(self.pixels[y * width + x].map(|byte| f32::from(byte) / 255.0))
        };
        let top = texel(x, y).lerp(texel(x_next, y), uv.x.fract());
        let bottom = texel(x, y_next).lerp(texel(x_next, y_next), uv.x.fract());
        top.lerp(bottom, uv.y.fract())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Alpha {
    Opaque,
    Mask(f32),
    Blend,
}

pub(crate) struct Material {
    pub(crate) texture: Option<usize>,
    pub(crate) factor: Vec4,
    pub(crate) alpha: Alpha,
    pub(crate) double_sided: bool,
    pub(crate) finish: Option<Finish>,
}

#[derive(Clone, Copy)]
pub(crate) struct Finish {
    pub(crate) roughness: f32,
    pub(crate) metallic: f32,
}

impl Finish {
    fn shade(self, base: Vec3, diffuse: f32, normal: Vec3, halfway: Vec3) -> Vec3 {
        let roughness = self.roughness.clamp(0.12, 1.0);
        let exponent = 2.0 / roughness.powi(2) - 2.0;
        let highlight = normal.dot(halfway).clamp(0.0, 1.0).powf(exponent);
        let reflectance = Vec3::splat(0.04).lerp(base, self.metallic);
        let diffuse_color = base * (diffuse * (1.0 - 0.22 * self.metallic));
        (diffuse_color + reflectance * (0.38 * (1.0 - roughness) * highlight)).min(Vec3::ONE)
    }
}

#[derive(Clone, Copy)]
struct Projected {
    position: Vec3,
    normal: Vec3,
    shade: f32,
    uv: Vec2,
}

#[derive(Clone, Copy)]
struct WaterPixel {
    front: f32,
    back: f32,
    normal: Vec3,
}

pub(crate) struct Surface<'a> {
    width: usize,
    height: usize,
    pixels: &'a mut [u8],
    depth: &'a mut [f32],
}

impl<'a> Surface<'a> {
    pub(crate) fn new(width: u32, height: u32, pixels: &'a mut [u8], depth: &'a mut [f32]) -> Self {
        Self {
            width: width as usize,
            height: height as usize,
            pixels,
            depth,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pixels.as_chunks_mut::<4>().0.fill(BACKGROUND);
        self.depth.fill(f32::NEG_INFINITY);
    }

    pub(crate) fn mesh(
        &mut self,
        camera: Camera,
        vertices: &[Vertex],
        indices: &[[u32; 3]],
        material: &Material,
        texture: Option<&Texture>,
    ) {
        let projected: Vec<_> = vertices
            .iter()
            .map(|vertex| Projected {
                position: camera.project(vertex.position),
                normal: vertex.normal,
                shade: 0.71 + 0.29 * vertex.normal.dot(camera.light).max(0.0),
                uv: vertex.uv,
            })
            .collect();
        let halfway = (camera.light + camera.toward).normalize_or_zero();
        for triangle in indices {
            self.triangle(
                triangle.map(|index| projected[index as usize]),
                material,
                texture,
                halfway,
            );
        }
    }

    fn triangle(
        &mut self,
        [a, b, c]: [Projected; 3],
        material: &Material,
        texture: Option<&Texture>,
        halfway: Vec3,
    ) {
        let ab = (b.position - a.position).truncate();
        let ac = (c.position - a.position).truncate();
        let area = ab.perp_dot(ac);
        if area.abs() < 1e-4 || (!material.double_sided && area > 0.0) {
            return;
        }
        let inverse_area = area.recip();
        let low = a.position.min(b.position).min(c.position).truncate();
        let high = a.position.max(b.position).max(c.position).truncate();
        let (xs, ys) = self.pixel_rect(low, high);
        for y in ys {
            for x in xs.clone() {
                let d = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a.position.truncate();
                let wb = d.perp_dot(ac) * inverse_area;
                let wc = ab.perp_dot(d) * inverse_area;
                let wa = 1.0 - wb - wc;
                if wa.min(wb).min(wc) < 0.0 {
                    continue;
                }
                let index = y * self.width + x;
                let depth = wa * a.position.z + wb * b.position.z + wc * c.position.z;
                if depth <= self.depth[index] {
                    continue;
                }
                let uv = wa * a.uv + wb * b.uv + wc * c.uv;
                let color =
                    texture.map_or(Vec4::ONE, |texture| texture.sample(uv)) * material.factor;
                let alpha = match material.alpha {
                    Alpha::Opaque => 1.0,
                    Alpha::Mask(cutoff) if color.w < cutoff => continue,
                    Alpha::Mask(_) => 1.0,
                    Alpha::Blend if color.w == 0.0 => continue,
                    Alpha::Blend => color.w,
                };
                let base = color.truncate();
                let shade = wa * a.shade + wb * b.shade + wc * c.shade;
                let color = if let Some(finish) = material.finish {
                    let normal =
                        (wa * a.normal + wb * b.normal + wc * c.normal).normalize_or_zero();
                    finish.shade(base, shade, normal, halfway)
                } else {
                    base * shade
                };
                self.blend(index, color, alpha);
                if alpha >= 0.98 {
                    self.depth[index] = depth;
                }
            }
        }
    }

    pub(crate) fn water_mesh(&mut self, camera: Camera, positions: &[Vec3], indices: &[[u32; 3]]) {
        if indices.is_empty() {
            return;
        }

        let mut normals = vec![Vec3::ZERO; positions.len()];
        for &triangle in indices {
            let [a, b, c] = triangle.map(|index| positions[index as usize]);
            let normal = (b - a).cross(c - a);
            for index in triangle {
                normals[index as usize] += normal;
            }
        }
        normals
            .iter_mut()
            .for_each(|normal| *normal = normal.normalize_or_zero());
        let projected: Vec<_> = positions
            .iter()
            .map(|&point| camera.project(point))
            .collect();
        let (low, high) = projected.iter().map(|point| point.truncate()).fold(
            (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
            |(low, high), point| (low.min(point), high.max(point)),
        );
        let (xs, ys) = self.pixel_rect(low, high);
        if xs.is_empty() || ys.is_empty() {
            return;
        }
        let stride = xs.len();
        let mut surface = vec![
            WaterPixel {
                front: f32::NEG_INFINITY,
                back: f32::INFINITY,
                normal: Vec3::ZERO,
            };
            stride * ys.len()
        ];

        // Resolve the frontmost water before compositing any color. Overlapping
        // triangles can then contribute thickness without blending twice.
        for &triangle in indices {
            let [a, b, c] = triangle.map(|index| projected[index as usize]);
            let [na, nb, nc] = triangle.map(|index| normals[index as usize]);
            let ab = (b - a).truncate();
            let ac = (c - a).truncate();
            let area = ab.perp_dot(ac);
            if area.abs() < 1e-4 {
                continue;
            }
            let inverse_area = area.recip();
            let (tx, ty) = self.pixel_rect(a.min(b).min(c).truncate(), a.max(b).max(c).truncate());
            for y in ty {
                for x in tx.clone() {
                    let offset = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a.truncate();
                    let wb = offset.perp_dot(ac) * inverse_area;
                    let wc = ab.perp_dot(offset) * inverse_area;
                    let wa = 1.0 - wb - wc;
                    if wa.min(wb).min(wc) < 0.0 {
                        continue;
                    }
                    let depth = wa * a.z + wb * b.z + wc * c.z;
                    let pixel = &mut surface[(y - ys.start) * stride + x - xs.start];
                    pixel.back = pixel.back.min(depth);
                    if depth > pixel.front {
                        pixel.front = depth;
                        pixel.normal = wa * na + wb * nb + wc * nc;
                    }
                }
            }
        }

        // Copy just the portion of the scene the refraction can sample.
        const REFRACTION_BORDER: usize = 5;
        let source_x = xs.start.saturating_sub(REFRACTION_BORDER)
            ..(xs.end + REFRACTION_BORDER).min(self.width);
        let source_y = ys.start.saturating_sub(REFRACTION_BORDER)
            ..(ys.end + REFRACTION_BORDER).min(self.height);
        let source_stride = source_x.len();
        let mut backdrop = Vec::with_capacity(source_stride * source_y.len());
        let colors = self.pixels.as_chunks::<4>().0;
        for y in source_y.clone() {
            backdrop.extend_from_slice(
                &colors[y * self.width + source_x.start..y * self.width + source_x.end],
            );
        }

        let light_halfway = (camera.light + camera.toward).normalize();
        for y in ys.clone() {
            for x in xs.clone() {
                let index = y * self.width + x;
                let water = surface[(y - ys.start) * stride + x - xs.start];
                if water.front <= self.depth[index] {
                    continue;
                }
                let normal = water.normal.try_normalize().unwrap_or(camera.toward);
                let facing = normal.dot(camera.toward);
                let normal = if facing < 0.0 { -normal } else { normal };
                let facing = facing.abs().min(1.0);
                let thickness =
                    (water.front - water.back.max(self.depth[index])).clamp(0.018, 0.14);
                let shift = (thickness * camera.scale * 0.35).min(REFRACTION_BORDER as f32);
                let rx = ((x as f32 - normal.dot(camera.right) * shift).round() as usize)
                    .clamp(source_x.start, source_x.end - 1);
                let ry = ((y as f32 + normal.dot(camera.up) * shift).round() as usize)
                    .clamp(source_y.start, source_y.end - 1);
                let (rx, ry) = if self.depth[ry * self.width + rx] > water.front {
                    (x, y)
                } else {
                    (rx, ry)
                };
                let [r, g, b, _] =
                    backdrop[(ry - source_y.start) * source_stride + rx - source_x.start];
                let behind = Vec3::new(r as f32, g as f32, b as f32) / 255.0;
                let transmittance = Vec3::new(
                    (-29.0 * thickness).exp(),
                    (-9.0 * thickness).exp(),
                    (-3.5 * thickness).exp(),
                );
                let tint = Vec3::new(0.04, 0.32, 0.48);
                let transmitted = behind * transmittance + tint * (Vec3::ONE - transmittance);
                let reflection = 2.0 * facing * normal - camera.toward;
                let sky = 0.5 + 0.5 * reflection.dot(camera.up);
                let reflected = Vec3::new(0.11, 0.29, 0.4).lerp(Vec3::new(0.81, 0.95, 1.0), sky);
                let fresnel = 0.02 + 0.98 * (1.0 - facing).powi(5);
                let highlight = normal.dot(light_halfway).max(0.0).powi(40);
                let color = transmitted.lerp(reflected, fresnel) + Vec3::splat(0.48 * highlight);
                self.blend(index, color.min(Vec3::ONE), 1.0);
            }
        }
        for y in ys.clone() {
            for x in xs.clone() {
                let index = y * self.width + x;
                self.depth[index] =
                    self.depth[index].max(surface[(y - ys.start) * stride + x - xs.start].front);
            }
        }
    }

    pub(crate) fn flow_line(
        &mut self,
        camera: Camera,
        start: Vec3,
        end: Vec3,
        value: f32,
        minimum_opacity: f32,
    ) {
        let color = rainbow(value);
        let opacity = minimum_opacity + (0.8 - minimum_opacity) * value.clamp(0.0, 1.0).sqrt();
        self.line::<true>(
            camera.project(start),
            camera.project(end),
            |_| color,
            opacity,
        );
    }

    pub(crate) fn guide_line(&mut self, camera: Camera, start: Vec3, end: Vec3, shade: f32) {
        let color = Vec3::new(0.40, 0.25, 0.57).lerp(Vec3::new(0.69, 0.53, 0.86), shade);
        self.line::<true>(camera.project(start), camera.project(end), |_| color, 0.86);
    }

    pub(crate) fn hair_line(&mut self, camera: Camera, start: Vec3, end: Vec3, color: [u8; 3]) {
        let color = Vec3::from_array(color.map(f32::from)) / 255.0;
        self.line::<true>(camera.project(start), camera.project(end), |_| color, 1.0);
    }

    pub(crate) fn tip_hair_line(
        &mut self,
        camera: Camera,
        start: Vec3,
        end: Vec3,
        midpoint: Option<Vec3>,
        color: impl Into<HairColors>,
        alpha: f32,
        widths: HairWidths,
    ) {
        if alpha <= 0.0 {
            return;
        }

        let color = color.into();
        let [first_color, second_color] = if midpoint.is_some() {
            color.split()
        } else {
            [color; 2]
        };
        let widths = HairWidths {
            cap: widths.cap.clamp(1.0, f32::from(MAX_ROOT_LINE_WIDTH)),
            ..widths
        };
        let (first_widths, second_widths) = if midpoint.is_some() {
            let middle = (widths.start + widths.end) * 0.5;
            (
                HairWidths {
                    end: middle,
                    ..widths
                },
                HairWidths {
                    start: middle,
                    ..widths
                },
            )
        } else {
            (widths, widths)
        };
        let first_end = midpoint.unwrap_or(end);
        if alpha >= 1.0 {
            self.tapered_hair_line(
                camera,
                start,
                first_end,
                first_widths.start,
                first_widths.end,
                first_widths.cap,
                first_color,
            );
            if let Some(midpoint) = midpoint {
                self.tapered_hair_line(
                    camera,
                    midpoint,
                    end,
                    second_widths.start,
                    second_widths.end,
                    second_widths.cap,
                    second_color,
                );
            }
            return;
        }

        let first_end = camera.project(first_end);
        let join = self.blend_tip_segment(
            camera.project(start),
            first_end,
            first_color.sample(true),
            alpha,
            first_widths,
            NO_JOIN_PIXELS,
        );
        if midpoint.is_some() {
            self.blend_tip_segment(
                first_end,
                camera.project(end),
                second_color.sample(true),
                alpha,
                second_widths,
                join,
            );
        }
    }

    fn blend_tip_segment(
        &mut self,
        start: Vec3,
        end: Vec3,
        color: impl Fn(f32) -> Vec3,
        alpha: f32,
        widths: HairWidths,
        skip_pixels: [usize; MAX_ROOT_LINE_WIDTH as usize],
    ) -> [usize; MAX_ROOT_LINE_WIDTH as usize] {
        let span = end - start;
        let along = usize::from(span.y.abs() >= span.x.abs());
        let across = 1 - along;
        let size = [self.width, self.height];
        let stride = [1, self.width];
        let end_row = end[along].floor();
        let mut join = NO_JOIN_PIXELS;

        // Read opaque depth without writing it. A split stroke shares the
        // band that its first piece already blended at the join.
        for (pixel, point, progress) in stroke_samples(start, end, along, size[along]) {
            let row = pixel * stride[along];
            let color = color(progress);
            for (offset, side) in widths
                .band(point[across], progress, size[across])
                .enumerate()
            {
                let index = row + side * stride[across];
                if point.z > self.depth[index] && !skip_pixels.contains(&index) {
                    self.blend(index, color, alpha);
                    if pixel as f32 == end_row {
                        join[offset] = index;
                    }
                }
            }
        }
        join
    }

    pub(crate) fn tapered_hair_line(
        &mut self,
        camera: Camera,
        start: Vec3,
        end: Vec3,
        start_width: f32,
        end_width: f32,
        root_width: f32,
        color: impl Into<HairColors>,
    ) {
        let color = color.into();
        let flat = color.flat_color();
        if root_width <= 1.0 || (start_width <= 1.0 && end_width <= 1.0) {
            if let Some(first) = flat {
                self.hair_line(camera, start, end, first);
            } else {
                self.line::<true>(
                    camera.project(start),
                    camera.project(end),
                    color.sample(true),
                    1.0,
                );
            }
            return;
        }

        let start = camera.project(start);
        let end = camera.project(end);
        let span = end - start;
        let along = usize::from(span.y.abs() >= span.x.abs());
        let across = 1 - along;
        let size = [self.width, self.height];
        let stride = [1, self.width];
        let widths = HairWidths {
            start: start_width,
            end: end_width,
            cap: root_width.clamp(1.0, f32::from(MAX_ROOT_LINE_WIDTH)),
        };
        let [r, g, b] = flat.unwrap_or(color.colors[0]);
        let solid = [r, g, b, 255];
        let gradient = flat.is_none().then(|| color.sample(false));

        // Sample once per row or column so a stroke never exceeds four pixels
        // across its dominant axis, even when the centerline crosses a pixel edge.
        for (pixel, point, progress) in stroke_samples(start, end, along, size[along]) {
            let row = pixel * stride[along];
            let color = gradient.as_ref().map_or(solid, |gradient| {
                let [r, g, b] = gradient(progress)
                    .to_array()
                    .map(|value| value.round() as u8);
                [r, g, b, 255]
            });
            for side in widths.band(point[across], progress, size[across]) {
                let index = row + side * stride[across];
                if point.z > self.depth[index] {
                    self.pixels[index * 4..index * 4 + 4].copy_from_slice(&color);
                    self.depth[index] = point.z;
                }
            }
        }
    }

    fn line<const WRITE_DEPTH: bool>(
        &mut self,
        start: Vec3,
        end: Vec3,
        color: impl Fn(f32) -> Vec3,
        opacity: f32,
    ) {
        let span = (end - start).abs().truncate();
        let steps = (span.max_element().ceil() as u32).max(1);
        for step in 0..=steps {
            let progress = step as f32 / steps as f32;
            let point = start.lerp(end, progress);
            if point.x >= 0.0
                && point.x < self.width as f32
                && point.y >= 0.0
                && point.y < self.height as f32
            {
                let index = point.y as usize * self.width + point.x as usize;
                if point.z > self.depth[index] {
                    self.blend(index, color(progress), opacity);
                    if WRITE_DEPTH {
                        self.depth[index] = point.z;
                    }
                }
            }
        }
    }

    pub(crate) fn reach_sphere(&mut self, camera: Camera, center: Vec3, radius: f32) {
        for axes in [[Vec3::X, Vec3::Y], [Vec3::Y, Vec3::Z], [Vec3::Z, Vec3::X]] {
            self.reach_circle(camera, center, radius, axes, 0.22);
        }
        self.reach_circle(camera, center, radius, [camera.right, camera.up], 0.58);
    }

    fn reach_circle(
        &mut self,
        camera: Camera,
        center: Vec3,
        radius: f32,
        axes: [Vec3; 2],
        opacity: f32,
    ) {
        const STEPS: usize = 128;
        const WIRE: Vec3 = Vec3::new(0.25, 0.35, 0.46);
        let [x, y] = axes;
        let mut previous = camera.project(center + radius * x);
        for step in 1..=STEPS {
            let (sin, cos) = (std::f32::consts::TAU * step as f32 / STEPS as f32).sin_cos();
            let next = camera.project(center + radius * (cos * x + sin * y));
            // The avatar hides the far-side wires. Passing air can still draw across them.
            self.line::<false>(previous, next, |_| WIRE, opacity);
            previous = next;
        }
    }

    pub(crate) fn ellipsoid(&mut self, camera: Camera, shape: Ellipsoid, color: Vec3) {
        let center = camera.project(shape.center);
        let extent = Vec2::new(
            (camera.right * shape.radii).length(),
            (camera.up * shape.radii).length(),
        ) * camera.scale;
        let (xs, ys) = self.pixel_rect(center.truncate() - extent, center.truncate() + extent);
        // Intersect orthographic rays in the ellipsoid's unit sphere coordinates.
        let right = shape.unit_offset(camera.right / camera.scale);
        let down = shape.unit_offset(-camera.up / camera.scale);
        let toward = shape.unit_offset(camera.toward);
        let a = toward.length_squared();
        for y in ys {
            for x in xs.clone() {
                let pixel = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - center.truncate();
                let offset = pixel.x * right + pixel.y * down;
                let b = offset.dot(toward);
                let discriminant = b * b - a * (offset.length_squared() - 1.0);
                let index = y * self.width + x;
                if discriminant >= 0.0
                    && center.z + (-b + discriminant.sqrt()) / a > self.depth[index]
                {
                    self.blend(index, color, 0.5);
                }
            }
        }
    }

    fn pixel_rect(
        &self,
        low: Vec2,
        high: Vec2,
    ) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let width = self.width;
        let height = self.height;
        (
            (low.x.floor() as usize).min(width)..(high.x.ceil() as usize).min(width),
            (low.y.floor() as usize).min(height)..(high.y.ceil() as usize).min(height),
        )
    }

    fn blend(&mut self, index: usize, color: Vec3, alpha: f32) {
        let pixel = &mut self.pixels[index * 4..index * 4 + 3];
        for (byte, channel) in pixel.iter_mut().zip(color.to_array()) {
            *byte = ((1.0 - alpha) * f32::from(*byte) + alpha * channel * 255.0).round() as u8;
        }
    }
}

fn stroke_samples(
    start: Vec3,
    end: Vec3,
    along: usize,
    extent: usize,
) -> impl Iterator<Item = (usize, Vec3, f32)> {
    let first = start[along].min(end[along]).floor() as usize;
    let last = (start[along].max(end[along]).floor() + 1.0) as usize;
    let span = end[along] - start[along];
    let inverse_span = span.recip();
    (first..last.min(extent)).map(move |pixel| {
        let progress = if span == 0.0 {
            u8::from(end.z > start.z) as f32
        } else {
            ((pixel as f32 + 0.5 - start[along]) * inverse_span).clamp(0.0, 1.0)
        };
        (pixel, start.lerp(end, progress), progress)
    })
}

// Piecewise rainbow in the same order as the FluidX3D streamline visualization.
fn rainbow(value: f32) -> Vec3 {
    const STOPS: [(f32, Vec3); 7] = [
        (0.0, Vec3::ZERO),
        (1.0 / 6.0, Vec3::new(0.4, 0.0, 0.5)),
        (2.0 / 6.0, Vec3::Z),
        (0.5, Vec3::new(0.0, 1.0, 1.0)),
        (4.0 / 6.0, Vec3::Y),
        (0.8, Vec3::new(1.0, 1.0, 0.0)),
        (1.0, Vec3::X),
    ];
    let value = value.clamp(0.0, 1.0);
    let next = STOPS
        .partition_point(|&(threshold, _)| threshold < value)
        .clamp(1, STOPS.len() - 1);
    let (start, low) = STOPS[next - 1];
    let (end, high) = STOPS[next];
    low.lerp(high, (value - start) / (end - start))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hair::ROOT_SRGB;

    const TEST_ACCENT: [u8; 3] = [56, 43, 81];
    const THIN_HAIR: HairWidths = HairWidths {
        start: 1.0,
        end: 1.0,
        cap: 1.0,
    };

    #[test]
    fn hair_lines_keep_their_colors_at_one_pixel_with_depth_testing() {
        const WIDTH: usize = 5;
        const HEIGHT: usize = 5;
        let camera = Camera {
            right: Vec3::X,
            up: Vec3::Y,
            toward: Vec3::Z,
            light: Vec3::Z,
            center: Vec3::ZERO,
            offset: Vec2::ZERO,
            scale: 1.0,
        };
        let start = Vec3::new(2.25, -0.25, 0.5);
        let end = Vec3::new(2.25, -4.25, 0.5);
        let behind = 0.25 * Vec3::Z;
        for shade in [ROOT_SRGB, TEST_ACCENT] {
            let mut pixels = [0; WIDTH * HEIGHT * 4];
            let mut depth = [0.0; WIDTH * HEIGHT];
            let mut surface = Surface::new(WIDTH as u32, HEIGHT as u32, &mut pixels, &mut depth);
            surface.clear();
            surface.depth[2 * WIDTH + 2] = 1.0;

            surface.hair_line(camera, start, end, shade);
            surface.tip_hair_line(
                camera,
                start - behind,
                end - behind,
                None,
                [255, 0, 0],
                1.0,
                THIN_HAIR,
            );

            let [r, g, b] = shade;
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let (expected_color, expected_depth) = match (x, y) {
                        (2, 2) => (BACKGROUND, 1.0),
                        (2, _) => ([r, g, b, 255], 0.5),
                        _ => (BACKGROUND, f32::NEG_INFINITY),
                    };
                    let index = y * WIDTH + x;
                    assert_eq!(surface.pixels.as_chunks::<4>().0[index], expected_color);
                    assert_eq!(surface.depth[index], expected_depth);
                }
            }
        }
    }

    #[test]
    fn translucent_tips_blend_once_and_respect_opaque_depth() {
        const WIDTH: usize = 3;
        const HEIGHT: usize = 3;
        let camera = Camera {
            right: Vec3::X,
            up: Vec3::Y,
            toward: Vec3::Z,
            light: Vec3::Z,
            center: Vec3::ZERO,
            offset: Vec2::ZERO,
            scale: 1.0,
        };
        let mut pixels = [0; WIDTH * HEIGHT * 4];
        let mut depth = [0.0; WIDTH * HEIGHT];
        let mut surface = Surface::new(WIDTH as u32, HEIGHT as u32, &mut pixels, &mut depth);
        surface.clear();
        surface.depth[WIDTH] = 0.25;
        surface.depth[WIDTH + 1] = 1.0;

        let start = Vec3::new(0.10, -1.25, 0.5);
        let end = Vec3::new(0.80, -1.25, 0.5);
        surface.tip_hair_line(camera, start, end, None, TEST_ACCENT, 0.5, THIN_HAIR);
        surface.tip_hair_line(
            camera,
            start + Vec3::X,
            end + Vec3::X,
            None,
            ROOT_SRGB,
            0.66,
            THIN_HAIR,
        );
        surface.tip_hair_line(
            camera,
            start + 2.0 * Vec3::X,
            end + 2.0 * Vec3::X,
            None,
            ROOT_SRGB,
            0.66,
            THIN_HAIR,
        );

        assert_eq!(camera.depth(start), 0.5);
        for (index, &pixel) in surface.pixels.as_chunks::<4>().0.iter().enumerate() {
            let expected_color = match index {
                WIDTH => [143, 139, 160, 255],
                index if index == WIDTH + 2 => [106, 101, 122, 255],
                _ => BACKGROUND,
            };
            assert_eq!(pixel, expected_color);
        }
        assert_eq!(surface.depth[WIDTH], 0.25);
        assert_eq!(surface.depth[WIDTH + 1], 1.0);
        assert_eq!(surface.depth[WIDTH + 2], f32::NEG_INFINITY);
    }

    #[test]
    fn translucent_split_tip_blends_the_shared_midpoint_once() {
        const SIDE: usize = 3;
        let camera = Camera {
            right: Vec3::X,
            up: Vec3::Y,
            toward: Vec3::Z,
            light: Vec3::Z,
            center: Vec3::ZERO,
            offset: Vec2::ZERO,
            scale: 1.0,
        };
        let mut pixels = [0; SIDE * SIDE * 4];
        let mut depth = [0.0; SIDE * SIDE];
        let mut surface = Surface::new(SIDE as u32, SIDE as u32, &mut pixels, &mut depth);
        surface.clear();
        let start = Vec3::new(0.5, -1.5, 0.5);
        let midpoint = Vec3::new(1.5, -1.5, 0.5);
        let end = Vec3::new(1.55, -2.5, 0.5);
        surface.tip_hair_line(
            camera,
            start,
            end,
            Some(midpoint),
            TEST_ACCENT,
            0.5,
            THIN_HAIR,
        );

        for (index, &pixel) in surface.pixels.as_chunks::<4>().0.iter().enumerate() {
            let expected = if [SIDE, SIDE + 1, 2 * SIDE + 1].contains(&index) {
                [143, 139, 160, 255]
            } else {
                BACKGROUND
            };
            assert_eq!(pixel, expected);
        }
        assert!(
            surface
                .depth
                .iter()
                .all(|&depth| depth == f32::NEG_INFINITY)
        );
    }

    #[test]
    fn translucent_split_tip_tapers_without_reblending_the_join_band() {
        const SIDE: usize = 9;
        let camera = Camera {
            right: Vec3::X,
            up: Vec3::Y,
            toward: Vec3::Z,
            light: Vec3::Z,
            center: Vec3::ZERO,
            offset: Vec2::ZERO,
            scale: 1.0,
        };
        let mut pixels = [0; SIDE * SIDE * 4];
        let mut depth = [0.0; SIDE * SIDE];
        let mut surface = Surface::new(SIDE as u32, SIDE as u32, &mut pixels, &mut depth);
        surface.clear();
        let blocked = 4 * SIDE + 4;
        surface.depth[blocked] = 0.75;
        surface.tip_hair_line(
            camera,
            Vec3::new(4.25, -0.5, 0.5),
            Vec3::new(4.25, -8.5, 0.5),
            Some(Vec3::new(4.25, -4.5, 0.5)),
            TEST_ACCENT,
            0.5,
            HairWidths {
                start: 4.0,
                end: 1.0,
                cap: 4.0,
            },
        );

        let bands = [2..6, 2..6, 3..6, 3..6, 3..6, 3..5, 3..5, 4..5, 4..5];
        for (y, band) in bands.iter().enumerate() {
            for x in 0..SIDE {
                let index = y * SIDE + x;
                let expected = if band.contains(&x) && index != blocked {
                    [143, 139, 160, 255]
                } else {
                    BACKGROUND
                };
                assert_eq!(surface.pixels.as_chunks::<4>().0[index], expected);
                assert_eq!(
                    surface.depth[index],
                    if index == blocked {
                        0.75
                    } else {
                        f32::NEG_INFINITY
                    }
                );
            }
        }
    }

    #[test]
    fn tapered_hair_lines_fill_centered_bands_and_respect_depth() {
        const SIZE: usize = 9;
        let camera = Camera {
            right: Vec3::X,
            up: Vec3::Y,
            toward: Vec3::Z,
            light: Vec3::Z,
            center: Vec3::ZERO,
            offset: Vec2::ZERO,
            scale: 1.0,
        };
        for vertical in [false, true] {
            let index_at = |along, across| {
                if vertical {
                    along * SIZE + across
                } else {
                    across * SIZE + along
                }
            };
            let mut pixels = [0; SIZE * SIZE * 4];
            let mut depth = [0.0; SIZE * SIZE];
            let mut surface = Surface::new(SIZE as u32, SIZE as u32, &mut pixels, &mut depth);
            surface.clear();
            surface.depth[index_at(0, 2)] = 1.0;
            let point_at = |along: f32, z| {
                if vertical {
                    Vec3::new(4.25, -along, z)
                } else {
                    Vec3::new(along, -4.25, z)
                }
            };
            let shade = TEST_ACCENT;
            surface.tapered_hair_line(
                camera,
                point_at(0.5, 0.5),
                point_at(8.5, 0.5),
                4.0,
                1.0,
                4.0,
                shade,
            );
            surface.tapered_hair_line(
                camera,
                point_at(0.5, 0.25),
                point_at(8.5, 0.25),
                4.0,
                1.0,
                4.0,
                ROOT_SRGB,
            );

            let [red, green, blue] = shade;
            let color = [red, green, blue, 255];
            let expected = [2..6, 2..6, 3..6, 3..6, 3..6, 3..5, 3..5, 4..5, 4..5];
            for (along, band) in expected.iter().enumerate() {
                for across in 0..SIZE {
                    let (color, depth) = if (along, across) == (0, 2) {
                        (BACKGROUND, 1.0)
                    } else if band.contains(&across) {
                        (color, 0.5)
                    } else {
                        (BACKGROUND, f32::NEG_INFINITY)
                    };
                    let index = index_at(along, across);
                    assert_eq!(surface.pixels.as_chunks::<4>().0[index], color);
                    assert_eq!(surface.depth[index], depth);
                }
            }
        }
    }

    #[test]
    fn hair_gradients_follow_stroke_progress_through_the_tip_join() {
        const SIZE: usize = 9;
        let camera = Camera {
            right: Vec3::X,
            up: Vec3::Y,
            toward: Vec3::Z,
            light: Vec3::Z,
            center: Vec3::ZERO,
            offset: Vec2::ZERO,
            scale: 1.0,
        };
        let start = Vec3::new(0.5, -4.5, 0.5);
        let middle = Vec3::new(4.5, -4.5, 0.5);
        let end = Vec3::new(8.5, -4.5, 0.5);
        let colors = [[20, 40, 60], [100, 120, 140]];
        let mut pixels = [0; SIZE * SIZE * 4];
        let mut depth = [0.0; SIZE * SIZE];
        let mut surface = Surface::new(SIZE as u32, SIZE as u32, &mut pixels, &mut depth);

        for width in [1.0, 3.0] {
            surface.clear();
            surface.tapered_hair_line(camera, start, end, width, width, width, colors);
            for (x, rgb) in [(0, colors[0]), (4, [60, 80, 100]), (8, colors[1])] {
                let index = 4 * SIZE + x;
                let [r, g, b] = rgb;
                assert_eq!(surface.pixels.as_chunks::<4>().0[index], [r, g, b, 255]);
                assert_eq!(surface.depth[index], 0.5);
            }
        }

        surface.clear();
        surface.tip_hair_line(camera, start, end, Some(middle), colors, 0.5, THIN_HAIR);
        for (x, rgb) in [(0, colors[0]), (4, [60, 80, 100]), (8, colors[1])] {
            let index = 4 * SIZE + x;
            let mut expected = BACKGROUND;
            for (dst, src) in expected.iter_mut().zip(rgb) {
                *dst = ((f32::from(*dst) + f32::from(src)) * 0.5).round() as u8;
            }
            assert_eq!(surface.pixels.as_chunks::<4>().0[index], expected);
            assert_eq!(surface.depth[index], f32::NEG_INFINITY);
        }
    }

    #[test]
    fn highlight_band_has_flat_flanks_and_plateau_within_a_single_chord() {
        const SIZE: usize = 17;
        const ROW: usize = 8 * SIZE;
        let camera = Camera {
            right: Vec3::X,
            up: Vec3::Y,
            toward: Vec3::Z,
            light: Vec3::Z,
            center: Vec3::ZERO,
            offset: Vec2::ZERO,
            scale: 1.0,
        };
        let start = Vec3::new(0.5, -8.5, 0.5);
        let middle = Vec3::new(8.5, -8.5, 0.5);
        let end = Vec3::new(16.5, -8.5, 0.5);
        // Keep the 50% blend with BACKGROUND away from channel rounding ties.
        let base = [11, 21, 31];
        let highlight = [91, 101, 111];
        let mut pixels = [0; SIZE * SIZE * 4];
        let mut depth = [0.0; SIZE * SIZE];
        let mut surface = Surface::new(SIZE as u32, SIZE as u32, &mut pixels, &mut depth);

        for width in [1.0, 3.0] {
            surface.clear();
            let ramp = HairColors::highlight_band(base, highlight, [-0.16 / 3.0, 0.0, 0.16 / 3.0]);
            surface.tapered_hair_line(camera, start, end, width, width, width, ramp);
            let row = &surface.pixels.as_chunks::<4>().0[ROW..ROW + SIZE];
            assert_eq!(&row[..3], &[[11, 21, 31, 255]; 3]);
            assert_eq!(row[3], [51, 61, 71, 255]);
            assert_eq!(&row[4..13], &[[91, 101, 111, 255]; 9]);
            assert_eq!(row[13], [51, 61, 71, 255]);
            assert_eq!(&row[14..], &[[11, 21, 31, 255]; 3]);
        }

        surface.clear();
        let ramp =
            HairColors::highlight_band(base, highlight, [-0.32 / 3.0, 0.1 / 3.0, 0.32 / 3.0]);
        surface.tip_hair_line(camera, start, end, Some(middle), ramp, 0.5, THIN_HAIR);
        for (x, rgb) in [(0, base), (6, highlight), (8, [51, 61, 71]), (16, base)] {
            let mut expected = BACKGROUND;
            for (dst, src) in expected.iter_mut().zip(rgb) {
                *dst = ((f32::from(*dst) + f32::from(src)) * 0.5).round() as u8;
            }
            assert_eq!(surface.pixels.as_chunks::<4>().0[ROW + x], expected);
        }
    }

    #[test]
    fn dark_root_fades_into_the_highlighted_tone_across_shared_chords() {
        const SIZE: usize = 17;
        const ROW: usize = 8 * SIZE;
        let camera = Camera {
            right: Vec3::X,
            up: Vec3::Y,
            toward: Vec3::Z,
            light: Vec3::Z,
            center: Vec3::ZERO,
            offset: Vec2::ZERO,
            scale: 1.0,
        };
        let start = Vec3::new(0.5, -8.5, 0.5);
        let middle = Vec3::new(8.5, -8.5, 0.5);
        let end = Vec3::new(16.5, -8.5, 0.5);
        let dark = [8, 20, 32];
        let base = [48, 68, 88];
        let highlight = [148, 168, 188];
        let band = [-0.32 / 3.0, 0.0, 0.32 / 3.0];
        let mut pixels = [0; SIZE * SIZE * 4];
        let mut depth = [0.0; SIZE * SIZE];
        let mut surface = Surface::new(SIZE as u32, SIZE as u32, &mut pixels, &mut depth);

        for width in [1.0, 3.0] {
            surface.clear();
            let color = HairColors::strand(dark, base, highlight, [-0.025, 0.025, 0.075], band);
            surface.tapered_hair_line(camera, start, end, width, width, width, color);
            for (x, rgb) in [
                (0, dark),
                (4, dark),
                (6, [43, 57, 71]),
                (8, [78, 94, 110]),
                (16, base),
            ] {
                let [r, g, b] = rgb;
                assert_eq!(surface.pixels.as_chunks::<4>().0[ROW + x], [r, g, b, 255]);
            }
        }

        surface.clear();
        let color = HairColors::strand(dark, base, highlight, [-0.025, 0.0125, 0.075], band);
        surface.tip_hair_line(camera, start, end, Some(middle), color, 0.5, THIN_HAIR);
        let mut expected = BACKGROUND;
        for (dst, src) in expected.iter_mut().zip([43_u8, 57, 71]) {
            *dst = ((f32::from(*dst) + f32::from(src)) * 0.5).round() as u8;
        }
        assert_eq!(surface.pixels.as_chunks::<4>().0[ROW + 8], expected);
        assert_eq!(surface.depth[ROW + 8], f32::NEG_INFINITY);
    }

    #[test]
    fn camera_fits_the_avatar_and_sphere_in_wide_and_tall_views() {
        let body_min = Vec3::new(-0.8, 0.0, -0.2);
        let body_max = Vec3::new(0.8, 1.6, 0.34);
        let center = Vec3::new(0.0, 1.42, -0.015);
        let radius = 1.0;
        for (width, height) in [(960, 720), (640, 960), (1280, 480)] {
            let viewport = Vec2::new(width as f32, height as f32);
            for yaw in [0.0, 0.6, 1.4, 2.3, 4.9] {
                for roll in [
                    0.0,
                    0.7,
                    core::f32::consts::FRAC_PI_2,
                    core::f32::consts::PI,
                ] {
                    let world_to_avatar = Quat::from_rotation_z(-roll);
                    let camera = Camera::new(
                        viewport,
                        yaw,
                        world_to_avatar,
                        (body_min, body_max),
                        center,
                        radius,
                        None,
                    );
                    let local_down = world_to_avatar * Vec3::NEG_Y;
                    assert!(camera.project(center + local_down).y > camera.project(center).y);
                    let inside_margin = |point| {
                        let pixels = camera.project(point).truncate();
                        assert!(pixels.cmpge(viewport * 0.049).all());
                        assert!(pixels.cmple(viewport * 0.951).all());
                    };
                    for x in [body_min.x, body_max.x] {
                        for y in [body_min.y, body_max.y] {
                            for z in [body_min.z, body_max.z] {
                                inside_margin(Vec3::new(x, y, z));
                            }
                        }
                    }
                    for edge in [camera.right, -camera.right, camera.up, -camera.up] {
                        inside_margin(center + radius * edge);
                    }
                }
            }
        }
    }

    #[test]
    fn orbit_keeps_the_initial_projection_scale() {
        let viewport = Vec2::new(960.0, 720.0);
        let bounds = (Vec3::new(-0.8, 0.0, -0.34), Vec3::new(0.8, 1.6, 0.34));
        let center = Vec3::new(0.0, 1.42, -0.015);
        let camera =
            |yaw, scale| Camera::new(viewport, yaw, Quat::IDENTITY, bounds, center, 0.75, scale);
        let scale = camera(165.0_f32.to_radians(), None).scale;
        for yaw in [0.0, 1.6, 4.7, 5.5] {
            let camera = camera(yaw, Some(scale));
            let projected_center = camera.project(center);
            let projected_right = camera.project(center + camera.right);
            let projected_up = camera.project(center + camera.up);
            assert!((projected_right.x - projected_center.x - scale).abs() < 1e-4);
            assert!((projected_center.y - projected_up.y - scale).abs() < 1e-4);
        }
    }
}
