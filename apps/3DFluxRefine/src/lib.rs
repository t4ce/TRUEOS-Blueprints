#![no_std]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use trueos_picasso::cam::{Camera, FlyCam, Projection, Quaternion, Wasd};

pub const ZOO_MESHES_BIN: &[u8] = include_bytes!("../assets/zoo_meshes.bin");

pub const CAPTURE_SIZE: u32 = 256;
pub const CAPTURE_RGBA_BYTES: usize = (CAPTURE_SIZE * CAPTURE_SIZE * 4) as usize;
pub const PALETTE_DIM: u32 = 64;
pub const PALETTE_PITCH: u32 = PALETTE_DIM * 4;
pub const PALETTE_BYTES: usize = (PALETTE_DIM * PALETTE_DIM * 4) as usize;
pub const MAX_CLIPPED_TRIANGLES: usize = 2048;
pub const VERTEX_STRIDE_BYTES: usize = 20; // [clip_x, clip_y, clip_z, u, v]
pub const DEFAULT_ZNEAR: f32 = 0.08;
pub const DEFAULT_ZFAR: f32 = 25.0;
pub const DEFAULT_YFOV_RAD: f32 = 42.0 * core::f32::consts::PI / 180.0;
pub const DEFAULT_ORBIT_YAW: f32 = 0.55;
pub const DEFAULT_ORBIT_ELEVATION: f32 = 0.28;
pub const DEFAULT_ORBIT_DISTANCE: f32 = 2.35;
pub const MIN_ORBIT_DISTANCE: f32 = 0.8;
pub const MAX_ORBIT_DISTANCE: f32 = 6.0;
pub const MAX_ORBIT_ELEVATION: f32 = core::f32::consts::FRAC_PI_2 - 0.04;

pub const COMMON_3DRF_DIR: &str = "/common/3DRF";

#[derive(Clone, Debug)]
pub struct AnimalMesh {
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

impl AnimalMesh {
    /// Decode all animals from the embedded `ZOO1` binary bundle.
    pub fn decode_bundle(bytes: &[u8]) -> Result<Vec<Self>, &'static str> {
        if bytes.len() < 8 || &bytes[0..4] != b"ZOO1" {
            return Err("invalid ZOO1 header");
        }
        let mut cursor = 4usize;
        let count = read_u32(bytes, &mut cursor)? as usize;
        if count == 0 || count > 64 {
            return Err("invalid animal count");
        }
        let mut animals = Vec::with_capacity(count);
        for _ in 0..count {
            let name_len = *bytes.get(cursor).ok_or("truncated name length")? as usize;
            cursor += 1;
            let name_end = cursor.checked_add(name_len).ok_or("name length overflow")?;
            let name_bytes = bytes.get(cursor..name_end).ok_or("truncated name")?;
            let name = core::str::from_utf8(name_bytes)
                .map_err(|_| "invalid utf8 animal name")?;
            cursor = name_end;

            let vertex_count = read_u32(bytes, &mut cursor)? as usize;
            let tri_count = read_u32(bytes, &mut cursor)? as usize;
            if vertex_count == 0 || tri_count == 0 {
                return Err("empty animal mesh");
            }
            let mut positions = Vec::with_capacity(vertex_count);
            for _ in 0..vertex_count {
                let x = read_f32(bytes, &mut cursor)?;
                let y = read_f32(bytes, &mut cursor)?;
                let z = read_f32(bytes, &mut cursor)?;
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return Err("non-finite vertex position");
                }
                positions.push([x, y, z]);
            }
            let mut triangles = Vec::with_capacity(tri_count);
            for _ in 0..tri_count {
                let i0 = read_u32(bytes, &mut cursor)?;
                let i1 = read_u32(bytes, &mut cursor)?;
                let i2 = read_u32(bytes, &mut cursor)?;
                if i0 as usize >= vertex_count
                    || i1 as usize >= vertex_count
                    || i2 as usize >= vertex_count
                {
                    return Err("triangle index out of range");
                }
                triangles.push([i0, i1, i2]);
            }
            animals.push(Self {
                name: String::from(name),
                positions,
                triangles,
            });
        }
        Ok(animals)
    }

    pub fn base_albedo(&self) -> [f32; 3] {
        match self.name.as_str() {
            "Bear" => [0.48, 0.34, 0.24],
            "Cat" => [0.82, 0.56, 0.34],
            "Cow" => [0.84, 0.80, 0.73],
            "Goat" => [0.74, 0.66, 0.54],
            "Horse" => [0.56, 0.35, 0.22],
            "Kangaroo" => [0.72, 0.52, 0.33],
            "Pig" => [0.86, 0.64, 0.60],
            "Rat" => [0.54, 0.53, 0.56],
            _ => [0.76, 0.74, 0.71],
        }
    }

    pub fn bounds_center_and_radius(&self) -> ([f32; 3], f32) {
        let mut mn = [f32::MAX; 3];
        let mut mx = [f32::MIN; 3];
        for p in &self.positions {
            for k in 0..3 {
                mn[k] = mn[k].min(p[k]);
                mx[k] = mx[k].max(p[k]);
            }
        }
        let center = [
            0.5 * (mn[0] + mx[0]),
            0.5 * (mn[1] + mx[1]),
            0.5 * (mn[2] + mx[2]),
        ];
        let mut max_r2 = 0.0f32;
        for p in &self.positions {
            let dx = p[0] - center[0];
            let dy = p[1] - center[1];
            let dz = p[2] - center[2];
            max_r2 = max_r2.max(dx * dx + dy * dy + dz * dz);
        }
        (center, libm::sqrtf(max_r2))
    }
}

fn read_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, &'static str> {
    let end = cursor.checked_add(4).ok_or("u32 offset overflow")?;
    let slice = bytes.get(*cursor..end).ok_or("truncated u32")?;
    *cursor = end;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_f32(bytes: &[u8], cursor: &mut usize) -> Result<f32, &'static str> {
    Ok(f32::from_bits(read_u32(bytes, cursor)?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderMode {
    FluxClay,
    BiomeTris,
    N64Tris,
    NormalCue,
}

impl ShaderMode {
    pub const ALL: [Self; 4] = [
        Self::FluxClay,
        Self::BiomeTris,
        Self::N64Tris,
        Self::NormalCue,
    ];

    pub const fn next(self) -> Self {
        match self {
            Self::FluxClay => Self::BiomeTris,
            Self::BiomeTris => Self::N64Tris,
            Self::N64Tris => Self::NormalCue,
            Self::NormalCue => Self::FluxClay,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::FluxClay => "FluxClay",
            Self::BiomeTris => "BiomeTris",
            Self::N64Tris => "N64Tris",
            Self::NormalCue => "NormalCue",
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::FluxClay => "fluxclay",
            Self::BiomeTris => "biometris",
            Self::N64Tris => "n64tris",
            Self::NormalCue => "normalcue",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackdropPreset {
    pub name: &'static str,
    pub rgba: [u8; 4],
}

pub const BACKDROPS: [BackdropPreset; 4] = [
    BackdropPreset {
        name: "StudioSlate",
        rgba: [116, 126, 140, 255],
    },
    BackdropPreset {
        name: "MeadowHaze",
        rgba: [126, 138, 122, 255],
    },
    BackdropPreset {
        name: "DarkN64",
        rgba: [34, 38, 46, 255],
    },
    BackdropPreset {
        name: "WarmDaylight",
        rgba: [168, 162, 150, 255],
    },
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MoveInput {
    pub w: bool,
    pub a: bool,
    pub s: bool,
    pub d: bool,
    pub q: bool,
    pub e: bool,
    pub z: bool,
    pub c: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraMode {
    Orbit,
    Fly,
}

impl CameraMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Orbit => "Orbit",
            Self::Fly => "FlyCam",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RigCam {
    pub mode: CameraMode,
    pub yaw: f32,
    pub elevation: f32,
    pub distance: f32,
    pub target: [f32; 3],
    pub fly: FlyCam,
}

impl Default for RigCam {
    fn default() -> Self {
        Self::new()
    }
}

impl RigCam {
    pub const fn new() -> Self {
        let initial = Camera {
            position: [0.0, 0.0, DEFAULT_ORBIT_DISTANCE],
            rotation: Quaternion::IDENTITY,
            projection: Projection::Perspective {
                yfov: DEFAULT_YFOV_RAD,
                znear: DEFAULT_ZNEAR,
                zfar: Some(DEFAULT_ZFAR),
                aspect_ratio: None,
            },
        };
        Self {
            mode: CameraMode::Orbit,
            yaw: DEFAULT_ORBIT_YAW,
            elevation: DEFAULT_ORBIT_ELEVATION,
            distance: DEFAULT_ORBIT_DISTANCE,
            target: [0.0, 0.0, 0.0],
            fly: FlyCam::new(initial, 2.2),
        }
    }

    pub fn reset(&mut self) {
        self.yaw = DEFAULT_ORBIT_YAW;
        self.elevation = DEFAULT_ORBIT_ELEVATION;
        self.distance = DEFAULT_ORBIT_DISTANCE;
        self.target = [0.0, 0.0, 0.0];
        if self.mode == CameraMode::Fly {
            self.fly.camera = self.orbit_camera();
        }
    }

    pub fn toggle_mode(&mut self) {
        match self.mode {
            CameraMode::Orbit => {
                self.fly.camera = self.orbit_camera();
                self.mode = CameraMode::Fly;
            }
            CameraMode::Fly => {
                // Re-derive orbit angles smoothly from current fly camera offset.
                let pos = self.fly.camera.position;
                let dx = pos[0] - self.target[0];
                let dy = pos[1] - self.target[1];
                let dz = pos[2] - self.target[2];
                let dist = libm::sqrtf(dx * dx + dy * dy + dz * dz);
                if dist > 0.05 {
                    self.distance = dist.clamp(MIN_ORBIT_DISTANCE, MAX_ORBIT_DISTANCE);
                    self.yaw = libm::atan2f(dx, dz);
                    let horiz = libm::sqrtf(dx * dx + dz * dz).max(1e-5);
                    self.elevation =
                        libm::atan2f(dy, horiz).clamp(-MAX_ORBIT_ELEVATION, MAX_ORBIT_ELEVATION);
                }
                self.mode = CameraMode::Orbit;
            }
        }
    }

    pub fn orbit_camera(&self) -> Camera {
        let yaw = Quaternion::from_axis_angle([0.0, 1.0, 0.0], self.yaw);
        let pitch = Quaternion::from_axis_angle([1.0, 0.0, 0.0], -self.elevation);
        let rotation = (yaw * pitch).normalized();
        let offset = rotation.rotate([0.0, 0.0, self.distance]);
        Camera {
            position: [
                self.target[0] + offset[0],
                self.target[1] + offset[1],
                self.target[2] + offset[2],
            ],
            rotation,
            projection: Projection::Perspective {
                yfov: DEFAULT_YFOV_RAD,
                znear: DEFAULT_ZNEAR,
                zfar: Some(DEFAULT_ZFAR),
                aspect_ratio: None,
            },
        }
    }

    pub fn active_camera(&self) -> Camera {
        match self.mode {
            CameraMode::Orbit => self.orbit_camera(),
            CameraMode::Fly => self.fly.camera,
        }
    }

    pub fn drag(&mut self, dx: f32, dy: f32) {
        match self.mode {
            CameraMode::Orbit => {
                const SENS: f32 = 0.008;
                self.yaw = libm::fmodf(self.yaw - dx * SENS, core::f32::consts::TAU);
                self.elevation =
                    (self.elevation + dy * SENS).clamp(-MAX_ORBIT_ELEVATION, MAX_ORBIT_ELEVATION);
            }
            CameraMode::Fly => {
                self.fly.look(dx, dy);
            }
        }
    }

    pub fn wheel(&mut self, ticks: i16) {
        match self.mode {
            CameraMode::Orbit => {
                self.distance = (self.distance * libm::expf(-(ticks as f32) * 0.12))
                    .clamp(MIN_ORBIT_DISTANCE, MAX_ORBIT_DISTANCE);
            }
            CameraMode::Fly => {
                let forward = self.fly.camera.rotation.rotate([0.0, 0.0, -1.0]);
                let step = ticks as f32 * 0.25;
                for k in 0..3 {
                    self.fly.camera.position[k] += forward[k] * step;
                }
            }
        }
    }

    /// Returns true if the camera pose changed.
    pub fn step_keys(&mut self, keys: MoveInput, dt: f32) -> bool {
        if dt <= 0.0 {
            return false;
        }
        let dt = dt.min(0.1);
        match self.mode {
            CameraMode::Orbit => {
                let mut changed = false;
                let yaw_dir = (keys.d as i8 - keys.a as i8) as f32;
                let zoom_dir = (keys.s as i8 - keys.w as i8) as f32;
                let elev_dir = (keys.e as i8 - keys.q as i8) as f32;
                if yaw_dir != 0.0 {
                    self.yaw = libm::fmodf(self.yaw + yaw_dir * 1.45 * dt, core::f32::consts::TAU);
                    changed = true;
                }
                if elev_dir != 0.0 {
                    self.elevation = (self.elevation + elev_dir * 1.05 * dt)
                        .clamp(-MAX_ORBIT_ELEVATION, MAX_ORBIT_ELEVATION);
                    changed = true;
                }
                if zoom_dir != 0.0 {
                    self.distance = (self.distance * libm::expf(zoom_dir * 1.25 * dt))
                        .clamp(MIN_ORBIT_DISTANCE, MAX_ORBIT_DISTANCE);
                    changed = true;
                }
                changed
            }
            CameraMode::Fly => {
                let before = self.fly.camera;
                self.fly.step(
                    Wasd {
                        w: keys.w,
                        a: keys.a,
                        s: keys.s,
                        d: keys.d,
                        q: keys.z,
                        e: keys.c,
                    },
                    dt,
                );
                let vert = (keys.e as i8 - keys.q as i8) as f32;
                if vert != 0.0 {
                    self.fly.camera.position[1] += vert * self.fly.speed() * dt;
                }
                self.fly.camera != before
            }
        }
    }
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = libm::sqrtf(dot3(v, v));
    if len <= 1e-8 || !len.is_finite() {
        [0.0, 1.0, 0.0]
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn to_u8(v: f32) -> u8 {
    let clamped = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.5
    };
    libm::roundf(clamped * 255.0) as u8
}

/// Computes an opaque RGBA8 per-triangle flat color for the active shader preset.
pub fn shade_triangle(
    mode: ShaderMode,
    world_normal: [f32; 3],
    view_normal: [f32; 3],
    view_dir: [f32; 3],
    albedo: [f32; 3],
) -> [u8; 4] {
    let n = normalize3(world_normal);
    let vn = normalize3(view_normal);
    let v = normalize3(view_dir);
    let ndotv = dot3(n, v).abs().clamp(0.0, 1.0);
    let rim = (1.0 - ndotv) * (1.0 - ndotv);

    let key_dir = normalize3([0.55, 0.72, 0.42]);
    let fill_dir = normalize3([-0.65, 0.25, -0.50]);
    let key_wrap = {
        let w = (0.5 * dot3(n, key_dir) + 0.5).clamp(0.0, 1.0);
        w * w
    };
    let fill_ndotl = dot3(n, fill_dir).max(0.0);
    let hemi_up = (0.5 * (n[1] + 1.0)).clamp(0.0, 1.0);

    // 3-point hemisphere irradiance
    let sky = [0.50f32, 0.60, 0.76];
    let ground = [0.40f32, 0.34, 0.28];
    let key_col = [1.00f32, 0.95, 0.88];
    let fill_col = [0.42f32, 0.48, 0.58];
    let hemi = lerp3(ground, sky, hemi_up);

    let rgb = match mode {
        ShaderMode::FluxClay => {
            let clay = [0.76f32, 0.74, 0.71];
            let mut out = [0.0f32; 3];
            for k in 0..3 {
                let lit = 0.48 * hemi[k]
                    + 0.58 * key_wrap * key_col[k]
                    + 0.14 * fill_ndotl * fill_col[k]
                    + 0.10 * rim;
                out[k] = (clay[k] * lit).clamp(0.14, 0.92);
            }
            out
        }
        ShaderMode::BiomeTris => {
            let mut out = [0.0f32; 3];
            for k in 0..3 {
                let lit = 0.48 * hemi[k]
                    + 0.62 * key_wrap * key_col[k]
                    + 0.14 * fill_ndotl * fill_col[k]
                    + 0.10 * rim;
                out[k] = (albedo[k] * lit).clamp(0.10, 0.94);
            }
            out
        }
        ShaderMode::N64Tris => {
            let head_dir = normalize3([0.35, 0.55, 0.75]);
            let ndotl = dot3(vn, head_dir).max(0.0);
            let lum = (0.20 + 0.80 * ndotl).clamp(0.15, 0.96);
            [lum, lum, lum]
        }
        ShaderMode::NormalCue => {
            let mut out = [0.0f32; 3];
            let clay = [0.78f32, 0.76, 0.73];
            for k in 0..3 {
                let lit = 0.48 * hemi[k] + 0.58 * key_wrap * key_col[k] + 0.10 * rim;
                let base = (clay[k] * lit).clamp(0.14, 0.92);
                let nc = (0.5 * vn[k] + 0.5).clamp(0.0, 1.0);
                out[k] = (0.75 * base + 0.25 * nc).clamp(0.10, 0.95);
            }
            out
        }
    };

    [to_u8(rgb[0]), to_u8(rgb[1]), to_u8(rgb[2]), 255]
}

/// Output buffers produced by `build_draw_buffers`.
pub struct FrameGeometry {
    /// Tightly packed `[clip_x, clip_y, clip_z, u, v]` vertices (20 bytes each).
    pub vertices: Vec<u8>,
    /// Sequential `u32` triangle list indices.
    pub indices: Vec<u8>,
    /// `64x64` RGBA8 palette buffer (16,384 bytes).
    pub palette: Vec<u8>,
    pub triangle_count: u32,
}

impl FrameGeometry {
    pub fn new() -> Self {
        Self {
            vertices: Vec::with_capacity(MAX_CLIPPED_TRIANGLES * 3 * VERTEX_STRIDE_BYTES),
            indices: Vec::with_capacity(MAX_CLIPPED_TRIANGLES * 3 * 4),
            palette: vec![255u8; PALETTE_BYTES],
            triangle_count: 0,
        }
    }
}

impl Default for FrameGeometry {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn to_camera_space(pos: [f32; 3], eye: [f32; 3], right: [f32; 3], up: [f32; 3], forward: [f32; 3]) -> [f32; 3] {
    let d = sub3(pos, eye);
    [dot3(d, right), dot3(d, up), dot3(d, forward)]
}

/// Clip a camera-space triangle against `z >= znear` (Sutherland-Hodgman single plane).
fn clip_near(tri: [[f32; 3]; 3], znear: f32) -> (usize, [[[f32; 3]; 3]; 2]) {
    let mut inside = [[0.0f32; 3]; 4];
    let mut count = 0usize;
    for i in 0..3 {
        let a = tri[i];
        let b = tri[(i + 1) % 3];
        let a_in = a[2] >= znear;
        let b_in = b[2] >= znear;
        if a_in {
            inside[count] = a;
            count += 1;
        }
        if a_in != b_in {
            let dz = b[2] - a[2];
            if dz.abs() > 1e-6 {
                let t = ((znear - a[2]) / dz).clamp(0.0, 1.0);
                inside[count] = [
                    a[0] + (b[0] - a[0]) * t,
                    a[1] + (b[1] - a[1]) * t,
                    znear,
                ];
                count += 1;
            }
        }
    }
    match count {
        3 => (1, [[inside[0], inside[1], inside[2]], [[0.0; 3]; 3]]),
        4 => (
            2,
            [
                [inside[0], inside[1], inside[2]],
                [inside[0], inside[2], inside[3]],
            ],
        ),
        _ => (0, [[[0.0; 3]; 3]; 2]),
    }
}

/// Projects and flat-shades the active animal into clip-space `[x, y, z, u, v]`
/// vertices and a `64x64` per-triangle nearest-sampled opaque RGBA8 palette.
pub fn build_draw_buffers(
    mesh: &AnimalMesh,
    camera: Camera,
    aspect: f32,
    shader: ShaderMode,
    out: &mut FrameGeometry,
) {
    out.vertices.clear();
    out.indices.clear();
    out.palette.fill(0);
    // Keep alpha opaque across the entire palette even for unused slots.
    for px in out.palette.chunks_exact_mut(4) {
        px[3] = 255;
    }

    let safe_aspect = if aspect.is_finite() && aspect > 0.05 {
        aspect
    } else {
        1.0
    };
    let (yfov, znear, zfar) = match camera.projection {
        Projection::Perspective {
            yfov, znear, zfar, ..
        } => (yfov, znear.max(0.01), zfar.unwrap_or(DEFAULT_ZFAR).max(1.0)),
        Projection::Orthographic { znear, zfar, .. } => {
            (DEFAULT_YFOV_RAD, znear.max(0.01), zfar.max(1.0))
        }
    };
    let focal_y = 1.0 / libm::tanf(yfov * 0.5);
    let focal_x = focal_y / safe_aspect;

    let rot = camera.rotation.normalized();
    let eye = camera.position;
    let right = rot.rotate([1.0, 0.0, 0.0]);
    let up = rot.rotate([0.0, 1.0, 0.0]);
    let forward = rot.rotate([0.0, 0.0, -1.0]);
    let inv_rot = Quaternion([-rot.0[0], -rot.0[1], -rot.0[2], rot.0[3]]);
    let albedo = mesh.base_albedo();

    let mut emitted = 0usize;
    let mut vert_index = 0u32;

    for &[i0, i1, i2] in &mesh.triangles {
        if emitted >= MAX_CLIPPED_TRIANGLES {
            break;
        }
        let p0 = mesh.positions[i0 as usize];
        let p1 = mesh.positions[i1 as usize];
        let p2 = mesh.positions[i2 as usize];

        let e1 = sub3(p1, p0);
        let e2 = sub3(p2, p0);
        let world_n = cross3(e1, e2);
        if dot3(world_n, world_n) <= 1e-12 {
            continue;
        }
        let centroid = [
            (p0[0] + p1[0] + p2[0]) / 3.0,
            (p0[1] + p1[1] + p2[1]) / 3.0,
            (p0[2] + p1[2] + p2[2]) / 3.0,
        ];
        let view_dir = sub3(eye, centroid);
        let view_n = inv_rot.rotate(world_n);
        let color = shade_triangle(shader, world_n, view_n, view_dir, albedo);

        let c0 = to_camera_space(p0, eye, right, up, forward);
        let c1 = to_camera_space(p1, eye, right, up, forward);
        let c2 = to_camera_space(p2, eye, right, up, forward);
        if c0[2] > zfar && c1[2] > zfar && c2[2] > zfar {
            continue;
        }

        let (sub_count, sub_tris) = clip_near([c0, c1, c2], znear);
        for sub_idx in 0..sub_count {
            if emitted >= MAX_CLIPPED_TRIANGLES {
                break;
            }
            let slot = emitted;
            let tx = (slot as u32) % PALETTE_DIM;
            let ty = (slot as u32) / PALETTE_DIM;
            let po = (slot) * 4;
            out.palette[po..po + 4].copy_from_slice(&color);

            let u = (tx as f32 + 0.5) / (PALETTE_DIM as f32);
            let v = (ty as f32 + 0.5) / (PALETTE_DIM as f32);

            let mut tri_ok = true;
            let mut verts = [[0.0f32; 5]; 3];
            for (k, vc) in sub_tris[sub_idx].iter().enumerate() {
                let z = vc[2].max(znear);
                let cx = (vc[0] * focal_x) / z;
                let cy = (vc[1] * focal_y) / z;
                let cz = ((zfar * (z - znear)) / (z * (zfar - znear))).clamp(0.0, 1.0);
                if !cx.is_finite() || !cy.is_finite() || !cz.is_finite() {
                    tri_ok = false;
                    break;
                }
                // Keep clip coordinates strictly bounded to avoid extreme rasterizer overflows.
                let cx = cx.clamp(-64.0, 64.0);
                let cy = cy.clamp(-64.0, 64.0);
                verts[k] = [cx, cy, cz, u, v];
            }
            if !tri_ok {
                continue;
            }
            for vert in &verts {
                for f in vert {
                    out.vertices.extend_from_slice(&f.to_le_bytes());
                }
                out.indices.extend_from_slice(&vert_index.to_le_bytes());
                vert_index += 1;
            }
            emitted += 1;
        }
    }

    out.triangle_count = emitted as u32;
}

/// Encode tightly packed straight RGBA8 pixels (`width * height * 4`) to PNG.
/// Forces alpha = 255 for every pixel so outputs are guaranteed opaque.
pub fn encode_opaque_rgba8_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row_bytes = width as usize * 4;
    assert_eq!(rgba.len(), row_bytes * height as usize);
    let mut rows = Vec::with_capacity(rgba.len() + height as usize);
    for row in rgba.chunks_exact(row_bytes) {
        rows.push(0); // PNG filter: None
        for px in row.chunks_exact(4) {
            rows.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    }
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&rows, 1);
    let mut png = Vec::with_capacity(compressed.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &compressed);
    write_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn write_png_chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend_from_slice(&(data.len() as u32).to_be_bytes());
    png.extend_from_slice(kind);
    png.extend_from_slice(data);
    let mut crc = !0u32;
    for byte in kind.iter().chain(data) {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    png.extend_from_slice(&(!crc).to_be_bytes());
}

/// CPU reference rasterizer used by tests and offline `hflux` smoke generation.
/// Matches the exact clip-space convention and z-buffer behavior of the GPU path.
pub fn rasterize_software_rgba8(
    mesh: &AnimalMesh,
    camera: Camera,
    width: u32,
    height: u32,
    shader: ShaderMode,
    backdrop: [u8; 4],
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut rgba = vec![0u8; w * h * 4];
    for px in rgba.chunks_exact_mut(4) {
        px.copy_from_slice(&[backdrop[0], backdrop[1], backdrop[2], 255]);
    }
    let mut depth = vec![1.0f32; w * h];
    let mut geom = FrameGeometry::new();
    build_draw_buffers(mesh, camera, width as f32 / height.max(1) as f32, shader, &mut geom);

    for t in 0..geom.triangle_count as usize {
        let base = t * 3 * VERTEX_STRIDE_BYTES;
        let read_v = |k: usize| -> [f32; 3] {
            let o = base + k * VERTEX_STRIDE_BYTES;
            [
                f32::from_le_bytes(geom.vertices[o..o + 4].try_into().unwrap()),
                f32::from_le_bytes(geom.vertices[o + 4..o + 8].try_into().unwrap()),
                f32::from_le_bytes(geom.vertices[o + 8..o + 12].try_into().unwrap()),
            ]
        };
        let v0 = read_v(0);
        let v1 = read_v(1);
        let v2 = read_v(2);
        let col = [
            geom.palette[t * 4],
            geom.palette[t * 4 + 1],
            geom.palette[t * 4 + 2],
            255u8,
        ];
        let to_scr = |v: [f32; 3]| -> [f32; 3] {
            [
                (v[0] * 0.5 + 0.5) * width as f32,
                (0.5 - v[1] * 0.5) * height as f32,
                v[2],
            ]
        };
        let s0 = to_scr(v0);
        let s1 = to_scr(v1);
        let s2 = to_scr(v2);
        let area = (s1[0] - s0[0]) * (s2[1] - s0[1]) - (s1[1] - s0[1]) * (s2[0] - s0[0]);
        if area.abs() < 1e-6 {
            continue;
        }
        let inv_area = 1.0 / area;
        let min_x = libm::floorf(s0[0].min(s1[0]).min(s2[0])).max(0.0) as usize;
        let max_x = libm::ceilf(s0[0].max(s1[0]).max(s2[0])).min(width as f32) as usize;
        let min_y = libm::floorf(s0[1].min(s1[1]).min(s2[1])).max(0.0) as usize;
        let max_y = libm::ceilf(s0[1].max(s1[1]).max(s2[1])).min(height as f32) as usize;

        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let w0 = ((s2[0] - s1[0]) * (py - s1[1]) - (s2[1] - s1[1]) * (px - s1[0])) * inv_area;
                let w1 = ((s0[0] - s2[0]) * (py - s2[1]) - (s0[1] - s2[1]) * (px - s2[0])) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let z = w0 * s0[2] + w1 * s1[2] + w2 * s2[2];
                    let idx = y * w + x;
                    if z >= 0.0 && z <= depth[idx] {
                        depth[idx] = z;
                        rgba[idx * 4..idx * 4 + 4].copy_from_slice(&col);
                    }
                }
            }
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_all_eight_zoo_animals_centered_and_normalized() {
        let animals = AnimalMesh::decode_bundle(ZOO_MESHES_BIN).expect("decode zoo_meshes.bin");
        assert_eq!(animals.len(), 8);
        let expected = ["Bear", "Cat", "Cow", "Goat", "Horse", "Kangaroo", "Pig", "Rat"];
        for (animal, want_name) in animals.iter().zip(expected.iter()) {
            assert_eq!(animal.name.as_str(), *want_name);
            let (center, radius) = animal.bounds_center_and_radius();
            for axis in center {
                assert!(axis.abs() < 1e-4, "{} center off: {center:?}", animal.name);
            }
            assert!(
                (radius - 1.0).abs() < 1e-3,
                "{} radius expected ~1.0, got {radius}",
                animal.name
            );
            assert!(animal.triangles.len() <= MAX_CLIPPED_TRIANGLES);
        }
    }

    #[test]
    fn orbit_and_flycam_emit_finite_clips_and_opaque_shaders() {
        let animals = AnimalMesh::decode_bundle(ZOO_MESHES_BIN).unwrap();
        let bear = &animals[0];
        let mut rig = RigCam::new();
        let mut geom = FrameGeometry::new();

        for shader in ShaderMode::ALL {
            build_draw_buffers(bear, rig.active_camera(), 1.0, shader, &mut geom);
            assert!(geom.triangle_count > 100);
            for t in 0..geom.triangle_count as usize {
                assert_eq!(geom.palette[t * 4 + 3], 255);
                let base = t * 3 * VERTEX_STRIDE_BYTES;
                for k in 0..3 {
                    let o = base + k * VERTEX_STRIDE_BYTES;
                    let cx = f32::from_le_bytes(geom.vertices[o..o + 4].try_into().unwrap());
                    let cy = f32::from_le_bytes(geom.vertices[o + 4..o + 8].try_into().unwrap());
                    let cz = f32::from_le_bytes(geom.vertices[o + 8..o + 12].try_into().unwrap());
                    let u = f32::from_le_bytes(geom.vertices[o + 12..o + 16].try_into().unwrap());
                    let v = f32::from_le_bytes(geom.vertices[o + 16..o + 20].try_into().unwrap());
                    assert!(cx.is_finite() && cy.is_finite() && cz.is_finite());
                    assert!((0.0..=1.0).contains(&cz));
                    assert!((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v));
                }
            }
        }

        // Toggle into FlyCam and drive straight through the mesh to stress near-plane clipping.
        rig.toggle_mode();
        assert_eq!(rig.mode, CameraMode::Fly);
        rig.step_keys(
            MoveInput {
                w: true,
                ..Default::default()
            },
            0.05,
        );
        rig.fly.camera.position = [0.0, 0.0, 0.25];
        build_draw_buffers(bear, rig.active_camera(), 1.0, ShaderMode::FluxClay, &mut geom);
        for chunk in geom.vertices.chunks_exact(4) {
            let f = f32::from_le_bytes(chunk.try_into().unwrap());
            assert!(f.is_finite());
        }
    }

    #[test]
    fn png_256x256_roundtrip_and_crc() {
        let animals = AnimalMesh::decode_bundle(ZOO_MESHES_BIN).unwrap();
        let rig = RigCam::new();
        let rgba = rasterize_software_rgba8(
            &animals[0],
            rig.active_camera(),
            CAPTURE_SIZE,
            CAPTURE_SIZE,
            ShaderMode::FluxClay,
            BACKDROPS[0].rgba,
        );
        let png = encode_opaque_rgba8_png(CAPTURE_SIZE, CAPTURE_SIZE, &rgba);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..20], &CAPTURE_SIZE.to_be_bytes());
        assert_eq!(&png[20..24], &CAPTURE_SIZE.to_be_bytes());
        assert_eq!(&png[24..29], &[8, 6, 0, 0, 0]);
        let idat_len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&png[41..41 + idat_len]).unwrap();
        assert_eq!(raw.len(), CAPTURE_RGBA_BYTES + CAPTURE_SIZE as usize);
        assert_eq!(
            &png[png.len() - 12..],
            &[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82]
        );
        // Verify alpha is 255 and the bear actually covers non-backdrop pixels.
        let non_bg = rgba
            .chunks_exact(4)
            .filter(|px| {
                assert_eq!(px[3], 255);
                px[0] != BACKDROPS[0].rgba[0]
                    || px[1] != BACKDROPS[0].rgba[1]
                    || px[2] != BACKDROPS[0].rgba[2]
            })
            .count();
        assert!(
            non_bg > 5_000,
            "expected bear to fill a substantial fraction of 256x256, got {non_bg} px"
        );
    }

    #[test]
    #[ignore]
    fn dump_shader_samples_to_env_dir() {
        extern crate std;
        let out_dir = std::env::var("OUT_3DRF_DIR").expect("set OUT_3DRF_DIR");
        std::fs::create_dir_all(&out_dir).unwrap();
        let animals = AnimalMesh::decode_bundle(ZOO_MESHES_BIN).unwrap();
        let rig = RigCam::new();
        for shader in ShaderMode::ALL {
            let rgba = rasterize_software_rgba8(
                &animals[0],
                rig.active_camera(),
                CAPTURE_SIZE,
                CAPTURE_SIZE,
                shader,
                BACKDROPS[0].rgba,
            );
            let png = encode_opaque_rgba8_png(CAPTURE_SIZE, CAPTURE_SIZE, &rgba);
            let path = alloc::format!("{out_dir}/shot-bear-{}.png", shader.slug());
            std::fs::write(&path, &png).unwrap();
        }
        // Also dump Horse & Cat in FluxClay to check orientation & framing.
        for idx in [1usize, 4usize] {
            let a = &animals[idx];
            let rgba = rasterize_software_rgba8(
                a,
                rig.active_camera(),
                CAPTURE_SIZE,
                CAPTURE_SIZE,
                ShaderMode::FluxClay,
                BACKDROPS[0].rgba,
            );
            let png = encode_opaque_rgba8_png(CAPTURE_SIZE, CAPTURE_SIZE, &rgba);
            let path = alloc::format!("{out_dir}/shot-{}-fluxclay.png", a.name.to_ascii_lowercase());
            std::fs::write(&path, &png).unwrap();
        }
    }
}
