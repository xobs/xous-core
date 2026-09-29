// SPDX-FileCopyrightText: 2020 Sean Cross <sean@xobs.io>
// SPDX-FileCopyrightText: 2023 Foundation Devices, Inc. <hello@foundationdevices.com>
// SPDX-License-Identifier: Apache-2.0

/// Prints to the debug output directly.
#[cfg(baremetal)]
#[macro_export]
macro_rules! print {
    ($($args:tt)+) => {{
        #[allow(unused_unsafe)]
        unsafe {
            use core::fmt::Write;
            if let Some(stream) = &mut *(&raw mut crate::debug::shell::OUTPUT) {
                write!(stream, $($args)+).unwrap();
            } else {
                // Before the shell exists there is no log path at all, which made
                // early kernel faults and scheduler progress invisible. Write
                // straight to the boot UART through a concrete type - `Output`
                // wraps a `dyn SerialWrite`, and an indirect call through an
                // object that is not set up yet is exactly what used to take the
                // boot down.
                #[cfg(feature = "esp32s31")]
                {
                    let mut early = crate::platform::esp32s31::KlogUart;
                    write!(early, $($args)+).ok();
                }
            }
        }
    }};
}

/// Prints to the debug output directly, with a newline.
#[cfg(baremetal)]
#[macro_export]
macro_rules! println {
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

#[cfg(feature = "debug-print")]
#[macro_export]
macro_rules! klog {
	() => ({
		println!(" [{}:{}]", file!(), line!())
	});
	($fmt:expr) => ({
        println!(concat!(" [{}:{} ", $fmt, "]"), file!(), line!())
	});
	($fmt:expr, $($args:tt)+) => ({
		println!(concat!(" [{}:{} ", $fmt, "]"), file!(), line!(), $($args)+)
	});
}

#[cfg(not(feature = "debug-print"))]
#[macro_export]
macro_rules! klog {
    ($($args:tt)+) => {{}};
}
