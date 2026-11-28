use glam::{Vec2, Vec3};

#[derive(Clone, Copy)]
pub struct HairVertex {
    pub position: Vec3,
    pub normal: Vec3,
    pub uv: Vec2,
}

pub(crate) struct Texture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<[u8; 4]>,
}
