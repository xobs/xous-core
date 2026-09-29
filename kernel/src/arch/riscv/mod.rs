// SPDX-FileCopyrightText: 2020 Sean Cross <sean@xobs.io>
// SPDX-License-Identifier: Apache-2.0

// Startup/context-switch assembly, assembled by rustc directly from the
// source file (no prebuilt bin/*.a archive): cargo tracks include_str!
// dependencies, so edits to asm.S always reach the kernel image.
#[cfg(baremetal)]
core::arch::global_asm!(
    ".set ESP32S31, {s31}\n.set FPU_ENABLED, {fpu}",
    ".set REGBYTES, {regbytes}\n.set HAS_ATOMICS, {has_atomics}",
    include_str!("asm.S"),
    s31 = const cfg!(feature = "esp32s31") as usize,
    fpu = const cfg!(feature = "fpu_enabled") as usize,
    regbytes = const core::mem::size_of::<usize>(),
    // S31's S-mode reservation-clear workaround suppresses sc.w.
    has_atomics = const (cfg!(target_feature = "a") && !cfg!(feature = "esp32s31")) as usize,
);
use riscv::register::{satp, sie, sstatus};

pub mod exception;
pub mod irq;
pub mod mem;
pub mod panic;
pub mod process;
pub mod syscall;

#[cfg(any(feature = "precursor", feature = "renode"))]
use utralib::generated::*;
#[cfg(any(feature = "bao1x", feature = "esp32s31"))]
use xous_kernel::PID;
#[cfg(any(feature = "precursor", feature = "renode"))]
use xous_kernel::{MemoryFlags, MemoryType, PID};

#[cfg(any(feature = "precursor", feature = "renode"))]
use crate::mem::MemoryManager;

#[cfg(any(feature = "precursor", feature = "renode"))]
pub const WFI_KERNEL: Wfi = Wfi {
    // the manually chosen virtual address has to be in the top 4MiB as it is the only page shared among all
    // processes
    base: 0xffcd_0000 as *mut usize, /* see https://github.com/betrusted-io/xous-core/blob/master/docs/memory.md */
};

#[cfg(any(feature = "precursor", feature = "renode"))]
pub struct Wfi {
    pub base: *mut usize,
}

/// The currently-executing process ID, in a static rather than in
/// satp.ASID: the ESP32-S31 silently drops ASID bits from S-mode satp
/// writes, so the hardware ASID always reads back 0 and PID::new(0)
/// returned None (panic during SystemServices init).  Updated by
/// MemoryMapping::activate(), which knows the intended PID from the
/// mapping's satp *value* (ASID there is preserved - it's just the
/// hardware register that loses it).  Initialized to 1: the kernel is
/// pid 1 from the first instruction.
static CURRENT_PID: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);

pub fn current_pid() -> PID {
    PID::new(CURRENT_PID.load(core::sync::atomic::Ordering::SeqCst) as _)
        .unwrap_or(unsafe { PID::new_unchecked(1) })
}

/// Record the process the kernel is about to execute (called by
/// MemoryMapping::activate before it programs satp).
pub fn set_current_pid(pid: PID) {
    CURRENT_PID.store(pid.get() as u32, core::sync::atomic::Ordering::SeqCst);
}

pub fn init() {
    #[cfg(any(feature = "precursor", feature = "renode"))]
    MemoryManager::with_mut(|memory_manager| {
        memory_manager
            .map_range(
                utra::wfi::HW_WFI_BASE as *mut u8,
                ((WFI_KERNEL.base as u32) & !4095) as *mut u8,
                4096,
                PID::new(1).unwrap(),
                MemoryFlags::R | MemoryFlags::W,
                MemoryType::Default,
            )
            .expect("unable to map WFI")
    });
    #[cfg(any(feature = "precursor", feature = "renode"))]
    let mut wfi_kernel_csr = CSR::new(WFI_KERNEL.base as *mut u32);
    #[cfg(any(feature = "precursor", feature = "renode"))]
    wfi_kernel_csr.wfo(utra::wfi::IGNORE_LOCKED_IGNORE_LOCKED, 1);

    // No `sie` access on this platform. The core runs the CLIC: the per-source
    // gate is the CLIC cell, and the S-side path is sip.SSIP plus the kernel's
    // shadow mask in the XPRIV mailbox (see arch/riscv/irq.rs). The inherited
    // `sie::set_ssoft()` / `sie::set_sext()` calls fault on this silicon - the
    // breadcrumbs I placed around them showed the trap firing on the first one,
    // between 'a' and 'b' - and earlier boots only got past this point because
    // the loader's S-mode diagnostic handler was silently stepping over the
    // faulting instruction, which is also where the stray 'P' byte in old boot
    // logs came from. Interrupt enables are armed by route_interrupts() instead.
}

/// Put the core to sleep until an interrupt hits. Returns `true`
/// to indicate the kernel should not exit.
pub fn idle() -> bool {
    // Issue `wfi`. This will return as soon as an external interrupt
    // is available.
    #[cfg(any(feature = "bao1x", feature = "renode", feature = "esp32s31"))]
    // "traditional" path for stopping a clock
    unsafe {
        riscv::asm::wfi()
    };

    #[cfg(any(feature = "precursor"))]
    {
        let mut wfi_kernel_csr = CSR::new(WFI_KERNEL.base as *mut u32);
        // this invokes Precusor-SoC specific path to gate clocks:
        // 1. ignore_locked prevents the chip from going into reset if the PLL goes unlocked
        wfi_kernel_csr.wfo(utra::wfi::IGNORE_LOCKED_IGNORE_LOCKED, 1);
        // 2. wfi gates all the clocks (stops them) until a SoC-defined interrupt comes in
        wfi_kernel_csr.wfo(utra::wfi::WFI_WFI, 1);
    }

    // Enable interrupts temporarily in Supervisor mode, allowing them
    // to drain. Aside from this brief instance, interrupts are
    // disabled when running in Supervisor mode.
    //
    // These interrupts are handled by userspace, so code execution will
    // immediately jump to the interrupt handler and return here after
    // all interrupts have been handled.
    unsafe {
        sstatus::set_sie();
        sstatus::clear_sie();
    };
    true
}
