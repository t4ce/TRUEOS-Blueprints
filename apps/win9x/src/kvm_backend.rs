//! Local Linux `/dev/kvm` 32-bit flat protected-mode x86 backend.
//!
//! Mirrors TRUEOS's `trueos::x86` carrier segment layout (CS=0x08 32-bit flat,
//! DS/ES/SS=0x10 32-bit flat, FS=0x18 pointing to TEB, x87/SSE enabled) and
//! provides instant RAM+register snapshots for frontier experimentation.

use std::ffi::CString;
use std::ptr;

use crate::guest::{GuestCpu, Regs32, RunExit};

pub const GUEST_RAM_BYTES: usize = 64 * 1024 * 1024; // 64 MiB flat 0x0000_0000..0x0400_0000
pub const TEB_VA: u32 = 0x0038_0000;
pub const GDT_VA: u32 = 0x0038_2000;

const O_RDWR: i32 = 2;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 1;
const MAP_PRIVATE: i32 = 2;
const MAP_ANONYMOUS: i32 = 0x20;
const MAP_FAILED: *mut u8 = usize::MAX as *mut u8;

const KVM_CREATE_VM: u64 = 0xae01;
const KVM_GET_VCPU_MMAP_SIZE: u64 = 0xae04;
const KVM_CREATE_VCPU: u64 = 0xae41;
const KVM_SET_USER_MEMORY_REGION: u64 = 0x4020_ae46;
const KVM_RUN: u64 = 0xae80;
const KVM_GET_REGS: u64 = 0x8090_ae81;
const KVM_SET_REGS: u64 = 0x4090_ae82;
const KVM_GET_SREGS: u64 = 0x8138_ae83;
const KVM_SET_SREGS: u64 = 0x4138_ae84;

const KVM_EXIT_HLT: u32 = 5;

unsafe extern "C" {
    fn open(path: *const i8, flags: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn mmap(
        addr: *mut u8,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut u8;
    fn munmap(addr: *mut u8, length: usize) -> i32;
}

#[repr(C)]
struct KvmUserspaceMemoryRegion {
    slot: u32,
    flags: u32,
    guest_phys_addr: u64,
    memory_size: u64,
    userspace_addr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct KvmRegs {
    rax: u64,
    rbx: u64,
    rcx: u64,
    rdx: u64,
    rsi: u64,
    rdi: u64,
    rsp: u64,
    rbp: u64,
    r8: u64,
    r9: u64,
    r10: u64,
    r11: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
    rip: u64,
    rflags: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct KvmSegment {
    base: u64,
    limit: u32,
    selector: u16,
    type_: u8,
    present: u8,
    dpl: u8,
    db: u8,
    s: u8,
    l: u8,
    g: u8,
    avl: u8,
    unusable: u8,
    padding: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct KvmDtable {
    base: u64,
    limit: u16,
    padding: [u16; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KvmSregs {
    cs: KvmSegment,
    ds: KvmSegment,
    es: KvmSegment,
    fs: KvmSegment,
    gs: KvmSegment,
    ss: KvmSegment,
    tr: KvmSegment,
    ldt: KvmSegment,
    gdt: KvmDtable,
    idt: KvmDtable,
    cr0: u64,
    cr2: u64,
    cr3: u64,
    cr4: u64,
    cr8: u64,
    efer: u64,
    apic_base: u64,
    interrupt_bitmap: [u64; 4],
}

impl Default for KvmSregs {
    fn default() -> Self {
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
struct KvmRunHeader {
    request_interrupt_window: u8,
    immediate_exit: u8,
    padding1: [u8; 6],
    exit_reason: u32,
    ready_for_interrupt_injection: u8,
    if_flag: u8,
    flags: u16,
    cr8: u64,
    apic_base: u64,
    detail0: u64,
    detail1: u64,
}

/// Complete snapshot of KVM guest memory and CPU state for frontier replay.
pub struct KvmSnapshot {
    pub regs: Regs32,
    pub ram: Vec<u8>,
}

pub struct KvmGuest32 {
    kvm_fd: i32,
    vm_fd: i32,
    vcpu_fd: i32,
    ram_ptr: *mut u8,
    ram_len: usize,
    run_ptr: *mut u8,
    run_len: usize,
}

impl KvmGuest32 {
    pub fn new() -> Result<Self, String> {
        let dev = CString::new("/dev/kvm").unwrap();
        let kvm_fd = unsafe { open(dev.as_ptr(), O_RDWR) };
        if kvm_fd < 0 {
            return Err("Failed to open /dev/kvm".into());
        }
        let vm_fd = unsafe { ioctl(kvm_fd, KVM_CREATE_VM, 0u64) };
        if vm_fd < 0 {
            unsafe { close(kvm_fd) };
            return Err("KVM_CREATE_VM failed".into());
        }

        let ram_ptr = unsafe {
            mmap(
                ptr::null_mut(),
                GUEST_RAM_BYTES,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ram_ptr == MAP_FAILED {
            unsafe {
                close(vm_fd);
                close(kvm_fd);
            }
            return Err("mmap guest RAM failed".into());
        }

        let region = KvmUserspaceMemoryRegion {
            slot: 0,
            flags: 0,
            guest_phys_addr: 0,
            memory_size: GUEST_RAM_BYTES as u64,
            userspace_addr: ram_ptr as u64,
        };
        if unsafe { ioctl(vm_fd, KVM_SET_USER_MEMORY_REGION, &region) } < 0 {
            unsafe {
                munmap(ram_ptr, GUEST_RAM_BYTES);
                close(vm_fd);
                close(kvm_fd);
            }
            return Err("KVM_SET_USER_MEMORY_REGION failed".into());
        }

        let vcpu_fd = unsafe { ioctl(vm_fd, KVM_CREATE_VCPU, 0u64) };
        if vcpu_fd < 0 {
            unsafe {
                munmap(ram_ptr, GUEST_RAM_BYTES);
                close(vm_fd);
                close(kvm_fd);
            }
            return Err("KVM_CREATE_VCPU failed".into());
        }

        let run_len = unsafe { ioctl(kvm_fd, KVM_GET_VCPU_MMAP_SIZE, 0u64) };
        if run_len <= 0 {
            unsafe {
                close(vcpu_fd);
                munmap(ram_ptr, GUEST_RAM_BYTES);
                close(vm_fd);
                close(kvm_fd);
            }
            return Err("KVM_GET_VCPU_MMAP_SIZE failed".into());
        }
        let run_len = run_len as usize;
        let run_ptr = unsafe {
            mmap(
                ptr::null_mut(),
                run_len,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                vcpu_fd,
                0,
            )
        };
        if run_ptr == MAP_FAILED {
            unsafe {
                close(vcpu_fd);
                munmap(ram_ptr, GUEST_RAM_BYTES);
                close(vm_fd);
                close(kvm_fd);
            }
            return Err("mmap kvm_run failed".into());
        }

        let mut guest = Self {
            kvm_fd,
            vm_fd,
            vcpu_fd,
            ram_ptr,
            ram_len: GUEST_RAM_BYTES,
            run_ptr,
            run_len,
        };
        guest.init_protected_mode_32()?;
        Ok(guest)
    }

    fn init_protected_mode_32(&mut self) -> Result<(), String> {
        // Write a minimal 4-entry GDT at GDT_VA so segment reloads work if guest touches them.
        // 0x00: null
        // 0x08: 32-bit flat code (base=0, limit=4G)
        // 0x10: 32-bit flat data (base=0, limit=4G)
        // 0x18: 32-bit FS data (base=TEB_VA, limit=4K)
        let mut gdt = [0u64; 4];
        gdt[1] = 0x00CF_9A00_0000_FFFF; // code
        gdt[2] = 0x00CF_9200_0000_FFFF; // data
        let base = TEB_VA as u64;
        gdt[3] = 0x0000_0FFF
            | ((base & 0x00FF_FFFF) << 16)
            | (0x92u64 << 40)
            | (0x40u64 << 48)
            | (((base >> 24) & 0xFF) << 56);
        let gdt_bytes: Vec<u8> = gdt.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.write_bytes(GDT_VA, &gdt_bytes)?;

        // Initialize TEB self-pointer at FS:[0x18] and SEH chain terminator at FS:[0x00] = 0xFFFFFFFF
        self.write_u32(TEB_VA, 0xFFFF_FFFF)?;
        self.write_u32(TEB_VA + 0x04, 0x0020_0000)?; // StackBase
        self.write_u32(TEB_VA + 0x08, 0x0010_0000)?; // StackLimit
        self.write_u32(TEB_VA + 0x18, TEB_VA)?; // Self linear pointer
        self.write_u32(TEB_VA + 0x20, 1)?; // PID
        self.write_u32(TEB_VA + 0x24, 1)?; // TID

        let mut sregs = KvmSregs::default();
        if unsafe { ioctl(self.vcpu_fd, KVM_GET_SREGS, &mut sregs) } < 0 {
            return Err("KVM_GET_SREGS failed".into());
        }

        let flat_code = KvmSegment {
            base: 0,
            limit: 0xFFFF_FFFF,
            selector: 0x08,
            type_: 0x0b, // execute/read/accessed
            present: 1,
            dpl: 0,
            db: 1, // 32-bit
            s: 1,
            l: 0,
            g: 1,
            avl: 0,
            unusable: 0,
            padding: 0,
        };
        let flat_data = KvmSegment {
            base: 0,
            limit: 0xFFFF_FFFF,
            selector: 0x10,
            type_: 0x03, // read/write/accessed
            present: 1,
            dpl: 0,
            db: 1,
            s: 1,
            l: 0,
            g: 1,
            avl: 0,
            unusable: 0,
            padding: 0,
        };
        let fs_seg = KvmSegment {
            base: TEB_VA as u64,
            limit: 0x0FFF,
            selector: 0x18,
            type_: 0x03,
            present: 1,
            dpl: 0,
            db: 1,
            s: 1,
            l: 0,
            g: 0,
            avl: 0,
            unusable: 0,
            padding: 0,
        };

        sregs.cs = flat_code;
        sregs.ds = flat_data;
        sregs.es = flat_data;
        sregs.ss = flat_data;
        sregs.fs = fs_seg;
        sregs.gs = flat_data;
        sregs.gdt = KvmDtable {
            base: GDT_VA as u64,
            limit: 31,
            padding: [0; 3],
        };
        // Protected mode (PE=1), math present (MP=1), numeric error (NE=1), no paging (PG=0)
        sregs.cr0 = 0x0000_0033;
        // Enable FXSR + XMM exceptions for x87/SSE
        sregs.cr4 = 0x0000_0600;
        sregs.efer = 0;

        if unsafe { ioctl(self.vcpu_fd, KVM_SET_SREGS, &sregs) } < 0 {
            return Err("KVM_SET_SREGS failed".into());
        }
        Ok(())
    }

    pub fn take_snapshot(&self) -> Result<KvmSnapshot, String> {
        let regs = self.regs()?;
        let ram = unsafe { std::slice::from_raw_parts(self.ram_ptr, self.ram_len) }.to_vec();
        Ok(KvmSnapshot { regs, ram })
    }

    pub fn restore_snapshot(&mut self, snap: &KvmSnapshot) -> Result<(), String> {
        if snap.ram.len() != self.ram_len {
            return Err("Snapshot RAM size mismatch".into());
        }
        unsafe {
            ptr::copy_nonoverlapping(snap.ram.as_ptr(), self.ram_ptr, self.ram_len);
        }
        self.set_regs(&snap.regs)
    }

    pub fn ram_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ram_ptr, self.ram_len) }
    }
}

impl Drop for KvmGuest32 {
    fn drop(&mut self) {
        unsafe {
            munmap(self.run_ptr, self.run_len);
            close(self.vcpu_fd);
            munmap(self.ram_ptr, self.ram_len);
            close(self.vm_fd);
            close(self.kvm_fd);
        }
    }
}

impl GuestCpu for KvmGuest32 {
    fn regs(&self) -> Result<Regs32, String> {
        let mut r = KvmRegs::default();
        if unsafe { ioctl(self.vcpu_fd, KVM_GET_REGS, &mut r) } < 0 {
            return Err("KVM_GET_REGS failed".into());
        }
        Ok(Regs32 {
            eax: r.rax as u32,
            ebx: r.rbx as u32,
            ecx: r.rcx as u32,
            edx: r.rdx as u32,
            esi: r.rsi as u32,
            edi: r.rdi as u32,
            ebp: r.rbp as u32,
            esp: r.rsp as u32,
            eip: r.rip as u32,
            eflags: r.rflags as u32,
        })
    }

    fn set_regs(&mut self, regs: &Regs32) -> Result<(), String> {
        let r = KvmRegs {
            rax: regs.eax as u64,
            rbx: regs.ebx as u64,
            rcx: regs.ecx as u64,
            rdx: regs.edx as u64,
            rsi: regs.esi as u64,
            rdi: regs.edi as u64,
            rsp: regs.esp as u64,
            rbp: regs.ebp as u64,
            rip: regs.eip as u64,
            rflags: (regs.eflags as u64) | 0x2,
            ..Default::default()
        };
        if unsafe { ioctl(self.vcpu_fd, KVM_SET_REGS, &r) } < 0 {
            return Err("KVM_SET_REGS failed".into());
        }
        Ok(())
    }

    fn read_bytes(&self, va: u32, buf: &mut [u8]) -> Result<(), String> {
        let start = va as usize;
        let end = start
            .checked_add(buf.len())
            .ok_or_else(|| format!("Guest read overflow at {va:#x}"))?;
        if end > self.ram_len {
            return Err(format!("Guest read OOB {va:#x}..{end:#x}"));
        }
        unsafe {
            ptr::copy_nonoverlapping(self.ram_ptr.add(start), buf.as_mut_ptr(), buf.len());
        }
        Ok(())
    }

    fn write_bytes(&mut self, va: u32, data: &[u8]) -> Result<(), String> {
        let start = va as usize;
        let end = start
            .checked_add(data.len())
            .ok_or_else(|| format!("Guest write overflow at {va:#x}"))?;
        if end > self.ram_len {
            return Err(format!("Guest write OOB {va:#x}..{end:#x}"));
        }
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), self.ram_ptr.add(start), data.len());
        }
        Ok(())
    }

    fn run(&mut self) -> Result<RunExit, String> {
        let rc = unsafe { ioctl(self.vcpu_fd, KVM_RUN, 0u64) };
        if rc < 0 {
            return Err("KVM_RUN ioctl failed".into());
        }
        let hdr = unsafe { &*(self.run_ptr as *const KvmRunHeader) };
        if hdr.exit_reason == KVM_EXIT_HLT {
            Ok(RunExit::Trap)
        } else {
            Ok(RunExit::Fault {
                reason: hdr.exit_reason,
                detail: hdr.detail0,
            })
        }
    }
}
