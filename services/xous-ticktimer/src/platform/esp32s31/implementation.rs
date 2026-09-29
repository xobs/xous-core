// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xobs.io>
// SPDX-License-Identifier: Apache-2.0
//
//! ESP32-S31 (Korvo-1) ticktimer platform, built on the SYSTIMER peripheral.
//!
//! Hardware facts (esp-idf esp32s31 headers, verified against register
//! headers, not yet bench-verified):
//!   * SYSTIMER base 0x2039_9000, 52-bit UNIT0 counter.
//!   * Counter clock: XTAL 40 MHz through a fixed 2.5 divider = 16 MHz
//!     (SYSTIMER_LL_FIXED_DIVIDER in systimer_ll.h).
//!   * The peripheral is held in reset and clock-gated out of CHIP_PU:
//!     HP_SYS_CLKRST.SYSTIMER_CTRL0 (0x2058_7120) must set APB_CLK_EN and
//!     CLK_EN (SRC_SEL = 0 selects XTAL, RST_EN = 0, FORCE_NORST = 1).
//!   * Alarm path: comparator 0 against UNIT0. CONF.TARGET0_WORK_EN arms the
//!     comparator, INT_ENA.TARGET0 gates the interrupt, INT_CLR.TARGET0 is
//!     write-1-to-clear. SYSTIMER_LL_ALARM_MISS_COMPENSATE means a target in
//!     the past fires immediately, so LATENCY_SLACK_MS stays 0.
//!   * Interrupt: source 33 (ETS_SYSTIMER_TARGET0_INTR_SOURCE). The loader's
//!     interrupt matrix routes it to CLIC id 20 (loader/src/platform/esp32s31.rs
//!     `irq::SYSTIMER`), which is the number the kernel IRQ pipeline and
//!     claim_interrupt() speak.

const TICKS_PER_MS: u64 = 16_000;
/// Xous IRQ number for the SYSTIMER comparator 0 interrupt: CLIC id 20,
/// routed from ETS source 33 by the loader.
pub const TICKTIMER_IRQ: usize = 20;

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::collections::BTreeMap;

#[cfg(feature = "susres")]
use susres::{RegManager, RegOrField, SuspendResume};
use utralib::generated::*;
use xous::definitions::MessageSender;

use crate::TimeoutExpiry;
use crate::TimerRequest;

/// Latency slack may be necessary for hardware implementations that can't handle
/// events that happened in the past. The ESP32-S31 systimer fires immediately
/// for targets in the past (SYSTIMER_LL_ALARM_MISS_COMPENSATE), so no slack is
/// needed.
const LATENCY_SLACK_MS: i64 = 0;

pub struct XousTickTimer {
    csr: utralib::CSR<u32>,
    #[cfg(feature = "susres")]
    ticktimer_sr_manager: RegManager<{ utra::systimer::SYSTIMER_NUMREGS }>,
    current_response: Option<TimerRequest>,
}

/// Connection ID to the ticktimer server, for use in interrupt contexts.
static TICKTIMER_CONNECTION: AtomicU32 = AtomicU32::new(0);

/// The Message ID of the last message we responded to
static LAST_RESPONDER: AtomicUsize = AtomicUsize::new(0);

/// This is incremented every time the ticktimer IRQ fires. It's used to
/// determine how many events were missed during processing of new
/// ticktimer events.
static TICKTIMER_SEQUENCE_NUMBER: AtomicUsize = AtomicUsize::new(0);

/// Response captured by the IRQ, replied to by the RecalculateSleep handler
/// in process context.  Doing ReturnScalar from the IRQ handler wedges the
/// esp32s31 kernel (its IRQ-context syscall plumbing traps into
/// _start_trap_rust and panic-loops), so the IRQ only stashes + notifies.
/// Packed: (kind << 40) | (data << 8) | sender-as-usize is too wide; use
/// three atomics instead.
static PENDING_SENDER: AtomicUsize = AtomicUsize::new(0);
static PENDING_KIND: AtomicUsize = AtomicUsize::new(0);
static PENDING_DATA: AtomicUsize = AtomicUsize::new(0);
static PENDING_VALID: AtomicUsize = AtomicUsize::new(0);

/// Drain a response stashed by schedule_response().  Returns (sender, kind, data).
pub fn take_pending_response() -> Option<(MessageSender, usize, usize)> {
    if PENDING_VALID.swap(0, Ordering::SeqCst) != 0 {
        let sender = MessageSender::from_usize(PENDING_SENDER.load(Ordering::SeqCst));
        // Record in process context so duplicate completion detection sees
        // the same responder as the RecalculateSleep bookkeeping.
        LAST_RESPONDER.store(sender.to_usize(), Ordering::SeqCst);
        Some((
            sender,
            PENDING_KIND.load(Ordering::SeqCst),
            PENDING_DATA.load(Ordering::SeqCst),
        ))
    } else {
        None
    }
}

/// True while a wakeup response is armed and its IRQ notification has not
/// been drained. The main loop uses this to avoid losing a racing self-message.
pub fn response_pending() -> bool {
    PENDING_VALID.load(Ordering::SeqCst) != 0
}

fn handle_irq(_irq_no: usize, arg: *mut usize) {
    let xtt: &mut XousTickTimer = unsafe { &mut *(arg as *mut XousTickTimer) };
    xtt.csr.wfo(utra::systimer::INT_ENA_TARGET0, 0);
    xtt.csr.rmwf(utra::systimer::CONF_TARGET0_WORK_EN, 0);
    xtt.csr.wfo(utra::systimer::INT_CLR_TARGET0, 1);
    TICKTIMER_SEQUENCE_NUMBER.fetch_add(1, Ordering::Relaxed);

    let Some(response) = xtt.current_response.take() else {
        PENDING_VALID.store(0, Ordering::SeqCst);
        return;
    };
    if PENDING_VALID.load(Ordering::SeqCst) == 0 {
        return;
    }

    // Returning the sleeper's scalar from IRQ context wedges this kernel.
    // Notify the ordinary server loop instead; it drains PENDING_* and sends
    // the reply in process context before recalculating the next alarm.
    use num_traits::ToPrimitive;
    xous::try_send_message(
        TICKTIMER_CONNECTION.load(Ordering::Relaxed),
        xous::Message::Scalar(xous::ScalarMessage {
            id: crate::api::Opcode::RecalculateSleep.to_usize().unwrap(),
            arg1: response.sender.to_usize(),
            arg2: response.kind as usize,
            arg3: response.data,
            arg4: 0,
        }),
    )
    .ok();
}


impl XousTickTimer {
    pub fn new(_connection: xous::CID) -> XousTickTimer {
        // Release the SYSTIMER from reset and clock it from XTAL.
        // Pin VA == PA: with virt=None the kernel hands out an anonymous
        // demand-paged VA that aliases the same hardware through a CACHED
        // mapping - writes reach the registers, but RMW reads return stale
        // zeros, which is what kept clobbering CONF (CLK_EN/UNIT0_WORK_EN
        // cleared, counter frozen ~15 ms in, sleep_ms never waking).
        let clkrst = xous::syscall::map_memory(
            xous::MemoryAddress::new(utra::hp_sys_clkrst::HW_HP_SYS_CLKRST_BASE),
            xous::MemoryAddress::new(utra::hp_sys_clkrst::HW_HP_SYS_CLKRST_BASE),
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map HP_SYS_CLKRST range");
        let mut clkrst_csr = CSR::new(clkrst.as_mut_ptr() as *mut u32);
        // APB_CLK_EN | FORCE_NORST | CLK_EN (bits 0, 2, 4), SRC_SEL = 0
        // (XTAL), RST_EN = 0.
        clkrst_csr.wo(utra::hp_sys_clkrst::SYSTIMER_CTRL0, 0x15);

        let csr = xous::syscall::map_memory(
            xous::MemoryAddress::new(utra::systimer::HW_SYSTIMER_BASE),
            xous::MemoryAddress::new(utra::systimer::HW_SYSTIMER_BASE),
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map SYSTIMER CSR range");
        #[cfg(feature = "susres")]
        let ticktimer_sr_manager = RegManager::new(csr.as_mut_ptr() as *mut u32);

        let mut xtt = XousTickTimer {
            csr: CSR::new(csr.as_mut_ptr() as *mut u32),
            #[cfg(feature = "susres")]
            ticktimer_sr_manager,
            current_response: None,
        };

        // Gate the register clock on and make sure UNIT0 is running.
        // Single wo(): wfo() would zero the other CONF bits (see handle_irq).
        xtt.csr.wo(utra::systimer::CONF, 0xC000_0000);
        // Comparator 0 watches UNIT0 in one-shot mode.
        xtt.csr.wfo(utra::systimer::TARGET0_CONF_TIMER_UNIT_SEL, 0);
        xtt.csr.wfo(utra::systimer::TARGET0_CONF_PERIOD_MODE, 0);

        TICKTIMER_CONNECTION.store(_connection.into(), Ordering::Relaxed);

        xtt
    }

    pub fn last_response(&self) -> MessageSender {
        MessageSender::from_usize(LAST_RESPONDER.load(Ordering::Relaxed))
    }

    /// Return the number of times the ticktimer IRQ has fired.
    ///
    /// # Safety
    ///
    /// This function is safe to call only if interrupts are disabled. Otherwise,
    /// the value may change during processing.
    pub unsafe fn sequence_number() -> usize { TICKTIMER_SEQUENCE_NUMBER.load(Ordering::Relaxed) }

    pub fn init(&mut self) {
        xous::claim_interrupt(TICKTIMER_IRQ, handle_irq, self as *mut XousTickTimer as *mut usize)
            .expect("couldn't claim SYSTIMER IRQ");
    }

    pub fn reset(&mut self) {
        // Load UNIT0 with zero and restart it. The counter runs free the
        // rest of the time; this is only called once at startup.
        self.csr.wfo(utra::systimer::INT_CLR_TARGET0, 1);
        self.csr.wo(utra::systimer::UNIT0_LOAD_HI, 0);
        self.csr.wo(utra::systimer::UNIT0_LOAD_LO, 0);
        // SYSTIMER_UNIT0_LOAD_REG (0x5c): strobe UNIT0 load. There is no SVD
        // entry for it; the offset is stable per systimer_reg.h.
        unsafe {
            core::ptr::write_volatile(
                (utra::systimer::HW_SYSTIMER_BASE as *mut u32).add(0x5c / 4),
                1,
            )
        };
        // Comparator off; CLK_EN + UNIT0_WORK_EN on (single wo() - wfo()
        // would zero the other bits, and did: every wfo(CONF_TARGET0_...)
        // in this file cleared CLK_EN/UNIT0_WORK_EN, freezing the counter
        // ~15 ms in and silently breaking sleep_ms() system-wide).
        self.csr.wo(utra::systimer::CONF, 0xC000_0000);
    }

    /// Latch the 52-bit counter and return it. Uses raw pointers because the
    /// snapshot strobe is a write but this takes `&self` (matching the bao1x
    /// platform signature used by the common main loop).
    pub fn raw_ticktime(&self) -> u64 {
        let base = utra::systimer::HW_SYSTIMER_BASE as *mut u32;
        unsafe {
            // Snapshot the counter: the high word must be read before the low
            // word per the datasheet read sequence.
            core::ptr::write_volatile(base.add(0x4 / 4), 1 << 30); // UNIT0_OP.UPDATE
            while core::ptr::read_volatile(base.add(0x4 / 4)) & (1 << 29) == 0 {} // VALUE_VALID
            let hi = core::ptr::read_volatile(base.add(0x40 / 4)) as u64;
            let lo = core::ptr::read_volatile(base.add(0x44 / 4)) as u64;
            (hi << 32) | lo
        }
    }

    pub fn elapsed_ms(&self) -> u64 { self.raw_ticktime() / TICKS_PER_MS }

    pub fn stop_interrupt(&mut self) -> Option<TimerRequest> {
        self.csr.rmwf(utra::systimer::CONF_TARGET0_WORK_EN, 0);
        self.csr.wfo(utra::systimer::INT_ENA_TARGET0, 0);

        // Now that the interrupt is disabled, we can see if the interrupt handler has a current response.
        // If it exists, then that means that an interrupt did NOT fire, and an existing interrupt
        // is in place.
        if let Some(sr) = self.current_response.take() {
            // The pending wakeup is cancelled; do not answer a sleeper whose
            // sleep was removed before its IRQ notification was drained.
            PENDING_VALID.store(0, Ordering::SeqCst);
            #[cfg(feature = "debug-print")]
            {
                log::info!(
                    "Stopping currently-running timer sr.msec: {}  elapsed_ms: {}",
                    sr.msec,
                    self.elapsed_ms()
                );
            }
            Some(sr)
        } else {
            None
        }
    }

    pub fn schedule_response(&mut self, request: TimerRequest) {
        let irq_target_ms = request.msec.to_i64().wrapping_add(LATENCY_SLACK_MS);
        let irq_target_ticks = (irq_target_ms.max(0) as u64).wrapping_mul(TICKS_PER_MS);
        println!(
            "TT: sched sender={:x} kind={} ms={} now_ms={}",
            request.sender.to_usize(),
            request.kind as u8,
            irq_target_ms,
            self.elapsed_ms()
        );

        // Disable the timer interrupt
        assert!(self.csr.rf(utra::systimer::CONF_TARGET0_WORK_EN) == 0);
        self.csr.rmwf(utra::systimer::CONF_TARGET0_WORK_EN, 0);

        // Stash for the normal server loop: after the IRQ sends
        // RecalculateSleep, the loop answers the sleeper in process context.
        PENDING_SENDER.store(request.sender.to_usize(), Ordering::SeqCst);
        PENDING_KIND.store(request.kind as usize, Ordering::SeqCst);
        PENDING_DATA.store(request.data, Ordering::SeqCst);
        PENDING_VALID.store(1, Ordering::SeqCst);
        // Save a copy of the current sleep request
        self.current_response = Some(request);

        // Set the new target time
        self.csr.wo(utra::systimer::TARGET0_HI, (irq_target_ticks >> 32) as u32);
        self.csr.wo(utra::systimer::TARGET0_LO, irq_target_ticks as u32);
        self.csr.wfo(utra::systimer::COMP0_LOAD_LOAD, 1);

        // Clear the previous match and arm both the comparator and its IRQ.
        self.csr.wfo(utra::systimer::INT_CLR_TARGET0, 1);
        self.csr.wfo(utra::systimer::INT_ENA_TARGET0, 1);
        self.csr.rmwf(utra::systimer::CONF_TARGET0_WORK_EN, 1);
    }

    pub fn suspend(&mut self) {
        log::trace!("suspending");
        #[cfg(feature = "susres")]
        self.ticktimer_sr_manager.suspend();
    }

    pub fn resume(&mut self) {
        #[cfg(feature = "susres")]
        self.ticktimer_sr_manager.resume();
        log::trace!("resumed");
    }

    pub(crate) fn stop_sleep(
        &mut self,
        sleep_heap: &mut BTreeMap<TimeoutExpiry, TimerRequest>,
    ) -> usize {
        if let Some(sr) = self.stop_interrupt() {
            // Because the currently-running timer may be removed multiple times, we
            // can only insert it into the sleep heap if the sender has not already
            // been responded to.
            if sr.sender.to_usize() != self.last_response().to_usize() {
                #[cfg(feature = "debug-print")]
                {
                    log::info!(
                        "Stopping existing sleep and adding to sleep_heap (sender: {:x?})",
                        sr.sender
                    );
                }
                sleep_heap.insert(sr.msec, sr);
            } else {
                #[cfg(feature = "debug-print")]
                {
                    log::info!("Not adding to sleep heap because we already responded to this sender");
                }
            }
        } else {
            #[cfg(feature = "debug-print")]
            {
                log::info!("There was no existing sleep() request");
            }
        }
        TICKTIMER_SEQUENCE_NUMBER.load(Ordering::Relaxed)
    }

    pub(crate) fn start_sleep(
        &mut self,
        sleep_heap: &mut BTreeMap<TimeoutExpiry, TimerRequest>, // min-heap with Reverse
    ) {
        // If there are items in the sleep heap, take the next item that will expire.
        if let Some((_msec, next_response)) = sleep_heap.pop_first() {
            #[cfg(feature = "debug-print")]
            log::info!(
                "scheduling a response at {} to {} (heap: {:?})",
                next_response.msec,
                next_response.sender,
                sleep_heap
            );

            self.schedule_response(next_response);
        } else {
            #[cfg(feature = "debug-print")]
            log::info!("not scheduling a response since the sleep heap is empty ({:?})", sleep_heap);
        }
    }

    /// Recalculate sleep without starting and stopping the sleep timer.
    ///
    /// # Safety
    ///
    /// This must be called with the sleep timer already stopped
    pub(crate) unsafe fn recalculate_sleep_offline(
        &mut self,
        sleep_heap: &mut BTreeMap<TimeoutExpiry, TimerRequest>,
        new: Option<TimerRequest>,
    ) {
        log::trace!("Elapsed: {}", self.elapsed_ms());

        // If we have a new sleep request, add it to the heap.
        if let Some(mut request) = new {
            #[cfg(feature = "debug-print")]
            log::info!("New sleep request was: {:?}", request);

            // Ensure that each timeout only exists once inside the tree
            request.msec += self.elapsed_ms() as i64;
            while sleep_heap.contains_key(&request.msec) {
                request.msec += 1;
            }

            #[cfg(feature = "debug-print")]
            log::info!("Modified, the request was: {:?}", request);
            assert!(
                sleep_heap.insert(request.msec, request).is_none(),
                "Existing sleep_heap entry would be overwritten"
            );
        } else {
            #[cfg(feature = "debug-print")]
            log::info!("No new sleep request");
        }
    }

    /// Recalculate the sleep timer, optionally adding a new Request to the list of available
    /// sleep events. This involves stopping the timer, recalculating the newest item, then
    /// restarting the timer.
    ///
    /// Note that interrupts are always enabled, which is why we must stop the timer prior to
    /// reordering the list.
    pub(crate) fn recalculate_sleep(
        &mut self,
        sleep_heap: &mut BTreeMap<TimeoutExpiry, TimerRequest>,
        new: Option<TimerRequest>,
    ) {
        self.stop_sleep(sleep_heap);
        unsafe { self.recalculate_sleep_offline(sleep_heap, new) }
        self.start_sleep(sleep_heap);
    }
}
