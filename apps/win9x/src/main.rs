//! Entry point for `win9x`:
//! - On Linux host: runs `/dev/kvm` sandbox with scripted input, frontier snapshot save/load, and PPM frame dump.
//! - On TRUEOS: runs as a Blueprint on `trueos::x86` + `trueos::ui4_scene` GPU sprite sink (BCS0/GPU).

#[cfg(not(target_os = "trueos"))]
fn main() {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use win9x::kvm_backend::KvmGuest32;
    use win9x::pe32::Pe32Image;
    use win9x::win9x::{Win9xConfig, Win9xRuntime};

    let args: Vec<String> = std::env::args().collect();
    let mut game_root = PathBuf::from("/home/t4ce/Repositories/LF2/game");
    let mut trace_api = false;
    let mut max_calls: u64 = 500_000;
    let mut stop_after_frames: u64 = 10;
    let mut dump_frame: Option<String> = None;
    let mut save_snap: Option<String> = None;
    let mut load_snap: Option<String> = None;
    // Scripted keys: frame_num -> Vec<vk> (pressed for 1 frame then released)
    let mut key_schedule: HashMap<u64, Vec<u8>> = HashMap::new();
    // Scripted clicks: frame_num -> Vec<(x, y)>
    let mut click_schedule: HashMap<u64, Vec<(u16, u16)>> = HashMap::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--game-root" if i + 1 < args.len() => {
                game_root = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--trace" => {
                trace_api = true;
                i += 1;
            }
            "--max-calls" if i + 1 < args.len() => {
                max_calls = args[i + 1].parse().unwrap_or(max_calls);
                i += 2;
            }
            "--frames" if i + 1 < args.len() => {
                stop_after_frames = args[i + 1].parse().unwrap_or(stop_after_frames);
                i += 2;
            }
            "--dump-frame" if i + 1 < args.len() => {
                dump_frame = Some(args[i + 1].clone());
                i += 2;
            }
            "--save-snapshot" if i + 1 < args.len() => {
                save_snap = Some(args[i + 1].clone());
                i += 2;
            }
            "--load-snapshot" if i + 1 < args.len() => {
                load_snap = Some(args[i + 1].clone());
                i += 2;
            }
            "--keys" if i + 1 < args.len() => {
                // Format: "frame:vk,frame:vk" e.g. "5:13,15:13,30:13" (13 = VK_RETURN)
                for pair in args[i + 1].split(',') {
                    if let Some((f_str, vk_str)) = pair.split_once(':') {
                        if let (Ok(f), Ok(vk)) = (f_str.parse::<u64>(), vk_str.parse::<u8>()) {
                            key_schedule.entry(f).or_default().push(vk);
                        }
                    }
                }
                i += 2;
            }
            "--clicks" if i + 1 < args.len() => {
                // Format: "frame:x:y,frame:x:y"
                for item in args[i + 1].split(',') {
                    let parts: Vec<&str> = item.split(':').collect();
                    if parts.len() == 3 {
                        if let (Ok(f), Ok(x), Ok(y)) = (
                            parts[0].parse::<u64>(),
                            parts[1].parse::<u16>(),
                            parts[2].parse::<u16>(),
                        ) {
                            click_schedule.entry(f).or_default().push((x, y));
                        }
                    }
                }
                i += 2;
            }
            _ => i += 1,
        }
    }

    let exe_path = game_root.join("lf2.exe");
    let raw = std::fs::read(&exe_path).expect("read lf2.exe");
    let pe = Pe32Image::parse(&raw).expect("parse lf2.exe PE32");
    eprintln!(
        "Loaded {}: base={:#010x} entry={:#010x} size={:#x} imports={} bitmaps={}",
        exe_path.display(),
        pe.image_base,
        pe.entry_va(),
        pe.size_of_image,
        pe.imports.len(),
        pe.bitmaps.len()
    );

    let cfg = Win9xConfig {
        game_root,
        trace_api,
        max_calls,
        stop_after_frames,
        use_vmcall: false,
    };
    let mut rt = Win9xRuntime::new(pe, &cfg).expect("init win9x runtime");
    let mut kvm = KvmGuest32::new().expect("init /dev/kvm 32-bit guest");
    rt.load_into_guest(&mut kvm).expect("load guest memory");

    if let Some(ref snap_path) = load_snap {
        let data = std::fs::read(snap_path).expect("read snapshot");
        if data.len() >= 40 {
            let mut regs = win9x::guest::Regs32::default();
            let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
            regs.eax = u32_at(0);
            regs.ebx = u32_at(4);
            regs.ecx = u32_at(8);
            regs.edx = u32_at(12);
            regs.esi = u32_at(16);
            regs.edi = u32_at(20);
            regs.ebp = u32_at(24);
            regs.esp = u32_at(28);
            regs.eip = u32_at(32);
            regs.eflags = u32_at(36);
            let snap = win9x::kvm_backend::KvmSnapshot {
                regs,
                ram: data[40..].to_vec(),
            };
            kvm.restore_snapshot(&snap).expect("restore snapshot");
            eprintln!("Restored KVM snapshot from {snap_path} (eip={:#010x})", regs.eip);
        }
    }

    let mut run_res = Ok(());
    let mut held_keys: Vec<u8> = Vec::new();
    let mut held_clicks: Vec<(u16, u16)> = Vec::new();
    for _ in 0..stop_after_frames {
        let f = rt.blit_sink.frame_count;
        for vk in held_keys.drain(..) {
            rt.release_key(vk);
        }
        for (x, y) in held_clicks.drain(..) {
            rt.mouse_up(x, y);
        }
        if let Some(vks) = key_schedule.get(&f) {
            for &vk in vks {
                eprintln!("[Input] frame {f}: press VK={vk:#x}");
                rt.press_key(vk);
                held_keys.push(vk);
            }
        }
        if let Some(clicks) = click_schedule.get(&f) {
            for &(x, y) in clicks {
                eprintln!("[Input] frame {f}: click ({x}, {y})");
                rt.mouse_down(x, y);
                held_clicks.push((x, y));
            }
        }
        run_res = rt.run_loop(&mut kvm, max_calls, 1);
        if run_res.is_err() || rt.exit_code.is_some() || (max_calls > 0 && rt.api_calls >= max_calls) {
            break;
        }
    }

    eprintln!(
        "\n=== Run finished: calls={} frames={} surfaces={} last_frame_blits={} exit_code={:?} ===",
        rt.api_calls,
        rt.blit_sink.frame_count,
        rt.surfaces.len(),
        rt.blit_sink.last_frame_ops.len(),
        rt.exit_code
    );
    if let Err(err) = &run_res {
        eprintln!("FRONTIER STOP: {err}");
    }

    if let Some(ref snap_path) = save_snap {
        let snap = kvm.take_snapshot().expect("take snapshot");
        let mut out = Vec::with_capacity(40 + snap.ram.len());
        for v in [
            snap.regs.eax,
            snap.regs.ebx,
            snap.regs.ecx,
            snap.regs.edx,
            snap.regs.esi,
            snap.regs.edi,
            snap.regs.ebp,
            snap.regs.esp,
            snap.regs.eip,
            snap.regs.eflags,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&snap.ram);
        std::fs::write(snap_path, out).expect("write snapshot");
        eprintln!("Saved KVM frontier snapshot to {snap_path}");
    }

    let mut counts: Vec<_> = rt.call_counts.iter().collect();
    counts.sort_by(|a, b| b.1.cmp(a.1));
    eprintln!("Top 20 API calls:");
    for (k, v) in counts.iter().take(20) {
        eprintln!("  {v:6}  {k}");
    }
    if !rt.unhandled_calls.is_empty() {
        eprintln!("Unhandled jokerbound calls:");
        for (k, v) in &rt.unhandled_calls {
            eprintln!("  {v:6}  {k}");
        }
    }

    if let Some(ppm_path) = dump_frame {
        if rt.blit_sink.frame_count > 0 {
            rt.blit_sink
                .write_last_frame_ppm(&rt.surfaces, &ppm_path)
                .expect("write PPM frame");
            eprintln!("Dumped frame #{} to {ppm_path}", rt.blit_sink.frame_count);
        } else {
            eprintln!("No frames presented yet; skipping PPM dump.");
        }
    }

    if run_res.is_err() {
        std::process::exit(1);
    }
}

#[cfg(target_os = "trueos")]
fn main() {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            trueos::logl::log(
                trueos::logl::level::ERROR,
                format_args!("win9x: tokio runtime failed: {e}"),
            );
            return;
        }
    };
    if let Err(e) = run_trueos(runtime) {
        trueos::logl::log(
            trueos::logl::level::ERROR,
            format_args!("win9x: stopped: {e}"),
        );
    }
}

#[cfg(target_os = "trueos")]
async fn preload_lf2_ram(
    root: &str,
    prefix: &str,
    out: &mut std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    use trueos::async_fs::{self, NodeKind};

    let mut stack = vec![(root.to_owned(), prefix.to_owned())];
    while let Some((dir, rel_prefix)) = stack.pop() {
        let listing = async_fs::list_dir(dir.as_bytes())
            .await
            .map_err(|e| format!("list_dir {dir}: {e}"))?;
        for entry in listing.entries {
            let full = format!("{dir}/{}", entry.name);
            let rel = if rel_prefix.is_empty() {
                entry.name.clone()
            } else {
                format!("{rel_prefix}/{}", entry.name)
            };
            match entry.kind {
                NodeKind::Directory => stack.push((full, rel)),
                NodeKind::File => {
                    if let Ok(bytes) = async_fs::read_file(full.as_bytes()).await {
                        out.insert(rel.to_ascii_lowercase(), bytes);
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "trueos")]
fn stamp_centered_placeholder(frame: &mut trueos::ui4_scene::Frame, text: &str) {
    use trueos::ui4_scene::{Damage, Font, SceneTextRow, rgba};
    let w = frame.width();
    let h = frame.height();
    let font_px = 22.0f32;
    let approx_w = (text.len() as f32) * (font_px * 0.55);
    let x = ((w as f32 - approx_w) * 0.5).max(16.0);
    let y = ((h as f32 - font_px) * 0.5).max(16.0);
    if frame.begin(rgba(16, 22, 40, 255)).is_ok() {
        let row = SceneTextRow {
            text,
            x,
            y,
            font_pixels: font_px,
        };
        let _ = frame.stamp_text_scene(
            Font::Default,
            (w, h),
            rgba(235, 240, 255, 255),
            core::slice::from_ref(&row),
        );
        let _ = frame.publish(Damage::full(w, h));
    }
}

#[cfg(target_os = "trueos")]
fn hid_usage_to_vk(usage: u8) -> Option<u8> {
    match usage {
        0x04..=0x1D => Some(b'A' + (usage - 0x04)),
        0x1E..=0x26 => Some(b'1' + (usage - 0x1E)),
        0x27 => Some(b'0'),
        0x28 => Some(0x0D), // VK_RETURN
        0x29 => Some(0x1B), // VK_ESCAPE
        0x2A => Some(0x08), // VK_BACK
        0x2B => Some(0x09), // VK_TAB
        0x2C => Some(0x20), // VK_SPACE
        0x2D => Some(0xBD), // VK_OEM_MINUS
        0x2E => Some(0xBB), // VK_OEM_PLUS
        0x33 => Some(0xBA), // VK_OEM_1 (;)
        0x34 => Some(0xDE), // VK_OEM_7 (')
        0x35 => Some(0xC0), // VK_OEM_3 (`)
        0x36 => Some(0xBC), // VK_OEM_COMMA
        0x37 => Some(0xBE), // VK_OEM_PERIOD
        0x38 => Some(0xBF), // VK_OEM_2 (/)
        0x39 => Some(0x14), // VK_CAPITAL
        0x3A..=0x45 => Some(0x70 + (usage - 0x3A)), // F1..F12
        0x49 => Some(0x2D), // VK_INSERT
        0x4A => Some(0x24), // VK_HOME
        0x4B => Some(0x21), // VK_PRIOR (PageUp)
        0x4C => Some(0x2E), // VK_DELETE
        0x4D => Some(0x23), // VK_END
        0x4E => Some(0x22), // VK_NEXT (PageDown)
        0x4F => Some(0x27), // VK_RIGHT
        0x50 => Some(0x25), // VK_LEFT
        0x51 => Some(0x28), // VK_DOWN
        0x52 => Some(0x26), // VK_UP
        0x54 => Some(0x6F), // VK_DIVIDE
        0x55 => Some(0x6A), // VK_MULTIPLY
        0x56 => Some(0x6D), // VK_SUBTRACT
        0x57 => Some(0x6B), // VK_ADD
        0x58 => Some(0x0D), // Keypad Enter -> VK_RETURN
        0x59..=0x61 => Some(0x61 + (usage - 0x59)), // VK_NUMPAD1..9
        0x62 => Some(0x60), // VK_NUMPAD0
        0x63 => Some(0x6E), // VK_DECIMAL
        _ => None,
    }
}

#[cfg(target_os = "trueos")]
fn run_trueos(runtime: tokio::runtime::Runtime) -> Result<(), String> {
    use std::path::PathBuf;
    use trueos::ui4_scene::{Frame, POINTER_BUTTON_PRIMARY};
    use trueos::x86::{AddressSpace, Context, ExitKind, Permissions, Registers};
    use win9x::guest::{GuestCpu, Regs32, RunExit};
    use win9x::pe32::Pe32Image;
    use win9x::win9x::{Win9xConfig, Win9xRuntime};

    const GAME_W: u32 = 794;
    const GAME_H: u32 = 550;
    const LF2_ROOT: &str = "/common/LF2";

    // Open UI4 winit-scaled frame (fallback to standard UI4 frame) and show centered placeholder text.
    let mut frame = Frame::open_winit_scaled(120, 90, GAME_W, GAME_H, 60, 1)
        .or_else(|_| Frame::open(120, 90, GAME_W, GAME_H))
        .map_err(|e| format!("open UI4 frame: {e:?}"))?;
    let _ = frame.set_title("Little Fighter 2 (Win98)");
    stamp_centered_placeholder(&mut frame, "Little Fighter 2 (Win98) — RAM-loading assets...");

    // Preload all /common/LF2 (or /common/lf2) files into RAM before starting the x86 guest.
    let mut ram_files = std::collections::BTreeMap::new();
    let load_res = match runtime.block_on(preload_lf2_ram(LF2_ROOT, "", &mut ram_files)) {
        Ok(()) => Ok(()),
        Err(_) => runtime.block_on(preload_lf2_ram("/common/lf2", "", &mut ram_files)),
    };
    if let Err(err) = load_res {
        let msg = format!("Missing /common/LF2 ({err}) — press Esc to close");
        trueos::logl::log(trueos::logl::level::ERROR, format_args!("win9x: {msg}"));
        stamp_centered_placeholder(&mut frame, &msg);
        loop {
            if let Ok(Some(kb)) = frame.keyboard_state() {
                if kb.is_down(0x29) {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        return Err(err);
    }
    trueos::logl::log(
        trueos::logl::level::IMPORTANT,
        format_args!("win9x: RAM-loaded {} files from {LF2_ROOT}", ram_files.len()),
    );
    let exe_raw = ram_files
        .get("lf2.exe")
        .ok_or_else(|| format!("{LF2_ROOT}/lf2.exe not found"))?
        .clone();

    let pe = Pe32Image::parse(&exe_raw)?;
    let cfg = Win9xConfig {
        game_root: PathBuf::from(LF2_ROOT),
        trace_api: false,
        max_calls: 0,
        stop_after_frames: 0,
        use_vmcall: true,
    };
    let mut rt = Win9xRuntime::new(pe, &cfg)?;
    rt.virtual_files = ram_files;

    struct TrueosX86Guest {
        space: AddressSpace,
        ctx: Context,
        started: bool,
        runtime: tokio::runtime::Runtime,
    }

    impl GuestCpu for TrueosX86Guest {
        fn regs(&self) -> Result<Regs32, String> {
            let r = self.ctx.registers().map_err(|e| format!("{e}"))?;
            Ok(Regs32 {
                eax: r.eax,
                ebx: r.ebx,
                ecx: r.ecx,
                edx: r.edx,
                esi: r.esi,
                edi: r.edi,
                ebp: r.ebp,
                esp: r.esp,
                eip: r.eip,
                eflags: r.eflags,
            })
        }
        fn set_regs(&mut self, r: &Regs32) -> Result<(), String> {
            let mut cur = self.ctx.registers().unwrap_or_default();
            cur.eax = r.eax;
            cur.ebx = r.ebx;
            cur.ecx = r.ecx;
            cur.edx = r.edx;
            cur.esi = r.esi;
            cur.edi = r.edi;
            cur.ebp = r.ebp;
            cur.esp = r.esp;
            cur.eip = r.eip;
            cur.eflags = r.eflags;
            self.ctx.set_registers(cur).map_err(|e| format!("{e}"))
        }
        fn read_bytes(&self, va: u32, buf: &mut [u8]) -> Result<(), String> {
            let n = self.space.read(va, buf).map_err(|e| format!("{e}"))?;
            if n != buf.len() {
                return Err(format!("short guest read at {va:#x}"));
            }
            Ok(())
        }
        fn write_bytes(&mut self, va: u32, data: &[u8]) -> Result<(), String> {
            let n = self.space.write(va, data).map_err(|e| format!("{e}"))?;
            if n != data.len() {
                return Err(format!("short guest write at {va:#x}"));
            }
            Ok(())
        }
        fn run(&mut self) -> Result<RunExit, String> {
            let exit = if !self.started {
                self.started = true;
                self.runtime.block_on(self.ctx.run())
            } else {
                self.runtime.block_on(self.ctx.resume())
            }
            .map_err(|e| format!("{e}"))?;
            match exit.kind {
                ExitKind::VmCall => Ok(RunExit::Trap),
                _ => Ok(RunExit::Fault {
                    reason: exit.detail,
                    detail: exit.qualification,
                }),
            }
        }
    }

    let space = AddressSpace::create().map_err(|e| format!("{e}"))?;
    let rw = Permissions::READ | Permissions::WRITE;
    let rwx = rw | Permissions::EXECUTE;
    space.map(0x0010_0000, 0x0010_0000, rw).map_err(|e| format!("{e}"))?; // stack
    space.map(0x0030_0000, 0x0001_0000, rwx).map_err(|e| format!("{e}"))?; // thunks
    space.map(0x0038_0000, 0x0008_0000, rw).map_err(|e| format!("{e}"))?; // TEB/data/COM
    space.map(0x0040_0000, 0x0050_0000, rwx).map_err(|e| format!("{e}"))?; // PE image
    space.map(0x0100_0000, 0x02C0_0000, rw).map_err(|e| format!("{e}"))?; // heap + lock scratch

    let mut init_regs = Registers::default();
    init_regs.fs_base = 0x0038_0000;
    let ctx = Context::create(&space, init_regs).map_err(|e| format!("{e}"))?;

    let mut guest = TrueosX86Guest {
        space,
        ctx,
        started: false,
        runtime,
    };
    // Initialize TEB at 0x0038_0000 (matching KVM backend)
    guest.write_u32(0x0038_0000, 0xFFFF_FFFF)?; // SEH chain terminator
    guest.write_u32(0x0038_0004, 0x0020_0000)?; // StackBase
    guest.write_u32(0x0038_0008, 0x0010_0000)?; // StackLimit
    guest.write_u32(0x0038_0018, 0x0038_0000)?; // Self linear pointer
    guest.write_u32(0x0038_0020, 1)?; // PID
    guest.write_u32(0x0038_0024, 1)?; // TID
    rt.load_into_guest(&mut guest)?;

    // Open TRUEOS shared audio sink (`trueos_cabi_http_audio_stream_v1`, same as lico/ptts/video).
    struct LiveAudioStream {
        token: Option<u64>,
    }
    impl LiveAudioStream {
        fn open() -> Option<Self> {
            let mut status = unsafe {
                v::bp_abi::trueos_cabi_http_audio_stream_v1(5, 0, core::ptr::null(), 0)
            };
            if status == -22 {
                status = unsafe {
                    v::bp_abi::trueos_cabi_http_audio_stream_v1(0, 0, core::ptr::null(), 0)
                };
            }
            if status > 0 {
                Some(Self {
                    token: Some(status as u64),
                })
            } else {
                trueos::logl::log(
                    trueos::logl::level::WARN,
                    format_args!("win9x: http audio sink unavailable ({status}); running silent"),
                );
                None
            }
        }
        fn append(&mut self, samples: &[i16]) {
            let Some(token) = self.token else { return };
            let bytes = unsafe {
                core::slice::from_raw_parts(samples.as_ptr() as *const u8, samples.len() * 2)
            };
            let rc = unsafe {
                v::bp_abi::trueos_cabi_http_audio_stream_v1(1, token, bytes.as_ptr(), bytes.len())
            };
            if rc != 0 && rc != -16 {
                // Stream closed or errored; drop token so we don't spam.
                self.token = None;
            }
        }
    }
    impl Drop for LiveAudioStream {
        fn drop(&mut self) {
            if let Some(token) = self.token.take() {
                unsafe {
                    v::bp_abi::trueos_cabi_http_audio_stream_v1(3, token, core::ptr::null(), 0);
                }
            }
        }
    }
    let mut audio_stream = LiveAudioStream::open();
    let mut audio_mix_buf = vec![0i16; 768 * 2]; // 16 ms @ 48 kHz stereo S16LE

    let mut prev_keys = [false; 256];
    let mut pending_resize: Option<(u32, u32)> = None;
    let frame_period = std::time::Duration::from_micros(16_667);
    let mut next_frame_at = std::time::Instant::now();
    loop {
        // Handle UI4 maximize/restore/fullscreen resize requests.
        while let Ok(Some(ev)) = frame.take_resize_event() {
            pending_resize = Some((ev.width.max(1), ev.height.max(1)));
        }
        if let Some((new_w, new_h)) = pending_resize {
            if (new_w, new_h) == (frame.width(), frame.height()) {
                pending_resize = None;
            } else {
                match frame.resize(new_w, new_h) {
                    Ok(()) => {
                        pending_resize = None;
                    }
                    Err(trueos::ui4_scene::Error::Busy) => {}
                    Err(err) => {
                        trueos::logl::log(
                            trueos::logl::level::WARN,
                            format_args!("win9x: resize {new_w}x{new_h} failed: {err:?}"),
                        );
                        pending_resize = None;
                    }
                }
            }
        }

        // Map UI4 pointer coordinates through the inverse aspect-preserving letterbox transform.
        let win_w = frame.width().max(1) as f32;
        let win_h = frame.height().max(1) as f32;
        let scale = (win_w / GAME_W as f32).min(win_h / GAME_H as f32).max(0.001);
        let off_x = (win_w - GAME_W as f32 * scale) * 0.5;
        let off_y = (win_h - GAME_H as f32 * scale) * 0.5;
        while let Ok(Some(ev)) = frame.take_pointer_event() {
            let gx = ((ev.local_x as f32 - off_x) / scale).round() as i32;
            let gy = ((ev.local_y as f32 - off_y) / scale).round() as i32;
            let x = gx.clamp(0, (GAME_W - 1) as i32) as u16;
            let y = gy.clamp(0, (GAME_H - 1) as i32) as u16;
            if (ev.buttons_pressed & POINTER_BUTTON_PRIMARY) != 0 {
                rt.mouse_down(x, y);
            } else if (ev.buttons_released & POINTER_BUTTON_PRIMARY) != 0 {
                rt.mouse_up(x, y);
            } else {
                rt.mouse_move(x, y);
            }
        }
        if let Ok(Some(kb)) = frame.keyboard_state() {
            for usage in 0x04u8..=0x63u8 {
                if let Some(vk) = hid_usage_to_vk(usage) {
                    let down = kb.is_down(usage);
                    if down && !prev_keys[vk as usize] {
                        rt.press_key(vk);
                    } else if !down && prev_keys[vk as usize] {
                        rt.release_key(vk);
                    }
                    prev_keys[vk as usize] = down;
                }
            }
            // Forward HID modifier bits (Ctrl=0x01|0x10, Shift=0x02|0x20, Alt=0x04|0x40)
            // so LF2's default Jump (Shift) and Defend (Ctrl) work!
            for (mask, vk) in [(0x11u8, 0x11u8), (0x22u8, 0x10u8), (0x44u8, 0x12u8)] {
                let down = (kb.modifiers & mask) != 0;
                if down && !prev_keys[vk as usize] {
                    rt.press_key(vk);
                } else if !down && prev_keys[vk as usize] {
                    rt.release_key(vk);
                }
                prev_keys[vk as usize] = down;
            }
        }

        rt.run_loop(&mut guest, 0, 1)?;
        if rt.exit_code.is_some() {
            break;
        }
        loop {
            match rt.blit_sink.present_ui4(&mut frame, &mut rt.surfaces) {
                Ok(()) => break,
                Err(trueos::ui4_scene::Error::Busy) => {
                    std::thread::sleep(std::time::Duration::from_millis(4));
                }
                Err(err) => {
                    trueos::logl::log(
                        trueos::logl::level::ERROR,
                        format_args!("win9x: present_ui4 failed: {err:?}"),
                    );
                    return Ok(());
                }
            }
        }
        // Mix active DirectSound SFX voices into TRUEOS shared audio sink (~16 ms chunk).
        if let Some(stream) = audio_stream.as_mut() {
            if rt.mix_audio_48k_stereo(&mut audio_mix_buf) {
                stream.append(&audio_mix_buf);
            }
        }
        // Deadline-based 60 Hz frame pacing (only sleeps for remaining frame budget).
        next_frame_at += frame_period;
        let now = std::time::Instant::now();
        if next_frame_at > now {
            std::thread::sleep(next_frame_at - now);
        } else if now.duration_since(next_frame_at) > frame_period * 4 {
            next_frame_at = now;
        }
    }
    Ok(())
}
