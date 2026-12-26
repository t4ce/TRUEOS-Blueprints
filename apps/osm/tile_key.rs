#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TileKey {
    pub z: u8,
    pub x: i64,
    pub y: i64,
}

impl TileKey {
    pub fn cache_key(self) -> String {
        format!("{}-{}-{}", self.z, self.x, self.y)
    }
}
