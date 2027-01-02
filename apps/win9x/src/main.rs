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
    use std::path::PathBuf;
    use trueos::ui4_scene::Frame;
    use trueos::x86::{AddressSpace, Context, DebugRegisters, ExitKind, ExtendedState, Permissions, Registers};
    use win9x::guest::{GuestCpu, Regs32, RunExit};
    use win9x::pe32::Pe32Image;
    use win9x::win9x::{Win9xConfig, Win9xRuntime};

    struct TrueosX86Guest {
        space: AddressSpace,
        ctx: Context,
        regs: Registers,
        xstate: ExtendedState,
        debug: DebugRegisters,
    }

    impl TrueosX86Guest {
        fn new() -> Result<Self, String> {
            let space = AddressSpace::create().map_err(|e| format!("{e}"))?;
            // Map 64 MiB flat guest region matching KVM layout
            let rw = Permissions::READ | Permissions::WRITE;
            let rwx = rw | Permissions::EXECUTE;
            space.map_zero(0x0010_0000, 0x0010_0000, rw).map_err(|e| format!("{e}"))?; // stack
            space.map_zero(0x0030_0000, 0x0001_0000, rwx).map_err(|e| format!("{e}"))?; // thunks
            space.map_zero(0x0038_0000, 0x0008_0000, rw).map_err(|e| format!("{e}"))?; // TEB/data/COM
            space.map_zero(0x0040_0000, 0x0050_0000, rwx).map_err(|e| format!("{e}"))?; // PE image
            space.map_zero(0x0100_0000, 0x02C0_0000, rw).map_err(|e| format!("{e}"))?; // heap + lock scratch
            let ctx = Context::create(&space, 0x0038_0000).map_err(|e| format!("{e}"))?;
            Ok(Self {
                space,
                ctx,
                regs: Registers::default(),
                xstate: ExtendedState::default(),
                debug: DebugRegisters::default(),
            })
        }
    }

    impl GuestCpu for TrueosX86Guest {
        fn regs(&self) -> Result<Regs32, String> {
            Ok(Regs32 {
                eax: self.regs.eax,
                ebx: self.regs.ebx,
                ecx: self.regs.ecx,
                edx: self.regs.edx,
                esi: self.regs.esi,
                edi: self.regs.edi,
                ebp: self.regs.ebp,
                esp: self.regs.esp,
                eip: self.regs.eip,
                eflags: self.regs.eflags,
            })
        }
        fn set_regs(&mut self, r: &Regs32) -> Result<(), String> {
            self.regs.eax = r.eax;
            self.regs.ebx = r.ebx;
            self.regs.ecx = r.ecx;
            self.regs.edx = r.edx;
            self.regs.esi = r.esi;
            self.regs.edi = r.edi;
            self.regs.ebp = r.ebp;
            self.regs.esp = r.esp;
            self.regs.eip = r.eip;
            self.regs.eflags = r.eflags;
            Ok(())
        }
        fn read_bytes(&self, va: u32, buf: &mut [u8]) -> Result<(), String> {
            self.space.read(va, buf).map_err(|e| format!("{e}"))
        }
        fn write_bytes(&mut self, va: u32, data: &[u8]) -> Result<(), String> {
            self.space.write(va, data).map_err(|e| format!("{e}"))
        }
        fn run(&mut self) -> Result<RunExit, String> {
            let exit = self
                .ctx
                .execute_sync(&mut self.regs, &mut self.xstate, &mut self.debug)
                .map_err(|e| format!("{e}"))?;
            self.regs = exit.registers;
            match exit.kind {
                ExitKind::VmCall => Ok(RunExit::Trap),
                _ => Ok(RunExit::Fault {
                    reason: exit.detail,
                    detail: exit.qualification,
                }),
            }
        }
    }

    let raw = std::fs::read("/common/LF2/lf2.exe").expect("read /common/LF2/lf2.exe");
    let pe = Pe32Image::parse(&raw).expect("parse lf2.exe");
    let cfg = Win9xConfig {
        game_root: PathBuf::from("/common/LF2"),
        trace_api: false,
        max_calls: 0,
        stop_after_frames: 0,
        use_vmcall: true,
    };
    let mut rt = Win9xRuntime::new(pe, &cfg).expect("init win9x");
    let mut guest = TrueosX86Guest::new().expect("init trueos::x86");
    rt.load_into_guest(&mut guest).expect("load guest");

    let mut frame = Frame::open(100, 100, 794, 550).expect("open UI4 frame");
    let _ = frame.set_title("Little Fighter 2 (Win98)");

    loop {
        if rt.run_loop(&mut guest, 0, 1).is_err() || rt.exit_code.is_some() {
            break;
        }
        if rt.blit_sink.present_ui4(&mut frame, &mut rt.surfaces).is_err() {
            break;
        }
    }
}
