//! DirectDraw -> GPU Sprite / BCS0 Blit Sink.
//!
//! Each DirectDraw offscreen surface maps to a retained RGBA8 sprite ID.
//! Every `Blt` / `BltFast` onto the backbuffer records a `BlitOp` (zero per-frame
//! CPU pixel copying on TRUEOS!). On `Flip` / primary `Blt`:
//! - On TRUEOS: uploads any dirty sprite surfaces once via `Frame::upload_sprite_rgba8`
//!   and submits the `BlitOp` list as `SpriteQuad`s to `Frame::draw_sprite_quads`.
//! - On Linux host: can also software-rasterize the `BlitOp` batch to a `.ppm` image
//!   for instant local visual verification.

use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }
    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurfaceRole {
    Primary,
    BackBuffer,
    Offscreen,
}

#[derive(Clone)]
pub struct DdSurface {
    pub id: u32,
    pub sprite_id: u32,
    pub role: SurfaceRole,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// RGB color key (`0x00RRGGBB`) if `SetColorKey(DDCKEY_SRCBLT)` was called.
    pub color_key: Option<u32>,
    /// Set whenever `rgba` or `color_key` changes so TRUEOS re-uploads the retained sprite once.
    pub dirty: bool,
    pub label: String,
}

impl DdSurface {
    pub fn new(id: u32, sprite_id: u32, role: SurfaceRole, width: u32, height: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        Self {
            id,
            sprite_id,
            role,
            width,
            height,
            rgba: vec![0u8; len],
            color_key: None,
            dirty: true,
            label: String::new(),
        }
    }

    /// Apply color key to alpha channel in-place (straight alpha for UI4 `SpriteQuad`).
    pub fn apply_color_key(&mut self, rgb: u32) {
        self.color_key = Some(rgb & 0x00ff_ffff);
        let kr = ((rgb >> 16) & 0xff) as u8;
        let kg = ((rgb >> 8) & 0xff) as u8;
        let kb = (rgb & 0xff) as u8;
        for px in self.rgba.chunks_exact_mut(4) {
            if px[0] == kr && px[1] == kg && px[2] == kb {
                px[3] = 0;
            } else {
                px[3] = 255;
            }
        }
        self.dirty = true;
    }
}

#[derive(Clone, Debug)]
pub enum BlitOp {
    FillRect {
        dst: Rect,
        rgba: u32,
    },
    Sprite {
        surface_id: u32,
        sprite_id: u32,
        src_w: u32,
        src_h: u32,
        src: Rect,
        dst: Rect,
        source_over: bool,
        flip_x: bool,
    },
}

pub struct BlitSink {
    pub width: u32,
    pub height: u32,
    pub clear_rgba: u32,
    pub ops: Vec<BlitOp>,
    pub frame_count: u64,
    pub last_frame_ops: Vec<BlitOp>,
    /// On-demand LRU GPU sprite slot cache (keeps total retained PPGTT VA well under UI4's 128 MiB arena).
    #[cfg(target_os = "trueos")]
    gpu_slots: Vec<GpuSpriteSlot>,
    #[cfg(target_os = "trueos")]
    gpu_surface_to_slot: BTreeMap<u32, usize>,
    #[cfg(target_os = "trueos")]
    gpu_bytes_used: usize,
}

#[cfg(target_os = "trueos")]
struct GpuSpriteSlot {
    sprite_id: u32,
    surface_id: u32,
    bytes: usize,
    last_used_frame: u64,
}

impl BlitSink {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            clear_rgba: u32::from_le_bytes([0, 0, 0, 255]),
            ops: Vec::with_capacity(512),
            frame_count: 0,
            last_frame_ops: Vec::new(),
            #[cfg(target_os = "trueos")]
            gpu_slots: Vec::with_capacity(64),
            #[cfg(target_os = "trueos")]
            gpu_surface_to_slot: BTreeMap::new(),
            #[cfg(target_os = "trueos")]
            gpu_bytes_used: 0,
        }
    }

    pub fn push_fill(&mut self, dst: Rect, rgba: u32) {
        if dst.left <= 0
            && dst.top <= 0
            && dst.right >= self.width as i32
            && dst.bottom >= self.height as i32
        {
            self.ops.clear();
            self.clear_rgba = rgba;
        } else {
            self.ops.push(BlitOp::FillRect { dst, rgba });
        }
    }

    pub fn push_blit(
        &mut self,
        surface: &DdSurface,
        src: Rect,
        dst: Rect,
        source_over: bool,
        flip_x: bool,
    ) {
        self.ops.push(BlitOp::Sprite {
            surface_id: surface.id,
            sprite_id: surface.sprite_id,
            src_w: surface.width,
            src_h: surface.height,
            src,
            dst,
            source_over,
            flip_x,
        });
    }

    pub fn commit_frame(&mut self) -> u64 {
        self.frame_count += 1;
        self.last_frame_ops.clear();
        self.last_frame_ops.append(&mut self.ops);
        self.frame_count
    }

    /// Host-side reference rasterizer to dump a presented frame to PPM (P6) for visual inspection.
    #[cfg(not(target_os = "trueos"))]
    pub fn write_last_frame_ppm(
        &self,
        surfaces: &BTreeMap<u32, DdSurface>,
        path: &str,
    ) -> Result<(), String> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut fb = vec![0u8; w * h * 3];
        let [cr, cg, cb, _] = self.clear_rgba.to_le_bytes();
        for px in fb.chunks_exact_mut(3) {
            px[0] = cr;
            px[1] = cg;
            px[2] = cb;
        }

        for op in &self.last_frame_ops {
            match op {
                BlitOp::FillRect { dst, rgba } => {
                    let [r, g, b, _] = rgba.to_le_bytes();
                    let x0 = dst.left.clamp(0, self.width as i32) as usize;
                    let y0 = dst.top.clamp(0, self.height as i32) as usize;
                    let x1 = dst.right.clamp(0, self.width as i32) as usize;
                    let y1 = dst.bottom.clamp(0, self.height as i32) as usize;
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let i = (y * w + x) * 3;
                            fb[i] = r;
                            fb[i + 1] = g;
                            fb[i + 2] = b;
                        }
                    }
                }
                BlitOp::Sprite {
                    surface_id,
                    src,
                    dst,
                    source_over,
                    flip_x,
                    ..
                } => {
                    let Some(surf) = surfaces.get(surface_id) else { continue };
                    let dw = dst.width();
                    let dh = dst.height();
                    let sw = src.width();
                    let sh = src.height();
                    if dw <= 0 || dh <= 0 || sw <= 0 || sh <= 0 {
                        continue;
                    }
                    for dy in 0..dh {
                        let ty = dst.top + dy;
                        if ty < 0 || ty >= self.height as i32 {
                            continue;
                        }
                        let sy = src.top + (dy * sh) / dh;
                        if sy < 0 || sy >= surf.height as i32 {
                            continue;
                        }
                        for dx in 0..dw {
                            let tx = dst.left + dx;
                            if tx < 0 || tx >= self.width as i32 {
                                continue;
                            }
                            let sx_rel = if *flip_x {
                                (dw - 1 - dx) * sw / dw
                            } else {
                                dx * sw / dw
                            };
                            let sx = src.left + sx_rel;
                            if sx < 0 || sx >= surf.width as i32 {
                                continue;
                            }
                            let si = ((sy as usize) * (surf.width as usize) + (sx as usize)) * 4;
                            let a = surf.rgba[si + 3];
                            if *source_over && a == 0 {
                                continue;
                            }
                            let di = ((ty as usize) * w + (tx as usize)) * 3;
                            fb[di] = surf.rgba[si];
                            fb[di + 1] = surf.rgba[si + 1];
                            fb[di + 2] = surf.rgba[si + 2];
                        }
                    }
                }
            }
        }

        let mut out = format!("P6\n{} {}\n255\n", self.width, self.height).into_bytes();
        out.extend_from_slice(&fb);
        std::fs::write(path, out).map_err(|e| format!("write {path}: {e}"))
    }

    /// Upload only sprites referenced by this frame (with LRU slot reuse under UI4's 128 MiB PPGTT arena)
    /// and submit the ordered `SpriteQuad` batch to TRUEOS UI4 (GPU/BCS0 path).
    #[cfg(target_os = "trueos")]
    pub fn present_ui4(
        &mut self,
        frame: &mut trueos::ui4_scene::Frame,
        surfaces: &mut BTreeMap<u32, DdSurface>,
    ) -> Result<(), trueos::ui4_scene::Error> {
        use trueos::ui4_scene::{SpriteCorner, SpriteQuad};

        const MAX_GPU_SLOTS: usize = 64;
        const MAX_GPU_BYTES: usize = 96 * 1024 * 1024;
        let now = self.frame_count;

        // Compute aspect-preserving letterbox/pillarbox transform into the current UI4 frame extent.
        let win_w = frame.width().max(1);
        let win_h = frame.height().max(1);
        let game_w = self.width.max(1) as f32;
        let game_h = self.height.max(1) as f32;
        let scale = (win_w as f32 / game_w).min(win_h as f32 / game_h);
        let off_x = (win_w as f32 - game_w * scale) * 0.5;
        let off_y = (win_h as f32 - game_h * scale) * 0.5;
        let map_x = |x: i32| off_x + (x as f32) * scale;
        let map_y = |y: i32| off_y + (y as f32) * scale;

        let mut quads = Vec::with_capacity(self.last_frame_ops.len() + 1);
        let opaque_black = u32::from_le_bytes([0, 0, 0, 255]);
        if self.clear_rgba != opaque_black {
            let x0 = map_x(0);
            let y0 = map_y(0);
            let x1 = map_x(self.width as i32);
            let y1 = map_y(self.height as i32);
            quads.push(SpriteQuad {
                sprite_id: 0,
                c0: SpriteCorner { x: x0, y: y0, u: 0.0, v: 0.0 },
                c1: SpriteCorner { x: x1, y: y0, u: 1.0, v: 0.0 },
                c2: SpriteCorner { x: x1, y: y1, u: 1.0, v: 1.0 },
                c3: SpriteCorner { x: x0, y: y1, u: 0.0, v: 1.0 },
                color_rgba: self.clear_rgba,
                source_over: false,
            });
        }
        for op in &self.last_frame_ops {
            match *op {
                BlitOp::FillRect { dst, rgba } => {
                    let x0 = map_x(dst.left);
                    let y0 = map_y(dst.top);
                    let x1 = map_x(dst.right);
                    let y1 = map_y(dst.bottom);
                    quads.push(SpriteQuad {
                        sprite_id: 0,
                        c0: SpriteCorner { x: x0, y: y0, u: 0.0, v: 0.0 },
                        c1: SpriteCorner { x: x1, y: y0, u: 1.0, v: 0.0 },
                        c2: SpriteCorner { x: x1, y: y1, u: 1.0, v: 1.0 },
                        c3: SpriteCorner { x: x0, y: y1, u: 0.0, v: 1.0 },
                        color_rgba: rgba,
                        source_over: false,
                    });
                }
                BlitOp::Sprite {
                    surface_id,
                    src_w,
                    src_h,
                    src,
                    dst,
                    source_over,
                    flip_x,
                    ..
                } => {
                    if src_w == 0 || src_h == 0 {
                        continue;
                    }
                    let Some(surf) = surfaces.get_mut(&surface_id) else {
                        continue;
                    };
                    if surf.width == 0 || surf.height == 0 {
                        continue;
                    }

                    // Ensure this surface is resident in one of our LRU GPU sprite slots.
                    let gpu_sprite_id = if let Some(&slot_idx) = self.gpu_surface_to_slot.get(&surface_id) {
                        let slot = &mut self.gpu_slots[slot_idx];
                        slot.last_used_frame = now;
                        if surf.dirty {
                            frame.upload_sprite_rgba8(slot.sprite_id, surf.width, surf.height, &surf.rgba)?;
                            self.gpu_bytes_used = self.gpu_bytes_used.saturating_sub(slot.bytes) + surf.rgba.len();
                            slot.bytes = surf.rgba.len();
                            surf.dirty = false;
                        }
                        slot.sprite_id
                    } else {
                        let need_bytes = surf.rgba.len();
                        let use_new_slot = self.gpu_slots.len() < MAX_GPU_SLOTS
                            && self.gpu_bytes_used + need_bytes <= MAX_GPU_BYTES;
                        if use_new_slot {
                            let sprite_id = (self.gpu_slots.len() as u32) + 1;
                            frame.upload_sprite_rgba8(sprite_id, surf.width, surf.height, &surf.rgba)?;
                            let slot_idx = self.gpu_slots.len();
                            self.gpu_slots.push(GpuSpriteSlot {
                                sprite_id,
                                surface_id,
                                bytes: need_bytes,
                                last_used_frame: now,
                            });
                            self.gpu_surface_to_slot.insert(surface_id, slot_idx);
                            self.gpu_bytes_used += need_bytes;
                            surf.dirty = false;
                            sprite_id
                        } else {
                            // Evict least-recently-used slot (preferring slots not used in this frame).
                            let victim_idx = self
                                .gpu_slots
                                .iter()
                                .enumerate()
                                .min_by_key(|(_, s)| s.last_used_frame)
                                .map(|(idx, _)| idx)
                                .unwrap_or(0);
                            let old_surface_id = self.gpu_slots[victim_idx].surface_id;
                            let old_bytes = self.gpu_slots[victim_idx].bytes;
                            let sprite_id = self.gpu_slots[victim_idx].sprite_id;
                            frame.upload_sprite_rgba8(sprite_id, surf.width, surf.height, &surf.rgba)?;
                            self.gpu_surface_to_slot.remove(&old_surface_id);
                            self.gpu_surface_to_slot.insert(surface_id, victim_idx);
                            self.gpu_bytes_used = self.gpu_bytes_used.saturating_sub(old_bytes) + need_bytes;
                            self.gpu_slots[victim_idx].surface_id = surface_id;
                            self.gpu_slots[victim_idx].bytes = need_bytes;
                            self.gpu_slots[victim_idx].last_used_frame = now;
                            surf.dirty = false;
                            sprite_id
                        }
                    };

                    let inv_w = 1.0 / (src_w as f32);
                    let inv_h = 1.0 / (src_h as f32);
                    let (u0, u1) = if flip_x {
                        (src.right as f32 * inv_w, src.left as f32 * inv_w)
                    } else {
                        (src.left as f32 * inv_w, src.right as f32 * inv_w)
                    };
                    let v0 = src.top as f32 * inv_h;
                    let v1 = src.bottom as f32 * inv_h;
                    let x0 = map_x(dst.left);
                    let y0 = map_y(dst.top);
                    let x1 = map_x(dst.right);
                    let y1 = map_y(dst.bottom);
                    quads.push(SpriteQuad {
                        sprite_id: gpu_sprite_id,
                        c0: SpriteCorner { x: x0, y: y0, u: u0, v: v0 },
                        c1: SpriteCorner { x: x1, y: y0, u: u1, v: v0 },
                        c2: SpriteCorner { x: x1, y: y1, u: u1, v: v1 },
                        c3: SpriteCorner { x: x0, y: y1, u: u0, v: v1 },
                        color_rgba: 0xFFFF_FFFF,
                        source_over,
                    });
                }
            }
        }

        frame.begin_sprite_frame(opaque_black)?;
        if !quads.is_empty() {
            frame.draw_sprite_quads(&quads)?;
        }
        frame.publish(trueos::ui4_scene::Damage::full(win_w, win_h))?;
        Ok(())
    }
}
