// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xous.io>
// SPDX-License-Identifier: Apache-2.0

//! xous-log output implementation for the ESP32-S31 target (UART0 console).

use core::fmt::{Error, Write};

use utralib::generated::*;

#[cfg(feature = "usb")]
pub static KBD_ENA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub struct Output {}

pub fn init() -> Output {
    if cfg!(feature = "logging") {
        let uart = xous::syscall::map_memory(
            xous::MemoryAddress::new(utra::uart0::HW_UART0_BASE),
            None,
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map serial port");
        unsafe { crate::platform::debug::DEFAULT_UART_ADDR = uart.as_mut_ptr() as _ };
        println!("Mapped UART @ {:08x}", uart.as_ptr() as usize);
        println!("Process: map success!");
        // M1: claim the UART0 RX interrupt and wire it to the keyboard injection
        // path, once the CLIC/interrupt-matrix driver exists.
    }
    Output {}
}

impl Output {
    pub fn get_writer(&self) -> OutputWriter { OutputWriter {} }

    pub fn run(&mut self) -> ! {
        loop {
            xous::wait_event();
        }
    }
}

pub struct OutputWriter {}

/// Console bytes go through the kernel's PlatformSpecific console syscall:
/// user-mode stores to the UART APB window are silently dropped on this
/// stepping, so only S-mode writes (inside the kernel) reach the pads.
/// op = 0xC0DE_0001, args = up to 24 bytes, NUL-terminated.
pub fn console_syscall(bytes: &[u8]) {
    for chunk in bytes.chunks(24) {
        let mut words = [0usize; 7];
        words[0] = 0xC0DE_0001;
        for (wi, word) in chunk.chunks(4).enumerate() {
            let mut v = 0usize;
            for (bi, b) in word.iter().enumerate() {
                v |= (*b as usize) << (bi * 8);
            }
            words[1 + wi] = v;
        }
        let _ = xous::arch::syscall(xous::SysCall::PlatformSpecific(
            words[0], words[1], words[2], words[3], words[4], words[5], words[6],
        ));
    }
}

impl OutputWriter {
    pub fn putc(&self, c: u8) {
        if cfg!(feature = "logging") {
            if c == b'\n' {
                console_syscall(b"\r\n");
            } else {
                console_syscall(&[c]);
            }
        }
    }
}

impl Write for OutputWriter {
    fn write_str(&mut self, s: &str) -> Result<(), Error> {
        if !cfg!(feature = "logging") {
            return Ok(());
        }
        let mut out = Vec::new();
        for c in s.bytes() {
            out.push(c);
            if c == b'\n' {
                out.push(b'\r');
                out.push(b'\n');
                out.pop();
                out.pop();
                out.pop();
                out.push(b'\r');
                out.push(b'\n');
            }
        }
        console_syscall(&out);
        Ok(())
    }
}
