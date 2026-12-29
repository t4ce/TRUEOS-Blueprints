#[cfg(target_os = "trueos")]
mod imp {
    use super::{fill_opaque_rgba8, preview_target_extent};
    use trueos::ui4_scene::{self, CloseRequest, Damage, Error, Frame, MenuEntry};
    use trueos::vsys;

    const MAX_BUSY_ITERS: usize = 2000;

    fn on_menu_save(requested: &mut bool) {
        *requested = true;
    }

    const SAVE_MENU: [MenuEntry<'static, bool>; 1] = [MenuEntry::new("Save again", on_menu_save)];

    pub struct Ui4Preview {
        frame: Option<Frame>,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    }

    impl Ui4Preview {
        pub fn new() -> Self {
            Self {
                frame: None,
                width: 0,
                height: 0,
                rgba: Vec::new(),
            }
        }

        #[allow(dead_code)]
        pub fn reset_white(
            &mut self,
            width: u32,
            height: u32,
            title: &str,
        ) -> Result<String, String> {
            self.present_inner(width, height, title, None)
        }

        pub fn present_rgb(
            &mut self,
            width: u32,
            height: u32,
            title: &str,
            rgb: &[u8],
        ) -> Result<String, String> {
            self.present_inner(width, height, title, Some(rgb))
        }

        fn present_inner(
            &mut self,
            width: u32,
            height: u32,
            title: &str,
            rgb: Option<&[u8]>,
        ) -> Result<String, String> {
            if width == 0 || height == 0 {
                return Err("preview frame has zero dimensions".to_owned());
            }
            if let Some(rgb) = rgb {
                let expected_rgb = (width as usize)
                    .checked_mul(height as usize)
                    .and_then(|px| px.checked_mul(3))
                    .ok_or_else(|| "preview RGB buffer overflow".to_owned())?;
                if rgb.len() != expected_rgb {
                    return Err(format!(
                        "preview RGB size mismatch: got {}, expected {expected_rgb}",
                        rgb.len()
                    ));
                }
            }

            let (sw, sh) = ui4_scene::output_dimensions()
                .map_err(|e| format!("ui4 output_dimensions: {e:?}"))?;
            let (req_w, req_h) = preview_target_extent(width, height, sw, sh);
            let (fw, fh) = ui4_scene::fit_frame_extent(req_w, req_h)
                .map_err(|e| format!("ui4 fit_frame_extent: {e:?}"))?;

            // Reopen rather than Frame::resize when the extent changes so the
            // compositor presents the new dimensions immediately without waiting
            // for a pointer drag.
            if self.frame.is_some() && (self.width != fw || self.height != fh) {
                self.close();
            }

            if self.frame.is_none() {
                let x = sw.saturating_sub(fw).saturating_sub(48) as i32;
                let y = (sh.saturating_sub(fh) / 2) as i32;
                let mut frame = Frame::open_streaming(x, y, fw, fh)
                    .map_err(|e| format!("ui4 open_streaming({fw}x{fh}): {e:?}"))?;
                // The terminal TUI owns all controls. A hit-testable preview
                // would become the selected UI4 frame and take keyboard focus
                // away from the attached Shell3 terminal. Registered menus
                // still receive secondary clicks without selecting the frame.
                frame
                    .set_hit_testable(false)
                    .map_err(|e| format!("ui4 set_hit_testable: {e:?}"))?;
                frame
                    .register_context_menu(&SAVE_MENU)
                    .map_err(|e| format!("ui4 register_context_menu: {e:?}"))?;
                self.frame = Some(frame);
                self.width = fw;
                self.height = fh;
            }

            match rgb {
                Some(rgb) => fill_opaque_rgba8(rgb, width, height, fw, fh, &mut self.rgba),
                None => {
                    let byte_len = fw as usize * fh as usize * 4;
                    self.rgba.resize(byte_len, 255);
                    self.rgba.fill(255);
                }
            }

            let frame = self.frame.as_mut().unwrap();
            let _ = frame.set_title(title);

            let clear = ui4_scene::rgba(16, 18, 22, 255);
            for attempt in 0..MAX_BUSY_ITERS {
                match frame.begin(clear) {
                    Ok(()) => break,
                    Err(Error::Busy) if attempt + 1 < MAX_BUSY_ITERS => {
                        vsys::poll_once();
                        vsys::sleep_ms(1);
                    }
                    Err(Error::NotFound) => {
                        self.frame = None;
                        return Ok("UI4 frame closed by user".to_owned());
                    }
                    Err(e) => return Err(format!("ui4 begin: {e:?}")),
                }
            }

            match frame.write_opaque_rgba8(&self.rgba) {
                Ok(()) => {}
                Err(Error::NotFound) => {
                    self.frame = None;
                    return Ok("UI4 frame closed by user".to_owned());
                }
                Err(e) => return Err(format!("ui4 write_opaque_rgba8: {e:?}")),
            }

            let damage = Damage::full(fw, fh);
            for attempt in 0..MAX_BUSY_ITERS {
                match frame.publish(damage) {
                    Ok(()) => break,
                    Err(Error::Busy) if attempt + 1 < MAX_BUSY_ITERS => {
                        vsys::poll_once();
                        vsys::sleep_ms(1);
                    }
                    Err(Error::NotFound) => {
                        self.frame = None;
                        return Ok("UI4 frame closed by user".to_owned());
                    }
                    Err(e) => return Err(format!("ui4 publish: {e:?}")),
                }
            }

            Ok(format!("UI4 frame updated ({fw}x{fh})"))
        }

        pub fn poll_save_requested(&mut self) -> bool {
            let Some(frame) = self.frame.as_mut() else {
                return false;
            };
            let mut requested = false;
            match frame.pump_context_menu(&SAVE_MENU, &mut requested) {
                Ok(_) => requested,
                Err(Error::NotFound) => {
                    self.frame = None;
                    false
                }
                Err(_) => false,
            }
        }

        pub fn close(&mut self) {
            if let Some(mut frame) = self.frame.take() {
                let _ = frame.clear_context_menu();
                let _ = frame.close(CloseRequest::default());
            }
            self.width = 0;
            self.height = 0;
        }
    }
}

#[cfg(any(target_os = "trueos", test))]
const MIN_PREVIEW_EXTENT: u32 = 512;

/// Ensures images smaller than 512x512 open in at least a 512x512 preview frame
/// (clamped to the output screen dimensions). Larger images keep their natural
/// extent unless clamped to the screen.
#[cfg(any(target_os = "trueos", test))]
fn preview_target_extent(width: u32, height: u32, screen_w: u32, screen_h: u32) -> (u32, u32) {
    let target_w = if width < MIN_PREVIEW_EXTENT {
        MIN_PREVIEW_EXTENT
    } else {
        width
    };
    let target_h = if height < MIN_PREVIEW_EXTENT {
        MIN_PREVIEW_EXTENT
    } else {
        height
    };
    (target_w.min(screen_w), target_h.min(screen_h))
}

/// Computes the centered `(off_x, off_y, fit_w, fit_h)` rectangle that fits
/// `(src_w, src_h)` inside `(dst_w, dst_h)` while preserving aspect ratio.
#[cfg(any(target_os = "trueos", test))]
fn letterbox_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (usize, usize, usize, usize) {
    let sw = src_w as u64;
    let sh = src_h as u64;
    let dw = dst_w as u64;
    let dh = dst_h as u64;
    let (fit_w, fit_h) = if sw * dh >= dw * sh {
        (dw, ((sh * dw) / sw).max(1).min(dh))
    } else {
        (((sw * dh) / sh).max(1).min(dw), dh)
    };
    let off_x = (dw - fit_w) / 2;
    let off_y = (dh - fit_h) / 2;
    (off_x as usize, off_y as usize, fit_w as usize, fit_h as usize)
}

#[cfg(any(target_os = "trueos", test))]
fn fill_opaque_rgba8(
    src_rgb: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    out_rgba: &mut Vec<u8>,
) {
    let px_count = dst_w as usize * dst_h as usize;
    out_rgba.resize(px_count * 4, 255);
    if src_w == dst_w && src_h == dst_h {
        for (src, dst) in src_rgb.chunks_exact(3).zip(out_rgba.chunks_exact_mut(4)) {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
            dst[3] = 255;
        }
        return;
    }

    // Fill background with opaque black for letterbox / pillarbox bars.
    for px in out_rgba.chunks_exact_mut(4) {
        px[0] = 0;
        px[1] = 0;
        px[2] = 0;
        px[3] = 255;
    }

    let (off_x, off_y, fit_w, fit_h) = letterbox_rect(src_w, src_h, dst_w, dst_h);
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    for y in 0..fit_h {
        let sy = (y * sh) / fit_h;
        let dy = off_y + y;
        for x in 0..fit_w {
            let sx = (x * sw) / fit_w;
            let si = (sy * sw + sx) * 3;
            let di = (dy * dw + off_x + x) * 4;
            out_rgba[di] = src_rgb[si];
            out_rgba[di + 1] = src_rgb[si + 1];
            out_rgba[di + 2] = src_rgb[si + 2];
            out_rgba[di + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_upscale_min_512_and_letterbox() {
        assert_eq!(preview_target_extent(256, 256, 1920, 1080), (512, 512));
        assert_eq!(preview_target_extent(320, 200, 1920, 1080), (512, 512));
        assert_eq!(preview_target_extent(768, 512, 1920, 1080), (768, 512));
        assert_eq!(preview_target_extent(256, 256, 400, 300), (400, 300));

        // Square 256x256 -> full 512x512 (no bars).
        assert_eq!(letterbox_rect(256, 256, 512, 512), (0, 0, 512, 512));
        // Wide 2:1 -> top/bottom black bars.
        assert_eq!(letterbox_rect(256, 128, 512, 512), (0, 128, 512, 256));
        // Tall 1:2 -> left/right black bars.
        assert_eq!(letterbox_rect(128, 256, 512, 512), (128, 0, 256, 512));

        // Verify bar pixels are opaque black and center pixel matches source.
        let src = vec![200u8, 100, 50].repeat(4 * 2); // 4x2 solid color
        let mut rgba = Vec::new();
        fill_opaque_rgba8(&src, 4, 2, 8, 8, &mut rgba);
        // Top bar (y=0, x=0) -> black opaque.
        assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
        // Bottom bar (y=7, x=0) -> black opaque.
        let bot = (7 * 8) * 4;
        assert_eq!(&rgba[bot..bot + 4], &[0, 0, 0, 255]);
        // Center (y=4, x=4) -> source color.
        let mid = (4 * 8 + 4) * 4;
        assert_eq!(&rgba[mid..mid + 4], &[200, 100, 50, 255]);
    }
}

#[cfg(not(target_os = "trueos"))]
mod imp {
    pub struct Ui4Preview;

    impl Ui4Preview {
        pub fn new() -> Self {
            Self
        }

        #[allow(dead_code)]
        pub fn reset_white(
            &mut self,
            _width: u32,
            _height: u32,
            _title: &str,
        ) -> Result<String, String> {
            Ok("UI4 preview unavailable on host target".to_owned())
        }

        pub fn present_rgb(
            &mut self,
            _width: u32,
            _height: u32,
            _title: &str,
            _rgb: &[u8],
        ) -> Result<String, String> {
            Ok("UI4 preview unavailable on host target".to_owned())
        }

        pub fn poll_save_requested(&mut self) -> bool {
            false
        }

        pub fn close(&mut self) {}
    }
}

pub use imp::Ui4Preview;
