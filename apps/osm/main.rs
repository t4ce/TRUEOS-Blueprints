mod camera;
#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
mod logo;
#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
mod menu;
mod tile_key;
mod tiles;
// trueos-blueprint: features=["tokio-net-probe", "ui4-scene"]
#[cfg(any(target_os = "trueos", target_os = "zkvm", test))]
mod loader;
mod ram_cache;
#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
mod shingle_map;

use anyhow::{Context, Result, ensure};
use camera::Map;
use image::RgbaImage;
use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};

const WIDTH: u32 = 512;
const HEIGHT: u32 = 512;
const FOOTER: u32 = 24;
const TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

struct Tiles {
    client: reqwest::Client,
    cache: Option<PathBuf>,
    ram: ram_cache::RamCache,
    base: String,
}
impl Tiles {
    fn new() -> Result<Self> {
        let base = std::env::var("OSM_TILE_URL")
            .unwrap_or_else(|_| "https://tile.openstreetmap.org".into());
        ensure!(base.starts_with("https://"), "OSM_TILE_URL must use HTTPS");
        let cache = PathBuf::from(
            std::env::var("OSM_CACHE_DIR").unwrap_or_else(|_| "osm-tile-cache".into()),
        );
        let ram_only = std::env::var("OSM_CACHE_MODE").is_ok_and(|mode| mode == "ram");
        ensure!(
            !ram_only || base.trim_end_matches('/') != "https://tile.openstreetmap.org",
            "public OSM tiles require persistent caching; use a provider permitting RAM-only caching"
        );
        let cache = if ram_only {
            None
        } else {
            std::fs::create_dir_all(&cache).context("create persistent tile cache")?;
            Some(cache)
        };
        Ok(Self {
            client: reqwest::Client::builder()
                .user_agent("TRUEOS-OSM/0.1")
                .timeout(Duration::from_secs(30))
                .build()?,
            cache,
            ram: ram_cache::RamCache::new()?,
            base: base.trim_end_matches('/').into(),
        })
    }
    async fn tile(&mut self, z: u8, x: i64, y: i64) -> Result<RgbaImage> {
        let key = tile_key::TileKey { z, x, y }.cache_key();
        if let Some(tile) = self.ram.get(&key)? {
            return Ok(tile);
        }
        let path = self
            .cache
            .as_ref()
            .map(|cache| cache.join(format!("{key}.png")));
        if let Some(path) = &path {
            if let Ok(meta) = std::fs::metadata(path) {
                if let Some(age) = meta
                    .modified()
                    .ok()
                    .and_then(|t| SystemTime::now().duration_since(t).ok())
                    .filter(|age| *age < TTL)
                {
                    if let Ok(image) = image::open(path) {
                        let image = image.to_rgba8();
                        if image.dimensions() == (256, 256) {
                            self.ram.insert(key, &image, TTL - age)?;
                            return Ok(image);
                        }
                    }
                    // A corrupt or incorrectly sized cache entry must not
                    // survive failed downloads and poison every later retry.
                    std::fs::remove_file(path).context("discard invalid cached tile PNG")?;
                }
            }
        }
        let bytes = self
            .client
            .get(format!("{}/{z}/{x}/{y}.png", self.base))
            .send()
            .await
            .context("fetch tile request")?
            .error_for_status()
            .context("fetch tile HTTP status")?
            .bytes()
            .await
            .context("fetch tile body")?;
        ensure!(bytes.len() <= 2 * 1024 * 1024, "tile too large");
        let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .context("decode tile PNG")?
            .to_rgba8();
        ensure!(
            image.dimensions() == (256, 256),
            "unexpected tile dimensions"
        );
        if let Some(path) = path {
            std::fs::write(path, &bytes).context("cache tile")?;
        }
        self.ram.insert(key, &image, TTL)?;
        Ok(image)
    }
}

#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
fn main() -> Result<()> {
    trueos::logl::log_record(
        trueos::logl::level::IMPORTANT,
        "osm",
        format_args!("startup runtime=tokio-current-thread phase=build"),
    );
    let runtime = trueos::runtime::current_thread_net().build()?;
    let local = tokio::task::LocalSet::new();
    runtime.block_on(local.run_until(run_ui()))
}

#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
async fn run_ui() -> Result<()> {
    use crate::shingle_map::{self, ShingleMap};
    use crate::tile_key::TileKey;
    use core::mem::size_of;
    use tokio::time::{Instant, sleep_until};
    use trueos::input::{KEYBOARD_OUTPUT_KIND_TEXT, TrueosKeyboardOutputEvent};
    use trueos::ui4_scene::{
        CursorSource, Damage, Error as UiError, Frame, POINTER_BUTTON_MIDDLE,
        POINTER_BUTTON_PRIMARY,
    };
    use trueos::vgpu::{
        self, BUFFER_USAGE_MAP_READ, BUFFER_USAGE_MAP_WRITE, BUFFER_USAGE_STORAGE, Capabilities,
        Device, QueueClass,
    };
    use trueos::vsys;

    const FRAME_INTERVAL: Duration = Duration::from_millis(16);
    const KEY_ROTATION_STEP: f32 = core::f32::consts::PI / 12.0;
    const GENERATION_BYTES: usize = shingle_map::SLAB_CAPACITY * size_of::<o1ui5::Shingle>();
    const FRAME_BYTES: usize = size_of::<o1ui5::FramePushV2>();
    const BUFFER_BYTES: usize = GENERATION_BYTES * 2 + FRAME_BYTES;
    const ATLAS_BYTES: usize = shingle_map::ATLAS_PAGES
        * shingle_map::ATLAS_PAGE_EDGE as usize
        * shingle_map::ATLAS_PAGE_EDGE as usize
        * 4;
    const FRAME_OFFSET: usize = GENERATION_BYTES * 2;
    const UI4_IMPORT_BUSY: i32 = -7;

    #[derive(Clone, Copy)]
    enum Drag {
        Pan {
            source: CursorSource,
            x: i32,
            y: i32,
        },
        Rotate {
            source: CursorSource,
            x: i32,
            y: i32,
        },
    }

    impl Drag {
        fn source(self) -> CursorSource {
            match self {
                Self::Pan { source, .. } | Self::Rotate { source, .. } => source,
            }
        }
    }

    fn keyboard_rotation(event: &TrueosKeyboardOutputEvent) -> f32 {
        if event.kind != KEYBOARD_OUTPUT_KIND_TEXT {
            return 0.0;
        }
        match char::from_u32(event.codepoint) {
            Some('q' | 'Q') => -KEY_ROTATION_STEP,
            Some('e' | 'E') => KEY_ROTATION_STEP,
            _ => 0.0,
        }
    }

    let tiles = Tiles::new()?;
    let mut loader = loader::Loader::start(tiles);
    let mut map = Map::new(51.471336, 13.827807, 17);
    let mut frame = Frame::open_visual(80, 80, WIDTH, HEIGHT + FOOTER, 60)
        .map_err(|e| anyhow::anyhow!("open map: {e:?}"))?;
    frame
        .set_primary_activation(true)
        .map_err(|e| anyhow::anyhow!("map pointer setup: {e:?}"))?;
    let icon = logo::decode()?;
    frame
        .enable_collapse(icon.width(), icon.height(), icon.as_raw())
        .map_err(|e| anyhow::anyhow!("map collapse setup: {e:?}"))?;
    let mut menu =
        menu::MapMenu::new(&mut frame).map_err(|e| anyhow::anyhow!("map menu setup: {e:?}"))?;
    let window = frame.window_id();
    let device = Device::open(Capabilities::DEFAULT.union(Capabilities::PRESENT))
        .map_err(|code| anyhow::anyhow!("open vgpu device: {code}"))?;
    let queue = device
        .create_queue(QueueClass::Render)
        .map_err(|code| anyhow::anyhow!("create render queue: {code}"))?;
    let slab = device
        .create_buffer(
            BUFFER_BYTES,
            BUFFER_USAGE_MAP_READ | BUFFER_USAGE_MAP_WRITE | BUFFER_USAGE_STORAGE,
        )
        .map_err(|code| anyhow::anyhow!("create shingle slab: {code}"))?;
    let atlas = device
        .create_buffer(
            ATLAS_BYTES,
            BUFFER_USAGE_MAP_READ | BUFFER_USAGE_MAP_WRITE | BUFFER_USAGE_STORAGE,
        )
        .map_err(|code| anyhow::anyhow!("create shingle atlas: {code}"))?;
    let mut shingle = ShingleMap::new(map, frame.width(), frame.height());
    loader.request(shingle.wanted_keys())?;

    let mut pending_resize = None;
    // Keep layout changes pending across Busy/continue paths; a successful
    // resize has already updated Frame before the shingle layout is rebuilt.
    let mut layout_dirty = false;
    let mut drag: Option<Drag> = None;
    let mut presentations = 0u64;
    let mut discarded = 0u64;
    let mut last_frame = Instant::now();
    let mut pending_tiles: Vec<(TileKey, RgbaImage)> = Vec::new();

    trueos::logl::log_record(
        trueos::logl::level::IMPORTANT,
        "osm",
        format_args!(
            "o1ui5-baseline online window={window} extent={}x{} slab_capacity={} loader=cooperative",
            frame.width(),
            frame.height(),
            shingle_map::SLAB_CAPACITY,
        ),
    );

    loop {
        let frame_deadline = Instant::now() + FRAME_INTERVAL;
        trueos::vsys::poll_once();
        let mut width = frame.width();
        let mut height = frame.height();
        let map_height = height.saturating_sub(FOOTER);

        menu.tick(&mut frame, |x, y| {
            map.coordinates_at(width, map_height, x, y)
        })
        .map_err(|e| anyhow::anyhow!("map menu: {e:?}"))?;

        let mut navigated = false;
        while let Some(event) = frame
            .take_resize_event()
            .map_err(|e| anyhow::anyhow!("map resize event: {e:?}"))?
        {
            pending_resize = Some((event.width, event.height));
        }
        while frame
            .take_pan_event()
            .map_err(|e| anyhow::anyhow!("map pan event: {e:?}"))?
            .is_some()
        {}
        while let Some(event) = frame
            .take_keyboard_event()
            .map_err(|e| anyhow::anyhow!("map keyboard event: {e:?}"))?
        {
            navigated |= map.rotate(keyboard_rotation(&event));
        }
        while let Some(event) = frame
            .take_pointer_event()
            .map_err(|e| anyhow::anyhow!("map pointer event: {e:?}"))?
        {
            let over_map = (0..width as i32).contains(&event.local_x)
                && (0..map_height as i32).contains(&event.local_y);
            if let Some(active) = drag
                && active.source() == event.source
            {
                match active {
                    Drag::Pan { x, y, .. } => {
                        if event.buttons_down & POINTER_BUTTON_PRIMARY != 0
                            || event.buttons_released & POINTER_BUTTON_PRIMARY != 0
                        {
                            navigated |= map.pan(event.local_x - x, event.local_y - y);
                        }
                        drag = (event.buttons_down & POINTER_BUTTON_PRIMARY != 0).then_some(
                            Drag::Pan {
                                source: event.source,
                                x: event.local_x,
                                y: event.local_y,
                            },
                        );
                    }
                    Drag::Rotate { x, y, .. } => {
                        if event.buttons_down & POINTER_BUTTON_MIDDLE != 0
                            || event.buttons_released & POINTER_BUTTON_MIDDLE != 0
                        {
                            navigated |= map.rotate_from_pointer(
                                width,
                                map_height,
                                (x, y),
                                (event.local_x, event.local_y),
                            );
                        }
                        drag = (event.buttons_down & POINTER_BUTTON_MIDDLE != 0).then_some(
                            Drag::Rotate {
                                source: event.source,
                                x: event.local_x,
                                y: event.local_y,
                            },
                        );
                    }
                }
            }
            if drag.is_none() && over_map {
                if event.buttons_pressed & POINTER_BUTTON_MIDDLE != 0 {
                    drag = Some(Drag::Rotate {
                        source: event.source,
                        x: event.local_x,
                        y: event.local_y,
                    });
                } else if event.buttons_pressed & POINTER_BUTTON_PRIMARY != 0 {
                    drag = Some(Drag::Pan {
                        source: event.source,
                        x: event.local_x,
                        y: event.local_y,
                    });
                }
            }
            if over_map && event.wheel != 0 {
                navigated |= map.zoom_at(
                    i32::from(event.wheel),
                    f64::from(event.local_x) - f64::from(width / 2),
                    f64::from(event.local_y) - f64::from(map_height / 2),
                );
            }
        }
        layout_dirty |= navigated;

        if let Some((new_width, new_height)) = pending_resize {
            if (new_width, new_height) == (width, height) {
                pending_resize = None;
            } else {
                match frame.resize(new_width, new_height) {
                    Ok(()) => {
                        pending_resize = None;
                        layout_dirty = true;
                        width = new_width;
                        height = new_height;
                        trueos::logl::log_record(
                            trueos::logl::level::IMPORTANT,
                            "osm",
                            format_args!(
                                "o1ui5-baseline resize window={window} extent={new_width}x{new_height}"
                            ),
                        );
                    }
                    Err(UiError::Busy) => {}
                    Err(error) => {
                        return Err(anyhow::anyhow!(
                            "map resize {new_width}x{new_height}: {error:?}"
                        ));
                    }
                }
            }
        }

        if let Err(error) = frame.begin_visual_gpu_frame() {
            if error == UiError::Busy {
                vsys::sleep_ms(1);
                continue;
            }
            return Err(anyhow::anyhow!("begin visual frame: {error:?}"));
        }
        let surface = loop {
            match device.acquire_ui4_surface(window) {
                Ok(surface) => break surface,
                Err(vgpu::ERR_BUSY | UI4_IMPORT_BUSY) => vsys::sleep_ms(1),
                Err(code) => {
                    return Err(anyhow::anyhow!("acquire ui4 surface: {code}"));
                }
            }
        };

        let now = Instant::now();
        let dt = now.duration_since(last_frame).as_secs_f32().min(0.1);
        last_frame = now;
        let retired = device
            .timeline(queue)
            .map_err(|code| anyhow::anyhow!("queue timeline: {code}"))?
            .completed;
        if shingle.begin_write(retired).is_err() {
            let _ = surface.discard();
            vsys::sleep_ms(1);
            continue;
        }
        if layout_dirty {
            shingle.apply_navigation(map, frame.width(), frame.height());
            layout_dirty = false;
        }

        loop {
            match loader.completions.try_recv() {
                Ok(completion) => match completion.image {
                    Ok(tile) => {
                        if shingle.mark_loaded(completion.key) {
                            pending_tiles.push((completion.key, tile));
                        } else {
                            discarded += 1;
                        }
                    }
                    Err(error) => {
                        trueos::logl::log(
                            trueos::logl::level::ERROR,
                            format_args!(
                                "osm: tile {}/{}/{} failed retry_ms={} error={error:#}",
                                completion.key.z,
                                completion.key.x,
                                completion.key.y,
                                completion.retry_after.unwrap_or_default().as_millis(),
                            ),
                        );
                    }
                },
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    return Err(anyhow::anyhow!("tile loader stopped"));
                }
            }
        }

        let mut still_pending = Vec::with_capacity(pending_tiles.len());
        for (key, tile) in pending_tiles.drain(..) {
            if !shingle.is_wanted(key) {
                discarded += 1;
                continue;
            }
            match shingle.acquire_tile(key, retired) {
                Some(shingle_map::TileAcquire::Resident) => {}
                Some(shingle_map::TileAcquire::Upload(lease)) => {
                    let raw = tile.as_raw();
                    let upload_end = lease.byte_offset.saturating_add(lease.byte_len);
                    if raw.len() < lease.byte_len || upload_end > ATLAS_BYTES {
                        shingle.abort_tile_upload(lease);
                        still_pending.push((key, tile));
                        continue;
                    }
                    match device.write_buffer(atlas, lease.byte_offset, &raw[..lease.byte_len]) {
                        Ok(written) if written == lease.byte_len => {
                            if !shingle.commit_tile_upload(key, lease) {
                                still_pending.push((key, tile));
                            }
                        }
                        Ok(_) | Err(_) => {
                            shingle.abort_tile_upload(lease);
                            still_pending.push((key, tile));
                        }
                    }
                }
                None => still_pending.push((key, tile)),
            }
        }
        pending_tiles = still_pending;
        loader.request(shingle.wanted_keys())?;

        let generation = shingle.generation_index();
        let generation_bytes = ShingleMap::generation_byte_len();
        if let Some((offset, bytes)) = shingle.take_dirty_span() {
            let source = shingle.generation_bytes(generation);
            let end = offset.saturating_add(bytes);
            if end > source.len() {
                let _ = surface.discard();
                return Err(anyhow::anyhow!("dirty span exceeds slab"));
            }
            match device.write_buffer(
                slab,
                generation * generation_bytes + offset,
                &source[offset..end],
            ) {
                Ok(written) if written == bytes => {}
                Ok(_) => {
                    let _ = surface.discard();
                    return Err(anyhow::anyhow!("partial slab upload"));
                }
                Err(code) => {
                    let _ = surface.discard();
                    return Err(anyhow::anyhow!("slab upload: {code}"));
                }
            }
        }

        let submit = shingle.build_submit_v2();
        match device.write_buffer(slab, FRAME_OFFSET, submit.push.as_bytes()) {
            Ok(written) if written == FRAME_BYTES => {}
            Ok(_) => {
                let _ = surface.discard();
                return Err(anyhow::anyhow!("partial frame upload"));
            }
            Err(code) => {
                let _ = surface.discard();
                return Err(anyhow::anyhow!("frame upload: {code}"));
            }
        }
        let point =
            match device.submit_ui4_shingle_floor_v2(queue, surface, slab, Some(atlas), &submit) {
                Ok(point) => point,
                Err(vgpu::ERR_BUSY) => {
                    vsys::sleep_ms(1);
                    continue;
                }
                Err(code) => {
                    return Err(anyhow::anyhow!("shingle submit: {code}"));
                }
            };
        shingle.commit_submitted(point.value);
        shingle.mark_submitted_in_flight(point.value);

        loop {
            match frame.publish(Damage::full(width, height)) {
                Ok(()) => break,
                Err(UiError::Busy) => vsys::sleep_ms(1),
                Err(error) => {
                    return Err(anyhow::anyhow!("map publish: {error:?}"));
                }
            }
        }

        presentations += 1;
        if presentations <= 4 || presentations % 120 == 0 {
            trueos::logl::log_record(
                trueos::logl::level::IMPORTANT,
                "osm",
                format_args!(
                    "o1ui5-baseline frame={presentations} zoom={:.2} extent={width}x{height} stale-skipped={discarded} dt={dt:.3}",
                    map.display_zoom(),
                ),
            );
        }

        let now = Instant::now();
        if frame_deadline <= now {
            tokio::task::yield_now().await;
        } else {
            sleep_until(frame_deadline).await;
        }
    }
}
