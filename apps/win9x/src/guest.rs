//! Portable 32-bit x86 guest CPU & memory trait shared between the local KVM
//! sandbox and the TRUEOS `trueos::x86` carrier.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Regs32 {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
    pub esi: u32,
    pub edi: u32,
    pub ebp: u32,
    pub esp: u32,
    pub eip: u32,
    pub eflags: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunExit {
    /// Guest hit our thunk trap instruction (`hlt` on KVM, `vmcall` on TRUEOS).
    /// `eax` holds the thunk ID.
    Trap,
    /// Guest faulted or halted unexpectedly.
    Fault { reason: u32, detail: u64 },
}

pub trait GuestCpu {
    fn regs(&self) -> Result<Regs32, String>;
    fn set_regs(&mut self, regs: &Regs32) -> Result<(), String>;
    fn read_bytes(&self, va: u32, buf: &mut [u8]) -> Result<(), String>;
    fn write_bytes(&mut self, va: u32, data: &[u8]) -> Result<(), String>;
    fn run(&mut self) -> Result<RunExit, String>;

    fn read_u8(&self, va: u32) -> Result<u8, String> {
        let mut b = [0u8; 1];
        self.read_bytes(va, &mut b)?;
        Ok(b[0])
    }

    fn read_u16(&self, va: u32) -> Result<u16, String> {
        let mut b = [0u8; 2];
        self.read_bytes(va, &mut b)?;
        Ok(u16::from_le_bytes(b))
    }

    fn read_u32(&self, va: u32) -> Result<u32, String> {
        let mut b = [0u8; 4];
        self.read_bytes(va, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn write_u8(&mut self, va: u32, v: u8) -> Result<(), String> {
        self.write_bytes(va, &[v])
    }

    fn write_u16(&mut self, va: u32, v: u16) -> Result<(), String> {
        self.write_bytes(va, &v.to_le_bytes())
    }

    fn write_u32(&mut self, va: u32, v: u32) -> Result<(), String> {
        self.write_bytes(va, &v.to_le_bytes())
    }

    fn read_cstr(&self, va: u32, max_len: usize) -> Result<String, String> {
        if va == 0 {
            return Ok(String::new());
        }
        let mut out = Vec::new();
        for i in 0..max_len {
            let b = self.read_u8(va.wrapping_add(i as u32))?;
            if b == 0 {
                break;
            }
            out.push(b);
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn write_cstr(&mut self, va: u32, s: &str) -> Result<(), String> {
        self.write_bytes(va, s.as_bytes())?;
        self.write_u8(va.wrapping_add(s.len() as u32), 0)
    }

    /// Read stdcall/cdecl stack argument `index` (0-based, right above return address at `[esp]`).
    fn arg(&self, esp: u32, index: u32) -> Result<u32, String> {
        self.read_u32(esp.wrapping_add(4 + index * 4))
    }
}
