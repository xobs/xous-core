// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xous.io>
// SPDX-License-Identifier: Apache-2.0

//! ESP32-S31 (Korvo-1) kernel platform support.
//!
//! Memory map reference: esp-idf `components/soc/esp32s31/include/soc/soc.h`.
//! The kernel architecture backend (arch/riscv, Supervisor-mode Sv32) is shared
//! with the precursor/renode targets; this module provides the chip-specific
//! glue that the generic kernel expects via `platform::init()` and
//! `platform::rand`.
//!
//! Interrupt model: the CLIC on this chip delivers external interrupts to
//! M-mode only. The loader leaves a resident M-mode trampoline that forwards
//! them to S via mip.SSIP + the XPRIV mailbox (see kernel/src/arch/riscv/irq.rs
//! and loader/src/platform/esp32s31.rs). The loader plants the mailbox mapping
//! in the kernel's virtual address space; it is deliberately outside the
//! loader-reported RAM regions so neither allocator will reuse it.

pub mod rand;

#[cfg(any(feature = "debug-print", feature = "print-panics"))]
pub mod uart;

use utralib::generated::*;
use crate::{mem::MemoryManager, PID};
use xous_kernel::{MemoryFlags, MemoryType};

/// Kernel virtual address of the cross-privilege mailbox page. Maps the
/// physical XPRIV block (4 KiB of HP SRAM at 0x2F06A000, below the ROM
/// bootloader's reserved region).
pub const XPRIV_VMEM: usize = 0xff80_2000;

/// Kernel-only MMIO aliases shared by every process root.
pub const CACHE_L1_VMEM: usize = 0xffe0_2000;
pub const SYSTIMER_VMEM: usize = 0xffe0_4000;

fn map_mmio(phys: usize, virt: usize) {
    MemoryManager::with_mut(|memory_manager| {
        memory_manager
            .map_range(
                phys as *mut u8,
                virt as *mut u8,
                4096,
                PID::new(1).unwrap(),
                MemoryFlags::R | MemoryFlags::W,
                MemoryType::Default,
            )
            .unwrap_or_else(|error| panic!("unable to map MMIO {:08x} at {:08x}: {:?}", phys, virt, error));
    });
}

/// Platform-specific initialization, called once from kmain before the
/// scheduler starts.
pub fn init() {
    // CACHE_L1 must be registered first: subsequent map_range() page-table
    // updates use it for S31 cache maintenance.
    map_mmio(0x2c00_0000, CACHE_L1_VMEM);
    map_mmio(0x2039_9000, SYSTIMER_VMEM);
    self::rand::init();
    #[cfg(any(feature = "debug-print", feature = "print-panics"))]
    self::uart::init();
}

/// A concrete `fmt::Write` that goes straight to the boot UART, used by the
/// `print!`/`println!` macros when `debug::shell::OUTPUT` is not initialized.
/// Intentionally not a trait object: the shell's `Output` holds a
/// `&'static mut dyn SerialWrite`, and formatting through an object whose
/// backing is not established yet produces an indirect call to garbage.
pub struct KlogUart;
impl core::fmt::Write for KlogUart {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self::uart::early_puts(s.as_bytes());
        Ok(())
    }
}

