use core::arch::asm;

use crate::platform;
// Assembly stubs for entering into the loader, and exiting it.

// Note: inline constants are not yet stable in Rust: https://github.com/rust-lang/rust/pull/104087
#[cfg(not(feature = "reset-debug"))]
#[link_section = ".text.init"]
#[export_name = "_start"]
pub extern "C" fn _start(_kernel_args: usize, loader_sig: usize) {
    #[cfg(any(feature = "precursor", feature = "renode"))]
    let _kernel_args = _kernel_args;
    #[cfg(any(feature = "bao1x", feature = "esp32s31"))]
    let _kernel_args = platform::FLASH_BASE + platform::KERNEL_OFFSET;

    unsafe {
        // ESP32-S31 safety net.  Historically both harts reached this entry
        // (doubled console output, LockedHeap::init hang).  Measured now
        // (JTAG): hart 1 stays in mask ROM at 0x2f80_46b4 and never gets
        // here; early_init() disables its clocks/reset outright.  Keep the
        // park in case the boot path ever hands both harts to us again.
        #[cfg(feature = "esp32s31")]
        asm!(
            "csrr    t0, mhartid",
            "beqz    t0, 3f",
            "1:",
            "wfi",
            "j       1b",
            "3:",
            // Zero .bss.  This loader's entry is hand-written (not riscv-rt's),
            // so nothing else does bss initialisation, and the ESP32-S31 ROM
            // does not clear SRAM for us.  Skipping it leaves every static with
            // a nonzero initialiser garbage - including the heap lock, whose
            // "held" state then spins forever.
            "la      t0, _sbss",
            "la      t1, _ebss",
            "2:",
            "bgeu    t0, t1, 4f",
            "sw      zero, 0(t0)",
            "addi    t0, t0, 4",
            "j       2b",
            "4:",
            options(nostack),
        );
    }
    unsafe {
        #[rustfmt::skip]
        asm! (
            // Place the stack pointer at the end of RAM
            "mv          sp, {ram_top}",
            // subtract four from sp to make room for a DMA "gutter"
            "addi        sp, sp, -4",
            ram_top = in(reg) (platform::RAM_BASE + platform::RAM_SIZE),
        );
    }
    unsafe {
        #[rustfmt::skip]
        asm! (
            // continue on boot
            "li          t0, 0xffffffff",
            "csrw        mideleg, t0",
            "li          t0, 0xfdff",
            "csrw        medeleg, t0",

            // decorate our stack area with a canary pattern
            "li          t1, 0xACE0BACE",
            "mv          t0, {stack_limit}",
            "mv          t2, {ram_top}",
        "100:", // fillstack
            "sw          t1, 0(t0)",
            "addi        t0, t0, 4",
            "bltu        t0, t2, 100b",

            // Install the machine-mode handler blob staged by the loader's
            // esp32s31 handoff block at 0x2f01c900 (it forwards a delivered
            // CLIC interrupt through the XPRIV mailbox + mip.SSIP, and records
            // plus skips the hardwired-M S-origin access faults). The S31 CLIC
            // only implements CLIC trap mode, so the mode bits must be 1 or the
            // write is WARL-rejected. mscratch carries the XPRIV page base the
            // blob addresses its save/record slots through - it uses no stack,
            // so it has to be set before the first trap can be taken.
            "li          t0, 0x2f062000",
            "csrw        mscratch, t0",
            // mtvec's base is masked to 4 KiB, so the effective vector table is
            // the page holding the address, not the address itself. main.rs
            // stages 48 jump slots at the 4 KiB-aligned page 0x2f01d000 and
            // repoints mtvec there once they exist; until then an early trap
            // lands on a zero slot (an illegal instruction) rather than on
            // page-table data, which is what the previous 0x2f01c901 value made
            // the core fetch and execute.
            "li          t0, 0x2f01d003",
            "csrw        mtvec, t0",

            // this forces a0/a1 to be "used" and thus not allocated for other parameters passed in
            "mv          a0, {kernel_args}",
            "mv          a1, {loader_sig}",
            // Start Rust
            "j   rust_entry",

            kernel_args = in(reg) _kernel_args,
            loader_sig = in(reg) loader_sig,
            ram_top = in(reg) (platform::RAM_BASE + platform::RAM_SIZE),
            // On Precursor - 0x40FFE01C: currently allowed stack extent - 8k - (7 words). 7 words are for kernel backup args - see bootloader in betrusted-soc
            stack_limit = in(reg) (platform::RAM_BASE + platform::RAM_SIZE - 8192 + 7 * core::mem::size_of::<usize>()),
            options(noreturn)
        );
    }
}

// This is code for debugging RV32 core reset on the bao1x target.
#[cfg(feature = "reset-debug")]
#[link_section = ".text.init"]
#[export_name = "_start"]
pub extern "C" fn _start(_kernel_args: usize, loader_sig: usize) {
    #[cfg(any(feature = "precursor", feature = "renode"))]
    let _kernel_args = _kernel_args;
    #[cfg(any(feature = "bao1x"))]
    let _kernel_args = platform::FLASH_BASE + platform::KERNEL_OFFSET;
    unsafe {
        #[rustfmt::skip]
        asm! (
            /*
            "li          t0, 0x40040000",
            "li          t1, 0x7f7f",
            "sw          t1, 0x14(t0)",
            "sw          t1, 0x18(t0)",
            "li          t1, 0x3f7f",
            "sw          t1, 0x1c(t0)",
            "li          t1, 0x1f3f",
            "sw          t1, 0x20(t0)",
            "li          t1, 0x0f1f",
            "sw          t1, 0x24(t0)",
            "li          t1, 0xFF",
            "sw          t1, 0x60(t0)",
            "sw          t1, 0x64(t0)",
            "sw          t1, 0x68(t0)",
            "sw          t1, 0x6c(t0)",
            "li          t2, 0x32",
            "sw          t2, 0x2c(t0)",
            */

            // GPIO twiddle
            /*
            "li          t0, 0x5012f000",
            "li          t1, 0x5550",
            "sw          t1, 0x8(t0)", // AFSEL
            "li          t2, 0x1803",
            "sw          t2, 0x14c(t0)", // OESEL
            "sw          x0, 0x134(t0)", // DAT
            "sw          t2, 0x134(t0)", // DAT
            "sw          x0, 0x134(t0)", // DAT
            "sw          t2, 0x134(t0)", // DAT
            "sw          x0, 0x134(t0)", // DAT
            "sw          t2, 0x134(t0)", // DAT
            */

            "add         x1, x0, x0",
            "li          x2, 0xF000",
            "20:",
            "addi        x1, x1, 1",
            "bne         x1, x2, 20b",

            /*
            // this, surprisingly, seems to have some effect..?
            // twiddle duart
            "li          t0, 0x40042000",
            "li          t1, 24",
            "sw          t1, 0xc(t0)",
            "li          t1, 0x1",
            "sw          x0, 0x4(t0)",
            "sw          t1, 0x4(t0)",
            "li          t1, 0x5A",
            "sw          t1, 0x0(t0)",
            */

            // ema adjust
            /*
            "li          t0, 0x40014000",
            "li          t1, 0x3",
            "sw          t1, 0xC(t0)",
            "sw          t1, 0x10(t0)",
            "sw          t1, 0x14(t0)",
            */

            // the RAM clearing code does not have an effect
            /*
            // clear ifram
            "li          t0, 0x50000000",
            "li          t1, 0x50040000",
            "30:",
            "sw          x0, 0(t0)",
            "addi        t0, t0, 4",
            "bltu        t0, t1, 30b",
            // clear main ram
            "li          t0, 0x61000000",
            "li          t1, 0x61200000",
            "20:",
            "sw          x0, 0(t0)",
            "addi        t0, t0, 4",
            "bltu        t0, t1, 20b",

            ".word       0x500f",
            */

            "li          t0, 0xffffffff",
            "csrw        mideleg, t0",
            "csrw        medeleg, t0",

            // decorate our stack area with a canary pattern
            /*
            "li          t1, 0xACE0BACE",
            "mv          t0, {stack_limit}",
            "mv          t2, {ram_top}",
        "100:", // fillstack
            "sw          t1, 0(t0)",
            "addi        t0, t0, 4",
            "bltu        t0, t2, 100b",
            */

            // Place the stack pointer at the end of RAM
            // "mv          sp, {ram_top}",
            "li          sp, 0x61200000",
            // subtract four from sp to make room for a DMA "gutter"
            "addi        sp, sp, -4",

            // Keep mtvec=0x2f01d003 and mtvt=0x2f01d040 installed by the
            // loader. The former 0x2f01c901 write aliased to the page-table
            // page at 0x2f01c000, so every runtime trap fetched PTE data.
            "li          t1, 0x000f0002",
            "csrs        mie, t1",
            "csrs        mstatus, 0x8",

            // this forces a0/a1 to be "used" and thus not allocated for other parameters passed in
            // "mv          a0, {kernel_args}",
            "li          a0, 0x60040000",
            "mv          a1, {loader_sig}",
            // Start Rust
            "j   rust_entry",

            // kernel_args = in(reg) _kernel_args,
            loader_sig = in(reg) loader_sig,
            // ram_top = in(reg) (platform::RAM_BASE + platform::RAM_SIZE),
            // On Precursor - 0x40FFE01C: currently allowed stack extent - 8k - (7 words). 7 words are for kernel backup args - see bootloader in betrusted-soc
            // stack_limit = in(reg) (platform::RAM_BASE + platform::RAM_SIZE - 8192 + 7 * core::mem::size_of::<usize>()),
            options(noreturn)
        );
    }
}

#[link_section = ".text.init"]
#[export_name = "abort"]
/// S31: this is the M-mode mtvec handler, and the S31 hardwires S-origin
/// faults to M-mode regardless of medeleg.  Instead of hanging, redirect:
/// print 'P' once (to the boot0 UART), skip the faulting instruction
/// (mepc += 4) and mret back so the kernel keeps running through accesses
/// the silicon fences during early boot.
pub extern "C" fn abort() -> ! {
    #[cfg(not(feature = "bao1x"))]
    unsafe {
        #[rustfmt::skip]
        asm!(
            "300:", // abort
            "li   t0, 0x2038a000",
            "li   t1, 'P'",
            "sw   t1, 0(t0)",
            "csrr t1, mepc",
            "addi t1, t1, 4",
            "csrw mepc, t1",
            "mret",
            "301:", // if mret faults, spin
            "j 301b",
            options(noreturn)
        );
    }
    #[cfg(feature = "bao1x")]
    unsafe {
        use utralib::generated::*;
        let uart = utra::duart::HW_DUART_BASE as *mut u32;

        while uart.add(utra::duart::SFR_SR.offset()).read_volatile() != 0 {}
        uart.add(utra::duart::SFR_TXD.offset()).write_volatile(0xa as u32);
        while uart.add(utra::duart::SFR_SR.offset()).read_volatile() != 0 {}
        uart.add(utra::duart::SFR_TXD.offset()).write_volatile(0xd as u32);
        while uart.add(utra::duart::SFR_SR.offset()).read_volatile() != 0 {}
        uart.add(utra::duart::SFR_TXD.offset()).write_volatile('0' as char as u32);
        while uart.add(utra::duart::SFR_SR.offset()).read_volatile() != 0 {}
        uart.add(utra::duart::SFR_TXD.offset()).write_volatile('x' as char as u32);
        let sc = riscv::register::scause::read();
        for &byte in sc.bits().to_be_bytes().iter() {
            let d = byte >> 4;
            let nyb = d & 0xF;
            let c = if nyb < 10 { nyb + 0x30 } else { nyb + 0x61 - 10 };
            while uart.add(utra::duart::SFR_SR.offset()).read_volatile() != 0 {}
            uart.add(utra::duart::SFR_TXD.offset()).write_volatile(c as u32);
            let d = byte & 0xF;
            let nyb = d & 0xF;
            let c = if nyb < 10 { nyb + 0x30 } else { nyb + 0x61 - 10 };
            while uart.add(utra::duart::SFR_SR.offset()).read_volatile() != 0 {}
            uart.add(utra::duart::SFR_TXD.offset()).write_volatile(c as u32);
        }
        while uart.add(utra::duart::SFR_SR.offset()).read_volatile() != 0 {}
        uart.add(utra::duart::SFR_TXD.offset()).write_volatile(0xa as u32);
        while uart.add(utra::duart::SFR_SR.offset()).read_volatile() != 0 {}
        uart.add(utra::duart::SFR_TXD.offset()).write_volatile(0xd as u32);

        loop {}
    }
}

#[inline(never)]
#[export_name = "start_kernel"]
pub extern "C" fn start_kernel(
    args: usize,
    ss: usize,
    rpt: usize,
    xpt: usize,
    satp: usize,
    entrypoint: usize,
    stack: usize,
    debug_resume: usize,
) -> ! {
    unsafe {
        #[rustfmt::skip]
        asm! (
            "mv          a0, {args}",
            "mv          a1, {ss}",
            "mv          a2, {rpt}",
            "mv          a3, {xpt}",
            // ESP32-S31: do NOT delegate the M-mode CLIC sources to S. OpenSBI
            // keeps mideleg=0 across the initial mret so a hardwired-M CLIC
            // source cannot create the cross-privilege SIL=0xff sentinel that
            // wedges the core on the M->S transition. Bit 1 is the exception,
            // and it is required: the M handler forwards a delivered peripheral
            // interrupt by raising mip.SSIP, and sip.SSIE is armed in
            // kernel/src/arch/riscv/asm.S (sie = 0x202). With mideleg[1] = 0
            // that notification stays an M-mode software interrupt, never
            // reaches the S-mode dispatcher, and - since only S clears it -
            // storms M forever.
            "li          t0, 0x2",
            "csrw        mideleg, t0",      // delegate SSIP only
            // The handler blob reaches its mailbox and record slots through a
            // base held in mscratch: it deliberately uses no stack, because
            // stack/mscratch setup cannot be assumed during the early window.
            "li          t0, 0x2f062000",
            "csrw        mscratch, t0",
            "li          t0, 0xfdff",      // medeleg (esp32s31_early_init)
            "csrw        medeleg, t0",

            // Set up PMP exactly like ~/simple/src/stage-1 (proven S-boot):
            // ZERO all four config words first - the ROM boots four TOR
            // entries whose windows silently deny S-mode every address
            // outside them - then one full-space NAPOT RWX entry.  The L
            // bit matches stage-1; addr[31:30] are unimplemented WARL, so
            // 0x3FFFFFFF selects the maximum coverage.
            "csrw        pmpcfg1, zero",
            "csrw        pmpcfg2, zero",
            "csrw        pmpcfg3, zero",
            "li          t0, 0x3FFFFFFF",
            "csrw        pmpaddr0, t0",
            "li          t0, 0x0000009F",  // L | A=NAPOT | R|W|X
            "csrw        pmpcfg0, t0",

            // ESP32-S31: PMA7 NAPOT cached-XIP aperture so S-mode can fetch
            // from the flash XIP window (OpenSBI esp32s31_pma_init).
            // PROBE: PMA7 disabled - PSRAM accesses take the default
            // (uncached) attribute so window writes bypass the cache write
            // path entirely.  Slow, but tells us whether the stall is in the
            // cache's write path.
            "csrwi       0xbc7, 0",        // PMACFG7 = off
            "csrwi       0xbd7, 0",        // PMAADDR7 = off
            "fence       iorw, iorw",

            // (CPU_APM region/filter setup is done in the loader in Rust, in
            //  M-mode just before this hand-off; see main.rs. Nothing to do
            //  here but order it before the transition.)
            "fence       iorw, iorw",

            // (mepc + satp are configured just before mret, below)

            // mret to S-mode: MPP=S(01), MPIE=0, SPIE=1 (0x820).
            // SPIE=1 so SIE=1 on entry (OpenSBI final_init sets SPIE).
            "li          t0, 0x00000820",
            "csrw        mstatus, t0",

            // Set up stack
            "mv          sp, {stack}",
            
            // Save satp and entrypoint for the S-mode entry below (same asm
            // block, so the compiler cannot clobber them)
            "mv          a4, {satp}",
            "mv          a5, {entrypoint}",
            // Kernel contract (asm.S): a7 carries the resume/boot flags; a
            // stale a7 with bit1 set sends the kernel down the silent resume
            // path instead of coldboot.
            "mv          a7, {debug_resume}",

            // ESP32-S31 CLIC: stvec must point into memory the KERNEL ROOT
            // maps.  esp32s31_mtrap_entry lives in the flash XIP window
            // (L1[0x100] is NOT in the phase2 root), so a trap with
            // stvec=0x40020103 re-faults on the vector fetch and the core
            // wedges in a silent loop at 0x40020100 - every S-fault this
            // handoff took was eaten that way.  The S-mode dump/redirect
            // handler at 0x2f01c800 sits in the HP-SRAM identity mapping
            // (root L1[188] -> ident L0), the same pages the diag handler
            // and stub already live in.  CLIC mode 1 (direct).
            "li          t0, 0x50358001", // S-diag relocated to PSRAM (S-side HP fetch faults)
            "csrw        0x105, t0",        // stvec = S handler | CLIC-direct
            
            // NOTE: the CLIC slot + INTMTX clears that used to sit here (and
            // the mintthresh = 0x3f mask that followed them) are GONE. They ran
            // inside start_kernel, i.e. AFTER platform::route_interrupts() had
            // programmed the matrix routes and armed the CLIC slot, so every
            // route was erased just before the kernel started and no peripheral
            // interrupt could ever reach S-mode - JTAG proof: 0x20585024
            // (source 9 -> UART0), 0x20585084 (source 33 -> SYSTIMER) and
            // 0x20585034 (source 13 -> LCD_CAM) all read 0 at runtime. The clear
            // now happens at the top of route_interrupts(), immediately before
            // the routes are written, so ordering cannot regress.
            //
            // The SIL=0xff sentinel warning that justified the mask is real but
            // was aimed at the wrong thing: it is raised by a source that is
            // armed with an invalid CTL level (esp32s31_clic_local_reset leaves
            // every CTL at 0), not by interrupts per se. route_interrupts now
            // programs exactly one level bit per routed id, and the dispatcher
            // drops latches for any source S-mode has not claimed.
            "li          t0, 0x10800000",   // MCLICCFG
            "lw          t1, 0(t0)",
            "li          t2, 0xffffff9f",   // ~(3<<5)
            "and         t1, t1, t2",
            "ori         t1, t1, 0x20",     // NMBITS = 1
            "sw          t1, 0(t0)",
            "li          t0, 0",
            "csrw        0x347, t0",        // mintthresh = 0: take level >= 1
            "csrw        0x147, zero",      // sintthresh = 0
            "li          t0, 1",
            "csrw        0x7f2, t0",        // MEXSTATUS = 1
            // ESP32-S31: enter the kernel WITH translation, satp = the
            // phase2 root + ASID = pid 1 ({satp} = 0x8042f01c).  The bare
            // experiment is retired: the kernel's current_pid() decodes
            // `satp.asid()` and panics on asid 0 (kernel/src/arch/
            // riscv/mod.rs:41), so the loader's tables must be active at
            // entry.  Every historical I-fetch blocker has since been
            // fixed (PMA cfg 0xE grants S, ROM PMA 4-6 cleared, tables
            // delivered RAM-direct under early uncached PMA14 + cc
            // writeback with correct SIZE), so the walker should now
            // complete; if it faults the diag handler T-dumps mepc.
            // stvec must point into mapped HP-SRAM (flash XIP is not in
            // the phase2 root).
            // TRANSLATED entry, ASID stripped (the proven 12.20.5
            // configuration): the kernel needs 0xff801000 (thread
            // contexts + its own page tables) mapped from the very first
            // SystemServices touch - bare mode can't provide it (PMA
            // hole) and the kernel faulted there right after 'C'
            // (T10000007 ... ff801004).  Every era where translation
            // worked used an ASID-free satp (0x8002f01e / 0x80050360);
            // every failing test wrote satp WITH ASID bits (0x80450322)
            // - so mask ASID off here.  current_pid no longer reads the
            // hardware ASID (AtomicU32), so pid bookkeeping is unaffected.
            "li          t0, 0x50358001", // S-diag relocated to PSRAM (S-side HP fetch faults)
            "csrw        0x105, t0",        // stvec = S handler | CLIC-direct
            "mv          t1, {satp}",
            "li          t2, 0x803FFFFF",
            "and         t1, t1, t2",       // MODE|PPN only (strip ASID)
            "csrw        satp, t1",
            "sfence.vma",
            // NOTE: do NOT touch MXSTATUS (0x7c0) here or anywhere else -
            // see the note above the 'M' marker: M-mode writes cannot set
            // bit1 (the MMU-enable) and a full-value csrw CLEARS the ROM's
            // value, wedging every subsequent I-walk.

            // Direct handoff: skip the PTE-format probe below.  Its leaf
            // gaps (UART leaf without W, only L0[0] of the HP-SRAM page,
            // no L1[0x140] for the variant stores) fault 24x under MPRV
            // and the diag park then never reaches the mret - verified on
            // the console: b/t print, then 24 T-dumps, then silence.
            // satp stays at {kernel tables} and MPRV stays 0, which is
            // exactly what the handoff needs.
            "j          9f",

            // ---- MMU PTE-format probe v3 (MPRV, MPP=S, medeleg=0) ----
            // S31 takes precise page faults but rejects standard-Sv32 leaf
            // encodings; try 8 candidate leaf words in one boot.  Marker
            // stores run under MPRV, so the probe root also identity-maps
            // the UART page and the HP-SRAM scratch page.
            "csrw        0x302, zero",
            "li          t2, 0x50360000",           // probe root
            "li          t4, 0x140D8401",           // L1[0x1c0] -> L0 0x50361000
            "sw          t4, 0x700(t2)",
            "li          t4, 0x140D8C01",           // L1[0x0bc] -> L0 0x50363000
            "sw          t4, 0x2f0(t2)",
            "li          t4, 0x140D9001",           // L1[0x080] -> L0 0x50364000
            "sw          t4, 0x200(t2)",
            "li          t3, 0x50363000",
            "li          t4, 0x0BC000CB",           // 0x2f000000 identity RW
            "sw          t4, 0(t3)",
            "li          t3, 0x50364000",
            "li          t4, 0x080E28CB",           // UART 0x2038a000 identity RW
            "li          t2, 0x50364e28",
            "sw          t4, 0(t2)",
            "li          t3, 0x50361000",           // leaf slot for 0x70000000
            "li          t4, 0x50362000",
            "li          t5, 0xA5A51234",
            "sw          t5, 0(t4)",                // pattern (M-mode store)
            "li          t0, 0x2038a000",
            "li          t1, 'b'",                  // tables built (bare)
            "sw          t1, 0(t0)",
            "li          t4, 0x80050360",
            "csrw        satp, t4",
            "sfence.vma",
            "li          t0, 0x2038a000",
            "li          t1, 't'",                  // satp+tlb flush done
            "sw          t1, 0(t0)",
            "li          t4, 0x20000",
            "csrs        mstatus, t4",              // MPRV=1 (MPP=S)
            "li          t6, 0x2038a000",
            "li          t1, 'm'",                  // MPRV on
            "sw          t1, 0(t6)",
            "li          t0, 0x2f01c034",           // identity-page self-test
            "li          t1, 0x5A",
            "sw          t1, 0(t0)",
            "li          t0, 0x2038a008",           // readback via UART-adjacent? no: read stash
            "lw          t1, 0(t0)",
            "li          t0, 0x2f01c038",
            "sw          t1, 0(t0)",
            "li          t1, 'i'",
            "sw          t1, 0(t6)",
            "li          t0, '0'",
            "sw          t0, 0(t6)",                // variant marker
            "li          t0, 0x140D88CB",          // std V|R|W|A|D
            "sw          t0, 0(t3)",
            "sfence.vma",
            "li          t0, 0x70000000",
            "lw          t1, 0(t0)",                // TEST LOAD
            "li          t0, 0x2f01c030",
            "sw          t1, 0(t0)",
            "li          t0, 's'",
            "sw          t0, 0(t6)",
            "li          t0, '1'",
            "sw          t0, 0(t6)",                // variant marker
            "li          t0, 0x140D88DB",          // plus U
            "sw          t0, 0(t3)",
            "sfence.vma",
            "li          t0, 0x70000000",
            "lw          t1, 0(t0)",                // TEST LOAD
            "li          t0, 0x2f01c030",
            "sw          t1, 0(t0)",
            "li          t0, 's'",
            "sw          t0, 0(t6)",
            "li          t0, '2'",
            "sw          t0, 0(t6)",                // variant marker
            "li          t0, 0x140D880B",          // V|R|W no A/D
            "sw          t0, 0(t3)",
            "sfence.vma",
            "li          t0, 0x70000000",
            "lw          t1, 0(t0)",                // TEST LOAD
            "li          t0, 0x2f01c030",
            "sw          t1, 0(t0)",
            "li          t0, 's'",
            "sw          t0, 0(t6)",
            "li          t0, '3'",
            "sw          t0, 0(t6)",                // variant marker
            "li          t0, 0x140D88CF",          // V|R|W|X|A|D
            "sw          t0, 0(t3)",
            "sfence.vma",
            "li          t0, 0x70000000",
            "lw          t1, 0(t0)",                // TEST LOAD
            "li          t0, 0x2f01c030",
            "sw          t1, 0(t0)",
            "li          t0, 's'",
            "sw          t0, 0(t6)",
            "li          t0, '4'",
            "sw          t0, 0(t6)",                // variant marker
            "li          t0, 0x141588CB",          // attr bit17
            "sw          t0, 0(t3)",
            "sfence.vma",
            "li          t0, 0x70000000",
            "lw          t1, 0(t0)",                // TEST LOAD
            "li          t0, 0x2f01c030",
            "sw          t1, 0(t0)",
            "li          t0, 's'",
            "sw          t0, 0(t6)",
            "li          t0, '5'",
            "sw          t0, 0(t6)",                // variant marker
            "li          t0, 0x540D88CB",          // bit30 set
            "sw          t0, 0(t3)",
            "sfence.vma",
            "li          t0, 0x70000000",
            "lw          t1, 0(t0)",                // TEST LOAD
            "li          t0, 0x2f01c030",
            "sw          t1, 0(t0)",
            "li          t0, 's'",
            "sw          t0, 0(t6)",
            "li          t0, '6'",
            "sw          t0, 0(t6)",                // variant marker
            "li          t0, 0x503620CB",          // PPN<<12 form
            "sw          t0, 0(t3)",
            "sfence.vma",
            "li          t0, 0x70000000",
            "lw          t1, 0(t0)",                // TEST LOAD
            "li          t0, 0x2f01c030",
            "sw          t1, 0(t0)",
            "li          t0, 's'",
            "sw          t0, 0(t6)",
            "li          t0, '7'",
            "sw          t0, 0(t6)",                // variant marker
            "li          t0, 0x140D88CB",          // retry std
            "sw          t0, 0(t3)",
            "sfence.vma",
            "li          t0, 0x70000000",
            "lw          t1, 0(t0)",                // TEST LOAD
            "li          t0, 0x2f01c030",
            "sw          t1, 0(t0)",
            "li          t0, 's'",
            "sw          t0, 0(t6)",
            "li          t4, 0x20000",
            "csrc        mstatus, t4",              // MPRV off
            "csrw        satp, zero",               // stay BARE afterwards
            "sfence.vma",
            "li          t0, 'e'",
            "sw          t0, 0(t6)",
            "csrw        mepc, {entrypoint}",
            "9:",

            // PMA: the ROM marks 0x40000000-0x5fffffff (flash+PSRAM window,
            // entry 15) R+X only, so PSRAM writes trap.  Restore/reprogram
            // entry 7 = NAPOT RWX over the 64 MB PSRAM window (OpenSBI
            // s31_pma_init / U-Boot s31_spl_pma_psram_rwx: cfg 0xC000001D =
            // A-NAPOT(0xC<<28) | R(bit4) | W(bit3) | X(bit2) | EN(bit0);
            // NOTE bit2 is X, not "cacheable" - an earlier 0x19 (RW, no X)
            // here stripped execute permission from HP-SRAM and broke the
            // kernel fetch), and restore PMA14 (HP-SRAM) to the boot0 RWX
            // value.
            // Entry 15 (flash+PSRAM window) is R+X only from the ROM -
            // W-denied for EVERY privilege, which stalled even M-mode PSRAM
            // writes (the phase1 RPT bzero).  Add W while KEEPING X (an
            // earlier 0x19 attempt dropped X and hung the XIP fetch): the
            // window becomes RWX for all modes.
            "li          t0, 0xe000001d",
            "csrw        0xbcf, t0",        // pma_cfg15 (flash+PSRAM): RWX cached
            // 0xe000001d (vendor esp32s31.c: "cached-PSRAM aperture") -
            // bits[31:30]=11 = CACHEABLE.  With 0xc the region is
            // uncached: stores never make dirty lines (the cc writeback is
            // a no-op) and a MMU-on translated INSTRUCTION fetch cannot
            // fill the I-cache -> instruction access fault.  This is the
            // root cause of the entire PSRAM write-path mystery.
            // pma_addr14: the HP-SRAM NAPOT (base 0x2f000000, 512 KiB):
            // (0x2f000000 >> 2) | (512K/8 - 1) = 0x0BC00000 | 0x0FFFF.
            // boot0 leaves pma_addr14 = 0 (an 8-byte region at 0x0) - the
            // whole HP-SRAM then sits OUTSIDE every PMA entry and its
            // stores take the never-flushed default attribute.  Write the
            // address first, then enable the config.
            "csrw        0xbce, zero",
            "li          t0, 0x0bc0ffff",
            "csrw        0xbde, t0",        // pma_addr14 (0xbd0+14): HP-SRAM NAPOT
            // stage-1 recipe: clear the ROM's leftover PMA entries 4-6
            // first (their TOR windows shadow the loader's entries for
            // some address classes) - ~/simple opens the S world with
            // exactly cfg4/5/6 = 0 before programming entry 7.
            "csrw        0xbc4, zero",
            "csrw        0xbc5, zero",
            "csrw        0xbc6, zero",
            "li          t0, 0xe000001d",
            "csrw        0xbce, t0",        // pma_cfg14 (HP-SRAM): RWX - the
            // stage-1/OpenSBI proven value (0xe), NOT the old 0xc.  cfg[29]
            // distinguishes them and 0xc drops S-world traffic: with 0xc the
            // kernel's S-mode UART stores vanished without a fault (the boot
            // printed MWH then nothing - no N/S/kec).  Delivery of phase2's
            // table writes (done under the early uncached cfg14=0xc in
            // boot_sequence) is already RAM-direct; runtime fetch/store now
            // uses the proven cached attribute.
            // Read the PMA CSRs back (WARL check) and stash them at
            // 0x2f01c010 for JTAG inspection: cfg14, addr14, cfg7, addr7.
            "li          t1, 0x2f01c010",
            "csrr        t0, 0xbce",
            "sw          t0, 0(t1)",
            "csrr        t0, 0xbde",
            "sw          t0, 4(t1)",
            "csrr        t0, 0xbc7",
            "sw          t0, 8(t1)",
            "csrr        t0, 0xbd7",
            "sw          t0, 12(t1)",
            "li          t0, 0x1401ffff",
            "csrw        0xbd7, t0",        // pma_addr7: PSRAM 4MB NAPOT
            // (0x50000000-0x50400000 = kernel pool only; was the 64MB
            // NAPOT 0x147fffff, but its lower index shadowed the
            // framebuffer's uncached PMA[12] - first-match wins, and the
            // cached attribute made CPU FB stores linger in the D-cache
            // where the broken cc engine never flushed them)
            // PMA8: the peripheral region 0x20000000-0x2fffffff (256MB
            // NAPOT, RWX uncached) - the kernel's UART MMIO at PA
            // 0x2038a000 lives here; uncovered regions fault on access.
            "li          t0, 0x09ffffff",
            "csrw        0xbd8, t0",        // pma_addr8: peripherals 256MB
            "li          t0, 0xe000001d",
            "csrw        0xbc8, t0",        // pma_cfg8: RWX - stage-1's proven
            // 0xe (was 0xc: S-world stores to the UART at 0x2038a000 were
            // silently dropped, so no kernel markers reached the console)
            // PSRAM = CACHED (0xe): kernel data/stack stores are
            // cache-resident (the unified L1), which works; the uncached
            // write path drops them.
            "li          t0, 0xe000001d",
            "csrw        0xbc7, t0",        // pma_cfg7 (PSRAM): RWX cached

            // PMA5: CACHE_L1 sync block 0x2C000000-0x2DFFFFFF (2MB NAPOT,
            // RWX, same 0xe attr as the other peripheral/MMIO regions -
            // S-mode cached-path accesses work there, uncached 0xc drops
            // them on this stepping).  The D-cache is writeback and the
            // DMA engines read memory directly, so any CPU-written DMA
            // buffer (framebuffer, descriptors, USB scratch) needs an
            // explicit clean via CACHE_SYNC_*; without a PMA entry the
            // 0x2C000000 window faults on access.
            "li          t0, 0x0b03ffff",
            "csrw        0xbd5, t0",        // pma_addr5: CACHE_L1 2MB NAPOT
            "li          t0, 0xe000001d",
            "csrw        0xbc5, t0",        // pma_cfg5

            // PMA4: CLIC 0x10800000-0x10bfffff (4MB NAPOT, RW uncached).
            // irq.rs::clic_set_ie reads/writes HW_CLIC_BASE+0x1000+4*id from
            // S-mode; the window is covered by neither PMA7/8/14 nor the
            // ROM's PMA15, and uncovered regions fault on access (observed:
            // scause 0x10000005/7 at VA 0x10801004 on the first
            // ClaimInterrupt, even with the root[66] page-table identity
            // present - the PMA is the outer gate).
            "li          t0, 0x0427ffff",
            "csrw        0xbd4, t0",        // pma_addr4: CLIC 4MB NAPOT
            "li          t0, 0xe000001d",
            "csrw        0xbc4, t0",        // pma_cfg4: RWX (same proven attr
            // as PMA8; the M-mode trampoline reads/writes CLIC registers here)

            // MXSTATUS (0x7c0): DO NOT WRITE IT FROM THE LOADER.
            // The ROM hands the core up with bit1 = the real MMU-enable
            // for this stepping (ROM default 0xc0008002).  The loader's
            // old `csrw 0x7c0, 1` CLEARED bit1, and M-mode cannot set it
            // again (WARL: csrw/csrs of bit1 from M reads back without
            // it; only debug-module writes latch) - so every translated
            // I-walk faulted (scause 0x1000000c/0x0800000c) no matter the
            // table layout.  JTAG proof: fetches advance under ANY
            // debug-written mxstatus value, while the M-mode-written
            // 0xc0000001 stays wedged.  bit0 (MAEE = T-Head extended PTE
            // format) must stay 0 for our standard Sv32 PTEs anyway.
            // 'M' marker kept for console continuity.
            "li          t0, 0x2038a000",
            "li          t1, 'M'",
            "sw          t1, 0(t0)",
            "li          t1, 1",
            // Vendor esp32s31_early_init also sets MEXSTATUS (0x7f2)=1 -
            // the S31's second extended-status CSR; without it S-mode
            // instruction translation is incomplete.
            "csrw        0x7f2, t1",        // MEXSTATUS = 1 (vendor init)
            // mintthresh = 0: take CLIC interrupts whose CTL level is >= 1
            // (route_interrupts programs exactly one level bit per routed id).
            // This used to be 0x3f - "mask ALL machine interrupts" - because
            // enabling them appeared to corrupt kernel state ("couldn't reserve
            // stack: ShareViolation" on 50% of boots). The real cause was never
            // the interrupts: install_trampoline wrote mtvec with mode bits 00,
            // which CLIC rejects, so mtvec stayed on the fault sink at
            // 0x2f01c900 and every interrupt skipped an arbitrary instruction in
            // the interrupted S-mode code; the entry stub also failed to save
            // t3-t6 around its Rust call. Both are fixed in platform/esp32s31.rs.
            "li          t0, 0",
            "csrw        0x347, t0",        // mintthresh = 0 (accept level >= 1)
            // No `mie` write on this core: JTAG probes show `mie` (0x304)
            // reads back 0 after any csrw, so that CSR is not the per-source
            // gate here - the memory-mapped CLIC cell (IE bit 8) and the
            // matrix route are. esp-idf never writes mie either, and its
            // reference build delivers routed interrupts, so a write here is
            // decorative at best. What is load-bearing is mstatus.MIE, set via
            // MPIE=1 in the handoff below, and the CLIC config word (see
            // esp32s31_early_init): the working reference leaves bits[6:5]
            // clear (cfg 0x00000003) while we were setting bit5 (0x23), which
            // changes how the CTL byte is interpreted.

            // HP-SRAM needs NO writeback anymore: everything the walker
            // reads (root B, ident L0s, stub, handlers, diag) was written
            // under the CONSTRUCTION-UNCACHED PMA14=0xc, so the bytes are
            // already in RAM.  The hand-rolled cc writeback passes are
            // DISABLED: their busy bit flaps 'w'/'x' between boots even
            // with the vendor fences, and a stuck pass not only fails to
            // deliver but is the prime suspect for wedging the cache/AXI
            // fabric that the S-side page-table walker shares (every
            // translated-entry test so far coincided with a cc op having
            // run).  PSRAM delivery is the ROM writeback's job (rc=0,
            // deterministic, covers text/data/staging at 0x50308000+
            // 0x44000).  Kept: 'W' marker for console continuity.
            "li          t0, 0x2038a000",
            "li          t1, 'W'",
            "sw          t1, 0(t0)",

            "fence.i",
            // Drain all M-mode MMIO config writes before the kernel's S-mode
            // MMIO can race them.
            "fence       iorw, iorw",
            "li          t0, 0x2038a000",
            "li          t1, 'H'",
            "sw          t1, 0(t0)",
            // M->S handoff: zero mcause first (CLIC mret copies the mcause
            // priority back into mintstatus - stage-1 recipe), then set
            // MPP=S IMMEDIATELY before the mret with stage-1's exact
            // csrc/csrs form (clear MPP+MPIE+MPRV, then set MPP=S|SPIE|MPIE).
            // MPIE MUST be set: mret loads MIE <- MPIE, and leaving MPIE=0 made
            // mstatus.MIE 0 for the whole kernel run, so no machine-targeted
            // (CLIC) interrupt could ever be taken while S-mode executed - the
            // last link in the chain that kept this port polling.
            // Separately, the early `csrw mstatus, 0x820` left a window in which
            // anything could zero MPP - and every symptom says the kernel was
            // entered in U-mode (csrw/csrr stvec illegal with mtval=0x10529073,
            // cfg[28]=U=0).  Stash the live mstatus at 0x2f01c020 for
            // post-boot JTAG (WARL truth: does the write stick?).
            "csrw        mcause, zero",
            "li          t0, 0x00021880",
            "csrc        mstatus, t0",      // clear MPP, MPIE, MPRV
            "li          t0, 0x000008a0",
            "csrs        mstatus, t0",      // MPP = S, SPIE = 1, MPIE = 1 (=> MIE=1)
            "csrr        t1, mstatus",
            "li          t0, 0x2f01c020",
            "sw          t1, 0(t0)",        // mstatus-at-mret stash (JTAG)
            // Post-write truth for the hart-side masks, stashed for JTAG: mie
            // at XPRIV+0xf3c and mip at +0xf48 (route_interrupts owns
            // 0xf10..0xf24, install_trampoline's CSR probe block owns
            // 0xf28..0xf38, the trampoline entry counter owns 0xf40/0xf44, so
            // both words are free). The reason: the matrix now reports the
            // source as passing into machine mode (SRC_PASS_IN_M_STATUS_0 =
            // bit13) and the CLIC cell is armed, yet the trampoline entry count
            // is 0 - so either mie[id]/MEIE do not survive the WARL, or the
            // CLIC->hart wire needs something not documented in the headers.
            "csrr        t1, 0x304",
            "li          t0, 0x2f060f3c",
            "sw          t1, 0(t0)",        // mie after the csrw (JTAG)
            "csrr        t1, 0x344",
            "li          t0, 0x2f060f48",
            "sw          t1, 0(t0)",        // mip at handoff (JTAG)
            // ESP32-S31: reset the translation walk state immediately
            // before mret.  The I-side walk state is not cleared by
            // sfence.vma alone (session-verified: an MXSTATUS write does,
            // but M-mode csrw of MXSTATUS is WARL-destructive here - it
            // cannot preserve MM=bit1).  Toggling satp bare->on forces the
            // walker to restart cleanly; without it the first S-side
            // instruction fetch (kernel entry, or the S-diag vector at
            // 0x2f01c800) page-faults forever (scause 0x1000000c).
            "csrw        satp, x0",
            "sfence.vma",
            "csrw        satp, {satp}",
            "sfence.vma",
            "fence       iorw, iorw",
            "csrw        mepc, {entrypoint}",
            "mret",
            args = in(reg) args,
            ss = in(reg) ss,
            rpt = in(reg) rpt,
            xpt = in(reg) xpt,
            satp = in(reg) satp,
            entrypoint = in(reg) entrypoint,
            stack = in(reg) stack,
            debug_resume = in(reg) debug_resume,
            out("t0") _, out("t1") _, out("t2") _, out("t3") _,
            out("t4") _, out("t5") _, out("t6") _,
        );
        loop {}
    }
}

// The resident machine-mode handler. The loader copies this blob verbatim into
// HP-SRAM at 0x2f01c900 (main.rs: `trap_park .. trap_park_end`) and mtvec points
// at 0x2f01c901 - mode bits 0b01, since mode 0b00 (Direct) is WARL-rejected on
// this core. *Where* the vector lives matters more than it looks: with
// MXSTATUS.MM set the vector fetch is itself translated, and the flash XIP
// window is not mapped in the phase-2 root or the process roots, so an mtvec
// inside XIP takes an instruction access fault the moment a trap fires. That is
// why repointing mtvec at `esp32s31_mtrap_entry` (0x40020200, XIP) made
// delivery disappear: the earlier evidence that traps *were* arriving is exactly
// this sink's instruction-skipping behaviour ("every interrupt skipped one
// arbitrary instruction of the interrupted S-mode code"), and the SHV=1
// vectoring experiment reproduced the fault directly - PMP instruction access
// fault with the PC in the HP-SRAM staging area.
//
// Hence the handler is self-contained asm: no `call` into XIP, and no stack,
// because mscratch/stack setup is not guaranteed during the early window - the
// interrupted registers go into fixed slots in the XPRIV page, reached through a
// base held in mscratch (preloaded by stage-1 and the handoff block).
//
// Two jobs:
//  - Interrupt: id = mcause[5:0]; clear that CLIC cell's IP latch; set the
//    XPRIV PENDING bit; raise mip.SSIP so S-mode runs its irq dispatcher
//    (kernel/src/arch/riscv/irq.rs: sip.SSIE is set, and the mailbox is mapped
//    into every process root). Needs mideleg[1] = 1, set in the handoff block.
//  - Exception: S-origin access faults, which the S31 hardwires to M (medeleg
//    WARL accepts only page faults and ecalls). Record mcause/mepc/mtval plus a
//    running count at XPRIV+0xf00..0xf0c and skip the faulting instruction -
//    hanging silently is worse than a recorded event, and a silently dropped
//    store caused a long series of ghost debugging sessions.
// The "MT" + id trace written to UART0 is the authoritative delivery oracle:
// UART0's FIFO is uncached MMIO, whereas the XPRIV page is *cached* at runtime
// (the kernel flips pma_cfg14), so a JTAG/system-bus read of the record words
// can report a stale zero even when the stores happened.
core::arch::global_asm!(
    ".section .text.trap",
    ".balign 64",
    ".global trap_park",
    "trap_park:",
    "    csrrw   t0, mscratch, t0",
    "    sw      ra,  -0x110(t0)",
    "    sw      t1,  -0x114(t0)",
    "    sw      t2,  -0x118(t0)",
    "    sw      a0,  -0x11c(t0)",
    "    sw      a1,  -0x120(t0)",
    "    sw      t3,  -0x124(t0)",
    "    sw      t4,  -0x128(t0)",
    "    sw      t5,  -0x12c(t0)",
    "    sw      t6,  -0x130(t0)",
    "    sw      a7,  -0x134(t0)",
    "    sw      a2,  -0x138(t0)",
    "    csrr    t1, mcause",
    "    sw      t1, -0xbc(t0)",
    "    lw      t2, -0xc0(t0)",
    "    addi    t2, t2, 1",
    "    sw      t2, -0xc0(t0)",
    // Interrupt vs exception is bit31: peripheral CLIC deliveries arrive as
    // 0x8800_0010 (id 16 = LCD_CAM). Bit27 on its own marks a synchronous event -
    // the S-origin `ecall` that this core forces into M mode arrives as
    // 0x0800_0009 with mtval 0 - and that is NORMAL traffic here:
    // kernel/src/arch/riscv/irq.rs handles sc==8 (user ecall) and sc==9
    // (supervisor ecall) and skips past the instruction. Masking with
    // 0x8800_0000, as an earlier attempt here did, sent those ecalls into the
    // interrupt branch where nothing advances sepc: boot died at ~10,800/s.
    "    li      t3, 0x80000000",
    "    and     t4, t1, t3",
    "    beqz    t4, 3f",
    "    li      t3, 8",
    "    bgt     t2, t3, 4f",
    "    li      t4, 0x2038a000",
    "    li      t5, 'M'",
    "    sw      t5, 0(t4)",
    "    li      t5, 'T'",
    "    sw      t5, 0(t4)",
    "    andi    t5, t1, 0x3f",
    "    srli    t6, t5, 4",
    "    li      a0, 10",
    "    bltu    t6, a0, 5f",
    "    addi    t6, t6, 39",
    "5:  addi    t6, t6, 48",
    "    sw      t6, 0(t4)",
    "    andi    t6, t5, 0xf",
    "    li      a0, 10",
    "    bltu    t6, a0, 6f",
    "    addi    t6, t6, 39",
    "6:  addi    t6, t6, 48",
    "    sw      t6, 0(t4)",
    "4:  andi    t5, t1, 0x3f",
    "    lui     t6, 0x10801",
    "    slli    a0, t5, 2",
    "    add     t6, t6, a0",
    "    lw      a1, 0(t6)",
    "    li      a0, -0x101",           // clear IP and IE until S acknowledges
    "    and     a1, a1, a0",
    "    sw      a1, 0(t6)",
    // Mailbox addressing. The kernel's contract (kernel/src/arch/riscv/irq.rs
    // 107-112: MASK at +0, PENDING at +4, physical 0x2F06A000) is relative to the
    // XPRIV page BASE, while this handler's base register t0 is the page TOP
    // (mscratch = 0x2F06B000). The previous code used `4(t0)` = 0x2F06B004, a
    // word the kernel never reads, so forwarded interrupts were recorded into a
    // location nobody polls: S never saw a pending source, which is also why an
    // ISR-driven display re-arm could never work. Offsets are now t0-0x1000
    // (MASK) and t0-0xffc (PENDING).
    //
    // The MASK test is the storm guard: a source with no S-mode owner gets its
    // latch dropped rather than forwarded. That is the policy the loader's
    // header comment specifies, and it is what keeps a level-triggered line from
    // re-trapping M forever.
    // lui-based addressing: the page-relative offsets here (-0x1000, -0xffc) do
    // not fit a 12-bit I-type immediate, and t0 is the page TOP while the
    // kernel's mailbox offsets are relative to the page BASE. Scratch registers
    // are limited to ones the epilogue restores (a0, a1, t3-t6, ra, t1, t2);
    // t6's earlier use as the CLIC slot pointer is finished at this point.
    "    li      a0, 1",
    "    sll     a0, a0, t5",
    "    lui     t6, 0x2f060",           // XPRIV page base
    "    lw      a1, 0(t6)",             // MASK    = 0x2F06A000
    "    and     a1, a1, a0",
    "    beqz    a1, 24f",               // unowned: drop the latch, no forward
    "    lw      a1, 4(t6)",             // PENDING = 0x2F06A004
    "    or      a1, a1, a0",
    "    sw      a1, 4(t6)",
    // The M-mode CLIC IP clear above is not reliable on this silicon. Keep
    // M interrupts disabled across the S-mode dispatch by clearing MPIE;
    // otherwise the still-pending line re-traps before S executes. S clears
    // the CLIC IP bits and uses the M-call below to re-arm after dispatch.
    "    csrr    t6, mstatus",
    "    li      a0, -0x81",
    "    and     t6, t6, a0",
    "    csrw    mstatus, t6",
    // `sie` is hardwired zero on this core, so mip.SSIP cannot generate an
    // S trap. Return directly to stvec with an S software-interrupt cause,
    // using the same cross-privilege path as forwarded exceptions.
    "    li      t1, 0x80000001",
    // Never nest a process callback into S-kernel execution. PENDING is already
    // recorded; the next atomic M->U return re-arms and delivers the source.
    "    csrr    t6, mstatus",
    "    li      a0, 0x800",
    "    and     t6, t6, a0",
    "    bnez    t6, 7f",
    "    j       25f",
    "24: j       7f",
    "3:  andi    t5, t1, 0x3f",       // cause id
    "    lw      a0, -0x134(t0)",
    "    li      t6, 0x0c0de004",
    "    bne     a0, t6, 37f",
    "    lw      a0, -0x11c(t0)",      // address
    "    lw      a1, -0x120(t0)",      // write enable
    "    beqz    a1, 27f",
    "    lw      t5, -0x138(t0)",      // write data
    "    sw      t5, 0(a0)",
    "27: lw      t5, 0(a0)",
    "    sw      t5, -0x11c(t0)",      // return value in a0
    "    csrr    t4, mepc",
    "    addi    t4, t4, 2",
    "    csrw    mepc, t4",
    "    j       7f",
    // Atomic restored-context return to U. sscratch carries user a7 and stval
    // carries the rearm policy, avoiding any cached-memory handoff between S/M.
    "37:",
    "    lw      a0, -0x134(t0)",
    "    li      t6, 0x0c0de005",
    "    bne     a0, t6, 39f",
    "    csrr    t5, mcycle",
    "    sw      t5, -0x11c(t0)",
    "    csrr    t4, mepc",
    "    addi    t4, t4, 2",
    "    csrw    mepc, t4",
    "    j       7f",
    // NOR operations must run with the external-memory cache suspended, which
    // also makes PSRAM stacks and data inaccessible. Enter the SRAM-only ROM
    // proxy through a request/payload staged in the uncached XPRIV page.
    "39:",
    "    lw      a0, -0x134(t0)",
    "    li      t6, 0x0c0de008",
    "    bne     a0, t6, 38f",
    "    sw      t0, -0x13c(t0)",
    "    li      a0, 0x2f060800",
    "    li      t6, 0x2f067000",
    "    jalr    ra, 0(t6)",
    "    lui     t0, 0x2f062",
    "    lw      t0, -0x13c(t0)",
    "    sw      a0, -0x11c(t0)",
    "    csrr    t4, mepc",
    "    addi    t4, t4, 2",
    "    csrw    mepc, t4",
    "    j       7f",
    "38:",
    "    lw      a0, -0x134(t0)",
    "    li      t6, 0x0c0de007",
    "    bne     a0, t6, 28f",
    "    csrr    t4, sepc",
    "    csrw    mepc, t4",
    "    csrr    t5, sscratch",
    "    sw      t5, -0x134(t0)",
    "    csrr    a1, stval",
    "    beqz    a1, 32f",
    "    lui     a0, 0x2f060",
    "    lw      a0, 0(a0)",
    "    lui     t4, 0x10801",
    "33:",
    "    beqz    a0, 34f",
    "    andi    t6, a0, 1",
    "    beqz    t6, 35f",
    "    li      t6, 0x3fc10100",
    "    sw      t6, 0(t4)",
    "35:",
    "    srli    a0, a0, 1",
    "    addi    t4, t4, 4",
    "    j       33b",
    "34:",
    "    fence   iorw, iorw",
    "32:",
    "    csrr    t6, mstatus",
    "    li      a0, -0x1881",
    "    and     t6, t6, a0",
    "    beqz    a1, 36f",
    "    li      a0, 0x80",
    "    or      t6, t6, a0",
    "36:",
    "    csrw    mstatus, t6",
    "    j       7f",
    "28:",
    "    andi    t5, t1, 0x3f",
    "    li      t6, 8",                // ecall-U: forward only, no print
    "    beq     t5, t6, 25f",
    "    li      t6, 9",                // ecall-S (the ~3k/forward normal
    "    beq     t5, t6, 25f",          //   traffic, source of the console
    "    li      t6, 11",               //   junk when printed)
    "    beq     t5, t6, 25f",
    "    li      t4, 0x2038a000",
    "    li      t5, 'P'",
    "    sw      t5, 0(t4)",
    // Ring record (12.47): 16 slots of (mcause, mepc, mtval, unused) at
    // 0x2f060d00 + slot*16, slot = old count & 15; count at 0x2f060f00.
    // (The -0x100 region collides with the interrupt path's stats words and
    // the count word overlapped slot 0 - both moved.) a0/t5 are dead here;
    // t4 is reloaded with mepc and t6 with mtval, preserving the forward
    // contract.
    "    lw      a0, -0x100(t0)",       // count (fault-class only)
    "    addi    t5, a0, 1",
    "    sw      t5, -0x100(t0)",       // count++
    "    andi    a0, a0, 15",
    "    slli    a0, a0, 4",            // slot * 16
    "    addi    t5, t0, -0x300",       // ring base = page top - 0x300
    "    add     t5, t5, a0",           // slot address
    "    sw      t1, 0(t5)",            // mcause
    "    csrr    t4, mepc",
    "    sw      t4, 4(t5)",
    "    csrr    t6, mtval",
    "    sw      t6, 8(t5)",
    // Diagnostic: an unexpected synchronous trap repeats forever, so name it.
    // The first eight exceptions print a7 (the syscall magic convention) and
    // mepc as hex to UART0 after the 'P' marker. Uncached MMIO, so it is
    // authoritative even though the XPRIV words are cached.
    //
    // Register discipline: this block must NOT touch t4 - the forward path below
    // feeds t4 (the saved mepc) into `csrw sepc, t4`. Using t4 here set sepc to
    // 0xa on every forwarded exception, which resumed faulting threads at a bogus
    // address and killed every service at its first syscall (observed as one M
    // entry, then user-stack store faults and console silence). The dump runs on
    // t2/a0/a1/t5/t6, all either dead here or restored by the epilogue.
    "    lw      t5, -0x100(t0)",
    "    li      t6, 8",
    "    bgtu    t5, t6, 8f",
    "    li      t6, 0x2038a000",
    "    li      t5, 'C'",
    "    sw      t5, 0(t6)",
    "    mv      a0, t1",
    "    li      t5, 28",
    "44: srl     a1, a0, t5",
    "    andi    a1, a1, 0xf",
    "    li      t2, 10",
    "    bltu    a1, t2, 45f",
    "    addi    a1, a1, 39",
    "45: addi    a1, a1, 48",
    "    sw      a1, 0(t6)",
    "    addi    t5, t5, -4",
    "    bgez    t5, 44b",
    "    li      t5, 'A'",
    "    sw      t5, 0(t6)",
    "    lw      a0, -0x134(t0)",
    "    li      t5, 28",
    "9:  srl     a1, a0, t5",
    "    andi    a1, a1, 0xf",
    "    li      t2, 10",
    "    bltu    a1, t2, 10f",
    "    addi    a1, a1, 39",
    "10: addi    a1, a1, 48",
    "    sw      a1, 0(t6)",
    "    addi    t5, t5, -4",
    "    bgez    t5, 9b",
    "    li      t5, 'E'",
    "    sw      t5, 0(t6)",
    "    mv      a0, t4",              // mepc (live, from the record above;
    //                                 // the old -0xfc slot is unmaintained)
    "    li      t5, 28",
    "11: srl     a1, a0, t5",
    "    andi    a1, a1, 0xf",
    "    li      t2, 10",
    "    bltu    a1, t2, 12f",
    "    addi    a1, a1, 39",
    "12: addi    a1, a1, 48",
    "    sw      a1, 0(t6)",
    "    addi    t5, t5, -4",
    "    bgez    t5, 11b",
    "8:",
    // Forward the synchronous exception to S-mode. The core WARL-forces
    // MODE=3 and runs synchronous exceptions from vector slot 0, so an
    // S-origin `ecall` lands here even with medeleg[9] = 1 (measured:
    // medeleg reads 0x0000b300). The old policy - record, `mepc += 4`,
    // `mret` - silently swallowed every kernel syscall: the S-mode handler
    // never ran, so `hardware_thread`/mailbox state went stale and the kernel
    // eventually branched through an unset sepc (the IPF-at-0x4 that ended
    // every boot). Instead hand S the original mepc/cause/tval and enter S at
    // its own vector base.
    "25: csrr    t4, mepc",           // faulting PC (both paths: the record
    //                                 // path used t4 as scratch, ecalls skip
    //                                 // it entirely)
    // The kernel is not thread-safe. Mask external interrupts for the whole
    // S-mode handler, not only for peripheral IRQ dispatch. resume() re-arms
    // on return to userspace.
    "    csrr    t6, mstatus",
    "    li      a0, -0x81",
    "    and     t6, t6, a0",
    "    csrw    mstatus, t6",
    "    csrw    sepc, t4",            // the faulting PC, unchanged
    // scause carries the raw cause: the S dispatcher keys on sc==8 / sc==9 for
    // ecalls and skips the instruction. OR-ing in the S interrupt bit, as an
    // earlier attempt here did, made every kernel M-call look like an unexpected
    // interrupt and the kernel answered by dumping its register set on a loop.
    "    csrw    scause, t1",
    "    csrr    t6, mtval",
    "    csrw    stval, t6",
    // Mask every owned CLIC source for the whole S-kernel stay. The atomic
    // M->U return re-arms this same owned set after the context is restored.
    "    lui     a0, 0x2f060",
    "    lw      a0, 0(a0)",
    "    lui     t4, 0x10801",
    "41:",
    "    beqz    a0, 42f",
    "    andi    t6, a0, 1",
    "    beqz    t6, 43f",
    "    lw      t6, 0(t4)",
    "    li      a1, -0x101",
    "    and     t6, t6, a1",
    "    sw      t6, 0(t4)",
    "43:",
    "    srli    a0, a0, 1",
    "    addi    t4, t4, 4",
    "    j       41b",
    "42:",
    // Carry the interrupted privilege through: an interrupt can arrive while a
    // user process is running, and forcing SPP to supervisor would make S's
    // `sret` return to user code with supervisor privileges.
    "    csrr    t5, mstatus",
    "    srli    t5, t5, 11",           // MPP = mstatus[12:11]
    "    andi    t5, t5, 1",            // 1 = supervisor, 0 = user
    "    slli    t5, t5, 1",            // -> sstatus.SPP (bit1)
    "    csrr    a0, sstatus",
    "    li      a1, -3",               // ~SPP
    "    and     a0, a0, a1",
    "    or      a0, a0, t5",
    "    csrw    sstatus, a0",
    "    csrr    t4, stvec",
    "    li      t5, -64",             // stvec & ~63 = S vector base
    "    and     t4, t4, t5",
    "    csrw    mepc, t4",
    "    li      t5, 0x800",           // mstatus.MPP = supervisor (2'b01<<11)
    "    li      a0, -0x1801",         // ~(3 << 11)
    "    csrr    t6, mstatus",
    "    and     t6, t6, a0",
    "    or      t6, t6, t5",
    "    csrw    mstatus, t6",
    "7:  lw      ra,  -0x110(t0)",
    "    lw      a2,  -0x138(t0)",
    "    lw      t1,  -0x114(t0)",
    "    lw      t2,  -0x118(t0)",
    "    lw      a0,  -0x11c(t0)",
    "    lw      a1,  -0x120(t0)",
    "    lw      a7,  -0x134(t0)",
    "    lw      t3,  -0x124(t0)",
    "    lw      t4,  -0x128(t0)",
    "    lw      t5,  -0x12c(t0)",
    "    lw      t6,  -0x130(t0)",
    "    csrrw   t0, mscratch, t0",
    "    mret",
    ".global trap_park_end",
    "trap_park_end:",
);

// Self-contained M-mode NOR proxy. The loader copies this to 0x2f067000.
// Request and payload live at physical 0x2f060800 and 0x2f060900. Only ROM,
// HP-SRAM, XPRIV, and MMIO are touched while the external-memory caches are
// suspended; in particular the incoming (normally PSRAM) stack is preserved
// as a value and restored without ever being dereferenced.
core::arch::global_asm!(
    ".section .text.flash_proxy",
    ".balign 4",
    ".global s31_flash_service",
    "s31_flash_service:",
    "    mv      t6, sp",
    "    li      sp, 0x2f062000",
    "    addi    sp, sp, -64",
    "    sw      t6, 32(sp)",
    "    sw      ra, 0(sp)",
    // Prevent speculative XIP fetches while its cache is suspended.
    "    csrr    t1, 0x7c1",
    "    sw      t1, 24(sp)",
    "    li      t2, 0x1030",
    "    csrc    0x7c1, t2",
    // ROM flash operations require automatic flash suspend/resume to be off.
    "    li      t0, 0x2050109c",
    "    lw      t1, 0(t0)",
    "    sw      t1, 28(sp)",
    "    li      t2, -0x3d",
    "    and     t1, t1, t2",
    "    sw      t1, 0(t0)",
    // Suspend I0, I1, and D, saving each autoload value for resume.
    "    li      t1, 0x2f800694",
    "    jalr    ra, 0(t1)",
    "    sw      a0, 8(sp)",
    "    li      t1, 0x2f8006a4",
    "    jalr    ra, 0(t1)",
    "    sw      a0, 12(sp)",
    "    li      t1, 0x2f8006b4",
    "    jalr    ra, 0(t1)",
    "    sw      a0, 16(sp)",
    "    li      t0, 0x2f060800",
    "    lw      t1, 0(t0)",
    "    beqz    t1, 50f",
    "    li      t2, 1",
    "    beq     t1, t2, 51f",
    "    li      t2, 2",
    "    beq     t1, t2, 52f",
    "    li      t2, 3",
    "    beq     t1, t2, 53f",
    "    li      t2, 4",
    "    beq     t1, t2, 54f",
    "    li      a0, 1",
    "    j       55f",
    // init: refresh the legacy chip geometry, then clear block protection.
    "50: li      t0, 0x2f07ffe0",
    "    lw      t0, 0(t0)",
    "    lw      a0, 0(t0)",
    "    li      a1, 0x01000000",
    "    li      a2, 0x00010000",
    "    li      a3, 0x00001000",
    "    li      a4, 0x00000100",
    "    li      a5, 0x0000ffff",
    "    li      t1, 0x2f80017c",
    "    jalr    ra, 0(t1)",
    "    bnez    a0, 55f",
    "    li      t1, 0x2f800170",
    "    jalr    ra, 0(t1)",
    "    j       55f",
    "51: lw      a0, 4(t0)",
    "    srli    a0, a0, 12",
    "    li      t1, 0x2f800160",
    "    jalr    ra, 0(t1)",
    "    j       55f",
    "52: lw      a0, 4(t0)",
    "    srli    a0, a0, 16",
    "    li      t1, 0x2f800164",
    "    jalr    ra, 0(t1)",
    "    j       55f",
    "53: lw      a0, 4(t0)",
    "    li      a1, 0x2f060900",
    "    lw      a2, 8(t0)",
    "    li      t1, 0x2f800168",
    "    jalr    ra, 0(t1)",
    "    j       55f",
    "54: lw      a0, 4(t0)",
    "    li      a1, 0x2f060900",
    "    lw      a2, 8(t0)",
    "    li      t1, 0x2f80016c",
    "    jalr    ra, 0(t1)",
    "55: sw      a0, 20(sp)",
    // Resume in reverse order, restoring each autoload value.
    "    lw      a0, 16(sp)",
    "    li      t1, 0x2f8006b8",
    "    jalr    ra, 0(t1)",
    "    lw      a0, 12(sp)",
    "    li      t1, 0x2f8006a8",
    "    jalr    ra, 0(t1)",
    "    lw      a0, 8(sp)",
    "    li      t1, 0x2f800698",
    "    jalr    ra, 0(t1)",
    // Drop stale XIP cache lines after erase/program (and harmlessly after read).
    "    li      t0, 0x2f060800",
    "    lw      t1, 0(t0)",
    "    beqz    t1, 56f",
    "    lw      a2, 8(t0)",
    "    beqz    a2, 56f",
    "    li      a0, 0x13",
    "    li      a1, 0x40000000",
    "    lw      t2, 4(t0)",
    "    add     a1, a1, t2",
    "    li      t1, 0x2f8005e8",
    "    jalr    ra, 0(t1)",
    "56: fence.i",
    "    li      t0, 0x2050109c",
    "    lw      t1, 28(sp)",
    "    sw      t1, 0(t0)",
    // Restore exactly the original branch-predictor enables.
    "    li      t1, 0x1030",
    "    csrc    0x7c1, t1",
    "    lw      t2, 24(sp)",
    "    and     t2, t2, t1",
    "    csrs    0x7c1, t2",
    "    lw      a0, 20(sp)",
    "    lw      ra, 0(sp)",
    "    lw      sp, 32(sp)",
    "    ret",
    ".global s31_flash_service_end",
    "s31_flash_service_end:",
);


