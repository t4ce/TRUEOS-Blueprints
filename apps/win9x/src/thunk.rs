//! 32-bit x86 thunk generator for Win32 IAT imports, COM vtables, and callback return trampolines.

pub const THUNK_PAGE_VA: u32 = 0x0030_0000;
pub const THUNK_STRIDE: u32 = 16;

/// Special thunk IDs reserved for control flow.
pub const THUNK_CALLBACK_RETURN: u32 = 0x0000_0001;
pub const THUNK_PROCESS_EXIT: u32 = 0x0000_0002;

/// First ID assigned to Win32 IAT imports and COM vtable methods.
pub const THUNK_FIRST_API_ID: u32 = 16;

/// Address of the callback return trampoline (pushed as return address when host invokes guest WndProc).
pub const CALLBACK_RETURN_VA: u32 = THUNK_PAGE_VA + THUNK_CALLBACK_RETURN * THUNK_STRIDE;
pub const PROCESS_EXIT_VA: u32 = THUNK_PAGE_VA + THUNK_PROCESS_EXIT * THUNK_STRIDE;

/// Emit one 16-byte thunk stub:
///   mov eax, <id>   ; b8 <id_le32>
///   <trap>          ; f4 (hlt on KVM) or 0f 01 c1 (vmcall on TRUEOS)
///   ret             ; c3 (host adjusts esp/eip directly for stdcall/cdecl, ret is fallback)
pub fn emit_thunk(id: u32, use_vmcall: bool) -> [u8; 16] {
    let mut code = [0x90u8; 16];
    code[0] = 0xb8; // mov eax, imm32
    code[1..5].copy_from_slice(&id.to_le_bytes());
    if use_vmcall {
        code[5] = 0x0f;
        code[6] = 0x01;
        code[7] = 0xc1;
        code[8] = 0xc3;
    } else {
        code[5] = 0xf4; // hlt
        code[6] = 0xc3;
    }
    code
}

pub fn thunk_va(id: u32) -> u32 {
    THUNK_PAGE_VA + id * THUNK_STRIDE
}

/// Complete registry of jokerbound thunks (both IAT imports and COM vtable methods).
pub struct ThunkTable {
    next_id: u32,
    use_vmcall: bool,
    pub bytes: Vec<u8>,
    pub names: Vec<String>,
}

impl ThunkTable {
    pub fn new(use_vmcall: bool) -> Self {
        let mut table = Self {
            next_id: THUNK_FIRST_API_ID,
            use_vmcall,
            bytes: vec![0x90u8; 0x1_0000], // 64 KiB = up to 4096 thunks
            names: vec![String::new(); THUNK_FIRST_API_ID as usize],
        };
        table.write_slot(THUNK_CALLBACK_RETURN, "<CALLBACK_RETURN>");
        table.write_slot(THUNK_PROCESS_EXIT, "<PROCESS_EXIT>");
        table
    }

    fn write_slot(&mut self, id: u32, label: &str) {
        let stub = emit_thunk(id, self.use_vmcall);
        let off = (id as usize) * (THUNK_STRIDE as usize);
        self.bytes[off..off + 16].copy_from_slice(&stub);
        if (id as usize) >= self.names.len() {
            self.names.resize(id as usize + 1, String::new());
        }
        self.names[id as usize] = label.to_owned();
    }

    pub fn alloc(&mut self, label: impl Into<String>) -> (u32, u32) {
        let id = self.next_id;
        self.next_id += 1;
        let label = label.into();
        self.write_slot(id, &label);
        (id, thunk_va(id))
    }

    pub fn label(&self, id: u32) -> &str {
        self.names
            .get(id as usize)
            .map(String::as_str)
            .unwrap_or("<unknown>")
    }
}
