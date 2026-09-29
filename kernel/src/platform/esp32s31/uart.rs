// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xous.io>
// SPDX-License-Identifier: Apache-2.0

//! ESP32-S31 kernel debug UART0 — used by the kernel debug shell and
//! panic printing when `debug-print`/`print-panics` is enabled.

#![allow(static_mut_refs)]

use utralib::generated::*;

use crate::{PID, io::SerialWrite, mem::MemoryManager};
use xous_kernel::{MemoryFlags, MemoryType};

/// UART0 kernel virtual address. On ESP32-S31 this is the krn_l0 alias
/// (root[1023] child, loader main.rs) at 0xffe0_0000 -> PA 0x2038_a000,
/// which is present in EVERY page-table root (kernel's and each process's).
/// The old identity VA 0x2038_a000 only existed through loader-planted
/// APB identity L0s in process roots; those are being removed.
pub const UART_ADDR: usize = 0xffe0_0000;

/// UART instance, initialized by [`init`].
pub static mut UART: Option<Uart> = None;

/// Best-effort single-character output. The krn_l0 UART alias is live from
/// the moment the kernel's root is loaded, so `early_putc` and the shell
/// share one mapping in every context (kernel root or process root).
pub fn early_putc(c: u8) {
    unsafe {
        // Bounded transmitter-empty poll. The earlier "S-mode MMIO read of
        // STATUS spins forever" observation predates the PMA[11] uncached
        // window over the peripheral range, which is what made those reads
        // return stale cache lines. Without a poll the 128-byte TX FIFO
        // silently drops characters: an 8-record trap history (330 characters
        // per record) arrived as roughly one readable record, which made the
        // traces unparseable. The loop is bounded so a misbehaving read can
        // never hang the boot.
        let lsr = (UART_ADDR + 0x14) as *const u32; // DW APB UART LSR
        for _ in 0u32..30_000 {
            if lsr.read_volatile() & 0x40 != 0 {
                // TEMT: shift register and TX FIFO empty - safe to push.
                break;
            }
        }
        core::ptr::write_volatile(UART_ADDR as *mut u32, c as u32);
    }
}

/// Multi-character output for the pre-log-server window. `println!` cannot be
/// used this early: it resolves the log server's `Server` vtable from a static
/// whose memory has not been bound yet, so the indirect call (`lw t,0xc([obj
/// +0x3c]); jalr t`) loads garbage and jumps to it - the fatal instruction page
/// fault at a wild fetch address that stopped the boot in `init()`. This writes
/// straight through the krn_l0 UART alias, the same path as `early_putc`.
pub fn early_puts(s: &[u8]) {
    for c in s {
        early_putc(*c);
    }
}

pub fn init() {
    // Map UART0. The ROM bootloader already programmed the baud rate
    // (115200 8N1) and pin routing (UART0_TXD = GPIO58, UART0_RXD = GPIO59),
    // so no register configuration is required here — the TX FIFO is fed
    // directly through the FIFO register.
    // Register the mapping through the kernel memory manager. The loader's
    // early alias has the same physical address, so the S31 remap is idempotent.
    MemoryManager::with_mut(|memory_manager| {
        memory_manager
            .map_range(
                HW_UART0_BASE as *mut u8,
                (UART_ADDR & !4095) as *mut u8,
                4096,
                PID::new(1).unwrap(),
                MemoryFlags::R | MemoryFlags::W,
                MemoryType::Default,
            )
            .expect("unable to map ESP32-S31 debug UART")
    });
    let uart = Uart::new(UART_ADDR);
    unsafe {
        UART = Some(uart);
    }
}

pub struct Uart {
    uart_csr: utralib::CSR<u32>,
}

impl Uart {
    pub fn new(addr: usize) -> Uart { Uart { uart_csr: utralib::CSR::new(addr as *mut u32) } }
}

impl SerialWrite for Uart {
    fn putc(&mut self, c: u8) {
        // No STATUS poll during bring-up: see early_putc().
        self.uart_csr.wo(utra::uart0::FIFO, c as u32);
    }
}
