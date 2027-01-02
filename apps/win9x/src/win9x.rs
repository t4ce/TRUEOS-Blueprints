//! Windows 95/98 ("Grandpa") pseudo-VM personality & full API jokerbinder for LF2.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};

use crate::blit::{BlitSink, DdSurface, Rect, SurfaceRole};
use crate::guest::{GuestCpu, Regs32, RunExit};
use crate::pe32::{DecodedBitmap, Pe32Image, decode_bmp_file, decode_dib};
use crate::thunk::{
    CALLBACK_RETURN_VA, PROCESS_EXIT_VA, THUNK_CALLBACK_RETURN, THUNK_PAGE_VA, THUNK_PROCESS_EXIT,
    ThunkTable,
};

pub const STACK_BASE_VA: u32 = 0x0010_0000;
pub const STACK_TOP_VA: u32 = 0x0020_0000;
pub const DATA_PAGE_VA: u32 = 0x0039_0000;
pub const COM_TABLE_VA: u32 = 0x003A_0000;
pub const HEAP_BASE_VA: u32 = 0x0100_0000;
pub const HEAP_LIMIT_VA: u32 = 0x03C0_0000;

const CMDLINE_VA: u32 = DATA_PAGE_VA + 0x0000;
const ENV_ANSI_VA: u32 = DATA_PAGE_VA + 0x0100;
const ENV_WIDE_VA: u32 = DATA_PAGE_VA + 0x0200;
const MODULE_PATH_VA: u32 = DATA_PAGE_VA + 0x0400;
const LOCK_SCRATCH_VA: u32 = 0x0380_0000; // 4 MiB scratch for DirectDraw/DirectSound Lock()

// DirectDraw flags
const DDBLT_COLORFILL: u32 = 0x0000_0400;
const DDBLT_KEYSRC: u32 = 0x0000_8000;
const DDBLT_DDFX: u32 = 0x0000_0800;
const DDBLTFX_MIRRORLEFTRIGHT: u32 = 0x0000_0002;
const DDBLTFAST_SRCCOLORKEY: u32 = 0x0000_0010;
const DDSCAPS_BACKBUFFER: u32 = 0x0000_0004;
const DDSCAPS_PRIMARYSURFACE: u32 = 0x0000_0200;
const DDSD_HEIGHT: u32 = 0x0000_0002;
const DDSD_WIDTH: u32 = 0x0000_0004;
const DDSD_CAPS: u32 = 0x0000_0001;
const LR_LOADFROMFILE: u32 = 0x0010;

const WM_CREATE: u32 = 0x0001;
const WM_PAINT: u32 = 0x000F;
const WM_ACTIVATEAPP: u32 = 0x001C;
const WM_ACTIVATE: u32 = 0x0006;

#[derive(Clone, Debug)]
pub enum ApiTarget {
    Win32 { dll: String, sym: String },
    Com { iface: &'static str, slot: u32 },
}

#[derive(Clone)]
struct OpenFile {
    data: Vec<u8>,
    pos: usize,
    writable: bool,
    vkey: String,
}

#[derive(Clone)]
struct MmioFile {
    data: Vec<u8>,
    pos: usize,
}

#[derive(Clone)]
pub struct SoundBuffer {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub raw_bytes: Vec<u8>,
    pub pcm_48k_stereo: Vec<i16>,
    pub play_frame: usize,
    pub playing: bool,
    pub looping: bool,
    pub lock_offset: usize,
}

#[derive(Clone)]
struct DcState {
    surface_id: Option<u32>,
    selected_bitmap: Option<u32>,
    text_color: u32,
    bk_color: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct WinMsg {
    pub hwnd: u32,
    pub msg: u32,
    pub wparam: u32,
    pub lparam: u32,
}

pub struct Win9xConfig {
    pub game_root: PathBuf,
    pub trace_api: bool,
    pub max_calls: u64,
    pub stop_after_frames: u64,
    pub use_vmcall: bool,
}

pub struct Win9xRuntime {
    pub pe: Pe32Image,
    pub thunks: ThunkTable,
    pub targets: HashMap<u32, ApiTarget>,
    pub game_root: PathBuf,
    pub trace_api: bool,

    // Memory / heap
    heap_cursor: u32,
    heap_allocs: HashMap<u32, u32>, // ptr -> size
    com_cursor: u32,
    com_vtables: HashMap<&'static str, u32>,
    com_objects: HashMap<u32, (String, u32)>, // guest_obj_va -> (iface, internal_id)

    // Files & MMIO
    next_handle: u32,
    files: HashMap<u32, OpenFile>,
    mmio: HashMap<u32, MmioFile>,
    last_error: u32,

    // Windowing & input
    pub wndproc_va: u32,
    pub main_hwnd: u32,
    pub msg_queue: VecDeque<WinMsg>,
    pub keys_down: [bool; 256],
    pub quit_requested: bool,
    pub exit_code: Option<u32>,

    // GDI & DirectDraw
    next_gdi: u32,
    bitmaps: HashMap<u32, DecodedBitmap>,
    hd_bitmaps: HashMap<u32, (DecodedBitmap, u32, u32)>, // (bitmap, anim_cols, anim_rows)
    dcs: HashMap<u32, DcState>,
    next_surface_id: u32,
    pub surfaces: BTreeMap<u32, DdSurface>,
    pub primary_surface_id: Option<u32>,
    pub backbuffer_surface_id: Option<u32>,
    pub blit_sink: BlitSink,

    // DirectSound buffers & mixer
    next_sound_id: u32,
    pub sound_buffers: BTreeMap<u32, SoundBuffer>,

    // Clock & stats
    pub tick_ms: u32,
    pub api_calls: u64,
    pub call_counts: HashMap<String, u64>,
    pub unhandled_calls: HashMap<String, u64>,
    pub debug_strings: Vec<String>,
    pub file_cache: HashMap<String, PathBuf>,
    pub virtual_files: BTreeMap<String, Vec<u8>>,
}

impl Win9xRuntime {
    pub fn new(pe: Pe32Image, cfg: &Win9xConfig) -> Result<Self, String> {
        let mut thunks = ThunkTable::new(cfg.use_vmcall);
        let mut targets = HashMap::new();

        // Bind all IAT imports to numbered thunks
        let mut iat_patches: Vec<(u32, u32)> = Vec::new();
        for imp in &pe.imports {
            let sym = imp.symbol.display();
            let dll_upper = imp.dll.to_ascii_uppercase();
            let label = format!("{dll_upper}!{sym}");
            let (id, va) = thunks.alloc(label);
            targets.insert(
                id,
                ApiTarget::Win32 {
                    dll: dll_upper,
                    sym,
                },
            );
            iat_patches.push((imp.iat_va, va));
        }

        // Build case-insensitive file cache for game_root on host (TRUEOS preloads via async_fs into virtual_files).
        let mut file_cache = HashMap::new();
        #[cfg(not(target_os = "trueos"))]
        if cfg.game_root.exists() {
            index_dir(&cfg.game_root, &cfg.game_root, &mut file_cache);
        }

        let mut rt = Self {
            pe,
            thunks,
            targets,
            game_root: cfg.game_root.clone(),
            trace_api: cfg.trace_api,
            heap_cursor: HEAP_BASE_VA,
            heap_allocs: HashMap::new(),
            com_cursor: COM_TABLE_VA,
            com_vtables: HashMap::new(),
            com_objects: HashMap::new(),
            next_handle: 0x100,
            files: HashMap::new(),
            mmio: HashMap::new(),
            last_error: 0,
            wndproc_va: 0,
            main_hwnd: 0,
            msg_queue: VecDeque::new(),
            keys_down: [false; 256],
            quit_requested: false,
            exit_code: None,
            next_gdi: 0x2000,
            bitmaps: HashMap::new(),
            hd_bitmaps: HashMap::new(),
            dcs: HashMap::new(),
            next_surface_id: 1,
            surfaces: BTreeMap::new(),
            primary_surface_id: None,
            backbuffer_surface_id: None,
            blit_sink: BlitSink::new(794, 550),
            next_sound_id: 1,
            sound_buffers: BTreeMap::new(),
            tick_ms: 1000,
            api_calls: 0,
            call_counts: HashMap::new(),
            unhandled_calls: HashMap::new(),
            debug_strings: Vec::new(),
            file_cache,
            virtual_files: BTreeMap::new(),
        };

        // Patch IAT directly inside pe.image before loading into guest
        let base = rt.pe.image_base;
        for (iat_va, thunk_va) in iat_patches {
            let off = (iat_va - base) as usize;
            rt.pe.image[off..off + 4].copy_from_slice(&thunk_va.to_le_bytes());
        }

        Ok(rt)
    }

    /// Load PE image, thunks, COM vtables, and Win9x environment into guest memory.
    pub fn load_into_guest(&mut self, cpu: &mut dyn GuestCpu) -> Result<(), String> {
        // 1. Pre-register COM vtables into thunk table before uploading thunk page
        self.register_com_vtable(cpu, "IDirectDraw", 24)?;
        self.register_com_vtable(cpu, "IDirectDrawSurface", 36)?;
        self.register_com_vtable(cpu, "IDirectDrawClipper", 10)?;
        self.register_com_vtable(cpu, "IDirectSound", 12)?;
        self.register_com_vtable(cpu, "IDirectSoundBuffer", 24)?;

        // 2. Upload PE image at image_base (0x0040_0000)
        cpu.write_bytes(self.pe.image_base, &self.pe.image)?;

        // 3. Upload thunk page at THUNK_PAGE_VA (0x0030_0000)
        cpu.write_bytes(THUNK_PAGE_VA, &self.thunks.bytes)?;

        // 4. Write Win9x command line, environment strings, module path
        cpu.write_cstr(CMDLINE_VA, "\"C:\\LF2\\lf2.exe\"")?;
        cpu.write_bytes(ENV_ANSI_VA, b"PATH=C:\\WINDOWS;C:\\LF2\0OS=Windows_98\0\0")?;
        let env_w: Vec<u8> = "PATH=C:\\WINDOWS;C:\\LF2\0OS=Windows_98\0\0"
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        cpu.write_bytes(ENV_WIDE_VA, &env_w)?;
        cpu.write_cstr(MODULE_PATH_VA, "C:\\LF2\\lf2.exe")?;

        // 5. Set initial registers: EIP = entry_va, ESP = STACK_TOP - 0x100 with PROCESS_EXIT_VA return
        let initial_esp = STACK_TOP_VA - 0x100;
        cpu.write_u32(initial_esp, PROCESS_EXIT_VA)?;
        let regs = Regs32 {
            eip: self.pe.entry_va(),
            esp: initial_esp,
            ebp: initial_esp,
            eflags: 0x0000_0202,
            ..Default::default()
        };
        cpu.set_regs(&regs)?;
        Ok(())
    }

    fn register_com_vtable(
        &mut self,
        cpu: &mut dyn GuestCpu,
        iface: &'static str,
        slots: u32,
    ) -> Result<u32, String> {
        let vtable_va = self.com_cursor;
        self.com_cursor = (self.com_cursor + slots * 4 + 15) & !15;
        for slot in 0..slots {
            let label = format!("{iface}::slot{slot}");
            let (id, va) = self.thunks.alloc(label);
            self.targets.insert(id, ApiTarget::Com { iface, slot });
            cpu.write_u32(vtable_va + slot * 4, va)?;
        }
        self.com_vtables.insert(iface, vtable_va);
        Ok(vtable_va)
    }

    fn alloc_com_object(
        &mut self,
        cpu: &mut dyn GuestCpu,
        iface: &'static str,
        internal_id: u32,
    ) -> Result<u32, String> {
        let vtable_va = *self
            .com_vtables
            .get(iface)
            .ok_or_else(|| format!("Unknown COM vtable {iface}"))?;
        let obj_va = self.com_cursor;
        self.com_cursor += 16;
        cpu.write_u32(obj_va, vtable_va)?;
        cpu.write_u32(obj_va + 4, internal_id)?;
        self.com_objects.insert(obj_va, (iface.to_owned(), internal_id));
        Ok(obj_va)
    }

    fn heap_alloc(&mut self, size: u32, zero: bool, cpu: &mut dyn GuestCpu) -> Result<u32, String> {
        let sz = size.max(16);
        let aligned = (sz + 15) & !15;
        let ptr = self.heap_cursor;
        if ptr.checked_add(aligned).map_or(true, |end| end > HEAP_LIMIT_VA) {
            return Ok(0);
        }
        self.heap_cursor += aligned;
        self.heap_allocs.insert(ptr, aligned);
        if zero {
            let zeros = vec![0u8; aligned as usize];
            cpu.write_bytes(ptr, &zeros)?;
        }
        Ok(ptr)
    }

    /// Queue a Win32 key-down event and update `GetKeyState` table.
    pub fn press_key(&mut self, vk: u8) {
        self.keys_down[vk as usize] = true;
        self.msg_queue.push_back(WinMsg {
            hwnd: self.main_hwnd,
            msg: 0x0100, // WM_KEYDOWN
            wparam: vk as u32,
            lparam: 1,
        });
    }

    /// Queue a Win32 key-up event and update `GetKeyState` table.
    pub fn release_key(&mut self, vk: u8) {
        self.keys_down[vk as usize] = false;
        self.msg_queue.push_back(WinMsg {
            hwnd: self.main_hwnd,
            msg: 0x0101, // WM_KEYUP
            wparam: vk as u32,
            lparam: 0xC000_0001,
        });
    }

    /// Queue a Win32 mouse move at `(x, y)`.
    pub fn mouse_move(&mut self, x: u16, y: u16) {
        let lp = ((y as u32) << 16) | (x as u32);
        self.msg_queue.push_back(WinMsg {
            hwnd: self.main_hwnd,
            msg: 0x0200, // WM_MOUSEMOVE
            wparam: 0,
            lparam: lp,
        });
    }

    /// Queue a Win32 mouse move + left button down at `(x, y)`.
    pub fn mouse_down(&mut self, x: u16, y: u16) {
        let lp = ((y as u32) << 16) | (x as u32);
        self.msg_queue.push_back(WinMsg {
            hwnd: self.main_hwnd,
            msg: 0x0200, // WM_MOUSEMOVE
            wparam: 0,
            lparam: lp,
        });
        self.msg_queue.push_back(WinMsg {
            hwnd: self.main_hwnd,
            msg: 0x0201, // WM_LBUTTONDOWN
            wparam: 1,   // MK_LBUTTON
            lparam: lp,
        });
    }

    /// Queue a Win32 left button up at `(x, y)`.
    pub fn mouse_up(&mut self, x: u16, y: u16) {
        let lp = ((y as u32) << 16) | (x as u32);
        self.msg_queue.push_back(WinMsg {
            hwnd: self.main_hwnd,
            msg: 0x0202, // WM_LBUTTONUP
            wparam: 0,
            lparam: lp,
        });
    }

    /// Mix `frames` stereo 48 kHz samples from all active DirectSound buffers into `out` (length = `frames * 2`).
    /// Returns `true` if any voice was active.
    pub fn mix_audio_48k_stereo(&mut self, out: &mut [i16]) -> bool {
        let frames = out.len() / 2;
        out.fill(0);
        let mut any = false;
        let mut accum = vec![0i32; frames * 2];
        for buf in self.sound_buffers.values_mut() {
            if !buf.playing || buf.pcm_48k_stereo.is_empty() {
                continue;
            }
            let total_frames = buf.pcm_48k_stereo.len() / 2;
            if total_frames == 0 {
                buf.playing = false;
                continue;
            }
            any = true;
            for f in 0..frames {
                if buf.play_frame >= total_frames {
                    if buf.looping {
                        buf.play_frame = 0;
                    } else {
                        buf.playing = false;
                        break;
                    }
                }
                let si = buf.play_frame * 2;
                let di = f * 2;
                accum[di] += buf.pcm_48k_stereo[si] as i32;
                accum[di + 1] += buf.pcm_48k_stereo[si + 1] as i32;
                buf.play_frame += 1;
            }
        }
        if any {
            for (dst, &s) in out.iter_mut().zip(accum.iter()) {
                *dst = s.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            }
        }
        any
    }

    /// Run guest until exit, frame target, call limit, or fault.
    pub fn run_loop(
        &mut self,
        cpu: &mut dyn GuestCpu,
        max_calls: u64,
        stop_after_frames: u64,
    ) -> Result<(), String> {
        let start_frames = self.blit_sink.frame_count;
        loop {
            if self.exit_code.is_some() {
                return Ok(());
            }
            if max_calls > 0 && self.api_calls >= max_calls {
                return Ok(());
            }
            if stop_after_frames > 0 && self.blit_sink.frame_count - start_frames >= stop_after_frames
            {
                return Ok(());
            }

            match cpu.run()? {
                RunExit::Trap => {
                    let regs = cpu.regs()?;
                    let thunk_id = regs.eax;
                    if thunk_id == THUNK_PROCESS_EXIT {
                        self.exit_code = Some(0);
                        return Ok(());
                    }
                    if thunk_id == THUNK_CALLBACK_RETURN {
                        return Err("Unexpected top-level CALLBACK_RETURN".into());
                    }
                    self.dispatch_thunk(cpu, thunk_id, regs)?;
                }
                RunExit::Fault { reason, detail } => {
                    let regs = cpu.regs()?;
                    let mut code = [0u8; 16];
                    let _ = cpu.read_bytes(regs.eip, &mut code);
                    return Err(format!(
                        "Guest fault reason={reason} detail={detail:#x} eip={:#010x} esp={:#010x} eax={:#010x} ebx={:#010x} ecx={:#010x} edx={:#010x} bytes={:02x?}",
                        regs.eip, regs.esp, regs.eax, regs.ebx, regs.ecx, regs.edx, code
                    ));
                }
            }
        }
    }

    /// Invoke guest `WndProc(hwnd, msg, wparam, lparam)` synchronously using CALLBACK_RETURN trampoline.
    fn call_wndproc(
        &mut self,
        cpu: &mut dyn GuestCpu,
        hwnd: u32,
        msg: u32,
        wparam: u32,
        lparam: u32,
    ) -> Result<u32, String> {
        if self.wndproc_va == 0 {
            return Ok(0);
        }
        let saved = cpu.regs()?;
        // Allocate a sub-frame on guest stack below current esp
        let mut esp = saved.esp - 0x40;
        esp -= 20;
        cpu.write_u32(esp, CALLBACK_RETURN_VA)?;
        cpu.write_u32(esp + 4, hwnd)?;
        cpu.write_u32(esp + 8, msg)?;
        cpu.write_u32(esp + 12, wparam)?;
        cpu.write_u32(esp + 16, lparam)?;

        let mut next = saved;
        next.eip = self.wndproc_va;
        next.esp = esp;
        cpu.set_regs(&next)?;

        loop {
            match cpu.run()? {
                RunExit::Trap => {
                    let r = cpu.regs()?;
                    if r.eax == THUNK_CALLBACK_RETURN {
                        let result = r.ebx; // wait: WndProc returns in eax, which our thunk overwrote!
                        // Wait: thunk did `mov eax, THUNK_CALLBACK_RETURN; hlt` so eax was clobbered!
                        // That's fine for WM_CREATE/WM_PAINT/etc. (or we can save eax via push/pop if needed).
                        let _ = result;
                        cpu.set_regs(&saved)?;
                        return Ok(0);
                    }
                    self.dispatch_thunk(cpu, r.eax, r)?;
                }
                RunExit::Fault { reason, detail } => {
                    let r = cpu.regs()?;
                    return Err(format!(
                        "Fault inside WndProc(msg={msg:#x}): reason={reason} detail={detail:#x} eip={:#010x} esp={:#010x}",
                        r.eip, r.esp
                    ));
                }
            }
        }
    }

    fn return_stdcall(
        cpu: &mut dyn GuestCpu,
        mut regs: Regs32,
        retval: u32,
        num_args: u32,
    ) -> Result<(), String> {
        let ret_addr = cpu.read_u32(regs.esp)?;
        regs.eax = retval;
        regs.eip = ret_addr;
        regs.esp = regs.esp.wrapping_add(4 + num_args * 4);
        cpu.set_regs(&regs)
    }

    fn read_hd_override(&self, win_path: &str) -> Option<(Vec<u8>, u32, u32)> {
        let vkey = normalize_vpath(win_path);
        // Check animated play-once 5x4 atlas first (`hd/<stem>.anim.bmp`), then static `hd/<relpath>` / `hd/<basename>` (with or without `.bmp`).
        if let Some(base) = vkey.rsplit('/').next() {
            let stem = base.strip_suffix(".bmp").unwrap_or(base);
            let anim_key = format!("hd/{stem}.anim.bmp");
            if let Some(bytes) = self.virtual_files.get(&anim_key) {
                return Some((bytes.clone(), 5, 4));
            }
            if let Some(p) = self.file_cache.get(&anim_key) {
                if let Ok(b) = std::fs::read(p) {
                    return Some((b, 5, 4));
                }
            }
            let flat_bmp = format!("hd/{stem}.bmp");
            if let Some(bytes) = self.virtual_files.get(&flat_bmp) {
                return Some((bytes.clone(), 0, 0));
            }
            if let Some(p) = self.file_cache.get(&flat_bmp) {
                if let Ok(b) = std::fs::read(p) {
                    return Some((b, 0, 0));
                }
            }
        }
        let full_hd = format!("hd/{vkey}");
        if let Some(bytes) = self.virtual_files.get(&full_hd) {
            return Some((bytes.clone(), 0, 0));
        }
        if let Some(p) = self.file_cache.get(&full_hd) {
            if let Ok(b) = std::fs::read(p) {
                return Some((b, 0, 0));
            }
        }
        None
    }

    fn read_game_file(&self, win_path: &str) -> Option<Vec<u8>> {
        let vkey = normalize_vpath(win_path);
        if let Some(bytes) = self.virtual_files.get(&vkey) {
            return Some(bytes.clone());
        }
        self.resolve_game_path(win_path)
            .and_then(|p| std::fs::read(&p).ok())
    }

    fn resolve_game_path(&self, win_path: &str) -> Option<PathBuf> {
        let cleaned = win_path
            .trim()
            .trim_matches('"')
            .replace('\\', "/");
        let rel = cleaned
            .strip_prefix("C:/LF2/")
            .or_else(|| cleaned.strip_prefix("c:/lf2/"))
            .or_else(|| cleaned.strip_prefix("./"))
            .unwrap_or(&cleaned)
            .trim_start_matches('/');
        let key = rel.to_ascii_lowercase();
        if let Some(p) = self.file_cache.get(&key) {
            return Some(p.clone());
        }
        let direct = self.game_root.join(rel);
        if direct.exists() {
            return Some(direct);
        }
        None
    }

    fn dispatch_thunk(
        &mut self,
        cpu: &mut dyn GuestCpu,
        thunk_id: u32,
        regs: Regs32,
    ) -> Result<(), String> {
        self.api_calls += 1;
        let label = self.thunks.label(thunk_id).to_owned();
        *self.call_counts.entry(label.clone()).or_insert(0) += 1;

        let target = self
            .targets
            .get(&thunk_id)
            .cloned()
            .ok_or_else(|| format!("Unknown thunk id {thunk_id}"))?;

        let esp = regs.esp;
        let caller = cpu.read_u32(esp)?;

        if self.trace_api {
            let a0 = cpu.arg(esp, 0).unwrap_or(0);
            let a1 = cpu.arg(esp, 1).unwrap_or(0);
            let a2 = cpu.arg(esp, 2).unwrap_or(0);
            let a3 = cpu.arg(esp, 3).unwrap_or(0);
            eprintln!(
                "[#{:05}] {label} caller={caller:#08x} args=({a0:#x}, {a1:#x}, {a2:#x}, {a3:#x})",
                self.api_calls
            );
        }

        match target {
            ApiTarget::Win32 { dll, sym } => {
                self.dispatch_win32(cpu, regs, &dll, &sym, &label)
            }
            ApiTarget::Com { iface, slot } => {
                self.dispatch_com(cpu, regs, iface, slot, &label)
            }
        }
    }

    fn dispatch_win32(
        &mut self,
        cpu: &mut dyn GuestCpu,
        regs: Regs32,
        dll: &str,
        sym: &str,
        label: &str,
    ) -> Result<(), String> {
        let esp = regs.esp;
        let a = |i: u32| -> Result<u32, String> { cpu.arg(esp, i) };

        match (dll, sym) {
            // ==================== KERNEL32 ====================
            ("KERNEL32.DLL", "GetVersion") => {
                // Windows 98 (major=4, minor=10, bit31=1 for Win9x)
                Self::return_stdcall(cpu, regs, 0xC000_0A04, 0)
            }
            ("KERNEL32.DLL", "GetCommandLineA") => Self::return_stdcall(cpu, regs, CMDLINE_VA, 0),
            ("KERNEL32.DLL", "GetEnvironmentStrings") => {
                Self::return_stdcall(cpu, regs, ENV_ANSI_VA, 0)
            }
            ("KERNEL32.DLL", "GetEnvironmentStringsW") => {
                Self::return_stdcall(cpu, regs, ENV_WIDE_VA, 0)
            }
            ("KERNEL32.DLL", "FreeEnvironmentStringsA")
            | ("KERNEL32.DLL", "FreeEnvironmentStringsW") => {
                Self::return_stdcall(cpu, regs, 1, 1)
            }
            ("KERNEL32.DLL", "GetStartupInfoA") => {
                let ptr = a(0)?;
                if ptr != 0 {
                    let zeros = [0u8; 68];
                    cpu.write_bytes(ptr, &zeros)?;
                    cpu.write_u32(ptr, 68)?; // cb
                }
                Self::return_stdcall(cpu, regs, 0, 1)
            }
            ("KERNEL32.DLL", "GetModuleHandleA") => {
                let name_ptr = a(0)?;
                if name_ptr == 0 {
                    Self::return_stdcall(cpu, regs, self.pe.image_base, 1)
                } else {
                    Self::return_stdcall(cpu, regs, 0x7000_0000, 1)
                }
            }
            ("KERNEL32.DLL", "GetModuleFileNameA") => {
                let _hmod = a(0)?;
                let buf = a(1)?;
                let nsize = a(2)? as usize;
                let path = b"C:\\LF2\\lf2.exe";
                let n = path.len().min(nsize.saturating_sub(1));
                if buf != 0 && nsize > 0 {
                    cpu.write_bytes(buf, &path[..n])?;
                    cpu.write_u8(buf + n as u32, 0)?;
                }
                Self::return_stdcall(cpu, regs, n as u32, 3)
            }
            ("KERNEL32.DLL", "GetCurrentProcess") => {
                Self::return_stdcall(cpu, regs, 0xFFFF_FFFF, 0)
            }
            ("KERNEL32.DLL", "GetStdHandle") => {
                let which = a(0)?;
                let h = match which {
                    0xFFFF_FFF6 => 1, // STDIN
                    0xFFFF_FFF5 => 2, // STDOUT
                    0xFFFF_FFF4 => 3, // STDERR
                    _ => 0xFFFF_FFFF,
                };
                Self::return_stdcall(cpu, regs, h, 1)
            }
            ("KERNEL32.DLL", "SetStdHandle") => Self::return_stdcall(cpu, regs, 1, 2),
            ("KERNEL32.DLL", "SetHandleCount") => {
                let count = a(0)?;
                Self::return_stdcall(cpu, regs, count, 1)
            }
            ("KERNEL32.DLL", "GetFileType") => {
                // FILE_TYPE_CHAR = 2 for std handles, FILE_TYPE_DISK = 1 otherwise
                let h = a(0)?;
                let ft = if h <= 3 { 2 } else { 1 };
                Self::return_stdcall(cpu, regs, ft, 1)
            }
            ("KERNEL32.DLL", "GetACP") => Self::return_stdcall(cpu, regs, 1252, 0),
            ("KERNEL32.DLL", "GetOEMCP") => Self::return_stdcall(cpu, regs, 437, 0),
            ("KERNEL32.DLL", "GetCPInfo") => {
                let _cp = a(0)?;
                let ptr = a(1)?;
                if ptr != 0 {
                    let zeros = [0u8; 20];
                    cpu.write_bytes(ptr, &zeros)?;
                    cpu.write_u32(ptr, 1)?; // MaxCharSize = 1
                    cpu.write_u8(ptr + 4, b'?')?;
                }
                Self::return_stdcall(cpu, regs, 1, 2)
            }
            ("KERNEL32.DLL", "HeapCreate") => Self::return_stdcall(cpu, regs, 0x0001_0001, 3),
            ("KERNEL32.DLL", "HeapDestroy") => Self::return_stdcall(cpu, regs, 1, 1),
            ("KERNEL32.DLL", "HeapAlloc") => {
                let _heap = a(0)?;
                let flags = a(1)?;
                let bytes = a(2)?;
                let ptr = self.heap_alloc(bytes, (flags & 0x08) != 0, cpu)?;
                Self::return_stdcall(cpu, regs, ptr, 3)
            }
            ("KERNEL32.DLL", "HeapReAlloc") => {
                let _heap = a(0)?;
                let flags = a(1)?;
                let old_ptr = a(2)?;
                let new_size = a(3)?;
                let new_ptr = self.heap_alloc(new_size, (flags & 0x08) != 0, cpu)?;
                if old_ptr != 0 && new_ptr != 0 {
                    let old_size = self.heap_allocs.get(&old_ptr).copied().unwrap_or(0);
                    let copy_len = old_size.min(new_size) as usize;
                    if copy_len > 0 {
                        let mut tmp = vec![0u8; copy_len];
                        cpu.read_bytes(old_ptr, &mut tmp)?;
                        cpu.write_bytes(new_ptr, &tmp)?;
                    }
                }
                Self::return_stdcall(cpu, regs, new_ptr, 4)
            }
            ("KERNEL32.DLL", "HeapFree") => Self::return_stdcall(cpu, regs, 1, 3),
            ("KERNEL32.DLL", "VirtualAlloc") => {
                let _addr = a(0)?;
                let size = a(1)?;
                let _type = a(2)?;
                let _prot = a(3)?;
                let aligned = (size.max(0x1000) + 0xfff) & !0xfff;
                let ptr = self.heap_alloc(aligned, true, cpu)?;
                Self::return_stdcall(cpu, regs, ptr, 4)
            }
            ("KERNEL32.DLL", "VirtualFree") => Self::return_stdcall(cpu, regs, 1, 3),
            ("KERNEL32.DLL", "GetLastError") => {
                Self::return_stdcall(cpu, regs, self.last_error, 0)
            }
            ("KERNEL32.DLL", "IsBadReadPtr")
            | ("KERNEL32.DLL", "IsBadWritePtr") => {
                let ptr = a(0)?;
                let bad = if ptr == 0 || ptr >= 0x0400_0000 { 1 } else { 0 };
                Self::return_stdcall(cpu, regs, bad, 2)
            }
            ("KERNEL32.DLL", "IsBadCodePtr") => {
                let ptr = a(0)?;
                let bad = if ptr == 0 || ptr >= 0x0400_0000 { 1 } else { 0 };
                Self::return_stdcall(cpu, regs, bad, 1)
            }
            ("KERNEL32.DLL", "SetUnhandledExceptionFilter") => {
                Self::return_stdcall(cpu, regs, 0, 1)
            }
            ("KERNEL32.DLL", "UnhandledExceptionFilter") => Self::return_stdcall(cpu, regs, 1, 1),
            ("KERNEL32.DLL", "RtlUnwind") => Self::return_stdcall(cpu, regs, 0, 4),
            ("KERNEL32.DLL", "lstrlenA") => {
                let ptr = a(0)?;
                let s = cpu.read_cstr(ptr, 65536)?;
                Self::return_stdcall(cpu, regs, s.len() as u32, 1)
            }
            ("KERNEL32.DLL", "OutputDebugStringA") => {
                let ptr = a(0)?;
                let s = cpu.read_cstr(ptr, 1024)?;
                eprintln!("[LF2 Debug] {}", s.trim_end());
                self.debug_strings.push(s);
                Self::return_stdcall(cpu, regs, 0, 1)
            }
            ("KERNEL32.DLL", "Sleep") => {
                let ms = a(0)?;
                self.tick_ms = self.tick_ms.wrapping_add(ms.max(1));
                Self::return_stdcall(cpu, regs, 0, 1)
            }
            ("KERNEL32.DLL", "LoadLibraryA") => {
                let name = cpu.read_cstr(a(0)?, 256)?;
                if self.trace_api {
                    eprintln!("  LoadLibraryA({name:?})");
                }
                Self::return_stdcall(cpu, regs, 0x7100_0000, 1)
            }
            ("KERNEL32.DLL", "GetProcAddress") => {
                let _hmod = a(0)?;
                let proc_arg = a(1)?;
                let name = if proc_arg > 0xffff {
                    cpu.read_cstr(proc_arg, 256)?
                } else {
                    format!("ord#{proc_arg}")
                };
                if self.trace_api {
                    eprintln!("  GetProcAddress({name:?}) -> 0");
                }
                Self::return_stdcall(cpu, regs, 0, 2)
            }
            ("KERNEL32.DLL", "CreateFileA") => {
                let path = cpu.read_cstr(a(0)?, 512)?;
                let access = a(1)?;
                let _share = a(2)?;
                let _sec = a(3)?;
                let disp = a(4)?;
                let _flags = a(5)?;
                let _tmpl = a(6)?;

                let want_write = (access & 0x4000_0000) != 0;
                let vkey = normalize_vpath(&path);
                let existing_data = if disp == 2 {
                    None // CREATE_ALWAYS truncates
                } else if let Some(vdata) = self.virtual_files.get(&vkey) {
                    Some(vdata.clone())
                } else if let Some(host_path) = self.resolve_game_path(&path) {
                    std::fs::read(&host_path).ok()
                } else {
                    None
                };

                if let Some(data) = existing_data {
                    let h = self.next_handle;
                    self.next_handle += 1;
                    self.files.insert(
                        h,
                        OpenFile {
                            data,
                            pos: 0,
                            writable: want_write,
                            vkey,
                        },
                    );
                    self.last_error = 0;
                    Self::return_stdcall(cpu, regs, h, 7)
                } else if want_write && (disp == 2 || disp == 4 || disp == 1) {
                    let h = self.next_handle;
                    self.next_handle += 1;
                    self.files.insert(
                        h,
                        OpenFile {
                            data: Vec::new(),
                            pos: 0,
                            writable: true,
                            vkey,
                        },
                    );
                    self.last_error = 0;
                    Self::return_stdcall(cpu, regs, h, 7)
                } else {
                    if self.trace_api {
                        eprintln!("  CreateFileA({path:?}) -> NOT FOUND");
                    }
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    Self::return_stdcall(cpu, regs, 0xFFFF_FFFF, 7)
                }
            }
            ("KERNEL32.DLL", "ReadFile") => {
                let h = a(0)?;
                let buf = a(1)?;
                let to_read = a(2)? as usize;
                let read_ptr = a(3)?;
                let _ovl = a(4)?;
                if let Some(f) = self.files.get_mut(&h) {
                    let avail = f.data.len().saturating_sub(f.pos);
                    let n = to_read.min(avail);
                    if n > 0 {
                        cpu.write_bytes(buf, &f.data[f.pos..f.pos + n])?;
                        f.pos += n;
                    }
                    if read_ptr != 0 {
                        cpu.write_u32(read_ptr, n as u32)?;
                    }
                    Self::return_stdcall(cpu, regs, 1, 5)
                } else {
                    Self::return_stdcall(cpu, regs, 0, 5)
                }
            }
            ("KERNEL32.DLL", "WriteFile") => {
                let h = a(0)?;
                let buf = a(1)?;
                let to_write = a(2)? as usize;
                let written_ptr = a(3)?;
                let _ovl = a(4)?;
                let mut tmp = vec![0u8; to_write];
                if to_write > 0 {
                    cpu.read_bytes(buf, &mut tmp)?;
                }
                if h <= 3 {
                    // stdout/stderr
                    let _ = std::io::Write::write_all(&mut std::io::stderr(), &tmp);
                    if written_ptr != 0 {
                        cpu.write_u32(written_ptr, to_write as u32)?;
                    }
                    Self::return_stdcall(cpu, regs, 1, 5)
                } else if let Some(f) = self.files.get_mut(&h) {
                    let end = f.pos + to_write;
                    if end > f.data.len() {
                        f.data.resize(end, 0);
                    }
                    f.data[f.pos..end].copy_from_slice(&tmp);
                    f.pos = end;
                    if written_ptr != 0 {
                        cpu.write_u32(written_ptr, to_write as u32)?;
                    }
                    Self::return_stdcall(cpu, regs, 1, 5)
                } else {
                    Self::return_stdcall(cpu, regs, 0, 5)
                }
            }
            ("KERNEL32.DLL", "SetFilePointer") => {
                let h = a(0)?;
                let dist = a(1)? as i32 as i64;
                let _high = a(2)?;
                let method = a(3)?;
                if let Some(f) = self.files.get_mut(&h) {
                    let base = match method {
                        0 => 0i64,
                        1 => f.pos as i64,
                        2 => f.data.len() as i64,
                        _ => f.pos as i64,
                    };
                    let new_pos = (base + dist).max(0) as usize;
                    f.pos = new_pos;
                    Self::return_stdcall(cpu, regs, new_pos as u32, 4)
                } else {
                    Self::return_stdcall(cpu, regs, 0xFFFF_FFFF, 4)
                }
            }
            ("KERNEL32.DLL", "SetEndOfFile") => {
                let h = a(0)?;
                if let Some(f) = self.files.get_mut(&h) {
                    f.data.truncate(f.pos);
                }
                Self::return_stdcall(cpu, regs, 1, 1)
            }
            ("KERNEL32.DLL", "FlushFileBuffers") => Self::return_stdcall(cpu, regs, 1, 1),
            ("KERNEL32.DLL", "CloseHandle") => {
                let h = a(0)?;
                if let Some(f) = self.files.remove(&h) {
                    if f.writable {
                        self.virtual_files.insert(f.vkey, f.data);
                    }
                }
                Self::return_stdcall(cpu, regs, 1, 1)
            }
            ("KERNEL32.DLL", "MultiByteToWideChar") => {
                let _cp = a(0)?;
                let _flags = a(1)?;
                let src_ptr = a(2)?;
                let src_len = a(3)? as i32;
                let dst_ptr = a(4)?;
                let dst_len = a(5)? as usize;
                let bytes = if src_len < 0 {
                    let mut v = cpu.read_cstr(src_ptr, 65536)?.into_bytes();
                    v.push(0);
                    v
                } else {
                    let mut v = vec![0u8; src_len as usize];
                    cpu.read_bytes(src_ptr, &mut v)?;
                    v
                };
                if dst_ptr == 0 || dst_len == 0 {
                    Self::return_stdcall(cpu, regs, bytes.len() as u32, 6)
                } else {
                    let n = bytes.len().min(dst_len);
                    let wide: Vec<u8> = bytes[..n]
                        .iter()
                        .flat_map(|&b| (b as u16).to_le_bytes())
                        .collect();
                    cpu.write_bytes(dst_ptr, &wide)?;
                    Self::return_stdcall(cpu, regs, n as u32, 6)
                }
            }
            ("KERNEL32.DLL", "WideCharToMultiByte") => {
                let _cp = a(0)?;
                let _flags = a(1)?;
                let src_ptr = a(2)?;
                let src_len = a(3)? as i32;
                let dst_ptr = a(4)?;
                let dst_len = a(5)? as usize;
                let _def = a(6)?;
                let _used = a(7)?;
                let mut out = Vec::new();
                if src_len < 0 {
                    for i in 0..65536u32 {
                        let w = cpu.read_u16(src_ptr + i * 2)?;
                        out.push((w & 0xff) as u8);
                        if w == 0 {
                            break;
                        }
                    }
                } else {
                    for i in 0..(src_len as u32) {
                        let w = cpu.read_u16(src_ptr + i * 2)?;
                        out.push((w & 0xff) as u8);
                    }
                }
                if dst_ptr == 0 || dst_len == 0 {
                    Self::return_stdcall(cpu, regs, out.len() as u32, 8)
                } else {
                    let n = out.len().min(dst_len);
                    cpu.write_bytes(dst_ptr, &out[..n])?;
                    Self::return_stdcall(cpu, regs, n as u32, 8)
                }
            }
            ("KERNEL32.DLL", "GetStringTypeA") => {
                let _lcid = a(0)?;
                let _info = a(1)?;
                let src_ptr = a(2)?;
                let count = a(3)? as i32;
                let out_ptr = a(4)?;
                let n = if count < 0 {
                    cpu.read_cstr(src_ptr, 4096)?.len() + 1
                } else {
                    count as usize
                };
                for i in 0..n {
                    let b = cpu.read_u8(src_ptr + i as u32)?;
                    cpu.write_u16(out_ptr + (i * 2) as u32, ctype1(b))?;
                }
                Self::return_stdcall(cpu, regs, 1, 5)
            }
            ("KERNEL32.DLL", "GetStringTypeW") => {
                let _info = a(0)?;
                let src_ptr = a(1)?;
                let count = a(2)? as i32;
                let out_ptr = a(3)?;
                let n = if count < 0 {
                    let mut k = 0;
                    while cpu.read_u16(src_ptr + k * 2)? != 0 && k < 4096 {
                        k += 1;
                    }
                    (k + 1) as usize
                } else {
                    count as usize
                };
                for i in 0..n {
                    let w = cpu.read_u16(src_ptr + (i * 2) as u32)?;
                    cpu.write_u16(out_ptr + (i * 2) as u32, ctype1((w & 0xff) as u8))?;
                }
                Self::return_stdcall(cpu, regs, 1, 4)
            }
            ("KERNEL32.DLL", "LCMapStringA") => {
                let _lcid = a(0)?;
                let flags = a(1)?;
                let src_ptr = a(2)?;
                let src_len = a(3)? as i32;
                let dst_ptr = a(4)?;
                let dst_len = a(5)? as usize;
                let mut bytes = if src_len < 0 {
                    let mut v = cpu.read_cstr(src_ptr, 4096)?.into_bytes();
                    v.push(0);
                    v
                } else {
                    let mut v = vec![0u8; src_len as usize];
                    cpu.read_bytes(src_ptr, &mut v)?;
                    v
                };
                if (flags & 0x0100) != 0 {
                    bytes.make_ascii_lowercase();
                } else if (flags & 0x0200) != 0 {
                    bytes.make_ascii_uppercase();
                }
                if dst_ptr != 0 && dst_len > 0 {
                    let n = bytes.len().min(dst_len);
                    cpu.write_bytes(dst_ptr, &bytes[..n])?;
                    Self::return_stdcall(cpu, regs, n as u32, 6)
                } else {
                    Self::return_stdcall(cpu, regs, bytes.len() as u32, 6)
                }
            }
            ("KERNEL32.DLL", "LCMapStringW") => {
                let _lcid = a(0)?;
                let _flags = a(1)?;
                let _src = a(2)?;
                let src_len = a(3)? as i32;
                let _dst = a(4)?;
                let _dst_len = a(5)?;
                Self::return_stdcall(cpu, regs, src_len.max(0) as u32, 6)
            }
            ("KERNEL32.DLL", "ExitProcess") => {
                let code = a(0)?;
                self.exit_code = Some(code);
                Ok(())
            }
            ("KERNEL32.DLL", "TerminateProcess") => {
                let code = a(1)?;
                self.exit_code = Some(code);
                Self::return_stdcall(cpu, regs, 1, 2)
            }

            // ==================== USER32 ====================
            ("USER32.DLL", "RegisterClassA") => {
                let wc_ptr = a(0)?;
                if wc_ptr != 0 {
                    self.wndproc_va = cpu.read_u32(wc_ptr + 4)?; // lpfnWndProc
                }
                Self::return_stdcall(cpu, regs, 0xC001, 1)
            }
            ("USER32.DLL", "CreateWindowExA") => {
                let hwnd = 0x0001_0010;
                self.main_hwnd = hwnd;
                // Push return value first, then invoke WM_CREATE on WndProc
                let ret_addr = cpu.read_u32(regs.esp)?;
                let mut next = regs;
                next.eax = hwnd;
                next.eip = ret_addr;
                next.esp = regs.esp.wrapping_add(4 + 12 * 4);
                cpu.set_regs(&next)?;
                self.call_wndproc(cpu, hwnd, WM_CREATE, 0, 0)?;
                self.call_wndproc(cpu, hwnd, WM_ACTIVATEAPP, 1, 0)?;
                self.call_wndproc(cpu, hwnd, WM_ACTIVATE, 1, 0)?;
                Ok(())
            }
            ("USER32.DLL", "ShowWindow") => Self::return_stdcall(cpu, regs, 1, 2),
            ("USER32.DLL", "UpdateWindow") => {
                let hwnd = a(0)?;
                let ret_addr = cpu.read_u32(regs.esp)?;
                let mut next = regs;
                next.eax = 1;
                next.eip = ret_addr;
                next.esp = regs.esp.wrapping_add(4 + 1 * 4);
                cpu.set_regs(&next)?;
                self.call_wndproc(cpu, hwnd, WM_PAINT, 0, 0)?;
                Ok(())
            }
            ("USER32.DLL", "DestroyWindow") => Self::return_stdcall(cpu, regs, 1, 1),
            ("USER32.DLL", "LoadIconA") => Self::return_stdcall(cpu, regs, 0x1001, 2),
            ("USER32.DLL", "LoadCursorA") => Self::return_stdcall(cpu, regs, 0x1002, 2),
            ("USER32.DLL", "SetCursor") => Self::return_stdcall(cpu, regs, 0x1002, 1),
            ("USER32.DLL", "GetSystemMetrics") => {
                let idx = a(0)?;
                let val = match idx {
                    0 => self.blit_sink.width,  // SM_CXSCREEN
                    1 => self.blit_sink.height, // SM_CYSCREEN
                    _ => 0,
                };
                Self::return_stdcall(cpu, regs, val, 1)
            }
            ("USER32.DLL", "GetClientRect") => {
                let _hwnd = a(0)?;
                let rc = a(1)?;
                if rc != 0 {
                    cpu.write_u32(rc, 0)?;
                    cpu.write_u32(rc + 4, 0)?;
                    cpu.write_u32(rc + 8, self.blit_sink.width)?;
                    cpu.write_u32(rc + 12, self.blit_sink.height)?;
                }
                Self::return_stdcall(cpu, regs, 1, 2)
            }
            ("USER32.DLL", "ClientToScreen") => Self::return_stdcall(cpu, regs, 1, 2),
            ("USER32.DLL", "SetRect") => {
                let rc = a(0)?;
                let l = a(1)?;
                let t = a(2)?;
                let r = a(3)?;
                let b = a(4)?;
                if rc != 0 {
                    cpu.write_u32(rc, l)?;
                    cpu.write_u32(rc + 4, t)?;
                    cpu.write_u32(rc + 8, r)?;
                    cpu.write_u32(rc + 12, b)?;
                }
                Self::return_stdcall(cpu, regs, 1, 5)
            }
            ("USER32.DLL", "InvalidateRect") => Self::return_stdcall(cpu, regs, 1, 3),
            ("USER32.DLL", "GetKeyState") => {
                let vk = (a(0)? & 0xff) as usize;
                let state: u32 = if self.keys_down[vk] { 0x8000 } else { 0 };
                Self::return_stdcall(cpu, regs, state, 1)
            }
            ("USER32.DLL", "PeekMessageA") => {
                let msg_ptr = a(0)?;
                let _hwnd = a(1)?;
                let _min = a(2)?;
                let _max = a(3)?;
                let remove = a(4)?;
                if let Some(m) = if (remove & 1) != 0 {
                    self.msg_queue.pop_front()
                } else {
                    self.msg_queue.front().copied()
                } {
                    write_msg(cpu, msg_ptr, m, self.tick_ms)?;
                    Self::return_stdcall(cpu, regs, 1, 5)
                } else {
                    // Advance synthetic clock slightly on idle message pump
                    self.tick_ms = self.tick_ms.wrapping_add(16);
                    Self::return_stdcall(cpu, regs, 0, 5)
                }
            }
            ("USER32.DLL", "GetMessageA") => {
                let msg_ptr = a(0)?;
                if let Some(m) = self.msg_queue.pop_front() {
                    write_msg(cpu, msg_ptr, m, self.tick_ms)?;
                    let ret = if m.msg == 0x0012 { 0 } else { 1 }; // WM_QUIT
                    Self::return_stdcall(cpu, regs, ret, 4)
                } else {
                    // No messages queued -> synthesize WM_QUIT if requested, else WM_PAINT
                    let m = WinMsg {
                        hwnd: self.main_hwnd,
                        msg: if self.quit_requested { 0x0012 } else { WM_PAINT },
                        wparam: 0,
                        lparam: 0,
                    };
                    write_msg(cpu, msg_ptr, m, self.tick_ms)?;
                    Self::return_stdcall(cpu, regs, if self.quit_requested { 0 } else { 1 }, 4)
                }
            }
            ("USER32.DLL", "TranslateMessage") => Self::return_stdcall(cpu, regs, 1, 1),
            ("USER32.DLL", "DispatchMessageA") => {
                let msg_ptr = a(0)?;
                let hwnd = cpu.read_u32(msg_ptr)?;
                let msg = cpu.read_u32(msg_ptr + 4)?;
                let wparam = cpu.read_u32(msg_ptr + 8)?;
                let lparam = cpu.read_u32(msg_ptr + 12)?;
                let ret_addr = cpu.read_u32(regs.esp)?;
                let mut next = regs;
                next.eax = 0;
                next.eip = ret_addr;
                next.esp = regs.esp.wrapping_add(4 + 1 * 4);
                cpu.set_regs(&next)?;
                self.call_wndproc(cpu, hwnd, msg, wparam, lparam)?;
                Ok(())
            }
            ("USER32.DLL", "DefWindowProcA") => Self::return_stdcall(cpu, regs, 0, 4),
            ("USER32.DLL", "PostMessageA") => {
                let hwnd = a(0)?;
                let msg = a(1)?;
                let wparam = a(2)?;
                let lparam = a(3)?;
                self.msg_queue.push_back(WinMsg {
                    hwnd,
                    msg,
                    wparam,
                    lparam,
                });
                Self::return_stdcall(cpu, regs, 1, 4)
            }
            ("USER32.DLL", "PostQuitMessage") => {
                let code = a(0)?;
                self.quit_requested = true;
                self.msg_queue.push_back(WinMsg {
                    hwnd: 0,
                    msg: 0x0012, // WM_QUIT
                    wparam: code,
                    lparam: 0,
                });
                Self::return_stdcall(cpu, regs, 0, 1)
            }
            ("USER32.DLL", "MessageBoxA") => {
                let text = cpu.read_cstr(a(1)?, 1024)?;
                let caption = cpu.read_cstr(a(2)?, 256)?;
                eprintln!("[LF2 MessageBox] [{caption}] {text}");
                Self::return_stdcall(cpu, regs, 1, 4) // IDOK
            }
            ("USER32.DLL", "LoadImageA") => {
                let _hinst = a(0)?;
                let name_arg = a(1)?;
                let _img_type = a(2)?;
                let _cx = a(3)?;
                let _cy = a(4)?;
                let flags = a(5)?;
                let name = if name_arg > 0xffff {
                    cpu.read_cstr(name_arg, 512)?
                } else {
                    format!("#{name_arg}")
                };
                let decoded = if (flags & LR_LOADFROMFILE) != 0 {
                    self.read_game_file(&name)
                        .and_then(|b| decode_bmp_file(&b).ok())
                } else {
                    self.pe
                        .bitmap_resource_bytes(&name)
                        .and_then(|dib| decode_dib(dib, None).ok())
                };
                if let Some(bmp) = decoded {
                    let h = self.next_gdi;
                    self.next_gdi += 1;
                    self.bitmaps.insert(h, bmp);
                    if let Some((raw_hd, cols, rows)) = self.read_hd_override(&name) {
                        if let Ok(hd_bmp) = decode_bmp_file(&raw_hd) {
                            self.hd_bitmaps.insert(h, (hd_bmp, cols, rows));
                        }
                    }
                    Self::return_stdcall(cpu, regs, h, 6)
                } else {
                    if self.trace_api {
                        eprintln!("  LoadImageA({name:?}, flags={flags:#x}) -> NULL");
                    }
                    Self::return_stdcall(cpu, regs, 0, 6)
                }
            }

            // ==================== GDI32 ====================
            ("GDI32.DLL", "CreateCompatibleDC") => {
                let h = self.next_gdi;
                self.next_gdi += 1;
                self.dcs.insert(
                    h,
                    DcState {
                        surface_id: None,
                        selected_bitmap: None,
                        text_color: 0x00FF_FFFF,
                        bk_color: 0,
                    },
                );
                Self::return_stdcall(cpu, regs, h, 1)
            }
            ("GDI32.DLL", "DeleteDC") => {
                self.dcs.remove(&a(0)?);
                Self::return_stdcall(cpu, regs, 1, 1)
            }
            ("GDI32.DLL", "SelectObject") => {
                let hdc = a(0)?;
                let obj = a(1)?;
                let prev = if let Some(dc) = self.dcs.get_mut(&hdc) {
                    let old = dc.selected_bitmap.unwrap_or(0);
                    dc.selected_bitmap = Some(obj);
                    old
                } else {
                    0
                };
                Self::return_stdcall(cpu, regs, prev, 2)
            }
            ("GDI32.DLL", "DeleteObject") => {
                let h = a(0)?;
                self.bitmaps.remove(&h);
                self.hd_bitmaps.remove(&h);
                Self::return_stdcall(cpu, regs, 1, 1)
            }
            ("GDI32.DLL", "GetObjectA") => {
                let hobj = a(0)?;
                let cb = a(1)?;
                let buf = a(2)?;
                if let Some(bmp) = self.bitmaps.get(&hobj) {
                    if buf != 0 && cb >= 24 {
                        cpu.write_u32(buf, 0)?; // bmType
                        cpu.write_u32(buf + 4, bmp.width)?; // bmWidth
                        cpu.write_u32(buf + 8, bmp.height)?; // bmHeight
                        cpu.write_u32(buf + 12, bmp.width * 3)?; // bmWidthBytes
                        cpu.write_u16(buf + 16, 1)?; // bmPlanes
                        cpu.write_u16(buf + 18, 24)?; // bmBitsPixel
                        cpu.write_u32(buf + 20, 0)?; // bmBits
                    }
                    Self::return_stdcall(cpu, regs, 24, 3)
                } else {
                    Self::return_stdcall(cpu, regs, 0, 3)
                }
            }
            ("GDI32.DLL", "StretchBlt") => {
                // Copies selected HBITMAP from src DC into dst DC's DirectDraw surface!
                let dst_dc = a(0)?;
                let dx = a(1)? as i32;
                let dy = a(2)? as i32;
                let dw = a(3)? as i32;
                let dh = a(4)? as i32;
                let src_dc = a(5)?;
                let sx = a(6)? as i32;
                let sy = a(7)? as i32;
                let sw = a(8)? as i32;
                let sh = a(9)? as i32;
                let _rop = a(10)?;

                let dst_sid = self.dcs.get(&dst_dc).and_then(|d| d.surface_id);
                let src_bmp_h = self.dcs.get(&src_dc).and_then(|d| d.selected_bitmap);
                if let (Some(sid), Some(bh)) = (dst_sid, src_bmp_h) {
                    if let (Some(bmp), Some(surf)) =
                        (self.bitmaps.get(&bh), self.surfaces.get_mut(&sid))
                    {
                        copy_bitmap_to_surface(bmp, surf, sx, sy, sw, sh, dx, dy, dw, dh);
                        if let Some((hd_bmp, cols, rows)) = self.hd_bitmaps.get(&bh) {
                            surf.hd_width = hd_bmp.width;
                            surf.hd_height = hd_bmp.height;
                            surf.hd_rgba = Some(hd_bmp.rgba.clone());
                            surf.hd_anim_cols = *cols;
                            surf.hd_anim_rows = *rows;
                            if let Some(ck) = surf.color_key {
                                surf.apply_color_key(ck);
                            } else {
                                surf.dirty = true;
                            }
                        }
                    }
                }
                Self::return_stdcall(cpu, regs, 1, 11)
            }
            ("GDI32.DLL", "SetTextColor") => {
                let hdc = a(0)?;
                let color = a(1)?;
                let prev = if let Some(dc) = self.dcs.get_mut(&hdc) {
                    let old = dc.text_color;
                    dc.text_color = color;
                    old
                } else {
                    0
                };
                Self::return_stdcall(cpu, regs, prev, 2)
            }
            ("GDI32.DLL", "SetBkColor") => {
                let hdc = a(0)?;
                let color = a(1)?;
                let prev = if let Some(dc) = self.dcs.get_mut(&hdc) {
                    let old = dc.bk_color;
                    dc.bk_color = color;
                    old
                } else {
                    0
                };
                Self::return_stdcall(cpu, regs, prev, 2)
            }
            ("GDI32.DLL", "TextOutA") => {
                // TextOutA(hdc, x, y, lpString, c)
                let hdc = a(0)?;
                let x = a(1)? as i32;
                let y = a(2)? as i32;
                let str_ptr = a(3)?;
                let count = (a(4)? as usize).min(256);
                if str_ptr != 0 && count > 0 {
                    let mut buf = vec![0u8; count];
                    if cpu.read_bytes(str_ptr, &mut buf).is_ok() {
                        let text = String::from_utf8_lossy(&buf)
                            .trim_end_matches('\0')
                            .to_owned();
                        // Win32 COLORREF is 0x00BBGGRR -> UI4 rgba is [R, G, B, 255]
                        let cref = self
                            .dcs
                            .get(&hdc)
                            .map(|d| d.text_color)
                            .unwrap_or(0x00FF_FFFF);
                        let r = (cref & 0xff) as u8;
                        let g = ((cref >> 8) & 0xff) as u8;
                        let b = ((cref >> 16) & 0xff) as u8;
                        let rgba = u32::from_le_bytes([r, g, b, 255]);
                        self.blit_sink.push_text(x, y, text, rgba);
                    }
                }
                Self::return_stdcall(cpu, regs, 1, 5)
            }

            // ==================== OLE32 / DDRAW / DSOUND ====================
            ("OLE32.DLL", "CoInitialize") => Self::return_stdcall(cpu, regs, 0, 1),
            ("DDRAW.DLL", "DirectDrawCreate") => {
                let _guid = a(0)?;
                let out_ptr = a(1)?;
                let _unk = a(2)?;
                let dd_obj = self.alloc_com_object(cpu, "IDirectDraw", 1)?;
                if out_ptr != 0 {
                    cpu.write_u32(out_ptr, dd_obj)?;
                }
                Self::return_stdcall(cpu, regs, 0, 3) // DD_OK
            }
            ("DSOUND.DLL", "ord#1") => {
                // DirectSoundCreate(lpGuid, ppDS, pUnkOuter)
                let _guid = a(0)?;
                let out_ptr = a(1)?;
                let _unk = a(2)?;
                let ds_obj = self.alloc_com_object(cpu, "IDirectSound", 1)?;
                if out_ptr != 0 {
                    cpu.write_u32(out_ptr, ds_obj)?;
                }
                Self::return_stdcall(cpu, regs, 0, 3) // DS_OK
            }

            // ==================== WINMM ====================
            ("WINMM.DLL", "timeGetTime") => {
                self.tick_ms = self.tick_ms.wrapping_add(16);
                Self::return_stdcall(cpu, regs, self.tick_ms, 0)
            }
            ("WINMM.DLL", "joyGetNumDevs") => Self::return_stdcall(cpu, regs, 0, 0),
            ("WINMM.DLL", "joyGetDevCapsA") => Self::return_stdcall(cpu, regs, 165, 3), // JOYERR_PARMS
            ("WINMM.DLL", "joyGetPosEx") => Self::return_stdcall(cpu, regs, 167, 2), // JOYERR_UNPLUGGED
            ("WINMM.DLL", "joySetCapture") => Self::return_stdcall(cpu, regs, 167, 4),
            ("WINMM.DLL", "joySetThreshold") => Self::return_stdcall(cpu, regs, 167, 2),
            ("WINMM.DLL", "mmioOpenA") => {
                let path = cpu.read_cstr(a(0)?, 512)?;
                if let Some(data) = self.read_game_file(&path) {
                    let h = self.next_handle;
                    self.next_handle += 1;
                    self.mmio.insert(h, MmioFile { data, pos: 0 });
                    return Self::return_stdcall(cpu, regs, h, 3);
                }
                Self::return_stdcall(cpu, regs, 0, 3)
            }
            ("WINMM.DLL", "mmioDescend") => {
                let h = a(0)?;
                let ck_ptr = a(1)?;
                let parent_ptr = a(2)?;
                let flags = a(3)?;
                let ok = self.handle_mmio_descend(cpu, h, ck_ptr, parent_ptr, flags)?;
                Self::return_stdcall(cpu, regs, if ok { 0 } else { 265 }, 4)
            }
            ("WINMM.DLL", "mmioRead") => {
                let h = a(0)?;
                let buf = a(1)?;
                let len = a(2)? as usize;
                if let Some(m) = self.mmio.get_mut(&h) {
                    let avail = m.data.len().saturating_sub(m.pos);
                    let n = len.min(avail);
                    if n > 0 {
                        cpu.write_bytes(buf, &m.data[m.pos..m.pos + n])?;
                        m.pos += n;
                    }
                    Self::return_stdcall(cpu, regs, n as u32, 3)
                } else {
                    Self::return_stdcall(cpu, regs, 0xFFFF_FFFF, 3)
                }
            }
            ("WINMM.DLL", "mmioAscend") => {
                let h = a(0)?;
                let ck_ptr = a(1)?;
                if let Some(m) = self.mmio.get_mut(&h) {
                    if ck_ptr != 0 {
                        let cksize = cpu.read_u32(ck_ptr + 4)? as usize;
                        let data_off = cpu.read_u32(ck_ptr + 12)? as usize;
                        let end = (data_off + cksize + (cksize & 1)).min(m.data.len());
                        m.pos = end;
                    }
                }
                Self::return_stdcall(cpu, regs, 0, 3)
            }
            ("WINMM.DLL", "mmioClose") => {
                self.mmio.remove(&a(0)?);
                Self::return_stdcall(cpu, regs, 0, 2)
            }

            // ==================== WSOCK32 (jokerbound) ====================
            ("WSOCK32.DLL", "ord#115") => Self::return_stdcall(cpu, regs, 0, 2), // WSAStartup
            ("WSOCK32.DLL", "ord#116") => Self::return_stdcall(cpu, regs, 0, 0), // WSACleanup
            ("WSOCK32.DLL", "ord#57") => {
                // gethostname(buf, len)
                let buf = a(0)?;
                if buf != 0 {
                    cpu.write_cstr(buf, "win98-lf2")?;
                }
                Self::return_stdcall(cpu, regs, 0, 2)
            }
            ("WSOCK32.DLL", "ord#52") => Self::return_stdcall(cpu, regs, 0, 1), // gethostbyname
            ("WSOCK32.DLL", "ord#101") => Self::return_stdcall(cpu, regs, 0, 4), // WSAAsyncSelect
            ("WSOCK32.DLL", "ord#23") => Self::return_stdcall(cpu, regs, 0xFFFF_FFFF, 3), // socket
            ("WSOCK32.DLL", "ord#3") => Self::return_stdcall(cpu, regs, 0, 1), // closesocket
            ("WSOCK32.DLL", "ord#12") => Self::return_stdcall(cpu, regs, 0, 3), // ioctlsocket
            ("WSOCK32.DLL", _) => {
                *self.unhandled_calls.entry(label.to_owned()).or_insert(0) += 1;
                Self::return_stdcall(cpu, regs, 0, 0)
            }

            _ => {
                *self.unhandled_calls.entry(label.to_owned()).or_insert(0) += 1;
                eprintln!("[JOKERBOUND UNHANDLED WIN32] {label}");
                Self::return_stdcall(cpu, regs, 0, 0)
            }
        }
    }

    fn dispatch_com(
        &mut self,
        cpu: &mut dyn GuestCpu,
        regs: Regs32,
        iface: &'static str,
        slot: u32,
        label: &str,
    ) -> Result<(), String> {
        let esp = regs.esp;
        let a = |i: u32| -> Result<u32, String> { cpu.arg(esp, i) };
        let this_va = a(0)?;
        let this_id = self.com_objects.get(&this_va).map(|v| v.1).unwrap_or(0);

        match (iface, slot) {
            // IUnknown (all COM interfaces)
            (_, 0) => Self::return_stdcall(cpu, regs, 0x8000_4002, 3), // QueryInterface -> E_NOINTERFACE
            (_, 1) => Self::return_stdcall(cpu, regs, 1, 1),           // AddRef
            (_, 2) => Self::return_stdcall(cpu, regs, 0, 1),           // Release

            // ==================== IDirectDraw ====================
            ("IDirectDraw", 4) => {
                // CreateClipper(this, dwFlags, lplpDDClipper, pUnkOuter)
                let out_ptr = a(2)?;
                let clip = self.alloc_com_object(cpu, "IDirectDrawClipper", 1)?;
                if out_ptr != 0 {
                    cpu.write_u32(out_ptr, clip)?;
                }
                Self::return_stdcall(cpu, regs, 0, 4)
            }
            ("IDirectDraw", 6) => {
                // CreateSurface(this, lpDDSurfaceDesc, lplpDDSurface, pUnkOuter)
                let ddsd = a(1)?;
                let out_ptr = a(2)?;
                let flags = cpu.read_u32(ddsd + 4)?;
                let h = if (flags & DDSD_HEIGHT) != 0 {
                    cpu.read_u32(ddsd + 8)?
                } else {
                    self.blit_sink.height
                };
                let w = if (flags & DDSD_WIDTH) != 0 {
                    cpu.read_u32(ddsd + 12)?
                } else {
                    self.blit_sink.width
                };
                let caps = if (flags & DDSD_CAPS) != 0 {
                    cpu.read_u32(ddsd + 104)?
                } else {
                    0
                };
                let role = if (caps & DDSCAPS_PRIMARYSURFACE) != 0 {
                    SurfaceRole::Primary
                } else if (caps & DDSCAPS_BACKBUFFER) != 0
                    || (self.primary_surface_id.is_some()
                        && self.backbuffer_surface_id.is_none()
                        && w == self.blit_sink.width
                        && h == self.blit_sink.height)
                {
                    SurfaceRole::BackBuffer
                } else {
                    SurfaceRole::Offscreen
                };
                let sid = self.next_surface_id;
                self.next_surface_id += 1;
                let surf = DdSurface::new(sid, sid, role, w, h);
                self.surfaces.insert(sid, surf);
                if role == SurfaceRole::BackBuffer {
                    self.backbuffer_surface_id = Some(sid);
                }
                if role == SurfaceRole::Primary {
                    self.primary_surface_id = Some(sid);
                    // Also create an implicit attached backbuffer if DDSCAPS_COMPLEX (0x8)
                    if (caps & 0x08) != 0 && self.backbuffer_surface_id.is_none() {
                        let bsid = self.next_surface_id;
                        self.next_surface_id += 1;
                        self.surfaces.insert(
                            bsid,
                            DdSurface::new(bsid, bsid, SurfaceRole::BackBuffer, w, h),
                        );
                        self.backbuffer_surface_id = Some(bsid);
                    }
                }
                let obj = self.alloc_com_object(cpu, "IDirectDrawSurface", sid)?;
                if out_ptr != 0 {
                    cpu.write_u32(out_ptr, obj)?;
                }
                Self::return_stdcall(cpu, regs, 0, 4)
            }
            ("IDirectDraw", 12) => {
                // GetDisplayMode(this, lpDDSurfaceDesc)
                let ddsd = a(1)?;
                if ddsd != 0 {
                    cpu.write_u32(ddsd + 8, self.blit_sink.height)?;
                    cpu.write_u32(ddsd + 12, self.blit_sink.width)?;
                }
                Self::return_stdcall(cpu, regs, 0, 2)
            }
            ("IDirectDraw", 19) => Self::return_stdcall(cpu, regs, 0, 1), // RestoreDisplayMode
            ("IDirectDraw", 20) => Self::return_stdcall(cpu, regs, 0, 3), // SetCooperativeLevel
            ("IDirectDraw", 21) => {
                // SetDisplayMode(this, w, h, bpp)
                let w = a(1)?;
                let h = a(2)?;
                if w > 0 && h > 0 {
                    self.blit_sink.width = w;
                    self.blit_sink.height = h;
                }
                Self::return_stdcall(cpu, regs, 0, 4)
            }

            // ==================== IDirectDrawSurface ====================
            ("IDirectDrawSurface", 5) => {
                // Blt(this, lpDestRect, lpDDSrcSurface, lpSrcRect, dwFlags, lpDDBltFx)
                let dst_rc_ptr = a(1)?;
                let src_obj = a(2)?;
                let src_rc_ptr = a(3)?;
                let flags = a(4)?;
                let fx_ptr = a(5)?;

                let dst_role = self.surfaces.get(&this_id).map(|s| s.role);
                let dst_dims = self.surfaces.get(&this_id).map(|s| (s.width, s.height)).unwrap_or((self.blit_sink.width, self.blit_sink.height));
                let dst_rect = read_rect_or_full(cpu, dst_rc_ptr, dst_dims.0, dst_dims.1)?;

                if (flags & DDBLT_COLORFILL) != 0 {
                    let fill_val = if fx_ptr != 0 {
                        cpu.read_u32(fx_ptr + 80)? // dwFillColor
                    } else {
                        0
                    };
                    let rgba = color_to_rgba(fill_val);
                    if dst_role != Some(SurfaceRole::Offscreen) {
                        self.blit_sink.push_fill(dst_rect, rgba);
                    }
                } else if src_obj != 0 {
                    let src_id = self.com_objects.get(&src_obj).map(|v| v.1).unwrap_or(0);
                    if dst_role == Some(SurfaceRole::Primary) {
                        // Presenting backbuffer (or fake flipper) to Primary -> commit frame!
                        self.blit_sink.commit_frame();
                    } else if dst_role == Some(SurfaceRole::Offscreen) {
                        // Offscreen-to-offscreen Blt (used by LF2 at load time to generate mirrored sprite sheets!).
                        let flip_x = if (flags & DDBLT_DDFX) != 0 && fx_ptr != 0 {
                            (cpu.read_u32(fx_ptr + 4)? & DDBLTFX_MIRRORLEFTRIGHT) != 0
                        } else {
                            false
                        };
                        if let Some(src_surf) = self.surfaces.get(&src_id).cloned() {
                            let src_rect =
                                read_rect_or_full(cpu, src_rc_ptr, src_surf.width, src_surf.height)?;
                            if let Some(dst_surf) = self.surfaces.get_mut(&this_id) {
                                blit_surface_to_surface(
                                    &src_surf,
                                    dst_surf,
                                    src_rect,
                                    dst_rect,
                                    flip_x,
                                );
                            }
                        }
                    } else if let Some(src_surf) = self.surfaces.get(&src_id) {
                        let src_rect =
                            read_rect_or_full(cpu, src_rc_ptr, src_surf.width, src_surf.height)?;
                        let source_over = (flags & DDBLT_KEYSRC) != 0 || src_surf.color_key.is_some();
                        let flip_x = if (flags & DDBLT_DDFX) != 0 && fx_ptr != 0 {
                            (cpu.read_u32(fx_ptr + 4)? & DDBLTFX_MIRRORLEFTRIGHT) != 0
                        } else {
                            false
                        };
                        self.blit_sink
                            .push_blit(src_surf, src_rect, dst_rect, source_over, flip_x);
                    }
                }
                Self::return_stdcall(cpu, regs, 0, 6)
            }
            ("IDirectDrawSurface", 7) => {
                // BltFast(this, dwX, dwY, lpDDSrcSurface, lpSrcRect, dwTrans)
                let dx = a(1)? as i32;
                let dy = a(2)? as i32;
                let src_obj = a(3)?;
                let src_rc_ptr = a(4)?;
                let trans = a(5)?;
                let src_id = self.com_objects.get(&src_obj).map(|v| v.1).unwrap_or(0);
                let dst_role = self.surfaces.get(&this_id).map(|s| s.role);
                if dst_role == Some(SurfaceRole::Primary) {
                    self.blit_sink.commit_frame();
                } else if let Some(src_surf) = self.surfaces.get(&src_id) {
                    let src_rect =
                        read_rect_or_full(cpu, src_rc_ptr, src_surf.width, src_surf.height)?;
                    let dst_rect = Rect {
                        left: dx,
                        top: dy,
                        right: dx + src_rect.width(),
                        bottom: dy + src_rect.height(),
                    };
                    let source_over =
                        (trans & DDBLTFAST_SRCCOLORKEY) != 0 || src_surf.color_key.is_some();
                    self.blit_sink
                        .push_blit(src_surf, src_rect, dst_rect, source_over, false);
                }
                Self::return_stdcall(cpu, regs, 0, 6)
            }
            ("IDirectDrawSurface", 11) => {
                // Flip(this, lpDDSurfaceTargetOverride, dwFlags)
                self.blit_sink.commit_frame();
                Self::return_stdcall(cpu, regs, 0, 3)
            }
            ("IDirectDrawSurface", 12) => {
                // GetAttachedSurface(this, lpDDSCaps, lplpDDAttachedSurface)
                let out_ptr = a(2)?;
                let bsid = self.backbuffer_surface_id.unwrap_or_else(|| {
                    let id = self.next_surface_id;
                    self.next_surface_id += 1;
                    self.surfaces.insert(
                        id,
                        DdSurface::new(
                            id,
                            id,
                            SurfaceRole::BackBuffer,
                            self.blit_sink.width,
                            self.blit_sink.height,
                        ),
                    );
                    self.backbuffer_surface_id = Some(id);
                    id
                });
                let obj = self.alloc_com_object(cpu, "IDirectDrawSurface", bsid)?;
                if out_ptr != 0 {
                    cpu.write_u32(out_ptr, obj)?;
                }
                Self::return_stdcall(cpu, regs, 0, 3)
            }
            ("IDirectDrawSurface", 17) => {
                // GetDC(this, lphDC)
                let out_hdc = a(1)?;
                let hdc = self.next_gdi;
                self.next_gdi += 1;
                self.dcs.insert(
                    hdc,
                    DcState {
                        surface_id: Some(this_id),
                        selected_bitmap: None,
                        text_color: 0x00FF_FFFF,
                        bk_color: 0,
                    },
                );
                if out_hdc != 0 {
                    cpu.write_u32(out_hdc, hdc)?;
                }
                Self::return_stdcall(cpu, regs, 0, 2)
            }
            ("IDirectDrawSurface", 21) => {
                // GetPixelFormat(this, lpDDPixelFormat) -> 32-bit X8R8G8B8
                let pf = a(1)?;
                if pf != 0 {
                    cpu.write_u32(pf, 32)?;
                    cpu.write_u32(pf + 4, 0x40)?; // DDPF_RGB
                    cpu.write_u32(pf + 12, 32)?; // dwRGBBitCount
                    cpu.write_u32(pf + 16, 0x00FF_0000)?;
                    cpu.write_u32(pf + 20, 0x0000_FF00)?;
                    cpu.write_u32(pf + 24, 0x0000_00FF)?;
                }
                Self::return_stdcall(cpu, regs, 0, 2)
            }
            ("IDirectDrawSurface", 22) => {
                // GetSurfaceDesc(this, lpDDSurfaceDesc)
                let ddsd = a(1)?;
                if let Some(surf) = self.surfaces.get(&this_id) {
                    if ddsd != 0 {
                        cpu.write_u32(ddsd + 4, DDSD_WIDTH | DDSD_HEIGHT)?;
                        cpu.write_u32(ddsd + 8, surf.height)?;
                        cpu.write_u32(ddsd + 12, surf.width)?;
                        cpu.write_u32(ddsd + 16, surf.width * 4)?; // lPitch
                    }
                }
                Self::return_stdcall(cpu, regs, 0, 2)
            }
            ("IDirectDrawSurface", 24) => Self::return_stdcall(cpu, regs, 0, 1), // IsLost -> DD_OK
            ("IDirectDrawSurface", 25) => {
                // Lock(this, lpDestRect, lpDDSurfaceDesc, dwFlags, hEvent)
                let ddsd = a(2)?;
                if let Some(surf) = self.surfaces.get(&this_id) {
                    if ddsd != 0 {
                        cpu.write_u32(ddsd + 8, surf.height)?;
                        cpu.write_u32(ddsd + 12, surf.width)?;
                        cpu.write_u32(ddsd + 16, surf.width * 4)?;
                        cpu.write_u32(ddsd + 36, LOCK_SCRATCH_VA)?; // lpSurface
                        // Also fill pixel format (offset 72) as 32-bit RGB
                        cpu.write_u32(ddsd + 72, 32)?;
                        cpu.write_u32(ddsd + 76, 0x40)?;
                        cpu.write_u32(ddsd + 84, 32)?;
                        cpu.write_u32(ddsd + 88, 0x00FF_0000)?;
                        cpu.write_u32(ddsd + 92, 0x0000_FF00)?;
                        cpu.write_u32(ddsd + 96, 0x0000_00FF)?;
                    }
                }
                Self::return_stdcall(cpu, regs, 0, 5)
            }
            ("IDirectDrawSurface", 26) => {
                // ReleaseDC(this, hDC)
                let hdc = a(1)?;
                self.dcs.remove(&hdc);
                Self::return_stdcall(cpu, regs, 0, 2)
            }
            ("IDirectDrawSurface", 27) => Self::return_stdcall(cpu, regs, 0, 1), // Restore
            ("IDirectDrawSurface", 28) => Self::return_stdcall(cpu, regs, 0, 2), // SetClipper
            ("IDirectDrawSurface", 29) => {
                // SetColorKey(this, dwFlags, lpDDColorKey)
                let ck_ptr = a(2)?;
                if ck_ptr != 0 {
                    let low = cpu.read_u32(ck_ptr)?;
                    if let Some(surf) = self.surfaces.get_mut(&this_id) {
                        surf.apply_color_key(low);
                    }
                }
                Self::return_stdcall(cpu, regs, 0, 3)
            }
            ("IDirectDrawSurface", 32) => Self::return_stdcall(cpu, regs, 0, 2), // Unlock

            // ==================== IDirectDrawClipper ====================
            ("IDirectDrawClipper", 8) => Self::return_stdcall(cpu, regs, 0, 3), // SetHWnd

            // ==================== IDirectSound ====================
            ("IDirectSound", 3) => {
                // CreateSoundBuffer(this, pcDSBufferDesc, ppDSBuffer, pUnkOuter)
                let desc_ptr = a(1)?;
                let out_ptr = a(2)?;
                let mut channels = 1u16;
                let mut sample_rate = 22050u32;
                let mut bits_per_sample = 16u16;
                let mut buf_bytes = 0usize;
                if desc_ptr != 0 {
                    buf_bytes = cpu.read_u32(desc_ptr + 8)? as usize;
                    let wfx_ptr = cpu.read_u32(desc_ptr + 16)?;
                    if wfx_ptr != 0 {
                        channels = cpu.read_u16(wfx_ptr + 2)?.max(1);
                        sample_rate = cpu.read_u32(wfx_ptr + 4)?.max(8000);
                        bits_per_sample = cpu.read_u16(wfx_ptr + 14)?;
                        if bits_per_sample != 8 && bits_per_sample != 16 {
                            bits_per_sample = 16;
                        }
                    }
                }
                let sid = self.next_sound_id;
                self.next_sound_id += 1;
                self.sound_buffers.insert(
                    sid,
                    SoundBuffer {
                        channels,
                        sample_rate,
                        bits_per_sample,
                        raw_bytes: vec![0u8; buf_bytes.min(4 * 1024 * 1024)],
                        pcm_48k_stereo: Vec::new(),
                        play_frame: 0,
                        playing: false,
                        looping: false,
                        lock_offset: 0,
                    },
                );
                let buf = self.alloc_com_object(cpu, "IDirectSoundBuffer", sid)?;
                if out_ptr != 0 {
                    cpu.write_u32(out_ptr, buf)?;
                }
                Self::return_stdcall(cpu, regs, 0, 4)
            }
            ("IDirectSound", 6) => Self::return_stdcall(cpu, regs, 0, 3), // SetCooperativeLevel

            // ==================== IDirectSoundBuffer ====================
            ("IDirectSoundBuffer", 9) => {
                // GetStatus(this, pdwStatus)
                let ptr = a(1)?;
                let status = self
                    .sound_buffers
                    .get(&this_id)
                    .map(|b| if b.playing { 1u32 } else { 0u32 })
                    .unwrap_or(0);
                if ptr != 0 {
                    cpu.write_u32(ptr, status)?;
                }
                Self::return_stdcall(cpu, regs, 0, 2)
            }
            ("IDirectSoundBuffer", 11) => {
                // Lock(this, offset, bytes, ppv1, pdw1, ppv2, pdw2, flags)
                let offset = a(1)? as usize;
                let bytes = a(2)?;
                let ppv1 = a(3)?;
                let pdw1 = a(4)?;
                let ppv2 = a(5)?;
                let pdw2 = a(6)?;
                if let Some(sb) = self.sound_buffers.get_mut(&this_id) {
                    sb.lock_offset = offset;
                }
                if ppv1 != 0 {
                    cpu.write_u32(ppv1, LOCK_SCRATCH_VA)?;
                }
                if pdw1 != 0 {
                    cpu.write_u32(pdw1, bytes.min(0x30_0000))?;
                }
                if ppv2 != 0 {
                    cpu.write_u32(ppv2, 0)?;
                }
                if pdw2 != 0 {
                    cpu.write_u32(pdw2, 0)?;
                }
                Self::return_stdcall(cpu, regs, 0, 8)
            }
            ("IDirectSoundBuffer", 12) => {
                // Play(this, reserved1, priority, flags)
                let flags = a(3)?;
                if let Some(sb) = self.sound_buffers.get_mut(&this_id) {
                    sb.playing = true;
                    sb.looping = (flags & 1) != 0;
                    if sb.play_frame >= sb.pcm_48k_stereo.len() / 2 {
                        sb.play_frame = 0;
                    }
                }
                Self::return_stdcall(cpu, regs, 0, 4)
            }
            ("IDirectSoundBuffer", 13) => {
                // SetCurrentPosition(this, dwNewPosition)
                let pos = a(1)? as usize;
                if let Some(sb) = self.sound_buffers.get_mut(&this_id) {
                    if pos == 0 {
                        sb.play_frame = 0;
                    } else {
                        let bps = ((sb.bits_per_sample as usize) / 8).max(1) * (sb.channels as usize).max(1);
                        let src_frame = pos / bps;
                        sb.play_frame = (src_frame as u64 * 48_000 / sb.sample_rate.max(1) as u64) as usize;
                    }
                }
                Self::return_stdcall(cpu, regs, 0, 2)
            }
            ("IDirectSoundBuffer", 14) => Self::return_stdcall(cpu, regs, 0, 2), // SetFormat
            ("IDirectSoundBuffer", 15) => Self::return_stdcall(cpu, regs, 0, 2), // SetVolume
            ("IDirectSoundBuffer", 16) => Self::return_stdcall(cpu, regs, 0, 2), // SetPan
            ("IDirectSoundBuffer", 17) => Self::return_stdcall(cpu, regs, 0, 2), // SetFrequency
            ("IDirectSoundBuffer", 18) => {
                // Stop(this)
                if let Some(sb) = self.sound_buffers.get_mut(&this_id) {
                    sb.playing = false;
                }
                Self::return_stdcall(cpu, regs, 0, 1)
            }
            ("IDirectSoundBuffer", 19) => {
                // Unlock(this, pv1, dw1, pv2, dw2)
                let pv1 = a(1)?;
                let dw1 = (a(2)? as usize).min(0x30_0000);
                if pv1 != 0 && dw1 > 0 {
                    let mut tmp = vec![0u8; dw1];
                    if cpu.read_bytes(pv1, &mut tmp).is_ok() {
                        if let Some(sb) = self.sound_buffers.get_mut(&this_id) {
                            let end = sb.lock_offset + dw1;
                            if end > sb.raw_bytes.len() {
                                sb.raw_bytes.resize(end, 0);
                            }
                            sb.raw_bytes[sb.lock_offset..end].copy_from_slice(&tmp);
                            sb.pcm_48k_stereo = resample_pcm_to_48k_stereo(
                                &sb.raw_bytes,
                                sb.channels,
                                sb.sample_rate,
                                sb.bits_per_sample,
                            );
                        }
                    }
                }
                Self::return_stdcall(cpu, regs, 0, 5)
            }
            ("IDirectSoundBuffer", 20) => Self::return_stdcall(cpu, regs, 0, 1), // Restore

            _ => {
                *self.unhandled_calls.entry(label.to_owned()).or_insert(0) += 1;
                eprintln!("[JOKERBOUND UNHANDLED COM] {label}");
                Self::return_stdcall(cpu, regs, 0, 1)
            }
        }
    }

    fn handle_mmio_descend(
        &mut self,
        cpu: &mut dyn GuestCpu,
        h: u32,
        ck_ptr: u32,
        _parent_ptr: u32,
        flags: u32,
    ) -> Result<bool, String> {
        let Some(m) = self.mmio.get_mut(&h) else {
            return Ok(false);
        };
        let want_id = cpu.read_u32(ck_ptr)?;
        let want_form = cpu.read_u32(ck_ptr + 8)?;
        let find_chunk = (flags & 0x10) != 0;
        let find_riff = (flags & 0x20) != 0;

        while m.pos + 8 <= m.data.len() {
            let ckid = u32::from_le_bytes(m.data[m.pos..m.pos + 4].try_into().unwrap());
            let cksize = u32::from_le_bytes(m.data[m.pos + 4..m.pos + 8].try_into().unwrap());
            let data_off = m.pos + 8;
            if find_riff {
                if ckid == u32::from_le_bytes(*b"RIFF") && data_off + 4 <= m.data.len() {
                    let form = u32::from_le_bytes(m.data[data_off..data_off + 4].try_into().unwrap());
                    if want_form == 0 || form == want_form {
                        cpu.write_u32(ck_ptr, ckid)?;
                        cpu.write_u32(ck_ptr + 4, cksize)?;
                        cpu.write_u32(ck_ptr + 8, form)?;
                        cpu.write_u32(ck_ptr + 12, data_off as u32)?;
                        m.pos = data_off + 4;
                        return Ok(true);
                    }
                }
            } else if !find_chunk || ckid == want_id {
                cpu.write_u32(ck_ptr, ckid)?;
                cpu.write_u32(ck_ptr + 4, cksize)?;
                cpu.write_u32(ck_ptr + 12, data_off as u32)?;
                m.pos = data_off;
                return Ok(true);
            }
            let step = 8 + (cksize as usize) + ((cksize as usize) & 1);
            m.pos = m.pos.saturating_add(step);
        }
        Ok(false)
    }
}

fn normalize_vpath(win_path: &str) -> String {
    let cleaned = win_path.trim().trim_matches('"').replace('\\', "/");
    let rel = cleaned
        .strip_prefix("C:/LF2/")
        .or_else(|| cleaned.strip_prefix("c:/lf2/"))
        .or_else(|| cleaned.strip_prefix("./"))
        .unwrap_or(&cleaned)
        .trim_start_matches('/');
    rel.to_ascii_lowercase()
}

fn index_dir(root: &Path, dir: &Path, out: &mut HashMap<String, PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            index_dir(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            let key = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
            out.insert(key, p);
        }
    }
}

fn read_rect_or_full(cpu: &dyn GuestCpu, ptr: u32, w: u32, h: u32) -> Result<Rect, String> {
    if ptr == 0 {
        return Ok(Rect {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        });
    }
    Ok(Rect {
        left: cpu.read_u32(ptr)? as i32,
        top: cpu.read_u32(ptr + 4)? as i32,
        right: cpu.read_u32(ptr + 8)? as i32,
        bottom: cpu.read_u32(ptr + 12)? as i32,
    })
}

fn write_msg(cpu: &mut dyn GuestCpu, ptr: u32, m: WinMsg, tick_ms: u32) -> Result<(), String> {
    if ptr == 0 {
        return Ok(());
    }
    cpu.write_u32(ptr, m.hwnd)?;
    cpu.write_u32(ptr + 4, m.msg)?;
    cpu.write_u32(ptr + 8, m.wparam)?;
    cpu.write_u32(ptr + 12, m.lparam)?;
    cpu.write_u32(ptr + 16, tick_ms)?;
    cpu.write_u32(ptr + 20, 0)?;
    cpu.write_u32(ptr + 24, 0)?;
    Ok(())
}

fn color_to_rgba(v: u32) -> u32 {
    let r = ((v >> 16) & 0xff) as u8;
    let g = ((v >> 8) & 0xff) as u8;
    let b = (v & 0xff) as u8;
    u32::from_le_bytes([r, g, b, 255])
}

fn ctype1(b: u8) -> u16 {
    let mut f = 0u16;
    if b.is_ascii_uppercase() { f |= 0x0001; }
    if b.is_ascii_lowercase() { f |= 0x0002; }
    if b.is_ascii_digit() { f |= 0x0004; }
    if b.is_ascii_whitespace() { f |= 0x0008; }
    if b.is_ascii_punctuation() { f |= 0x0010; }
    if b.is_ascii_control() { f |= 0x0020; }
    if b == b' ' { f |= 0x0040; }
    if b.is_ascii_hexdigit() { f |= 0x0080; }
    if b.is_ascii_alphabetic() { f |= 0x0100; }
    f
}

fn resample_pcm_to_48k_stereo(
    raw: &[u8],
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
) -> Vec<i16> {
    let ch = (channels as usize).max(1);
    let bytes_per_sample = if bits_per_sample == 8 { 1 } else { 2 };
    let frame_bytes = ch * bytes_per_sample;
    if frame_bytes == 0 || raw.len() < frame_bytes || sample_rate == 0 {
        return Vec::new();
    }
    let src_frames = raw.len() / frame_bytes;
    let dst_frames = ((src_frames as u64) * 48_000 / (sample_rate as u64)).max(1) as usize;
    let read_lr = |f: usize| -> (i16, i16) {
        let base = f.min(src_frames - 1) * frame_bytes;
        let sample = |c: usize| -> i16 {
            let off = base + c * bytes_per_sample;
            if bits_per_sample == 8 {
                ((raw[off] as i32) - 128) as i16 * 256
            } else {
                i16::from_le_bytes([raw[off], raw[off + 1]])
            }
        };
        let l = sample(0);
        let r = if ch >= 2 { sample(1) } else { l };
        (l, r)
    };
    let mut out = Vec::with_capacity(dst_frames * 2);
    for df in 0..dst_frames {
        let pos = (df as f64) * (sample_rate as f64) / 48_000.0;
        let i0 = (pos as usize).min(src_frames - 1);
        let i1 = (i0 + 1).min(src_frames - 1);
        let frac = pos - (i0 as f64);
        let (l0, r0) = read_lr(i0);
        let (l1, r1) = read_lr(i1);
        let l = (l0 as f64 + (l1 as f64 - l0 as f64) * frac) as i16;
        let r = (r0 as f64 + (r1 as f64 - r0 as f64) * frac) as i16;
        out.push(l);
        out.push(r);
    }
    out
}

fn blit_surface_to_surface(
    src: &DdSurface,
    dst: &mut DdSurface,
    src_rect: Rect,
    dst_rect: Rect,
    flip_x: bool,
) {
    let dw = dst_rect.width();
    let dh = dst_rect.height();
    let sw = src_rect.width();
    let sh = src_rect.height();
    if dw <= 0 || dh <= 0 || sw <= 0 || sh <= 0 || src.width == 0 || src.height == 0 || dst.width == 0 || dst.height == 0 {
        return;
    }
    for y in 0..dh {
        let ty = dst_rect.top + y;
        if ty < 0 || ty >= dst.height as i32 {
            continue;
        }
        let sy = src_rect.top + (y * sh) / dh;
        if sy < 0 || sy >= src.height as i32 {
            continue;
        }
        for x in 0..dw {
            let tx = dst_rect.left + x;
            if tx < 0 || tx >= dst.width as i32 {
                continue;
            }
            let sx_rel = if flip_x {
                (dw - 1 - x) * sw / dw
            } else {
                x * sw / dw
            };
            let sx = src_rect.left + sx_rel;
            if sx < 0 || sx >= src.width as i32 {
                continue;
            }
            let si = ((sy as usize) * (src.width as usize) + (sx as usize)) * 4;
            let di = ((ty as usize) * (dst.width as usize) + (tx as usize)) * 4;
            dst.rgba[di..di + 4].copy_from_slice(&src.rgba[si..si + 4]);
        }
    }
    if let Some(ck) = dst.color_key {
        dst.apply_color_key(ck);
    } else {
        dst.dirty = true;
    }
}

fn copy_bitmap_to_surface(
    bmp: &DecodedBitmap,
    surf: &mut DdSurface,
    sx: i32,
    sy: i32,
    sw: i32,
    sh: i32,
    dx: i32,
    dy: i32,
    dw: i32,
    dh: i32,
) {
    if dw <= 0 || dh <= 0 || sw <= 0 || sh <= 0 || surf.width == 0 || surf.height == 0 {
        return;
    }
    for y in 0..dh {
        let ty = dy + y;
        if ty < 0 || ty >= surf.height as i32 {
            continue;
        }
        let by = sy + (y * sh) / dh;
        if by < 0 || by >= bmp.height as i32 {
            continue;
        }
        for x in 0..dw {
            let tx = dx + x;
            if tx < 0 || tx >= surf.width as i32 {
                continue;
            }
            let bx = sx + (x * sw) / dw;
            if bx < 0 || bx >= bmp.width as i32 {
                continue;
            }
            let si = ((by as usize) * (bmp.width as usize) + (bx as usize)) * 4;
            let di = ((ty as usize) * (surf.width as usize) + (tx as usize)) * 4;
            surf.rgba[di..di + 4].copy_from_slice(&bmp.rgba[si..si + 4]);
        }
    }
    if let Some(ck) = surf.color_key {
        surf.apply_color_key(ck);
    } else {
        surf.dirty = true;
    }
}
