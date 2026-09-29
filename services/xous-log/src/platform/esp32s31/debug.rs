// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xous.io>
// SPDX-License-Identifier: Apache-2.0

//! Debug console for the ESP32-S31 target: UART0, which the ROM bootloader
//! leaves configured at 115200 8N1.

use core::fmt::{Error, Write};

use utralib::generated::*;

#[macro_export]
macro_rules! print
{
	($($args:tt)+) => ({
            use core::fmt::Write;
			let _ = write!(crate::platform::debug::Uart {}, $($args)+);
	});
}
#[macro_export]
macro_rules! println
{
	() => ({
		print!("\r\n")
	});
	($fmt:expr) => ({
		print!(concat!($fmt, "\r\n"))
	});
	($fmt:expr, $($args:tt)+) => ({
		print!(concat!($fmt, "\r\n"), $($args)+)
	});
}

pub struct Uart {}

// this is a hack to bypass an explicit initialization/allocation step for the debug structure
pub static mut DEFAULT_UART_ADDR: *mut usize = 0x0000_0000 as *mut usize;

pub const DEFAULT: Uart = Uart {};

impl Uart {
    fn map_uart(&self) {
        /*
           Note: the memory address and interrupt specified here needs to map to a unique hardware
           UART resource. Modify in this function as necessary.
        */
        let uart = xous::syscall::map_memory(
            xous::MemoryAddress::new(utra::uart0::HW_UART0_BASE),
            None,
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map debug uart");
        unsafe {
            DEFAULT_UART_ADDR = uart.as_mut_ptr() as _;
        }
        println!("Mapped UART @ {:08x}", uart.as_ptr() as usize);
    }

    pub fn putc(&self, c: u8) {
        // User-mode stores to the UART APB window are silently dropped on
        // this stepping; route through the kernel console syscall instead.
        let _ = unsafe { DEFAULT_UART_ADDR as usize };
        let mut words = [0usize; 7];
        words[0] = 0xC0DE_0001;
        words[1] = c as usize;
        let _ = xous::arch::syscall(xous::SysCall::PlatformSpecific(
            words[0], words[1], words[2], words[3], words[4], words[5], words[6],
        ));
    }

    /// This is an abstraction violation, but this call is actually relied upon by the
    /// non-debug path to re-enable UART RX during a resume. This should be cleaned up.
    pub fn enable_rx(&self) {
        // M1: enable UART0 RX FIFO threshold interrupt + routing to the CLIC.
    }
}

impl Write for Uart {
    fn write_str(&mut self, s: &str) -> Result<(), Error> {
        for c in s.bytes() {
            self.putc(c);
        }
        Ok(())
    }
}
