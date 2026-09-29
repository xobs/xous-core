// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xous.io>
// SPDX-License-Identifier: Apache-2.0

//! ESP32-S31 kernel randomness — M0 placeholder.
//!
//! The ESP32-S31 has a hardware TRNG (datasheet 4.1.5.10), but its register
//! block is not yet in the utralib SVD; the real driver lands in M1.
//!
//! SECURITY: this placeholder is *not* cryptographically sound. It exists
//! only to satisfy the kernel's SID-generation and TRNG plumbing at boot.
//! Do not enable security features (root-keys, PDDB production mode) on this
//! target until the TRNG driver replaces this.

/// One-time initialization hook required by the platform contract. The
/// xorshift state self-seeds from the SYSTIMER counter on first use, so
/// there is nothing to do until the TRNG driver replaces this (see header).
pub fn init() {}

/// Return a 32-bit "random" value.
///
/// Temporary implementation: xorshift seeded from the SYSTIMER UNIT0 counter
/// (MMIO at 0x2039_9040, inside the APB identity window so it is reachable
/// from S-mode without extra mappings). The RISC-V `mcycle` CSR is machine-only
/// on this SoC - reading it from S-mode takes an illegal-instruction trap
/// (observed: scause 0x10000002, mtval 0x2573 = `csrr a0, mcycle`), which
/// parked the boot.
pub fn get_u32() -> u32 {
    use core::sync::atomic::{AtomicU32, Ordering};
    static STATE: AtomicU32 = AtomicU32::new(0);

    let mut x = STATE.load(Ordering::Relaxed);
    if x == 0 {
        // Use the kernel-installed shared alias; callers run under process
        // roots that do not contain a physical peripheral identity map.
        let systimer_lo = unsafe { core::ptr::read_volatile((super::SYSTIMER_VMEM + 0x44) as *const u32) };
        let systimer_hi = unsafe { core::ptr::read_volatile((super::SYSTIMER_VMEM + 0x40) as *const u32) };
        // avoid a zero seed
        x = systimer_lo ^ systimer_hi.rotate_left(16) ^ 0xACE0_BACE;
    }
    // xorshift32
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    STATE.store(x, Ordering::Relaxed);
    x
}
