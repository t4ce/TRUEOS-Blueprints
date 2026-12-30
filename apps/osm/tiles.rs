//! Rectangular tile coverage for the current viewport.

use crate::{
    camera::{Map, rotate_vector},
    tile_key::TileKey,
};

pub const TILE_PIXELS: f64 = 256.0;
pub const TILE_SLOTS: usize = 192;

pub struct VisibleTile {
    pub key: TileKey,
    pub tx: i64,
    pub ty: i64,
}

pub struct TileLayout {
    pub scale: f64,
    pub anchor_tx: i64,
    pub anchor_ty: i64,
    pub root_x: f64,
    pub root_y: f64,
    pub tiles: Vec<VisibleTile>,
}

/// Return a complete rectangular tile grid for the viewport.
///
/// If the requested tile level would need more slots than the retained slab
/// holds, step out to a coarser level rather than truncating the grid by a
/// center distance. Cropping only remains as a last resort at zoom zero.
pub fn tile_layout(map: Map, width: u32, map_height: u32) -> TileLayout {
    let scale = map.tile_scale();
    if width == 0 || map_height == 0 {
        return TileLayout {
            scale,
            anchor_tx: 0,
            anchor_ty: 0,
            root_x: 0.0,
            root_y: 0.0,
            tiles: Vec::new(),
        };
    }

    let center_x = f64::from(width) * 0.5;
    let center_y = f64::from(map_height) * 0.5;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (x, y) in [
        (-center_x, -center_y),
        (center_x, -center_y),
        (-center_x, center_y),
        (center_x, center_y),
    ] {
        let (x, y) = rotate_vector(x, y, -f64::from(map.rotation));
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    // Tile demand follows the inverse-rotated screen rectangle in world
    // space. Its axis-aligned bounds conservatively cover every exposed
    // corner at any rotation while keeping the same capacity fallback below.
    let left = map.x + min_x;
    let top = map.y + min_y;
    let right = map.x + max_x;
    let bottom = map.y + max_y;
    let mut z = map.zoom;
    let mut scale = scale;

    loop {
        let tile_px = TILE_PIXELS * scale;
        let anchor_tx = (left / tile_px).floor() as i64;
        let anchor_ty = (top / tile_px).floor() as i64;
        let n = 1i64 << z;
        let mut tile_left = anchor_tx;
        let mut tile_right = (right / tile_px).ceil() as i64;
        let mut tile_top = anchor_ty.max(0);
        let mut tile_bottom = ((bottom / tile_px).ceil() as i64).min(n);
        let cols = (tile_right - tile_left).max(0) as usize;
        let rows = (tile_bottom - tile_top).max(0) as usize;

        if cols.saturating_mul(rows) <= TILE_SLOTS || z == 0 {
            if cols.saturating_mul(rows) > TILE_SLOTS {
                // At zoom zero there is no coarser level. Keep a centered
                // rectangle whose aspect follows the viewport instead of a
                // radius-shaped selection that drops corners.
                let target_cols = ((TILE_SLOTS as f64 * cols as f64 / rows.max(1) as f64)
                    .sqrt()
                    .round() as usize)
                    .clamp(1, cols.min(TILE_SLOTS));
                let keep_rows = (TILE_SLOTS / target_cols).clamp(1, rows);
                tile_left += ((cols - target_cols) / 2) as i64;
                tile_top += ((rows - keep_rows) / 2) as i64;
                tile_right = tile_left + target_cols as i64;
                tile_bottom = tile_top + keep_rows as i64;
            }

            let mut tiles = Vec::new();
            for ty in tile_top..tile_bottom {
                for tx in tile_left..tile_right {
                    tiles.push(VisibleTile {
                        key: TileKey {
                            z,
                            x: tx.rem_euclid(n),
                            y: ty,
                        },
                        tx,
                        ty,
                    });
                }
            }

            let center_tx = (left + f64::from(width) * 0.5) / tile_px;
            let center_ty = (top + f64::from(map_height) * 0.5) / tile_px;
            tiles.sort_by(|a, b| {
                let distance = |tile: &VisibleTile| {
                    let dx = tile.tx as f64 + 0.5 - center_tx;
                    let dy = tile.ty as f64 + 0.5 - center_ty;
                    dx * dx + dy * dy
                };
                distance(a).total_cmp(&distance(b))
            });

            return TileLayout {
                scale,
                anchor_tx,
                anchor_ty,
                root_x: center_x + anchor_tx as f64 * tile_px - map.x,
                root_y: center_y + anchor_ty as f64 * tile_px - map.y,
                tiles,
            };
        }

        z -= 1;
        scale *= 2.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covers(layout: &TileLayout, width: u32, map_height: u32) {
        let tile_px = TILE_PIXELS * layout.scale;
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for tile in &layout.tiles {
            let x = layout.root_x + (tile.tx - layout.anchor_tx) as f64 * tile_px;
            let y = layout.root_y + (tile.ty - layout.anchor_ty) as f64 * tile_px;
            min_x = min_x.min(x);
            max_x = max_x.max(x + tile_px);
            min_y = min_y.min(y);
            max_y = max_y.max(y + tile_px);
        }
        assert!(min_x <= 0.0 && max_x >= f64::from(width));
        assert!(min_y <= 0.0 && max_y >= f64::from(map_height));
    }

    #[test]
    fn fullscreen_layout_fits_and_covers_with_capacity_for_more_than_64_tiles() {
        let map = Map::new(51.471336, 13.827807, 17);
        let layout = tile_layout(map, 2560, 1416);
        assert!(layout.tiles.len() > 64);
        assert!(layout.tiles.len() <= TILE_SLOTS);
        assert_eq!(
            layout.anchor_tx,
            layout.tiles.iter().map(|t| t.tx).min().unwrap()
        );
        assert_eq!(
            layout.anchor_ty,
            layout.tiles.iter().map(|t| t.ty).min().unwrap()
        );
        covers(&layout, 2560, 1416);
    }

    #[test]
    fn oversized_layout_steps_out_instead_of_truncating_corners() {
        let mut map = Map::new(51.471336, 13.827807, 17);
        assert!(map.zoom_at(-3, 0.0, 0.0));
        let layout = tile_layout(map, 3840, 2136);
        assert!(layout.tiles.len() <= TILE_SLOTS);
        assert!(layout.tiles.iter().all(|tile| tile.key.z < map.zoom));
        covers(&layout, 3840, 2136);
    }

    #[test]
    fn fractional_and_resize_layouts_keep_full_rectangular_coverage() {
        let mut map = Map::new(51.471336, 13.827807, 17);
        for delta in [-3, -2, -1, 1, 2, 3] {
            assert!(map.zoom_at(delta, 0.0, 0.0));
            for (width, height) in [(512, 512), (2560, 1416), (512, 1800)] {
                let layout = tile_layout(map, width, height);
                assert!(layout.tiles.len() <= TILE_SLOTS);
                covers(&layout, width, height);
            }
            assert!(map.zoom_at(-delta, 0.0, 0.0));
        }
    }

    #[test]
    fn rotation_demand_covers_every_viewport_corner() {
        let mut map = Map::new(51.471336, 13.827807, 17);
        for degrees in [15.0f32, 45.0, 90.0, 180.0, 315.0] {
            map.rotation = degrees.to_radians();
            for (width, height) in [(512, 488), (2560, 1392), (512, 1776)] {
                let layout = tile_layout(map, width, height);
                assert!(layout.tiles.len() <= TILE_SLOTS);
                let tile_px = TILE_PIXELS * layout.scale;
                let min_tx = layout.tiles.iter().map(|tile| tile.tx).min().unwrap();
                let max_tx = layout.tiles.iter().map(|tile| tile.tx).max().unwrap() + 1;
                let min_ty = layout.tiles.iter().map(|tile| tile.ty).min().unwrap();
                let max_ty = layout.tiles.iter().map(|tile| tile.ty).max().unwrap() + 1;
                let grid_left = min_tx as f64 * tile_px;
                let grid_right = max_tx as f64 * tile_px;
                let grid_top = min_ty as f64 * tile_px;
                let grid_bottom = max_ty as f64 * tile_px;
                for (x, y) in [
                    (-f64::from(width) * 0.5, -f64::from(height) * 0.5),
                    (f64::from(width) * 0.5, -f64::from(height) * 0.5),
                    (-f64::from(width) * 0.5, f64::from(height) * 0.5),
                    (f64::from(width) * 0.5, f64::from(height) * 0.5),
                ] {
                    let (x, y) = rotate_vector(x, y, -f64::from(map.rotation));
                    assert!(grid_left <= map.x + x && map.x + x <= grid_right);
                    assert!(grid_top <= map.y + y && map.y + y <= grid_bottom);
                }
            }
        }
    }
}
