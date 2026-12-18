#[cfg(target_os = "trueos")]
mod imp {
    use trueos::ui4_scene::{self, CloseRequest, Damage, Error, Frame};
    use trueos::vsys;

    const MAX_BUSY_ITERS: usize = 2000;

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
            let (fw, fh) = ui4_scene::fit_frame_extent(width.min(sw), height.min(sh))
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
                let frame = Frame::open_streaming(x, y, fw, fh)
                    .map_err(|e| format!("ui4 open_streaming({fw}x{fh}): {e:?}"))?;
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

        pub fn close(&mut self) {
            if let Some(frame) = self.frame.take() {
                let _ = frame.close(CloseRequest::default());
            }
            self.width = 0;
            self.height = 0;
        }
    }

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
        let sw = src_w as usize;
        let sh = src_h as usize;
        let dw = dst_w as usize;
        let dh = dst_h as usize;
        for y in 0..dh {
            let sy = (y * sh) / dh;
            for x in 0..dw {
                let sx = (x * sw) / dw;
                let si = (sy * sw + sx) * 3;
                let di = (y * dw + x) * 4;
                out_rgba[di] = src_rgb[si];
                out_rgba[di + 1] = src_rgb[si + 1];
                out_rgba[di + 2] = src_rgb[si + 2];
                out_rgba[di + 3] = 255;
            }
        }
    }
}

#[cfg(not(target_os = "trueos"))]
mod imp {
    pub struct Ui4Preview;

    impl Ui4Preview {
        pub fn new() -> Self {
            Self
        }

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

        pub fn close(&mut self) {}
    }
}

pub use imp::Ui4Preview;
