// SPDX-FileCopyrightText: 2020 Sean Cross <sean@xobs.io>
// SPDX-License-Identifier: Apache-2.0

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use riscv::register::{scause, sepc, sstatus, stval};
use xous_kernel::{PID, SysCall, TID};

use crate::arch::current_pid;
use crate::arch::exception::RiscvException;
use crate::arch::mem::MemoryMapping;
#[cfg(feature = "swap")]
use crate::arch::process::RETURN_FROM_SWAPPER;
use crate::arch::process::{EXIT_THREAD, RETURN_FROM_ISR, Thread};

#[cfg(feature = "esp32s31")]
pub(crate) static LAST_SYSCALL_NR: AtomicUsize = AtomicUsize::new(0);
use crate::arch::process::{Process as ArchProcess, RETURN_FROM_EXCEPTION_HANDLER};
use crate::services::SystemServices;
#[cfg(feature = "swap")]
use crate::swap::Swap;

extern "Rust" {
    fn _xous_syscall_return_result(
        result: &xous_kernel::Result,
        context: &Thread,
        rearm: bool,
    ) -> !;
}

// use RAM-based backing so this variable is automatically saved on suspend
static SIM_BACKING: AtomicUsize = AtomicUsize::new(0);

// Interrupts are enabled very early on, so just assume they're on by default
static IRQ_ENABLED: AtomicBool = AtomicBool::new(true);

// Indicate when we handle an IRQ
static HANDLING_IRQ: AtomicBool = AtomicBool::new(false);

// S31 pending work must outlive the kernel stack that launched a userspace
// callback. Each bit is consumed only when its handler is selected.
#[cfg(feature = "esp32s31")]
static PENDING_IRQS: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "swap")]
pub fn is_handling_irq() -> bool { HANDLING_IRQ.load(Ordering::SeqCst) }

#[cfg(all(not(feature = "vexii-test"), not(feature = "esp32s31")))]
fn sim_read() -> usize {
    let existing: usize;
    unsafe { core::arch::asm!("csrrs {0}, 0x9C0, zero", out(reg) existing) };
    existing
}

#[cfg(all(not(feature = "vexii-test"), not(feature = "esp32s31")))]
fn sim_write(new: usize) { unsafe { core::arch::asm!("csrrw zero, 0x9C0, {0}", in(reg) new) }; }

#[cfg(all(not(feature = "vexii-test"), not(feature = "esp32s31")))]
fn sip_read() -> usize {
    let existing: usize;
    unsafe { core::arch::asm!("csrrs {0}, 0xDC0, zero", out(reg) existing) };
    existing
}

// using verilator-only as a proxy for the bao1x config;
// when the flag is off, assume precursor config
#[cfg(all(feature = "vexii-test", feature = "verilator-only"))]
use crate::platform::bao1x::{
    LEGACY_INT_VMEM,
    legacy_int::{SUPER_MASK, SUPER_PENDING},
};
#[cfg(all(feature = "vexii-test", not(feature = "verilator-only")))]
use crate::platform::precursor::{
    LEGACY_INT_VMEM,
    legacy_int::{SUPER_MASK, SUPER_PENDING},
};

#[cfg(feature = "vexii-test")]
fn sim_read() -> usize {
    let legacy_int = utralib::CSR::new(LEGACY_INT_VMEM as *mut u32);
    legacy_int.r(SUPER_MASK) as usize
}

#[cfg(feature = "vexii-test")]
fn sim_write(new: usize) {
    let mut legacy_int = utralib::CSR::new(LEGACY_INT_VMEM as *mut u32);
    legacy_int.wo(SUPER_MASK, new as u32);
}

#[cfg(feature = "vexii-test")]
fn sip_read() -> usize {
    let legacy_int = utralib::CSR::new(LEGACY_INT_VMEM as *mut u32);
    legacy_int.r(SUPER_PENDING) as usize
}

// ---- ESP32-S31 ----
//
// All external interrupts on the ESP32-S31 are machine-mode-only (the CLIC
// per-interrupt ATTR.MODE field is RO, fixed to 2'b11). The loader leaves a
// resident machine-mode trampoline installed (mtvec) that claims enabled CLIC
// interrupts and forwards them to the S-mode kernel:
//
//   M trampoline: fwd = CLIC_pending & XPRIV.MASK; if fwd != 0:
//                 XPRIV.PENDING |= fwd; CLIC.IP[n] = 0;
//                 sepc = interrupted PC; scause = SSIP; mret -> stvec
//   S kernel:     dispatches on XPRIV.PENDING & sim, then clears the
//                 forwarded PENDING bits. `sie` is hardwired zero on this
//                 core, so delivery cannot rely on mip.SSIP being enabled.
//
// sim state is shadowed in the XPRIV mailbox MASK word (physical
// 0x2F06A000, mapped at XPRIV_VMEM) so the trampoline can read it from M-mode.
#[cfg(feature = "esp32s31")]
use crate::platform::esp32s31::XPRIV_VMEM;

#[cfg(feature = "esp32s31")]
fn xpriv_ptr(offset: usize) -> *mut u32 { (XPRIV_VMEM + offset) as *mut u32 }

// The CLIC MMIO (HW_CLIC_BASE) is machine-only on this SoC: S-mode access
// takes an access fault, and CLIC_INT_ATTR_MODE is RO-hardwired to M. All
// IE control therefore lives in the loader's M-mode trampoline; the kernel
// only communicates through the XPRIV mailbox (MASK at +0, PENDING at +4).

#[cfg(feature = "esp32s31")]
fn sim_read() -> usize { unsafe { core::ptr::read_volatile(xpriv_ptr(0)) as usize } }

#[cfg(feature = "esp32s31")]
fn sim_write(new: usize) {
    // Publish through the S virtual alias, then clean+invalidate the physical
    // page so M-mode's alias observes the same MASK value.
    unsafe {
        core::ptr::write_volatile(xpriv_ptr(0), new as u32);
        crate::arch::mem::flush_page_phys(utralib::HW_XPRIV_BASE);
    }
}

#[cfg(feature = "esp32s31")]
fn sip_read() -> usize { unsafe { core::ptr::read_volatile(xpriv_ptr(4)) as usize } }

/// Acknowledge one selected pending bit and re-arm its CLIC IE if the source
/// remains unmasked. Other queued bits stay pending until their own callbacks
/// are selected. If a peripheral line is still asserted it re-traps into the
/// trampoline, which re-claims it — the same level-triggered semantics as the
/// VexRiscv targets.
#[cfg(feature = "esp32s31")]
fn irq_ack_and_rearm(pending: usize) {
    // Only clear the forwarded-pending mailbox bits here. The M-mode
    // trampoline re-applies the CLIC IE bits from (MASK, PENDING) on its
    // next periodic wakeup, so no S-mode CLIC access happens anywhere.
    let mut to_clear = pending;
    let mut id = 0;
    while to_clear != 0 {
        if to_clear & 1 != 0 {
            unsafe {
                let pend = xpriv_ptr(4);
                core::ptr::write_volatile(pend, core::ptr::read_volatile(pend) & !(1 << id));
            }
        }
        to_clear >>= 1;
        id += 1;
    }
}

#[cfg(feature = "esp32s31")]
pub(crate) fn can_rearm() -> bool { !HANDLING_IRQ.load(Ordering::Relaxed) }

#[cfg(not(feature = "esp32s31"))]
pub(crate) fn can_rearm() -> bool { false }

/// Disable external interrupts
pub fn disable_all_irqs() {
    SIM_BACKING.store(sim_read(), Ordering::Relaxed);
    IRQ_ENABLED.store(false, Ordering::Relaxed);
    sim_write(0x0);
}

/// Enable external interrupts
#[export_name = "_enable_all_irqs"]
pub extern "C" fn enable_all_irqs() {
    IRQ_ENABLED.store(true, Ordering::Relaxed);
    sim_write(SIM_BACKING.load(Ordering::Relaxed));
}

/// Enable a given IRQ. If interrupts are currently disabled, then update the
/// SIM backing instead so that it will be enabled when interrupts are restored.
pub fn enable_irq(irq_no: usize) {
    // Note that the vexriscv "IRQ Mask" register is inverse-logic --
    // that is, setting a bit in the "mask" register unmasks (i.e. enables) it.
    #[cfg(not(feature = "esp32s31"))]
    if IRQ_ENABLED.load(Ordering::Relaxed) {
        sim_write(sim_read() | (1 << irq_no));
    } else {
        SIM_BACKING
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |existing| Some(existing | (1 << irq_no)))
            .ok();
    }
    #[cfg(feature = "esp32s31")]
    {
        // CLIC arming stays gated until process roots contain the CLIC
        // identity mapping; update the S31 forwarding mask directly.
        SIM_BACKING.fetch_or(1 << irq_no, Ordering::Relaxed);
        sim_write(sim_read() | (1 << irq_no));
    }
}

/// Disable a given IRQ. If interrupts are currently disabled, then update the
/// SIM backing instead so that it will be disabled when interrupts are restored.
pub fn disable_irq(irq_no: usize) {
    #[cfg(not(feature = "esp32s31"))]
    if IRQ_ENABLED.load(Ordering::Relaxed) {
        sim_write(sim_read() & !(1 << irq_no));
    } else {
        SIM_BACKING
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |existing| Some(existing & !(1 << irq_no)))
            .ok();
    }
    #[cfg(feature = "esp32s31")]
    {
        SIM_BACKING.fetch_and(!(1 << irq_no), Ordering::Relaxed);
        sim_write(sim_read() & !(1 << irq_no));
    }
}

static mut PREVIOUS_PAIR: Option<(PID, TID)> = None;

pub unsafe fn set_isr_return_pair(pid: PID, tid: TID) { PREVIOUS_PAIR = Some((pid, tid)); }

#[cfg(feature = "gdb-stub")]
pub unsafe fn take_isr_return_pair() -> Option<(PID, TID)> { (&mut *(&raw mut PREVIOUS_PAIR)).take() }

#[cfg(feature = "esp32s31")]
fn dispatch_next_irq() -> bool {
    loop {
        let pending = PENDING_IRQS.load(Ordering::Relaxed);
        if pending == 0 {
            return false;
        }
        let bit = 1usize << pending.trailing_zeros();
        PENDING_IRQS.fetch_and(!bit, Ordering::Relaxed);
        irq_ack_and_rearm(bit);
        if crate::irq::handle(bit).expect("Couldn't handle IRQ") {
            return true;
        }
        // No registered handler: handle() masks the source; continue with
        // the next queued bit instead of resuming a nonexistent callback.
    }
}

/// Shared S-mode external-interrupt dispatch: fold the pending bits (sip) into
/// the enabled mask (sim), run the registered handlers, then resume. On the
/// ESP32-S31 this is entered either via a delegated SEIP or via the trampoline
/// notification (SSIP); the flow after entry is identical.
///
/// Safety: must be called from the trap handler with interrupts disabled.
unsafe fn dispatch_external_irq() -> ! {
    let pid = current_pid();
    let irqs_pending = sip_read() & sim_read();

    // Safe to access globals since interrupts are disabled
    // when this function runs.
    if (&mut *(&raw mut PREVIOUS_PAIR)).is_none() {
        let tid = crate::arch::process::current_tid();
        *(&mut *(&raw mut PREVIOUS_PAIR)) = Some((pid, tid));
    }
    HANDLING_IRQ.store(true, Ordering::Relaxed);
    #[cfg(feature = "esp32s31")]
    {
        PENDING_IRQS.fetch_or(irqs_pending, Ordering::Relaxed);
        if !dispatch_next_irq() {
            // The pending sources were all unregistered and have been masked.
            // Complete the empty dispatch rather than leaving HANDLING_IRQ and
            // PREVIOUS_PAIR stuck while the interrupted thread runs.
            finish_isr();
        }
    }
    #[cfg(not(feature = "esp32s31"))]
    crate::irq::handle(irqs_pending).expect("Couldn't handle IRQ");
    ArchProcess::with_current_mut(|process| {
        crate::arch::syscall::resume(current_pid().get() == 1, process.current_thread())
    })
}

/// Finish a pending ISR. Return `false` if there was none.
fn finish_isr() -> bool {
    if !HANDLING_IRQ.load(Ordering::Relaxed) {
        return false;
    }
    #[cfg(feature = "esp32s31")]
    if dispatch_next_irq() {
        // Another registered source was pending. PREVIOUS_PAIR still belongs
        // to the original interrupted thread; resume the new callback now and
        // restore that pair only after the queue is empty.
        return true;
    }
    HANDLING_IRQ.store(false, Ordering::Relaxed);

    // If we hit this address, then an ISR has just returned.  Since
    // we're in an interrupt context, it is safe to access this
    // global variable.
    let (previous_pid, previous_context) =
        unsafe { (&mut *(&raw mut PREVIOUS_PAIR)).take().expect("got RETURN_FROM_ISR with no previous PID") };
    // println!(
    //     "ISR: Resuming previous pair of ({}, {})",
    //     previous_pid, previous_context
    // );
    // Switch to the previous process' address space.
    SystemServices::with_mut(|ss| {
        ss.finish_callback_and_resume(previous_pid, previous_context).expect("unable to resume previous PID")
    });

    // Restore the owned mask; the atomic M-mode user return re-arms the CLIC
    // cells only after the interrupted context has been fully restored.
    enable_all_irqs();

    true
}

/// Convert a RISC-V `Exception` into a Xous exception argument list.
fn generate_exception_args(ex: &RiscvException) -> Option<[usize; 3]> {
    match *ex {
        RiscvException::InstructionAddressMisaligned(epc, addr) => {
            Some([xous_kernel::ExceptionType::InstructionAddressMisaligned as usize, epc, addr])
        }
        RiscvException::InstructionAccessFault(epc, addr) => {
            Some([xous_kernel::ExceptionType::InstructionAccessFault as usize, epc, addr])
        }
        RiscvException::IllegalInstruction(epc, instruction) => {
            Some([xous_kernel::ExceptionType::IllegalInstruction as usize, epc, instruction])
        }
        RiscvException::LoadAddressMisaligned(epc, addr) => {
            Some([xous_kernel::ExceptionType::LoadAddressMisaligned as usize, epc, addr])
        }
        RiscvException::LoadAccessFault(epc, addr) => {
            Some([xous_kernel::ExceptionType::LoadAccessFault as usize, epc, addr])
        }
        RiscvException::StoreAddressMisaligned(epc, addr) => {
            Some([xous_kernel::ExceptionType::StoreAddressMisaligned as usize, epc, addr])
        }
        RiscvException::StoreAccessFault(epc, addr) => {
            Some([xous_kernel::ExceptionType::StoreAccessFault as usize, epc, addr])
        }
        RiscvException::InstructionPageFault(epc, addr) => {
            Some([xous_kernel::ExceptionType::InstructionPageFault as usize, epc, addr])
        }
        RiscvException::LoadPageFault(epc, addr) => {
            Some([xous_kernel::ExceptionType::LoadPageFault as usize, epc, addr])
        }
        RiscvException::StorePageFault(epc, addr) => {
            Some([xous_kernel::ExceptionType::StorePageFault as usize, epc, addr])
        }
        _ => None,
    }
}

/// Trap entry point rust (_start_trap_rust)
///
/// scause is read to determine the cause of the trap. The top bit indicates if
/// it's an interrupt or an exception. The result is converted to an element of
/// the Interrupt or Exception enum and passed to handle_interrupt or
/// handle_exception.
#[export_name = "_start_trap_rust"]
#[allow(unreachable_code)] // panic handler will terminate execution
pub extern "C" fn trap_handler(
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
    a7: usize,
) -> ! {
    let sc = scause::read();
    // Bring-up trace: the log server does not exist yet, so the println! below
    // goes nowhere and an early kernel fault looks like a silent hang. Send the
    // first traps straight to the boot UART: scause, sepc, stval, and the saved
    // return address of the faulting context (context slot 0, see asm.S), which
    // names the caller that branched into garbage when sepc is not kernel text.
    #[cfg(feature = "esp32s31")]
    {
        use core::sync::atomic::{AtomicU32, Ordering};
        static EARLY_TRAPS: AtomicU32 = AtomicU32::new(0);
        if EARLY_TRAPS.fetch_add(1, Ordering::Relaxed) < 8 {
            let ctx = unsafe {
                core::ptr::read_volatile((crate::arch::mem::THREAD_CONTEXT_AREA + 4) as *const u32)
            } as usize;
            // The context index is only meaningful after the kernel has run a
            // context switch. An early trap reads whatever that slot holds, so
            // clamp before dereferencing the save area - and report the raw
            // index too, because an out-of-range index means the trap prologue
            // wrote its register save to an arbitrary offset and that corrupted
            // sepc is what resumes into garbage.
            // asm.S indexes contexts by size_of::<Thread>() (128 bytes without
            // FPU state, 256 with it); x1 is slot 0, sp slot 1, sepc slot 31.
            // Scan the saved stack for kernel-text words: that is the caller
            // chain, and it is only trustworthy from here, because JTAG reads the
            // physical stack while the kernel's writes are still in the cache.
            let context_size = core::mem::size_of::<crate::arch::process::Thread>();
            let (ra, sp_saved) = if ctx < 128 {
                let base = crate::arch::mem::THREAD_CONTEXT_AREA + ctx * context_size - 128;
                unsafe {
                    (
                        core::ptr::read_volatile(base as *const u32) as usize,
                        core::ptr::read_volatile((base + 4) as *const u32) as usize,
                    )
                }
            } else {
                (0xffff_ffff, 0xffff_ffff)
            };
            // Full register context at the moment of the trap: slot 0 = ra,
            // slot 1 = sp, slots 2..30 = x3..x31, slot 31 = sepc (see asm.S).
            // Tags are the slot index in hex, prefixed by 'r'.
            for i in 0..33usize {
                let v = if ctx < 128 {
                    (unsafe {
                        core::ptr::read_volatile(
                            (crate::arch::mem::THREAD_CONTEXT_AREA + ctx * context_size - 128 + i * 4) as *const u32,
                        )
                    }) as usize
                } else {
                    0
                };
                crate::platform::esp32s31::uart::early_putc(b'r');
                crate::platform::esp32s31::uart::early_putc(if i < 10 {
                    b'0' + i as u8
                } else {
                    b'a' + (i - 10) as u8
                });
                for shift in (0..8).rev() {
                    let d = ((v >> (shift * 4)) & 0xf) as u8;
                    crate::platform::esp32s31::uart::early_putc(if d < 10 {
                        b'0' + d
                    } else {
                        b'a' + d - 10
                    });
                }
            }
            crate::platform::esp32s31::uart::early_putc(b'C');
            crate::platform::esp32s31::uart::early_putc(if ctx < 10 {
                b'0' + ctx as u8
            } else {
                b'a' + (ctx & 0xf) as u8
            });
            crate::platform::esp32s31::uart::early_putc(b'X');
            for v in [sc.bits(), sepc::read(), stval::read(), ra] {
                for shift in (0..8).rev() {
                    let d = ((v >> (shift * 4)) & 0xf) as u8;
                    crate::platform::esp32s31::uart::early_putc(if d < 10 {
                        b'0' + d
                    } else {
                        b'a' + d - 10
                    });
                }
            }
            // Vector base and privilege at the moment of the trap. With CLIC
            // vectored mode (stvec mode 3) the hart fetches its handler from
            // `(stvec & ~63) + 4 * id`, so a zeroed stvec turns any trap into a
            // fetch from a tiny address - id 1 fetches VA 4, which is exactly the
            // "instruction page fault of 0x4 at 0x4" this port reports. 'S' then
            // stvec in hex; 'P' then SPP (0 = user, 1 = supervisor).
            let stvec_val: u32;
            unsafe { core::arch::asm!("csrr {}, stvec", out(reg) stvec_val) };
            crate::platform::esp32s31::uart::early_putc(b'S');
            for shift in (0..8).rev() {
                let d = ((stvec_val >> (shift * 4)) & 0xf) as u8;
                crate::platform::esp32s31::uart::early_putc(if d < 10 {
                    b'0' + d
                } else {
                    b'a' + d - 10
                });
            }
            crate::platform::esp32s31::uart::early_putc(b'P');
            crate::platform::esp32s31::uart::early_putc(if sstatus::read().spp()
                == sstatus::SPP::Supervisor
            {
                b'1'
            } else {
                b'0'
            });
        }
    }

    // If we were previously in Supervisor mode and we've just tried to write to
    // invalid memory, then we likely blew out the stack.
    if cfg!(target_arch = "riscv32") && sstatus::read().spp() == sstatus::SPP::Supervisor && sc.bits() == 0xf
    {
        let pid = current_pid();
        let ex = RiscvException::from_regs(sc.bits(), sepc::read(), stval::read());
        MemoryMapping::current().print_map();
        panic!("KERNEL({}): RISC-V fault: {} - maybe ran out of kernel stack?", pid, ex);
    }

    let pid = current_pid();
    let epc = sepc::read();

    let ex = RiscvException::from_regs(sc.bits(), epc, stval::read());
    #[cfg(any(feature = "debug-print"))] // , feature = "debug-swap-verbose"
    {
        let pid = current_pid();
        let ex = RiscvException::from_regs(sc.bits(), sepc::read(), stval::read());
        let tid = ArchProcess::with_current(|p| p.current_tid());
        println!(
            "IRQ ({}.{}): {} sepc {:x} sim {:x}", //  reg {:08x?}
            pid,
            tid,
            ex,
            sepc::read(),
            sim_read(),
            // ArchProcess::with_current(|p| p.current_thread().registers)
        );
    }
    match ex {
        RiscvException::CallFromSMode(_epc, _) | RiscvException::CallFromUMode(_epc, _) => {
            // We got here because of an `ecall` instruction, either from User mode (sc==8)
            // or from Supervisor mode (sc==9).  When we return, skip past the `ecall`
            // instruction.
            // If this is a call such as `SwitchTo`, then we will want to adjust the return
            // value of the current process prior to performing the switch in order to
            // avoid constantly executing the same instruction.
            let tid = ArchProcess::with_current_mut(|p| {
                p.current_thread_mut().sepc += 4;
                p.current_tid()
            });
            let call = SysCall::from_args(a0, a1, a2, a3, a4, a5, a6, a7).unwrap_or_else(|_| {
                ArchProcess::with_current_mut(|p| unsafe {
                    _xous_syscall_return_result(
                        &xous_kernel::Result::Error(xous_kernel::Error::UnhandledSyscall),
                        p.current_thread(),
                        can_rearm(),
                    )
                })
            });
            #[cfg(feature = "esp32s31")]
            {
                LAST_SYSCALL_NR.store(a0, core::sync::atomic::Ordering::Relaxed);
            }

            let response =
                crate::syscall::handle(pid, tid, unsafe { (&mut *(&raw mut PREVIOUS_PAIR)).is_some() }, call)
                    .unwrap_or_else(xous_kernel::Result::Error);

            // println!("Syscall Result: {:?}", response);
            ArchProcess::with_current_mut(|p| {
                let thread = p.current_thread();
                // If we're resuming a process that was previously sleeping, restore the
                // thread context. Otherwise, keep the thread context the same and pass the
                // return values in 8 argument registers.
                if response == xous_kernel::Result::ResumeProcess {
                    crate::arch::syscall::resume(current_pid().get() == 1, thread);
                } else {
                    // println!("Returning to address {:08x}", thread.sepc);
                    unsafe { _xous_syscall_return_result(&response, thread, can_rearm()) };
                }
            });
        }
        // Hardware interrupt
        RiscvException::UserExternalInterrupt(_) | RiscvException::SupervisorExternalInterrupt(_) => unsafe {
            dispatch_external_irq()
        },

        // On the ESP32-S31 the machine-mode trampoline uses mip.SSIP as its
        // "forwarded external interrupt pending" notification (CLIC delivers
        // external interrupts to M only). Acknowledge the software interrupt,
        // then dispatch on the mailbox pending bits exactly like a normal
        // external interrupt.
        #[cfg(feature = "esp32s31")]
        RiscvException::SupervisorSoftwareInterrupt(_) => unsafe {
            core::arch::asm!("csrci 0x142, 0x1", options(nostack, nomem)); // sip.SSIP, write-1-to-clear
            dispatch_external_irq();
        },

        // See if it's a known exception, such as writing to a demand-paged area
        // or returning from a handler or thread. If so, handle the exception
        // and return right away.
        RiscvException::StorePageFault(_pc, addr) | RiscvException::LoadPageFault(_pc, addr) => {
            #[cfg(all(feature = "debug-print", feature = "print-panics"))]
            println!("KERNEL({}): RISC-V fault: {} @ {:08x}, addr {:08x} - ", pid, ex, _pc, addr);
            crate::arch::mem::ensure_page_exists_inner(addr)
                .map(|_new_page| {
                    ArchProcess::with_current_mut(|process| {
                        #[cfg(all(feature = "debug-print", feature = "print-panics"))]
                        println!(
                            "SPF Handing page {:08x} to pid {} tid {} sepc {:x}",
                            _new_page,
                            process.pid().get(),
                            process.current_tid(),
                            process.current_thread().sepc,
                        );
                        crate::arch::syscall::resume(current_pid().get() == 1, process.current_thread())
                    });
                })
                .ok(); // If this fails, fall through.
        }

        RiscvException::InstructionPageFault(RETURN_FROM_EXCEPTION_HANDLER, _offset) => {
            // A process can branch here on purpose without ever having entered an
            // exception handler. Only perform the resume dance if the process was
            // genuinely in an Exception state; otherwise fall through to the
            // unhandled-fault path, which terminates just this process.
            if SystemServices::with_mut(|ss| ss.finish_exception_handler_and_resume(pid)).is_ok() {
                ArchProcess::with_current_mut(|p| {
                    let pc_adjust = a0 as isize;
                    if pc_adjust < 0 {
                        p.current_thread_mut().sepc -= pc_adjust.abs() as usize;
                    } else {
                        p.current_thread_mut().sepc += pc_adjust.abs() as usize;
                    }
                    crate::arch::syscall::resume(pid.get() == 1, p.current_thread());
                });
            }
            // On Err: do nothing here, let control reach the bottom-of-handler
            // containment that calls terminate_process(pid).
        }

        RiscvException::InstructionPageFault(EXIT_THREAD, _offset) => {
            let tid = ArchProcess::with_current(|process| process.current_tid());
            // This address indicates a thread has exited. Destroy the thread.
            // This activates another thread within this process.
            if SystemServices::with_mut(|ss| ss.destroy_thread(pid, tid)).unwrap() {
            #[cfg(feature = "esp32s31")]
            crate::platform::esp32s31::uart::early_putc(b'r');
                crate::syscall::reset_switchto_caller();
            }

            // Now that the thread is destroyed, switch to a different process if
            // we're in an interrupt handler.
            finish_isr();

            // Resume the new thread within the same process.
            ArchProcess::with_current_mut(|p| {
                crate::arch::syscall::resume(current_pid().get() == 1, p.current_thread())
            });
        }

        // On S31, sepc can retain the interrupted kernel PC while stval holds
        // the return sentinel. Accept either field for this deliberate trap.
        RiscvException::InstructionPageFault(_pc, _offset)
            if _pc == RETURN_FROM_ISR || _offset == RETURN_FROM_ISR =>
        {
            finish_isr();
            ArchProcess::with_current_mut(|process| {
                crate::arch::syscall::resume(current_pid().get() == 1, process.current_thread())
            });
        }
        #[cfg(feature = "swap")]
        RiscvException::InstructionPageFault(RETURN_FROM_SWAPPER, _offset) => {
            /* #[cfg(feature = "debug-swap")]
            {
                let pid = crate::arch::process::current_pid();
                let hardware_pid = (riscv::register::satp::read().bits() >> 22) & ((1 << 9) - 1);
                println!("IPF RFS from PID{}, hw{}, offset {:x}", pid.get(), hardware_pid, _offset);
            } */
            // Cleanup after the swapper
            if crate::arch::process::current_pid().get() != xous_kernel::SWAPPER_PID {
                // Not the swapper - illegal branch. Fall through to containment.
            } else {
                let response = Swap::with_mut(|s|
                    // safety: this is safe because on return from swapper, we're in the swapper's memory space.
                    unsafe { s.exit_blocking_call() })
                .unwrap_or_else(xous_kernel::Result::Error);

                #[cfg(feature = "debug-swap-verbose")]
                {
                    // debugging
                    SystemServices::with(|ss| {
                        let hardware_pid = (riscv::register::satp::read().bits() >> 22) & ((1 << 9) - 1);
                        let current = ss.get_process(current_pid()).unwrap();
                        let state = current.state();
                        ArchProcess::with_current(|p| {
                            println!(
                                "Swapper userspace handler returning to PID{}(hw{})-{:?} with result {:?}; tid {}, sepc {:x}\n{:x?}",
                                current.pid.get(),
                                hardware_pid,
                                state,
                                response,
                                p.current_tid(),
                                p.current_thread().sepc,
                                p.current_thread().registers,
                            );
                        });
                    });
                }

                ArchProcess::with_current_mut(|p| {
                    let thread = p.current_thread();
                    #[cfg(feature = "debug-swap-verbose")]
                    println!(
                        "Swapper syscall returning to address {:08x} in pid {}.{}",
                        thread.sepc,
                        p.pid().get(),
                        p.current_tid(),
                    );
                    // this is necessary because ClearMemoryNow diverges on this path instead of
                    // cleaning exiting out of its entry point. Means every thunk out has to check
                    // this special case, even though it's rare...
                    Swap::with_mut(|s| s.clearmem_restore_irq());
                    unsafe { _xous_syscall_return_result(&response, thread, can_rearm()) };
                });
            }
        }

        // Handle faulted instruction pages, because we can now actually have instruction pages that are
        // swapped out.
        #[cfg(feature = "swap")]
        RiscvException::InstructionPageFault(_pc, addr) => {
            #[cfg(all(feature = "debug-print", feature = "print-panics"))]
            println!("IPF swap KERNEL({}): RISC-V fault: {} @ {:08x}, addr {:08x} - ", pid, ex, _pc, addr);
            crate::arch::mem::ensure_page_exists_inner(addr)
                .map(|_new_page| {
                    #[cfg(all(feature = "debug-print", feature = "print-panics"))]
                    println!("IPF Handing page {:08x} to process", _new_page);
                    ArchProcess::with_current_mut(|process| {
                        crate::arch::syscall::resume(current_pid().get() == 1, process.current_thread())
                    });
                })
                .ok(); // If this fails, fall through.
        }

        #[cfg(feature = "gdb-stub")]
        RiscvException::Breakpoint(_address) => {
            let insn_lo = crate::arch::mem::peek_memory(epc as *mut u16).unwrap_or(0xffff);
            let insn_hi = crate::arch::mem::peek_memory((epc + 2) as *mut u16).unwrap_or(0xffff);
            if (insn_lo & 0xffff == 0x9002) || (insn_hi == 0x0010 && insn_lo == 0x0073) {
                // Report that the process has stopped
                let tid = ArchProcess::with_current_mut(|process| process.current_tid());

                // Note that we report the current `epc` here without manipulation --
                // the debugger will unpatch the opcode and re-issue the instruction.
                crate::debug::gdb::report_stop(pid, tid, epc);

                // Pause for debugging, which switches to the parent process
                SystemServices::with_mut(|ss| {
                    ss.pause_process_for_debug(pid).expect("couldn't debug current process");
                    #[cfg(feature = "esp32s31")]
                    crate::platform::esp32s31::uart::early_putc(b'r');
                    crate::syscall::reset_switchto_caller();
                });

                // Don't lock up when debugging ISRs
                finish_isr();

                // Resume the parent process.
                ArchProcess::with_current_mut(|process| {
                    crate::arch::syscall::resume(current_pid().get() == 1, process.current_thread())
                })
            }
        }

        _ => {
            #[cfg(not(any(feature = "precursor", feature = "renode")))]
            println!("!!! Unrecognized exception: {:x?}", ex);
            #[cfg(any(feature = "precursor", feature = "renode"))]
            panic!("!!! Unrecognized exception: {:x?}", ex);
        }
    }

    // This exception is not due to something we're aware of. In this case,
    // determine if there is an exception handler in this particular program
    // and call that handler if so.
    if let Some(args) = generate_exception_args(&ex) {
        if let Some(handler) = SystemServices::with_mut(|ss| ss.begin_exception_handler(pid)) {
            klog!("Exception handler for process exists ({:x?})", handler);
            // If this is the sort of exception that may be able to be handled by
            // the userspace program, generate a list of arguments to pass to
            // the handler.
            // Invoke the handler in userspace and exit this exception handler.
            klog!(
                "At start of exception, current thread was: {}",
                SystemServices::with(|ss| ss.get_process(pid).unwrap().current_thread)
            );
            ArchProcess::with_current_mut(|process| {
                crate::arch::syscall::invoke(
                    process.thread_mut(crate::arch::process::EXCEPTION_TID),
                    current_pid().get() == 1,
                    handler.pc,
                    handler.sp,
                    RETURN_FROM_EXCEPTION_HANDLER,
                    &args,
                );
                crate::arch::syscall::resume(
                    current_pid().get() == 1,
                    process.thread(crate::arch::process::EXCEPTION_TID),
                )
            });
        }
    }

    let is_kernel_failure = sstatus::read().spp() == sstatus::SPP::Supervisor;
    // The exception was not handled. We should terminate the program here.
    // For now, let's halt the whole system instead so that it becomes
    // immediately obvious that we screwed up. On hardware this will trigger
    // a watchdog reset.
    #[cfg(not(any(feature = "precursor", feature = "renode")))]
    println!(
        "{}: CPU Exception on PID {}: {}",
        if is_kernel_failure { "!!! KERNEL FAILURE !!!" } else { "PROGRAM HALT" },
        pid,
        ex
    );
    #[cfg(any(feature = "precursor", feature = "renode"))]
    println!(
        "{}: CPU Exception on PID {}: {}",
        if is_kernel_failure { "!!! KERNEL FAILURE !!!" } else { "PROGRAM HALT" },
        pid,
        ex
    );
    ArchProcess::with_current(|process| {
        println!("Current thread {}:", process.current_tid());
        process.print_current_thread();
    });

    // If this is a failure in the kernel, go into an infinite loop
    // ESP32-S31: do NOT print the page table map here. A process that dies
    // with corrupt page tables (e.g. an L0 whose entries form a cycle or
    // span a bogus region) sends print_map() into a near-endless walk; the
    // kernel wedges inside the console print loop and takes the whole
    // system down with it. The fault PC/registers above suffice.
    #[cfg(not(feature = "esp32s31"))]
    MemoryMapping::current().print_map();
    // ESP32-S31: dump the page-table walk for the faulting address so a
    // killed process's unmapped-page cause is visible without JTAG.
    #[cfg(feature = "esp32s31")]
    {
        let (epc, addr) = match ex {
            RiscvException::StorePageFault(pc, a)
            | RiscvException::LoadPageFault(pc, a)
            | RiscvException::InstructionPageFault(pc, a) => (pc, a),
            _ => (0, 0),
        };
        // RPT owner probe: which PID owns a physical page per the
        // allocator's bookkeeping (non-swap RPT = 1 byte per page:
        // 0 = free, n = owner pid).  Decides double-allocation: the
        // corruption suspects are table pages owned by one PID that
        // carry another subsystem's data.
        let rpt_owner = |pa: usize| -> (usize, u8) {
            if pa == 0 {
                return (0, 255);
            }
            crate::mem::MemoryManager::with(|mm| {
                let (rs, rn) = mm.ram_range();
                let idx = pa.wrapping_sub(rs) / 4096;
                if pa >= rs && idx < rn / 4096 {
                    let o = unsafe { *((mm.rpt_base() + idx) as *const u8) };
                    (idx, o)
                } else {
                    (idx, 254) // outside the pool
                }
            })
        };
        if addr != 0 {
            // Walk through the kernel's own page-table machinery (root
            // self-map + PAGE_TABLE_OFFSET window): works under ANY root,
            // no identity L0s required.
            let satp_bits = riscv::register::satp::read().bits();
            let vpn1 = (addr >> 22) & 0x3ff;
            let root_va = 0xff80_0000usize as *const u32; // PAGE_TABLE_ROOT_OFFSET: current root self-map
            let l1e = unsafe { root_va.add(vpn1).read_volatile() };
            let child_pa = if l1e & 1 != 0 && l1e & 0xE == 0 { ((l1e >> 10) << 12) as usize } else { 0usize };
            match crate::arch::mem::pagetable_entry(addr) {
                Ok(pte) => {
                    let val = unsafe { *pte } as usize;
                    println!(
                        "FAULTWALK va={:08x} pc={:08x} satp={:08x} l1[{}]={:08x} pte={:08x}->{:08x}",
                        addr, epc, satp_bits, vpn1, l1e, pte as usize, val
                    );
                    let leaf_pa = if val & 1 != 0 { (val >> 10) << 12 } else { 0 };
                    let (ci, co) = rpt_owner(child_pa);
                    let (li, lo) = rpt_owner(leaf_pa);
                    println!(
                        "RPTOWN child={:08x} idx={} owner={} | leaf={:08x} idx={} owner={}",
                        child_pa, ci, co, leaf_pa, li, lo
                    );
                }
                Err(e) => {
                    println!(
                        "FAULTWALK va={:08x} pc={:08x} satp={:08x} l1[{}]={:08x} walk_err={:?}",
                        addr, epc, satp_bits, vpn1, l1e, e
                    );
                    let (ci, co) = rpt_owner(child_pa);
                    println!("RPTOWN child={:08x} idx={} owner={}", child_pa, ci, co);
                }
            }
            // S31SCAN: the window-L0 page (child_pa) is RPT-owned by the
            // faulting process yet carries data bytes.  Either something
            // mapped the SAME physical page as data under some VA (double
            // map - kernel bug), or a stray pointer hits it (wild write).
            // Scan every live root for a leaf pointing at it, walking each
            // root through its own self-map (0xff80_0000) and window
            // (0xff40_0000) - the same machinery the kernel uses for
            // activate/map - with satp restored afterwards.
            if child_pa != 0 {
                let mut sats: [usize; 20] = [0; 20];
                let mut n = 0usize;
                SystemServices::with(|ss| {
                    for p in ss.processes.iter() {
                        if !p.free() && n < 20 {
                            sats[n] = p.mapping.satp_bits() as usize;
                            n += 1;
                        }
                    }
                });
                let saved = riscv::register::satp::read().bits() as usize;
                let mut hits = 0usize;
                let mut skip = 0usize;
                for i in 0..n {
                    let sat = sats[i];
                    if sat == 0 {
                        continue;
                    }
                    if sat != saved {
                        unsafe {
                            riscv::register::satp::write(sat as usize);
                            core::arch::asm!("sfence.vma");
                        }
                    }
                    let l1 = 0xff80_0000usize as *const u32;
                    // window table = L1[1021] child: gives per-slot window validity
                    let wtab = (0xff40_0000usize + 1021 * 0x1000) as *const u32;
                    for v1 in 0..1024usize {
                        let e1 = unsafe { *l1.add(v1) };
                        if e1 & 1 == 0 {
                            continue;
                        }
                        if e1 & 0xE != 0 {
                            let base = ((e1 >> 10) << 12) as usize;
                            if base <= child_pa && child_pa < base + 0x40_0000 {
                                println!(
                                    "S31SCAN satp={:08x} L1[{}] superleaf base={:08x} covers {:08x}",
                                    sat, v1, base, child_pa
                                );
                                hits += 1;
                            }
                            continue;
                        }
                        if v1 == 1021 {
                            continue;
                        }
                        if unsafe { *wtab.add(v1) } & 1 == 0 {
                            skip += 1; // no window alias for this slot; can't scan it
                            continue;
                        }
                        let l0 = (0xff40_0000usize + v1 * 0x1000) as *const u32;
                        for v0 in 0..1024usize {
                            let e2 = unsafe { *l0.add(v0) };
                            if e2 & 1 != 0 && ((e2 >> 10) << 12) as usize == child_pa {
                                println!(
                                    "S31SCAN satp={:08x} VA {:08x} leaf -> {:08x} pte={:08x}",
                                    sat,
                                    (v1 << 22) | (v0 << 12),
                                    child_pa,
                                    e2
                                );
                                hits += 1;
                            }
                        }
                    }
                }
                unsafe {
                    riscv::register::satp::write(saved);
                    core::arch::asm!("sfence.vma");
                }
                println!("S31SCAN done target={:08x} roots={} hits={} skipped_slots={}", child_pa, n, hits, skip);
            }
        }
    }
    if is_kernel_failure {
        #[allow(clippy::empty_loop)]
        loop {}
    }

    finish_isr();

    // If it's not a failure in the kernel, terminate or debug the current process.
    SystemServices::with_mut(|ss| {
        #[cfg(feature = "gdb-stub")]
        {
            ss.pause_process_for_debug(pid).expect("couldn't debug current process");
            crate::debug::gdb::report_terminated(pid);
            println!("Program suspended. You may inspect it using gdb.");
        }
        #[cfg(not(feature = "gdb-stub"))]
        println!("Process {:?} terminated", pid);
        #[cfg(not(feature = "gdb-stub"))]
        ss.terminate_process(pid).expect("couldn't terminate current process");
        #[cfg(feature = "esp32s31")]
        crate::platform::esp32s31::uart::early_putc(b'r');
        crate::syscall::reset_switchto_caller();
    });

    // Resume the parent process.
    ArchProcess::with_current_mut(|process| {
        crate::arch::syscall::resume(current_pid().get() == 1, process.current_thread())
    })
}
