//! Minimal O1UI5 retained-slab view for the first OSM baseline pass.
//!
//! The network loader, cache, and camera stay intact. This module replaces the
//! CPU compositor and BCS0 sprite presenter with one invisible map root and a
//! bounded grid of opaque 256x256 tile shingles. Tiles start pink and flip to
//! green once a wanted key completes. Pixel texturing is deliberately deferred
//! to the next pass.

use crate::{camera::Map, tile_key::TileKey};
use o1ui5::{
    rgba, Cmd, FramePush, Handle, Shingle, ShingleFloorSubmitV1, SlabRing, NO_PARENT,
    SHINGLE_WGSL_FNV1A64,
};
use std::collections::HashSet;

pub const FOOTER: u32 = 24;
pub const TILE_PIXELS: f64 = 256.0;
pub const TILE_SLOTS: usize = 192;
pub const SLAB_CAPACITY: usize = TILE_SLOTS + 2;

const MAP_ROOT: Handle = Handle(0);
const FOOTER_SLOT: Handle = Handle((TILE_SLOTS + 1) as u32);

const PINK: u32 = rgba(255, 80, 180, 255);
const GREEN: u32 = rgba(80, 240, 130, 255);
const FOOTER_COLOR: u32 = rgba(24, 28, 38, 255);

#[derive(Copy, Clone)]
struct TileSlot {
    key: TileKey,
    active: bool,
}

const EMPTY_SLOT: TileSlot = TileSlot {
    key: TileKey { z: 0, x: 0, y: 0 },
    active: false,
};

struct VisibleTile {
    key: TileKey,
    tx: i64,
    ty: i64,
}

pub struct ShingleMap {
    ring: SlabRing<SLAB_CAPACITY>,
    width: u32,
    height: u32,
    visible: usize,
    slots: [TileSlot; TILE_SLOTS],
    wanted: Vec<TileKey>,
    loaded: HashSet<TileKey>,
}

impl ShingleMap {
    pub fn new(map: Map, width: u32, height: u32) -> Self {
        let mut state = Self {
            ring: SlabRing::new(),
            width,
            height,
            visible: 0,
            slots: [EMPTY_SLOT; TILE_SLOTS],
            wanted: Vec::new(),
            loaded: HashSet::new(),
        };

        // Generation zero is the coherent baseline. Every write queued below
        // mirrors into generation one on the first real frame step.
        let _ = state.ring.begin_write(u64::MAX);
        for _ in 0..SLAB_CAPACITY {
            let _ = state.ring.reserve_handle();
        }
        for index in 0..TILE_SLOTS {
            let _ = state.ring.write_shingle(tile_handle(index), Shingle::HIDDEN);
        }
        state.write_footer();
        state.apply_navigation(map, width, height);
        state.ring.commit_submitted(0);
        state
    }

    pub const fn capacity(&self) -> usize {
        SLAB_CAPACITY
    }

    pub fn generation_index(&self) -> usize {
        self.ring.generation_index()
    }

    pub const fn generation_byte_len() -> usize {
        SlabRing::<SLAB_CAPACITY>::generation_byte_len()
    }

    pub fn generation_bytes(&self, generation: usize) -> &[u8] {
        self.ring.generation_bytes(generation)
    }

    pub fn active_count(&self) -> u32 {
        self.ring.active_count()
    }

    pub fn begin_write(
        &mut self,
        retired_timeline: u64,
    ) -> Result<usize, o1ui5::RingAcquireError> {
        self.ring.begin_write(retired_timeline)
    }

    pub fn take_dirty_span(&mut self) -> Option<(usize, usize)> {
        self.ring.take_dirty_span()
    }

    pub fn commit_submitted(&mut self, timeline_point: u64) -> usize {
        self.ring.commit_submitted(timeline_point)
    }

    pub fn apply_navigation(&mut self, map: Map, width: u32, height: u32) {
        self.width = width;
        self.height = height;

        let map_height = height.saturating_sub(FOOTER);
        let tile_scale = map.tile_scale();
        let tile_px = TILE_PIXELS * tile_scale;
        let left = map.x - f64::from(width) * 0.5;
        let top = map.y - f64::from(map_height) * 0.5;
        let anchor_tx = (left / tile_px).floor() as i64;
        let anchor_ty = (top / tile_px).floor() as i64;
        let root_x = (anchor_tx as f64) * tile_px - left;
        let root_y = (anchor_ty as f64) * tile_px - top;

        self.ring.write_shingle(
            MAP_ROOT,
            Shingle::group(
                root_x as f32,
                root_y as f32,
                0.0,
                tile_scale as f32,
                tile_scale as f32,
                NO_PARENT,
            ),
        );
        self.write_footer();

        let tiles = visible_tiles(map, width, map_height);
        self.wanted = tiles.iter().map(|tile| tile.key).collect();
        let wanted_set: HashSet<TileKey> = self.wanted.iter().copied().collect();
        self.loaded.retain(|key| wanted_set.contains(key));
        let new_visible = tiles.len().min(TILE_SLOTS);
        for index in 0..new_visible {
            let tile = &tiles[index];
            let local_x = ((tile.tx - anchor_tx) as f32) * TILE_PIXELS as f32;
            let local_y = ((tile.ty - anchor_ty) as f32) * TILE_PIXELS as f32;
            let loaded = self.loaded.contains(&tile.key);
            self.slots[index] = TileSlot {
                key: tile.key,
                active: true,
            };
            let color = if loaded { GREEN } else { PINK };
            self.ring.write_shingle(
                tile_handle(index),
                Shingle::rect(local_x, local_y, 0.10, 256.0, 256.0, color, MAP_ROOT.0),
            );
        }
        for index in new_visible..self.visible {
            self.slots[index] = EMPTY_SLOT;
            self.ring.write_shingle(tile_handle(index), Shingle::HIDDEN);
        }
        self.visible = new_visible;
    }

    pub fn mark_loaded(&mut self, key: TileKey) -> bool {
        if !self.loaded.insert(key) {
            return false;
        }
        for index in 0..self.visible {
            let slot = &mut self.slots[index];
            if slot.active && slot.key == key {
                self.ring.apply(Cmd::SetColor(tile_handle(index), GREEN));
                return true;
            }
        }
        false
    }

    pub fn wanted_keys(&self) -> Vec<TileKey> {
        self.wanted
            .iter()
            .copied()
            .filter(|key| !self.loaded.contains(key))
            .collect()
    }

    pub fn build_submit_v1(&self) -> ShingleFloorSubmitV1 {
        let generation = self.ring.generation_index();
        let active = self.ring.active_count();
        ShingleFloorSubmitV1 {
            shader_package_digest: SHINGLE_WGSL_FNV1A64,
            slab_generation: generation as u8,
            reserved: [0; 7],
            slab_byte_offset: SlabRing::<SLAB_CAPACITY>::generation_byte_offset(generation) as u64,
            slab_byte_length: SlabRing::<SLAB_CAPACITY>::generation_byte_len() as u64,
            active_count: active,
            capacity: SLAB_CAPACITY as u32,
            push: FramePush::ortho(self.width as f32, self.height as f32, 0.0, active),
        }
    }

    fn write_footer(&mut self) {
        let y = self.height.saturating_sub(FOOTER) as f32;
        self.ring.write_shingle(
            FOOTER_SLOT,
            Shingle::rect(0.0, y, 0.90, self.width as f32, FOOTER as f32, FOOTER_COLOR, NO_PARENT),
        );
    }
}

fn tile_handle(index: usize) -> Handle {
    Handle(index as u32 + 1)
}

fn visible_tiles(map: Map, width: u32, map_height: u32) -> Vec<VisibleTile> {
    let mut out = Vec::new();
    if width == 0 || map_height == 0 {
        return out;
    }
    let tile_scale = map.tile_scale();
    let tile_px = TILE_PIXELS * tile_scale;
    let left = map.x - f64::from(width) * 0.5;
    let top = map.y - f64::from(map_height) * 0.5;
    let n = 1i64 << map.zoom;
    let tile_left = (left / tile_px).floor() as i64;
    let tile_right = ((left + f64::from(width)) / tile_px).ceil() as i64;
    let tile_top = ((top / tile_px).floor() as i64).max(0);
    let tile_bottom = (((top + f64::from(map_height)) / tile_px).ceil() as i64).min(n);
    for ty in tile_top..tile_bottom {
        for tx in tile_left..tile_right {
            out.push(VisibleTile {
                key: TileKey {
                    z: map.zoom,
                    x: tx.rem_euclid(n),
                    y: ty,
                },
                tx,
                ty,
            });
        }
    }
    // Center-out demand makes the loader show useful tiles first.
    out.sort_by(|a, b| {
        let distance = |tile: &VisibleTile| {
            let dx = tile.tx as f64 - left / tile_px - f64::from(width) * 0.5 / tile_px;
            let dy = tile.ty as f64 - top / tile_px - f64::from(map_height) * 0.5 / tile_px;
            dx * dx + dy * dy
        };
        distance(a).total_cmp(&distance(b))
    });
    out
}
