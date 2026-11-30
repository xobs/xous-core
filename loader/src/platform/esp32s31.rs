// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xous.io>
// SPDX-License-Identifier: Apache-2.0

//! ESP32-S31 (Korvo-1) loader platform support.
//!
//! Boot flow: the in-package ROM bootloader loads `boot0` from flash offset
//! 0x2000 (esptool `BOOTLOADER_FLASH_OFFSET`); `boot0` brings up the flash
//! cache XIP mapping and jumps to this loader at its VMA. The loader locates
//! the signed Xous image in flash, validates it, installs the resident
//! machine-mode interrupt trampoline, and starts the kernel in Supervisor
//! mode.
//!
//! Flash layout (see also the `esp32s31-flash` xtask verb):
//!   0x00000..0x02000  reserved (flash-encryption, per esptool)
//!   0x02000           boot0 image (ESP image format, built in M1)
//!   0x20000           loader.bin (VMA 0x40020000 in the flash XIP window)
//!   0x200000          xous.img (signed kernel + init bundle)
//!
//! Memory map reference: esp-idf `components/soc/esp32s31/include/soc/soc.h`:
//! - HP SRAM (DIRAM): 0x2F00_0000 .. 0x2F08_0000 (512 KiB)
//! - flash XIP window: 0x4000_0000 (16 MiB on the WROOM-3 N16R16V module)
//! - PSRAM window:     0x5000_0000 (16 MiB octal DDR, in-package; M2)
//!
//! Interrupt model: all external interrupts on the ESP32-S31 are
//! machine-mode-only (CLIC per-interrupt ATTR.MODE is RO, fixed to 2'b11;
//! esp-idf `clic_reg.h`). The Xous kernel runs in S-mode, so this loader
//! leaves a resident M-mode trampoline installed (mtvec) that claims enabled
//! CLIC interrupts and forwards them to the kernel via mip.SSIP plus the
//! XPRIV mailbox page (top 4 KiB of SRAM, excluded from every memory pool):
//!
//!   trampoline: fwd = CLIC_pending & XPRIV.MASK
//!               XPRIV.PENDING |= fwd; CLIC.IE[n] = 0 for claimed n
//!               csrs mip.SSIP; mret
//!   S kernel:   dispatch XPRIV.PENDING & sim; then clear pending bits and
//!               re-arm CLIC.IE for still-unmasked sources.

use utralib::generated::*;

/// Octal PSRAM bring-up (16 MiB in-package part at 0x5000_0000).
pub mod psram;

/// Where the loader runs: base of HP SRAM.
pub const RAM_BASE: usize = 0x2F00_0000;
/// Usable HP SRAM for the loader heap and image staging. The top 96 KiB
/// (0x2F06_A000..0x2F08_0000) is left for the ROM bootloader's own use:
/// ESP-IDF's second-stage loader starts at 0x2F06_CFB0 and ROM data/stack
/// lives above that. The XPRIV mailbox/trampoline stack sits just below, at
/// 0x2F06_A000, outside every memory pool.
pub const RAM_SIZE: usize = 0x0006_A000;
/// Cache-MMU flash XIP base (linear mapping offset 0).
pub const FLASH_BASE: usize = 0x4000_0000;
/// Offset of the signed Xous image within flash.
pub const KERNEL_OFFSET: usize = 0x0020_0000;

/// Xous IRQ numbers == CLIC interrupt ids. Routed peripheral sources live at
/// ids >= 16: esp32s31 clic_reg.h defines CLIC_EXT_INTR_NUM_OFFSET = 16, and
/// the port's esp_cpu_intr.c states "the first 16 lines (0..15) are reserved
/// for software" interrupts. Routing a source into 0-15 cannot work: those
/// cells are not implemented and writes to them are silently dropped - JTAG
/// shows the id-4 cell staying 0 through any write, while the id-16 cell at
/// 0x10801040 resets to 0x1f000000 and reads back 0x1f000100 after a write.
pub mod irq {
    /// First CLIC id usable by a routed peripheral source.
    pub const FIRST_PERIPHERAL: usize = 16;
    /// SYSTIMER TARGET0 - kernel ticktimer alarm (source 33). Routed to its
    /// own CLIC id, matching ESP-IDF; sharing WiFi's id 17 would alias two
    /// unrelated level sources. The ticktimer is currently polled.
    pub const SYSTIMER: usize = 20;
    /// UART0 - console/debug RX (source 9). Routed but not armed: the console
    /// is polled.
    pub const UART0: usize = 18;
    /// LCD_CAM frame boundary (matrix source 13 = ETS_LCD_CAM_INTR_SOURCE).
    pub const LCD_CAM: usize = FIRST_PERIPHERAL;
    /// Wi-Fi MAC FIQ (matrix sources 120 and 122, both mapped to id 17 by ESP-IDF).
    pub const WIFI_FIQ: usize = 17;
}

const WDT_KEY: u32 = 0x50D8_3AA1;
const DR_REG_TIMERG0_BASE: usize = 0x2058_0000;
const TIMG_WDTCONFIG0: usize = DR_REG_TIMERG0_BASE + 0x48;
const TIMG_WDTWPROTECT: usize = DR_REG_TIMERG0_BASE + 0x64;
const DR_REG_RTC_WDT_BASE: usize = 0x2080_1000;
const RTC_WDT_CONFIG0: usize = DR_REG_RTC_WDT_BASE + 0x00;
const RTC_WDT_WPROTECT: usize = DR_REG_RTC_WDT_BASE + 0x18;
/// Super watchdog (SWD) stage: same block, separate enable/disable.
const RTC_WDT_SWD_CONFIG: usize = DR_REG_RTC_WDT_BASE + 0x1c;
const RTC_WDT_SWD_WPROTECT: usize = DR_REG_RTC_WDT_BASE + 0x20;

/// Disable the flashboot protection watchdogs (MWDT0 and RWDT). The ROM
/// enables both during boot; without this they reset the chip ~seconds after
/// handoff. Mirrors esp-idf `bootloader_init.c` / `wdt_hal`.
fn disable_flashboot_wdt() {
    unsafe {
        // MWDT0 (TIMG0)
        core::ptr::write_volatile(TIMG_WDTWPROTECT as *mut u32, WDT_KEY);
        let v = core::ptr::read_volatile(TIMG_WDTCONFIG0 as *const u32);
        core::ptr::write_volatile(TIMG_WDTCONFIG0 as *mut u32, v & !(1 << 14) /* FLASHBOOT_MOD_EN */);
        core::ptr::write_volatile(TIMG_WDTWPROTECT as *mut u32, 0);
        // RWDT (RTC_WDT)
        core::ptr::write_volatile(RTC_WDT_WPROTECT as *mut u32, WDT_KEY);
        let v = core::ptr::read_volatile(RTC_WDT_CONFIG0 as *const u32);
        core::ptr::write_volatile(RTC_WDT_CONFIG0 as *mut u32, v & !(1 << 12) /* FLASHBOOT_MOD_EN */);
        core::ptr::write_volatile(RTC_WDT_WPROTECT as *mut u32, 0);

        // Super watchdog (SWD), a separate stage in the same block that the
        // ROM arms: once the loader stops looking like "active boot code" it
        // fires and resets the chip every few seconds, which cut the kernel
        // off mid-boot.  Disable it outright.
        core::ptr::write_volatile(RTC_WDT_SWD_WPROTECT as *mut u32, WDT_KEY);
        let v = core::ptr::read_volatile(RTC_WDT_SWD_CONFIG as *const u32);
        core::ptr::write_volatile(RTC_WDT_SWD_CONFIG as *mut u32, v | (1 << 30) /* SWD_DISABLE */);
        core::ptr::write_volatile(RTC_WDT_SWD_WPROTECT as *mut u32, 0);
    }
}

/// Route peripheral interrupt sources to Xous CLIC ids and arm the CLIC slots
/// the port actually uses. Called from M-mode before the kernel starts.
///
/// The hazard that made an earlier attempt give up is a configuration failure,
/// not a prohibition: "a pending machine interrupt taken during S-mode
/// execution creates the hardware SIL=0xff sentinel and wedges the core".
/// `esp32s31_clic_local_reset` leaves every slot's CTL (the CLIC level byte) at
/// 0, and with MCLICCFG.NMBITS=1 a level of 0 can never be taken while an
/// all-ones level is exactly that invalid sentinel. So each routed id gets
/// CTL=0x80: one level bit, threshold 0, non-nested.
///
/// IE is armed here (only M-mode may write the CLIC at all - CLIC_INT_ATTR
/// privilege is hardwired 2'b11 and S-mode CLIC accesses take a fault) and
/// stays armed: the trampoline only runs on an M trap, so a handler that
/// cleared IE could never re-arm it and the source would die after its first
/// claim. Duplicate forwards are prevented instead by the one-outstanding
/// guard in the dispatcher. Arming IE cannot storm: a routed source stays
/// silent until its own peripheral enable bit is set (LC_INT_ENA for the LCD).
pub fn route_interrupts() {
    unsafe {
        // Clear first, then route. These two loops used to live inside
        // start_kernel - i.e. after this function ran - which silently erased
        // every route (JTAG: all three matrix words read 0 at runtime). 128
        // CLIC slots (IP/IE/ATTR/CTL) and the 256-word source matrix.
        let clic = (HW_CLIC_BASE + 0x1000) as *mut u32;
        for i in 0..512 {
            core::ptr::write_volatile(clic.add(i), 0);
        }
        let matrix = HW_INTRMATRIX_BASE as *mut u32;
        for i in 0..256 {
            core::ptr::write_volatile(matrix.add(i), 0);
        }
        // Interrupt matrix: one 6-bit MAP field per source at 4*source.
        core::ptr::write_volatile((HW_INTRMATRIX_BASE + 4 * 9) as *mut u32, irq::UART0 as u32);
        core::ptr::write_volatile((HW_INTRMATRIX_BASE + 4 * 33) as *mut u32, irq::SYSTIMER as u32);
        // Map word: bits[5:0] = CLIC id, and that is all the working reference
        // writes (`src 33 map=00000014` -> id 20, `src 35 map=00000012` -> id
        // 18). Its SRC_PASS_IN_S/M_STATUS bitmaps are both 0 while its
        // interrupts deliver, so bits[9:8] are not a delivery gate: writing
        // 1<<8 / 1<<9 only filled those read-only status mirrors (source 13
        // showed up in them) and changed nothing.
        core::ptr::write_volatile((HW_INTRMATRIX_BASE + 4 * 13) as *mut u32, irq::LCD_CAM as u32);
        core::ptr::write_volatile((HW_INTRMATRIX_BASE + 4 * 120) as *mut u32, irq::WIFI_FIQ as u32);
        core::ptr::write_volatile((HW_INTRMATRIX_BASE + 4 * 122) as *mut u32, irq::WIFI_FIQ as u32);
        // CLIC cell: CTL = 0x3f, ATTR = 0xc1 (machine target,
        // positive-edge triggered, non-vectored), IE set, IP clear. This is
        // the exact cell word read back from the working ESP-IDF Wi-Fi boot.
        for id in [irq::LCD_CAM, irq::WIFI_FIQ, irq::UART0, irq::SYSTIMER] {
            let slot = (HW_CLIC_BASE + 0x1000 + 4 * id) as *mut u32;
            slot.write_volatile(0x3fc1_0100);
        }
        // This SoC's MMIO config writes need draining before they can be read
        // back or observed by other masters - the handoff block does the same
        // thing before the kernel runs. Without it, the probe below can read a
        // value that has not landed yet, which is exactly what it appeared to
        // show earlier.
        core::arch::asm!("fence iorw, iorw", options(nomem, nostack));
        // Reset the cross-privilege mailbox.
        core::ptr::write_volatile(HW_XPRIV_BASE as *mut u32, 0); // MASK
        core::ptr::write_volatile((HW_XPRIV_BASE + 4) as *mut u32, 0); // PENDING
        // The handler's trap records have to start empty. It caps its UART
        // traces and its a7/mepc diagnostic against the counters in this range,
        // and HP-SRAM survives a warm reset, so a stale large count from a
        // previous boot silently disables the cap forever (observed: the
        // diagnostic never printed even though 3,200 'P' markers did).
        for off in (0xf00..=0xf44).step_by(4) {
            core::ptr::write_volatile((HW_XPRIV_BASE + off) as *mut u32, 0);
            core::ptr::write_volatile((0x2f06_1000usize + off) as *mut u32, 0);
        }
        // Read the config back over the boot UART. This runs in M-mode before
        // any console exists, and a store that the hardware silently drops is
        // otherwise invisible. Two such failures were found this way: the routes
        // were being erased by a later clear inside start_kernel (JTAG showed
        // all three matrix words at 0 at runtime), and byte stores to a CLIC
        // slot never landed at all. The console UART here is written without
        // checking the TX FIFO, so characters can be lost - JTAG is the
        // authority for these words, the probe is only a hint.
        // 'I' marks entry; u/s/l = matrix words for sources 9 (UART0), 33
        // (SYSTIMER), 13 (LCD_CAM); c/w = the CLIC cell word for the routed id
        // (expect 0x3fc00100: CTL 0x3f, ATTR 0xc0, IE set, IP clear).
        let uart = 0x2038_a000usize as *mut u32;
        core::ptr::write_volatile(uart, 'I' as u32);
        let slot_base = HW_CLIC_BASE + 0x1000 + 4 * irq::LCD_CAM;
        // 'w' is a WORD read of the CLIC slot; 'i'/'t' are BYTE reads of the
        // same slot's INT_IE and INT_CTL lanes (expect 01 and 3f). The CLIC
        // per-interrupt array is defined as byte lanes, so the access width
        // matters: a word read can report 0 while the bytes are set.
        let probes: [(char, usize); 6] = [
            ('u', HW_INTRMATRIX_BASE + 4 * 9),
            ('s', HW_INTRMATRIX_BASE + 4 * 33),
            ('l', HW_INTRMATRIX_BASE + 4 * 13),
            ('w', slot_base),
            ('i', slot_base + 1),
            ('t', slot_base + 3),
        ];
        let mut stash = [0u32; 6];
        for (idx, (tag, addr)) in probes.iter().enumerate() {
            let v = if *tag == 'i' || *tag == 't' {
                core::ptr::read_volatile(*addr as *const u8) as u32
            } else {
                core::ptr::read_volatile(*addr as *const u32)
            };
            stash[idx] = v;
            core::ptr::write_volatile(uart, *tag as u32);
            for shift in (0..8).rev() {
                let d = (v >> (shift * 4)) & 0xf;
                let ch = if d < 10 { b'0' + d as u8 } else { b'a' + d as u8 - 10 };
                core::ptr::write_volatile(uart, ch as u32);
            }
        }
        // Stash the same values for the kernel's early_putc dump (XPRIV page,
        // offsets 0xf10..0xf24; clear of the fault record at 0xf00..0xf0c and
        // the trampoline stack at 0x400..0x800). Direct UART stores here do not
        // check the TX FIFO, so characters are frequently lost; the kernel-side
        // copy is the reliable one.
        for (idx, v) in stash.iter().enumerate() {
            core::ptr::write_volatile(
                (HW_XPRIV_BASE + 0xf10 + idx * 4) as *mut u32,
                *v,
            );
        }
    }
}

core::arch::global_asm!(
    r#"
    .section .text.esp32s31_mtrap, "ax"
    .globl esp32s31_mtrap_entry
    .align 8
esp32s31_mtrap_entry:
    # swap to the M-mode trampoline stack
    csrrw   sp, mscratch, sp
    addi    sp, sp, -128
    sw      ra,  0(sp)
    sw      t0,  4(sp)
    sw      t1,  8(sp)
    sw      t2, 12(sp)
    sw      a0, 16(sp)
    sw      a1, 20(sp)
    sw      a2, 24(sp)
    sw      a3, 28(sp)
    sw      a4, 32(sp)
    sw      a5, 36(sp)
    sw      a6, 40(sp)
    sw      a7, 44(sp)
    sw      t3, 48(sp)
    sw      t4, 52(sp)
    sw      t5, 56(sp)
    sw      t6, 60(sp)

    csrr    a0, mcause
    call    esp32s31_mtrap_dispatch

    lw      ra,  0(sp)
    lw      t0,  4(sp)
    lw      t1,  8(sp)
    lw      t2, 12(sp)
    lw      a0, 16(sp)
    lw      a1, 20(sp)
    lw      a2, 24(sp)
    lw      a3, 28(sp)
    lw      a4, 32(sp)
    lw      a5, 36(sp)
    lw      a6, 40(sp)
    lw      a7, 44(sp)
    lw      t3, 48(sp)
    lw      t4, 52(sp)
    lw      t5, 56(sp)
    lw      t6, 60(sp)
    addi    sp, sp, 128
    csrrw   sp, mscratch, sp
    mret
"#
);

/// Poll-mode UART0 hex dumper for the M trap frame. MMIO only (no PSRAM
/// access) because it runs before translation is known-good.
unsafe fn debug_panic_uart(tag: &str, a: usize, b: usize, c: usize) {
    const UART: *mut u32 = 0x2038a000 as *mut u32;
    for ch in tag.bytes() {
        core::ptr::write_volatile(UART, ch as u32);
    }
    for v in [a, b, c] {
        for shift in (0..8).rev() {
            let d = ((v >> (shift * 4)) & 0xf) as u8;
            let ch = if d < 10 { b'0' + d } else { b'a' + d - 10 };
            core::ptr::write_volatile(UART, ch as u32);
        }
        core::ptr::write_volatile(UART, b' ' as u32);
    }
    core::ptr::write_volatile(UART, 0x0d as u32);
    core::ptr::write_volatile(UART, 0x0a as u32);
}

/// Machine-mode trap dispatcher. Runs on the trampoline stack (mscratch).
/// Only M-external (CLIC) interrupts are expected; anything else indicates a
/// serious problem and is reported over UART0 by the caller of
/// [`install_trampoline`]'s panic path.
#[no_mangle]
pub extern "C" fn esp32s31_mtrap_dispatch(mcause: usize) {
    const MIP_SSIP: usize = 1 << 1;
    // Liveness record for every trampoline entry, over two channels:
    //  - XPRIV+0xf40 (count) and +0xf44 (mcause), JTAG-readable. Weak: this page
    //    is *cached* at runtime (the kernel flips pma_cfg14 to cached), so a
    //    system-bus read can report a stale zero even though the store happened.
    //    (Every earlier "counter = 0" reading has to be discounted for that.)
    //  - UART0's TX FIFO (0x2038a000): uncached MMIO, and the bytes appear in a
    //    console capture, so "MT" + the hex mcause is authoritative. Capped at
    //    the first eight entries so a 46 Hz source cannot flood the console.
    unsafe {
        core::ptr::write_volatile((HW_XPRIV_BASE + 0xf44) as *mut u32, mcause as u32);
        let ctr = (HW_XPRIV_BASE + 0xf40) as *mut u32;
        let n = ctr.read_volatile().wrapping_add(1);
        core::ptr::write_volatile(ctr, n);
        if n <= 8 {
            let uart = 0x2038_a000usize as *mut u32;
            core::ptr::write_volatile(uart, 'M' as u32);
            core::ptr::write_volatile(uart, 'T' as u32);
            for shift in (0..8).rev() {
                let d = ((mcause >> (shift * 4)) & 0xf) as u32;
                let ch = if d < 10 { (b'0' as u32) + d } else { (b'a' as u32) + d - 10 };
                core::ptr::write_volatile(uart, ch);
            }
        }
    }
    if mcause & 0x8000_0000 == 0 {
        // M-mode exception. On the S31 every S-origin exception is hardwired
        // to M-mode, so this is where a kernel fault lands. Dump the trap
        // frame over UART0 (polled) and park - silent wfi made the early
        // handoff impossible to debug.
        let mepc: usize;
        let mtval: usize;
        unsafe {
            core::arch::asm!("csrr {}, mepc", out(reg) mepc);
            core::arch::asm!("csrr {}, mtval", out(reg) mtval);
        }
        unsafe {
            debug_panic_uart("EXC ", mcause, mepc, mtval);
        }
        loop {
            unsafe { core::arch::asm!("wfi") };
        }
    }
    // CLIC trap mode puts the level/privilege in mcause's low bits and the id
    // higher up, so the previous `mcause & 0x3f == 11` gate rejected every
    // CLIC interrupt before it could be forwarded. Bit31 (is-interrupt) is all
    // the dispatcher needs: the scan below identifies the real source by
    // reading IP/IE, which is independent of how mcause encodes the id.
    let mask = unsafe { core::ptr::read_volatile(HW_XPRIV_BASE as *const u32) };
    let pending = unsafe { core::ptr::read_volatile((HW_XPRIV_BASE + 4) as *const u32) };
    let mut fwd = 0u32;
    for id in 0..32 {
        let reg = (HW_CLIC_BASE + 0x1000 + 4 * id) as *mut u32;
        let v = unsafe { core::ptr::read_volatile(reg) };
        if v & 1 == 0 {
            continue; // no pending latch
        }
        if mask & (1 << id) == 0 || pending & (1 << id) != 0 {
            // Either nobody in S-mode owns this source, or an earlier instance
            // is still un-acknowledged. Drop the latch and leave IE as it is:
            // without this, an unowned level-triggered line re-traps M forever
            // (the "interrupt storm" seen when a vector had no owner).
            unsafe { core::ptr::write_volatile(reg, v & !1) };
            continue;
        }
        unsafe { core::ptr::write_volatile(reg, v & !1) }; // clear IP, keep IE
        fwd |= 1 << id;
    }
    if fwd != 0 {
        unsafe {
            let pend = HW_XPRIV_BASE as *mut u32;
            core::ptr::write_volatile(pend, core::ptr::read_volatile(pend) | fwd);
            core::arch::asm!("csrs mip, {}", in(reg) MIP_SSIP);
        }
    }
}


pub fn install_trampoline() {
    unsafe {
        // mtvec is deliberately left where the early blocks put it: 0x2f01c901,
        // the HP-SRAM copy of the handler blob in asm.rs (mode bits 0b01, since
        // mode 0b00 is WARL-rejected). The previous revision repointed mtvec at
        // the XIP copy of the Rust trampoline (0x40020200) and that silently
        // killed interrupt delivery: with MXSTATUS.MM set the vector fetch is
        // translated, and the flash XIP window is not mapped in the phase-2 or
        // process roots, so the trap faulted on the fetch. Hardware vectoring
        // (SHV=1 + `mtvt`) was tried and wedged the machine the same way, so the
        // handler stays in mapped memory and trap-mode only.
        // mscratch must hold the XPRIV base the blob uses instead of a stack.
        core::arch::asm!(
            "li          t0, 0x2f062000",
            "csrw        mscratch, t0",
            "li          t1, 0x00102c00",
            "csrw        0x7e1, t1",
            "li          t1, 0x00001030",
            "csrw        0x7c1, t1",
            "csrw        0x7c5, zero",
            options(nomem, nostack),
        );
        // Interrupt CSR readback, stashed for the kernel's early_putc dump
        // (XPRIV +0xf28..0xf38; route_interrupts owns 0xf10..0xf24, the handler
        // blob owns 0xed0..0xf0c and 0xf40..0xf48). Tags: v = mtvec (is the
        // vector the HP-SRAM blob, and did the mode bits survive WARL?), e = mie
        // (reads 0 on this core - the CSR is not the per-source gate, the CLIC
        // cell is), m = mstatus, p = mip, x = MXSTATUS.
        // Read the interrupt CSRs back and stash them for the kernel's
        // early_putc dump (XPRIV +0xf28..0xf38; route_interrupts owns
        // 0xf10..0xf24). Tags: v = mtvec (did the CLIC mode bits survive the
        // WARL, and is the vector actually ours?), e = mie (MEIE armed?),
        // m = mstatus, p = mip, x = MXSTATUS (is this core in CLIC mode at all?
        // If not, the per-interrupt CLIC array is inert and the slot writes go
        // nowhere - which is what the M-mode slot readback suggested).
        let (mtvec, mie, msts, mip, mxst);
        core::arch::asm!("csrr {}, 0x305", out(reg) mtvec, options(nomem, nostack));
        core::arch::asm!("csrr {}, 0x304", out(reg) mie, options(nomem, nostack));
        core::arch::asm!("csrr {}, 0x300", out(reg) msts, options(nomem, nostack));
        core::arch::asm!("csrr {}, 0x344", out(reg) mip, options(nomem, nostack));
        core::arch::asm!("csrr {}, 0x7c0", out(reg) mxst, options(nomem, nostack));
        let uart = 0x2038_a000usize as *mut u32;
        let csr_probes = [('v', mtvec), ('e', mie), ('m', msts), ('p', mip), ('x', mxst)];
        for (idx, (tag, v)) in csr_probes.iter().enumerate() {
            core::ptr::write_volatile((HW_XPRIV_BASE + 0xf28 + idx * 4) as *mut u32, *v);
            core::ptr::write_volatile(uart, *tag as u32);
            for shift in (0..8).rev() {
                let d = (*v >> (shift * 4)) & 0xf;
                let ch = if d < 10 { b'0' + d as u8 } else { b'a' + d as u8 - 10 };
                core::ptr::write_volatile(uart, ch as u32);
            }
        }
    }
}

extern "C" {
    fn esp32s31_mtrap_entry();
}

/// Early hardware initialization, called from `_start` before anything else.
///
/// M1: the ROM bootloader has already configured the MSPI flash interface
/// (boot0 finishes that job, including the cache XIP mapping this loader
/// executes from) and UART0 (115200 8N1), so this only turns off the
/// flashboot watchdogs that the ROM armed.
///
/// Returns the APB clock frequency in Hz, used for timer scaling elsewhere
/// in the loader (`soc.h` APB_CLK_FREQ).
pub fn early_init() -> u32 {
    disable_flashboot_wdt();
    // ESP32-S31: hart 1 never reaches our entry point - ROM bring-up clocks
    // it and releases its reset, and JTAG shows it spinning a 2-instruction
    // loop in mask ROM at 0x2f80_46b4 (PC unchanged across a 3 s resume gap).
    // The `wfi` park in asm.rs is therefore dead code for hart 1.  Re-assert
    // its global reset and gate both of its clocks so the second core is
    // genuinely disabled: one less live bus master, no ROM spin.
    // HP_SYS_CLKRST_HPCORE1_CTRL0 (base 0x2058_7000 + 0x20):
    //   bit0 = CORE1_CLIC_CLK_EN, bit1 = CORE1_CPU_CLK_EN,
    //   bit2 = CORE1_GLOBAL_RST_EN (1 = held in reset).
    unsafe {
        let core1_ctrl0 = (0x2058_7000usize + 0x20) as *mut u32;
        core1_ctrl0.write_volatile(0b100);
    }
    // CLIC non-nested configuration (vendor esp32s31_clic_local_init):
    // MCLICCFG.NMBITS=1 and the machine threshold 0.  Without this the
    // S-mode traps malfunction and escalate to M-mode even when stvec
    // points at a valid handler.
    // One-shot diagnostic: sample the CLIC window as the ROM left it, BEFORE our
    // local reset wipes it, at the addresses the esp32s31 headers claim hold the
    // per-interrupt cells. If the ROM left anything nonzero here, the array does
    // exist at these offsets and it is our own stores that are being dropped; if
    // it is all zero, the header layout may not match this silicon. Stashed at
    // XPRIV+0xf3c..0xf48 for the kernel's early_putc dump (tags A-D) because the
    // boot UART here drops characters. If a read faults, the M-mode sink records
    // mcause/mepc and the kernel prints that record.
    unsafe {
        let samples = [
            0x1080_1000usize, // CLIC_INT_CTRL_REG(0)
            0x1080_1010,      // CLIC_INT_CTRL_REG(4) - the id this port arms
            0x1080_1030,      // CLIC_INT_CTRL_REG(12)
            0x1080_1100,      // deeper in the array
        ];
        for (idx, addr) in samples.iter().enumerate() {
            core::ptr::write_volatile(
                (0x2f06_a000usize + 0xf3c + idx * 4) as *mut u32,
                core::ptr::read_volatile(*addr as *const u32),
            );
        }
    }
    unsafe {
        // CLIC local reset (vendor esp32s31_clic_local_reset): disconnect
        // every IDF interrupt source in the int matrix, then clear all 128
        // CLIC slots (IP/IE/ATTR/CTL = 0).  A pending machine interrupt
        // taken during S-mode execution creates the hardware SIL=0xff
        // sentinel and wedges the core.
        let matrix = 0x2058_5000usize as *mut u32;
        for i in (0..=0x2a0usize).step_by(4) {
            matrix.add(i / 4).write_volatile(0);
        }
        let clic = 0x1080_1000usize as *mut u8;
        for i in 0..128usize {
            let slot = clic.add(i * 4);
            slot.add(0).write_volatile(0); // IP
            slot.add(1).write_volatile(0); // IE
            slot.add(2).write_volatile(0); // ATTR
            slot.add(3).write_volatile(0); // CTL
        }
        // Match the working ESP-IDF CLIC setup: NMBITS=1, NVBITS=1,
        // non-nested machine interrupts, and the architectural machine
        // threshold at its reset/reference value of 0x1f.
        core::ptr::write_volatile(0x1080_0000usize as *mut u32, 3);
        core::arch::asm!("csrw 0x347, {threshold}", threshold = in(reg) 0x1fu32);
        core::arch::asm!("fence iorw, iorw");
    }

    // PMA entry 15 (the ROM's R+X-only mapping of 0x40000000-0x5fffffff,
    // which includes the PSRAM window) must become RWX **now** - before
    // phase1 writes the RPT through the PSRAM window.  W-denied stores
    // stall the bus.  Keep X so the flash XIP instruction fetch keeps
    // working (an earlier 0x19 value dropped X and hung immediately).
    unsafe {
        core::arch::asm!(
            "li   {val}, 0xc000001d",
            "csrw 0xbcf, {val}",   // pma_cfg15: RWX over flash+PSRAM
            val = in(reg) 0xc000_001du32,
        );
    }
    // XPRIV is shared between S-mode's virtual alias and M-mode's physical
    // alias. Entry 10 overrides the cached HP-SRAM entry 14 for just this
    // 4 KiB page, preventing stale MASK/PENDING values across the aliases.
    unsafe {
        core::arch::asm!(
            "csrw 0xbca, zero",
            "li   {addr}, 0x0bc183ff",
            "csrw 0xbda, {addr}",  // pma_addr10: 0x2f06a000, 4 KiB NAPOT
            "li   {cfg}, 0xc000001d",
            "csrw 0xbca, {cfg}",   // pma_cfg10: UNCACHED RWX
            addr = out(reg) _,
            cfg = out(reg) _,
        );
    }
    // HP peripheral window 0x20000000-0x207FFFFF (8MB): UNCACHED RWX.
    // Without a PMA entry the region falls back to cacheable, so user-mode
    // MMIO reads (USB OTG-HS etc.) return stale D-cache lines while JTAG
    // reads the live registers - the USB driver was debugging ghosts.
    // pmaaddr = (base + size - 4) >> 2 (decoded from the ROM's table:
    // PMA[14] 0x2f000000+256K -> 0x0bc0ffff, PMA[15] 0x40000000+256M ->
    // 0x13ffffff).
    unsafe {
        core::arch::asm!(
            "li   {addr}, 0x081fffff",
            "csrw 0xbdb, {addr}",  // pma_addr11 = end of 0x20000000+8M
            "li   {cfg}, 0xc000001d",
            "csrw 0xbcb, {cfg}",   // pma_cfg11: UNCACHED RWX
            addr = out(reg) _,
            cfg = out(reg) _,
        );
    }
    // LP_PERI_PMS gates every LP peripheral by security mode: TEE is allowed,
    // REE0/REE1/REE2 are denied by default, so the non-TEE CPU reads 0 and
    // writes vanish on all of them while JTAG reads live registers. M-mode has
    // full access, so ungate ALL LP peripherals here (0x0-0x70 = 29 control
    // regs, read+write for all modes) so future LP driver bringup isn't
    // blocked. Not a map - hardware permission config.
    unsafe {
        for off in (0..0x74usize).step_by(4) {
            core::ptr::write_volatile((0x2070_6000usize + off) as *mut u32, 0xff);
        }
    }
    // TRNG block 0x20814000-0x20814FFF (4KB): UNCACHED RWX. The S31 RNG
    // (TRNG_CRC_SYNC_DATA_REG at 0x20814048) returns live entropy via JTAG,
    // but with no PMA entry the region is cacheable and CPU accesses hit a
    // fake/demand-paged page - reads return 0 and the enable writes vanish
    // (JTAG-verified: CONF reads 0 after the CPU wrote it). This made every
    // canvas GID [0,0,0,0]. Uncached access makes reads/writes hit the live
    // registers. pma_addr = (0x20814000 + 0x1000 - 4) >> 2 = 0x082053ff.
    unsafe {
        core::arch::asm!(
            "li   {addr}, 0x082053ff",
            "csrw 0xbdc, {addr}",  // pma_addr12: 0x20814000 + 4KiB range
            "li   {cfg}, 0xc000001d",
            "csrw 0xbcc, {cfg}",   // pma_cfg12: UNCACHED RWX
            addr = out(reg) _,
            cfg = out(reg) _,
        );
    }
    // Verify the TRNG PMA entry landed and compare with the working entries.
    #[cfg(feature = "esp32s31")]
    unsafe {
        let (c12, a12, c11, c7, c2): (u32, u32, u32, u32, u32);
        core::arch::asm!("csrr {0}, 0xbcc", out(reg) c12);
        core::arch::asm!("csrr {0}, 0xbdc", out(reg) a12);
        core::arch::asm!("csrr {0}, 0xbcb", out(reg) c11);
        core::arch::asm!("csrr {0}, 0xbc7", out(reg) c7);
        core::arch::asm!("csrr {0}, 0xbc2", out(reg) c2);
        crate::println!("pma12 cfg={:08x} addr={:08x} | pma11={:08x} pma7={:08x} pma2={:08x}",
            c12, a12, c11, c7, c2);
    }
    // CACHE_L1 cache-sync block 0x2C000000-0x2C000FFF (4KB): UNCACHED RWX.
    // The CPU's D-cache otherwise swallows the MAP/ADDR/SIZE/CTRL stores
    // (they share one 64B line) and the DONE poll reads the stale cached
    // copy - the engine completes but the CPU never sees it, and drivers
    // spin their full guard on every cache_sync (JTAG-verified: CTRL reads
    // back DONE while the CPU polls a stale line).  Uncached accesses make
    // every trigger and poll hit the live registers.
    // pma_addr2 = (0x2C000000 + 0x1000 - 4) >> 2 = 0x0B0003FF (range mode).
    unsafe {
        core::arch::asm!(
            "li   {addr}, 0x0b0003ff",
            "csrw 0xbd2, {addr}",  // pma_addr2: 0x2C000000 + 4KiB range
            "li   {cfg}, 0xc000001d",
            "csrw 0xbc2, {cfg}",   // pma_cfg2: UNCACHED RWX
            addr = out(reg) _,
            cfg = out(reg) _,
        );
    }
    // LCD framebuffer 0x50000000-0x500FFFFF (1 MiB NAPOT): UNCACHED RWX.
    // Lives at the base of the PSRAM window, NOT above the pool: pages
    // above the ROM-mapped 4 MiB pool are void (JTAG reads return the
    // 0addbad0 bus-fill, writes drop silently), while this range is
    // verifiably real PSRAM.  The loader RPT-marks 0x50000000-0x500C0000
    // owner-1 so the demand pager never hands these pages out.  Index 3 is
    // deliberate: PMA[7] (cached, 4 MiB pool) overlaps this range and the
    // T-Head first-match rule gives the lower index priority - an
    // uncached entry at 12+ was shadowed and FB stores lingered in the
    // D-cache where the broken cache-sync engine never flushed them.
    // pma_addr3 = (base>>2) | (size/8 - 1) = 0x14000000 | 0x1ffff.
    unsafe {
        core::arch::asm!(
            "li   {addr}, 0x1401ffff",
            "csrw 0xbd3, {addr}",  // pma_addr3: 0x50000000 + 1MiB NAPOT
            "li   {cfg}, 0xc000001d",
            "csrw 0xbc3, {cfg}",   // pma_cfg3: UNCACHED RWX
            addr = out(reg) _,
            cfg = out(reg) _,
        );
    }
    // ESP32-S31: the entire remainder of the 4 MiB RAM pool
    // (0x5010_0000-0x503f_ffff) is made UNCACHED, entries 4/5/6 - one
    // MiB each, NAPOT.  Page-table child pages are allocated from the
    // demand pager anywhere in this span (observed 0x501e-0x503f), and
    // the HW page walker reads them straight from RAM: every cached
    // PTE write is a coherence hazard that has now produced three
    // distinct corruption families (process-record splats, "page wasn't
    // shared" panics, and dlmalloc heap splats via stale window
    // aliases). Hardware-uncached memory removes the entire class:
    // stores land in RAM immediately, loads see the walker's world.
    // Index < 7 matters (ROM's cached PMA[7] covers the pool; first
    // match wins by lower index, per the PMA[3] lesson above).
    // pma_addr = (base>>2) | (1MiB/8 - 1) = 0x14040000|0x3ffff etc.
    unsafe {
        core::arch::asm!(
            "li   {addr}, 0x1407ffff",
            "csrw 0xbd4, {addr}",  // pma_addr4: 0x50100000 + 1MiB NAPOT
            "li   {cfg}, 0xc000001d",
            "csrw 0xbc4, {cfg}",   // pma_cfg4: UNCACHED RWX
            addr = out(reg) _,
            cfg = out(reg) _,
        );
        core::arch::asm!(
            "li   {addr}, 0x140bffff",
            "csrw 0xbd5, {addr}",  // pma_addr5: 0x50200000 + 1MiB
            "li   {cfg}, 0xc000001d",
            "csrw 0xbc5, {cfg}",   // pma_cfg5: UNCACHED RWX
            addr = out(reg) _,
            cfg = out(reg) _,
        );
        core::arch::asm!(
            "li   {addr}, 0x140fffff",
            "csrw 0xbd6, {addr}",  // pma_addr6: 0x50300000 + 1MiB
            "li   {cfg}, 0xc000001d",
            "csrw 0xbc6, {cfg}",   // pma_cfg6: UNCACHED RWX
            addr = out(reg) _,
            cfg = out(reg) _,
        );
    }
    // ESP32-S31: enable the USB-Serial/JTAG device so the debug port
    // enumerates during normal boot (the ROM only exposes it in download
    // mode, 303a:0020/DFU).  With the USJ clocked and its pad powered,
    // 303a:1001 enumerates and `openocd -f board/esp32s31-builtin.cfg`
    // (espressif fork) can attach - even while the loader/kernel is hung -
    // because the debug unit is independent of the stalled CPU path.
    // Sequence from esp_hal_usb/esp32s31/include/hal/usb_serial_jtag_ll.h:
    //   usb_serial_jtag_ll_enable_bus_clock / _reset_register / _phy_enable_pad
    unsafe {
        let usj_apb = 0x2058_7144usize; // HP_SYS_CLKRST.usb_device_ctrl0
        let cnnt = 0x2035_9034usize;    // CNNT_SYS.hp_usb_device_ctrl
        let usj_conf0 = 0x2039_1018usize;
        let rd = |a: usize| (a as *const u32).read_volatile();
        let wr = |a: usize, v: u32| (a as *mut u32).write_volatile(v);
        // Power the 480M SPLL ("BBPLL") - the source of the USJ 48M clock
        // (clk_ll_bbpll_enable): PMU active + immediate power ties, then the
        // HP_ALIVE_SYS gate.  Defaults give 480M, CNNT divider 10 -> 48M.
        let pmu_ck = 0x2070_401cusize;  // PMU_HP_ACTIVE_HP_CK_POWER
        let pmu_imm = 0x2070_40f4usize; // PMU_IMM_HP_CK_POWER_1
        let alive = 0x2058_9000usize;   // HP_ALIVE_SYS.hp_clk_ctrl
        wr(pmu_ck, rd(pmu_ck) | (1 << 24) | (1 << 28));   // XPD_BBPLL_I2C, XPD_BBPLL
        wr(pmu_imm, rd(pmu_imm) | (1 << 28) | (1 << 24) | (1 << 20)); // XPD_BBPLL, XPD_BBPLL_I2C, GLOBAL_BBPLL_ICG
        wr(alive, rd(alive) | (1 << 30));                 // HP_SPLL_480M_CLK_EN
        for t in 0..1000 {
            core::hint::spin_loop();
            let _ = t;
        }
        wr(usj_apb, rd(usj_apb) | 1);            // reg_usb_device_apb_clk_en
        wr(cnnt, rd(cnnt) | (1 << 30));          // sys_usb_device_48m_clk_en
        wr(cnnt, rd(cnnt) | (1 << 31));          // sys_usb_device_rst_en pulse
        wr(cnnt, rd(cnnt) & !(1 << 31));
        wr(usj_conf0, rd(usj_conf0) | (1 << 14)); // usb_pad_enable
        // Route the USJ to a USB FSLS PHY (LP_SYSTEM.usb_ctrl: bit0 = SW
        // control of the mux, bit1 = phy index).  Without this the USJ is
        // not wired to any pad and never enumerates; the ROM's download
        // mode uses the USB_WRAP device on the other path (303a:0020).
        wr(0x2070_0100usize, 0x3);
    }
    // CACHE_L1_CACHE_ACS_FAIL_CTRL left at the default (0).  An earlier
    // build set 0x1f (fail-check on icache0-3 + dcache) to turn failing
    // PSRAM window accesses into visible faults - but the fail-check mode
    // also appears to drop cache writeback/invalidate results, which is
    // why the RAM never received the loader's writes.  The vendor never
    // touches this register; keep the default.
    match psram::init() {
        Some(size) => {
            crate::println!("PSRAM: {} MiB at 0x50000000", size >> 20);
            // HP-SRAM in-band roundtrip at 0x2f030000 (the kernel copy
            // dest) - run AFTER the PSRAM/cachecfg step to catch it
            // breaking HP-SRAM store delivery.
            unsafe {
                let pa = 0x2f03_0000usize as *mut u32;
                pa.write_volatile(0xC0DE_C0DE);
                let back = pa.read_volatile();
                crate::println!(
                    "hpsram post-init w=c0dec0de r={:08x} ({})",
                    back,
                    if back == 0xC0DE_C0DE { "OK" } else { "FAIL" }
                );
                // Call the ROM's own Cache_WriteBack_Addr (map, addr, size)
                // and print its return code - the authoritative delivery.
                let wback: unsafe extern "C" fn(u32, u32, u32) -> i32 =
                    core::mem::transmute(0x2F80_05F0usize);
                for (sz, label) in [(0x40u32, "64B"), (0x1000u32, "4KB"), (0x30000u32, "192KB")] {
                    let rc = wback(0x10, 0x2f03_0000, sz);
                    crate::println!("rom wback {} rc={}", label, rc);
                }
                // Also try the PSRAM-side address (0x50308000) both ways
                for (a, sz, label) in [(0x5030_8000u32, 0x40u32, "psram-64B"), (0x5030_8000u32, 0x30000u32, "psram-192KB")] {
                    let rc = wback(0x10, a, sz);
                    crate::println!("rom wback {} rc={}", label, rc);
                }
                // And Cache_WriteBack_All
                let wall: unsafe extern "C" fn(u32) -> i32 = core::mem::transmute(0x2F80_0600usize);
                if true {
                    // locate Cache_WriteBack_All from the rom ld if the
                    // hard-coded address is wrong this just prints rc
                    let rc = wall(0x10);
                    crate::println!("rom writeback-all rc={}", rc);
                }
            }
            // MSPI1 command-path roundtrip self-test: the staged page tables
            // and the hardware walker both depend on this path landing data
            // in the part.  Verify it immediately after init.
            {
                use psram::{read_stage_words, write_stage_words};
                let marker: [u32; 4] = [0xAB12_CD34, 0x0BAD_C0DE, 0x1234_5678, 0x9ABC_DEF0];
                write_stage_words(0x007f_f000, &marker);
                let mut back = [0u32; 4];
                read_stage_words(0x007f_f000, &mut back);
                crate::println!(
                    "mspi1 roundtrip w={:08x} r={:08x} {:?}",
                    marker[0],
                    back[0],
                    back
                );
                // Variant: cached window store + a per-line cache-controller
                // writeback, then read the part back over MSPI1.
                unsafe {
                    let dst = 0x507f_f000usize; // window address of the same part offset
                    for (i, w) in marker.iter().enumerate() {
                        ((dst + i * 4) as *mut u32).write_volatile(*w);
                    }
                    let cc = 0x2c00_0000usize;
                    (cc as *mut u32).write_volatile(0x10); // MAP_DCACHE
                    (cc as *mut u32).add(0xa4 / 4).write_volatile(0x507f_f000 as u32);
                    // +0xa8 is SIZE, not end (OpenSBI esp32s31.c): the old
                    // 0x507ff100 here spanned a nonsense range.  With the
                    // correct SIZE the operation actually runs - and this
                    // PSRAM-window variant can leave the busy bit stuck, so
                    // BOTH polls are bounded: a wedge here must not hang the
                    // boot (it did, on first try).
                    (cc as *mut u32).add(0xa8 / 4).write_volatile(0x100 as u32);
                    for _ in 0..2 {
                        (cc as *mut u32).add(0x9c / 4).write_volatile(0x4);
                        for _ in 0..200_000 {
                            if (cc as *const u32).add(0x9c / 4).read_volatile() & 0x10 == 0 {
                                break;
                            }
                        }
                    }
                    let mut back2 = [0u32; 4];
                    read_stage_words(0x007f_f000, &mut back2);
                    crate::println!("wback+mspi1 r={:08x} {:?}", back2[0], back2);
                }
                // Variant 3: MSPI1 write -> invalidate the window line ->
                // window read = the part's true content as the CPU sees it.
                unsafe {
                    use psram::write_stage_words;
                    write_stage_words(0x007f_e000, &marker);
                    type FnCacheInvalidate = unsafe extern "C" fn(u32, u32);
                    let inv: FnCacheInvalidate = core::mem::transmute(0x2F80_05E8usize);
                    inv(0x507f_e000, 0x507f_e010);
                    let mut back3 = [0u32; 4];
                    for (i, slot) in back3.iter_mut().enumerate() {
                        *slot = ((0x507f_e000 + i * 4) as *const u32).read_volatile();
                    }
                    crate::println!("mspi1w+inv+winr {:08x} {:?}", back3[0], back3);
                }
            }
        }
        None => {
            // The signed image's XArg declares this window as main RAM
            // (16 MiB of PSRAM at 0x5000_0000; "psram" matches the image
            // creator's "sram" region filter), so the loader cannot stage the
            // kernel or any process without it.  Halt loudly instead of
            // faulting silently part-way through staging.
            crate::println!("FATAL: PSRAM bring-up failed; this image needs it as main RAM");
            loop {
                core::hint::spin_loop();
            }
        }
    }
    40_000_000
}
