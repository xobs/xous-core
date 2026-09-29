use core::panic::PanicInfo;

use crate::arch;

#[cfg(baremetal)]
#[panic_handler]
fn handle_panic(_arg: &PanicInfo) -> ! {
    // ESP32-S31: print the panic through the lock-free early UART FIRST.
    // The generic println! below formats `current_pid()`, which takes the
    // SystemServices lock - and panics inside SystemServices::with_mut
    // (exactly where init-time asserts fire) deadlock there silently,
    // hiding the message.  fmt::Write over early_putc has no locks.
    #[cfg(feature = "esp32s31")]
    {
        use core::fmt::Write;
        struct EarlyUart;
        impl Write for EarlyUart {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                for &b in s.as_bytes() {
                    crate::platform::esp32s31::uart::early_putc(b);
                }
                Ok(())
            }
        }
        let _ = writeln!(EarlyUart, "\r\nPANIC: {}", _arg);
    }
    println!("PANIC in PID {}: {}", crate::arch::current_pid(), _arg);
    #[cfg(any(feature = "precursor", feature = "renode"))]
    {
        use core::fmt::Write;

        use crate::platform::precursor::lcdpanic::ErrorWriter;
        if let Ok(mut writer) = ErrorWriter::new() {
            writeln!(writer, "PANIC in PID {}: {}", crate::arch::current_pid(), _arg).ok();
            let process = crate::arch::process::Process::current();
            writeln!(writer, "Current thread: {}", process.current_tid()).ok();
            writeln!(writer, "{}", crate::arch::process::Process::current().current_thread()).ok();
        }
    }
    loop {
        arch::idle();
    }
}
