// SPDX-FileCopyrightText: 2020 Sean Cross <sean@xobs.io>
// SPDX-License-Identifier: Apache-2.0

use riscv::register::{sepc, sstatus};

use crate::services::Thread;

extern "C" {
    fn _xous_resume_context(regs: *const usize, atomic: bool) -> !;
}

pub fn invoke(thread: &mut Thread, supervisor: bool, pc: usize, sp: usize, ret_addr: usize, args: &[usize]) {
    set_supervisor(supervisor);
    thread.registers[0] = ret_addr;
    thread.registers[1] = sp;
    assert!(args.len() <= 8, "too many arguments to invoke()");
    for (idx, arg) in args.iter().enumerate() {
        thread.registers[9 + idx] = *arg;
    }
    thread.sepc = pc;
}

fn set_supervisor(supervisor: bool) {
    if supervisor {
        unsafe { sstatus::set_spp(sstatus::SPP::Supervisor) };
    } else {
        unsafe { sstatus::set_spp(sstatus::SPP::User) };
    }
}

pub fn resume(supervisor: bool, thread: &Thread) -> ! {
    #[cfg(feature = "esp32s31")]
    if thread.sepc < 0x1000 {
        // Raw-UART mark for a resume that targets the null hole: 'R', then the
        // current pid, the tid, and the three low hex digits of the sepc being
        // installed. Raw `early_putc` is used deliberately: kernel `println!`
        // output is unreliable this early (see platform/esp32s31/uart.rs).
        let hx = |n: usize| -> u8 {
            if n < 10 {
                b'0' + n as u8
            } else {
                b'a' + (n & 0xf) as u8
            }
        };
        crate::platform::esp32s31::uart::early_puts(b"<<");
        crate::platform::esp32s31::uart::early_putc(hx(crate::arch::current_pid().get() as usize));
        crate::platform::esp32s31::uart::early_putc(hx(crate::arch::process::current_tid() as usize));
        crate::platform::esp32s31::uart::early_putc(hx((thread.sepc >> 8) & 0xf));
        crate::platform::esp32s31::uart::early_putc(hx((thread.sepc >> 4) & 0xf));
        crate::platform::esp32s31::uart::early_putc(hx(thread.sepc));
    }
    sepc::write(thread.sepc);

    // Return to the appropriate CPU mode. A swap-parked thread's sepc is
    // the KERNEL's swap-return address (kernel text window), not a user
    // PC, so resume those frames in supervisor mode (IPF at 0xffd0_xxxx
    // otherwise, when the user root fetches kernel text in user mode).
    set_supervisor(supervisor || thread.sepc >= 0xff00_0000);
    #[cfg(feature = "debug-print")]
    println!(
        "Switching to PID {}, SP: {:08x}, PC: {:08x}",
        crate::arch::current_pid(),
        thread.registers[1],
        thread.sepc,
    );
    #[cfg(feature = "esp32s31")]
    let rearm = crate::arch::irq::can_rearm();
    #[cfg(not(feature = "esp32s31"))]
    let rearm = false;
    unsafe { _xous_resume_context(thread.registers.as_ptr(), rearm) };
}
