//! Minimal polled DWC2-style USB OTG-HS host driver for the ESP32-S31.
//!
//! USER-SIDE (runs inside the keyboard service): the loader grants REE0 R/W
//! over the USB OTG-HS block through HP_PERI0_PMS (and UART/SYSTIMER/CLKRST
//! through HP_PERI1_PMS), so the controller is driven here. The driver owns
//! the full controller bring-up and the USB state machine, and delivers
//! decoded key events to the keyboard service directly.
//!
//! Register facts are from esp-idf `usb_otghs_reg.h` (DWC2-derived IP:
//! GOTGCTL/GAHBCFG/... HCCHAR at 0x500+32*n, HCFG block at 0x400), the
//! clock/PHY bring-up mirrors `esp_hal_usb/esp32s31/include/hal/usb_utmi_ll.h`,
//! and the data FIFO access uses the DWC2 per-channel windows at 0x1000+4*ch.
//!
//! HID report handling follows the USB HID boot-protocol layout: one
//! interface with subclass=1/protocol=1 is claimed; mouse and joystick
//! interfaces of composite devices (e.g. wireless receiver dongles) are
//! ignored.
//!
//! Current status (2026-11-27): the NuPhy receiver enumerates through the
//! scatter/gather DMA control path, and its 64-QTD interrupt-IN ring delivers
//! boot-keyboard reports through the keyboard listener to Chat. The DMA scratch
//! is a demand-paged PSRAM page whose physical address is obtained with
//! `virt_to_phys`; all descriptor/payload cache maintenance uses that physical
//! address. Port power is never cycled because the board hard-wires it on.

#![allow(dead_code)]

use crate::api::KeyRawStates;


// ---------------- register offsets (verified against usb_otghs_reg.h) ------
const GOTGCTL: usize = 0x000;
const GAHBCFG: usize = 0x008;
const GUSBCFG: usize = 0x00c;
const GRSTCTL: usize = 0x010;
const GINTSTS: usize = 0x014;
const GRXFSIZ: usize = 0x024;
const GNPTXFSIZ: usize = 0x028;
const HPTXFSIZ: usize = 0x100;
const HCFG: usize = 0x400;
const HFIR: usize = 0x404;
const HAINT: usize = 0x414;
const HPRT: usize = 0x440;
const HCCHAR: usize = 0x500; // + n * 0x20
const HCINT: usize = 0x508; // + n * 0x20
const HCTSIZ: usize = 0x510; // + n * 0x20
const DFIFO_BASE: usize = 0x1000; // + 4 * channel

// OTGHS_CTRL0 (HP_SYS_CLKRST @0x20587000 + 0xac) - mapped at runtime
const CLKRST_BASE: usize = 0x2058_7000;
// CNNT_SYS USB_OTG20_CTRL (@0x20359000 + 0x30) - inside the identity window
const CNNT_OTG20_CTRL: usize = 0x2035_9030;
// HP_ALIVE_SYS USB_CTRL (@0x20589000 + 0x24), USB_OTGHS_CTRL (@..+ 0xb0)
const ALIVE_BASE: usize = 0x2058_9000;
// DWC2 Scatter/Gather scratch: one page mapped by the service, plus the
// PHYSICAL address of that mapping (UsbHost::dma_phys). The core is fed raw
// physical addresses, so the number handed to HCDMA/QTDs must be the page the
// CPU actually stores to - see new() for the failure that pinned this down.
// Layout inside the page (512 B-aligned regions): control QTD list at
// QTD_CTRL_OFF, HID QTD ring at QTD_INTR_OFF, payload at DATA_OFF, HID report
// slots at HID_BUF_OFF, periodic frame list at 0x800.
const DMA_SCRATCH_SIZE: usize = 4096;

/// CACHE_L1 sync block.  Offsets from soc/cache_reg.h; the trigger is
/// self-clearing and must be issued twice with a DONE poll each, exactly
/// like the ROM patch Cache_WriteBack_Invalidate_Addr
/// (esp_rom_cache_writeback_esp32p4_esp32s31.c).
const CACHE_L1_BASE: usize = 0x2C00_0000;
const CACHE_SYNC_CTRL: usize = 0x9c; // bit0 invalidate, bit3 wb+invalidate, bit4 DONE (RO)
const CACHE_SYNC_MAP: usize = 0xa0; // bit4 = L1 DCACHE
const CACHE_SYNC_ADDR: usize = 0xa4;
const CACHE_SYNC_SIZE: usize = 0xa8;

/// Synchronize the L1 D-cache over a CPU-VIRTUAL byte range, ONE 64-BYTE LINE
/// AT A TIME, triggering twice with a DONE poll per line - the recipe that
/// demonstrably works on this SoC (kernel/src/arch/riscv/mem.rs
/// flush_pte_phys/flush_page_phys). A single multi-line request never asserted
/// DONE: the QTD page stayed in the D-cache, the USB AHB master fetched
/// uninitialized SRAM, and every channel died with AHBERR/XACTERR while the CPU
/// happily read back its own stores.
///
/// The address MUST be PHYSICAL.  This sync engine walks the cache by physical
/// address (PIPT): a virtual-address request completes with DONE asserted yet
/// matches no tags, so it silently flushes nothing.  Measured directly with an
/// A/B probe - one store per cache line in the DMA scratch page, read back over
/// JTAG: the PA-keyed line appeared, the VA-keyed line stayed zero, and both
/// reported zero DONE timeouts.  The kernel's flush_page_phys and
/// graphics-server's proven framebuffer flush are physical for the same reason.
///
/// `op` = bit3 (write-back+invalidate, after CPU stores) or bit0 (invalidate,
/// before the CPU reads DMA-written bytes).  Returns lines whose DONE timed out.
fn cache_sync(cache: *mut u32, op: u32, addr: usize, len: usize) -> u32 {
    const LINE: usize = 64;
    let start = addr & !(LINE - 1);
    let end = (addr + len + LINE - 1) & !(LINE - 1);
    let mut failures = 0u32;
    unsafe {
        cache.add(CACHE_SYNC_MAP / 4).write_volatile(1 << 4); // L1 DCACHE only
        let mut a = start;
        while a < end {
            cache.add(CACHE_SYNC_ADDR / 4).write_volatile(a as u32);
            cache.add(CACHE_SYNC_SIZE / 4).write_volatile(LINE as u32);
            for _ in 0..2 {
                cache.add(CACHE_SYNC_CTRL / 4).write_volatile(op);
                let mut guard = 0u32;
                while cache.add(CACHE_SYNC_CTRL / 4).read_volatile() & (1 << 4) == 0 {
                    guard += 1;
                    if guard > 1 << 16 {
                        failures += 1;
                        break;
                    }
                    core::hint::spin_loop();
                }
            }
            a += LINE;
        }
    }
    failures
}

// ---- Scatter/Gather DMA (QTD) layer ----
// This core is a DESCRIPTOR-DMA instantiation (GHWCFG4 readback 0xde11aa30:
// DESCDMA=bit31, DESCDMAENABLED=bit30 both 1 - buffered DMA does not exist
// here).  Per esp-usb's S31 hal: HCDMA[31:9] = 512B-aligned QTD list base,
// HCDMA[8:3] = starting QTD index, HCTSIZ.XFERSIZE[15:8] = NTD-1,
// HCTSIZ.PID[30:29] = data pid (DOPNG=bit31 must be clear).  Each QTD is
// 8 bytes: {status/ctrl word, buffer pointer}; a QTD with EOL halts the
// channel when reached (that halt IS the completion signal - XFERCOMPL is
// only asserted for short interrupt-IN without EOL).
// Page layout (512 B slots; HCDMA needs a 512 B-aligned list base and a
// 6-bit index, hence HID_QTDS = 64).  Every address stored here is the
// physical page the core is given - see UsbHost::dma_phys.
const QTD_CTRL_OFF: usize = 0x400; // control: setup / data / status
const QTD_INTR_OFF: usize = 0x600; // HID IN ring: HID_QTDS descriptors
const HID_QTDS: usize = 64; // one report per descriptor; last carries EOL. 64 = the 6-bit HCDMA index limit
const HID_BUF_OFF: usize = 0x000; // per-QTD report slots: HID_QTDS x 8 bytes (512 B)
const DATA_OFF: usize = 0x200; // payload: [setup 8B][data...]
const SCRATCH_SYNC: usize = 0x1000; // every sync covers the whole scratch page
// QTD word0 bits (esp32s31 usb_dwc_ll.h in_non_iso/out_non_iso)
const QTD_ACTIVE: u32 = 1 << 31;
const QTD_EOL: u32 = 1 << 26; // halt the channel at this descriptor
const QTD_IOC: u32 = 1 << 25; // interrupt on completion (with EOL)
const QTD_SETUP: u32 = 1 << 24; // OUT only: SETUP token

/// Write one QTD through the scratch page's CPU VA; `buf` is the PHYSICAL
/// address (the DMA master reads it).
fn qtd_set(va: usize, buf: usize, len: u32, hoc: bool, setup: bool) {
    let mut w0 = len & 0x1_ffff;
    if setup {
        w0 |= QTD_SETUP;
    }
    if hoc {
        w0 |= QTD_IOC | QTD_EOL;
    }
    w0 |= QTD_ACTIVE;
    unsafe {
        (va as *mut u32).write_volatile(w0);
        (va as *mut u32).add(1).write_volatile(buf as u32);
    }
}
/// Zero a QTD (skipped control stage / cleared after parse).
fn qtd_clear(va: usize) {
    unsafe {
        (va as *mut u32).write_volatile(0);
        (va as *mut u32).add(1).write_volatile(0);
    }
}
/// Parse a QTD the core has written back: (executed, status, bytes-left).
/// status 0 = success (USB_DWC_LL_QTD_STATUS_SUCCESS).
fn qtd_parse(va: usize) -> (bool, u32, usize) {
    let w0 = unsafe { (va as *const u32).read_volatile() };
    if w0 & QTD_ACTIVE != 0 || w0 == 0 {
        return (false, 0xff, 0); // never processed
    }
    (true, (w0 >> 28) & 3, (w0 & 0x1_ffff) as usize)
}

const OTGHS_BASE: usize = 0x2030_0000;

// HCINT bits (S31: AHBERR=2 STALL=3 NAK=4 ACK=5 NYET=6 XACTERR=7 BBLEER=8
// FRMOVRUN=9 DATATGLERR=10 BNAINTR=11 XCS_XACT=12)
const HCINT_XFERCOMPL: u32 = 1 << 0;
const HCINT_CHHLTD: u32 = 1 << 1;
const HCINT_ERRORS: u32 = (1 << 2) | (1 << 3) | (1 << 7) | (1 << 8) | (1 << 9)
    | (1 << 10) | (1 << 11) | (1 << 12);

// HPRT bits
const HPRT_CONSTS: u32 = 1 << 0;
const HPRT_CONDET: u32 = 1 << 1;
const HPRT_ENA: u32 = 1 << 2;
const HPRT_ENCHNG: u32 = 1 << 3;
const HPRT_OVRCHNG: u32 = 1 << 5;
const HPRT_RES: u32 = 1 << 6;
const HPRT_SUSP: u32 = 1 << 7;
const HPRT_RST: u32 = 1 << 8;
const HPRT_PWR: u32 = 1 << 12;
const HPRT_SPD_MASK: u32 = 3 << 17;
const HPRT_SPD_HS: u32 = 0 << 17;
const HPRT_SPD_FS: u32 = 1 << 17;
const HPRT_SPD_LS: u32 = 2 << 17;
const HPRT_W1C: u32 = HPRT_CONDET | HPRT_ENCHNG | HPRT_OVRCHNG;

// HCTSIZ PIDs
// HCTSIZ.PID[30:29] field values (S31 encoding; DOPNG lives at bit31)
const PID_DATA0: u32 = 0;
const PID_DATA1: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Speed {
    High,
    Full,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    /// Waiting for the port to settle after power-on.
    Boot,
    /// Device detected; issuing the port reset.
    Detect,
    /// Port enabled; run the enumeration control sequence.
    Enum(EnumStep),
    /// Operational: poll the keyboard interrupt-IN endpoint.
    Running,
    /// No device / fatal - wait for a disconnect and restart.
    Dormant,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum EnumStep {
    DevDesc,
    SetAddr,
    CfgHead,
    CfgFull,
    SetConfig,
    SetProtocol,
    Done,
}

pub struct UsbHost {
    csr: *mut u32,
    dma: *mut u32,
    dma_phys: usize,
    clkrst: *mut u32,
    alive: *mut u32,
    pmu: *mut u32,
    pvt: *mut u32,
    cnnt: *mut u32,
    utmi: *mut u32,
    cache: *mut u32,
    /// The synthesized events from the last report diff.
    events: KeyRawStates,
    state: State,
    step: EnumStep,
    /// Spin deadline guard for bounded waits (loop iterations).
    spin: u32,
    /// Cached device info.
    dev_addr: u8,
    speed: Speed,
    ep_mps: u16,
    ep_num: u8,
    iface: u8,
    interval: u8,
    /// HID IN data-toggle (HCTSIZ.PID field value), flips per transfer.
    hid_pid: u32,
    hid_next: usize, // next unread QTD of the HID ring
    /// Last HID boot report, for diffing.
    prev: [u8; 8],
    /// Raw report scratch.
    report: [u8; 8],
    /// Bumped each time a fresh report arrives.
    seq: u32,
    /// Set after a successful port reset and enable.
    reset_done: bool,
    /// Config descriptor scratch.
    cfg: [u8; 128],
    /// Total length of the active config descriptor.
    cfg_len: usize,
}

#[inline]
fn rd(base: *mut u32, off: usize) -> u32 {
    unsafe { core::ptr::read_volatile(base.add(off / 4)) }
}

#[inline]
fn wr(base: *mut u32, off: usize, val: u32) {
    unsafe { core::ptr::write_volatile(base.add(off / 4), val) }
}

#[inline]
fn setbits(base: *mut u32, off: usize, bits: u32) {
    wr(base, off, rd(base, off) | bits);
}

#[inline]
fn clrbits(base: *mut u32, off: usize, bits: u32) {
    wr(base, off, rd(base, off) & !bits);
}


/// Map one MMIO page so its physical address is also valid as a VA in
/// this process (the roots carry no identity L0s for the peripheral
/// window; the kernel's esp32s31 claim bypass covers the 0x2000_0000-
/// 0x2fff_ffff range).
fn mmap(pa: usize, what: &str) -> *mut u32 {
    xous::syscall::map_memory(
        xous::MemoryAddress::new(pa),
        Some(xous::MemoryAddress::new(pa).unwrap()),
        4096,
        xous::MemoryFlags::R | xous::MemoryFlags::W,
    )
    .expect(what)
    .as_mut_ptr() as *mut u32
}

/// Startup milestone mirror.  The scratch page is hardware-uncached (PMA[4]),
/// so a plain volatile store lands in PSRAM with no cache operation and is
/// readable over JTAG - the only reliable instrumentation once the log server
/// stops forwarding.  `mdw <scratch_pa>+0x910`: [0]=0x4D41524B "MARK",
/// [1]=milestone, [2]=monotonic write counter.  1 = UsbHost::new done,
/// 2 = keyboard service struct built, 3 = llio client built, 4 = loop entered.
fn mark_at(dma: usize, off: usize, milestone: u32) {
    unsafe {
        static mut MTICK: u32 = 0;
        MTICK = MTICK.wrapping_add(1);
        let t = (dma + off) as *mut u32;
        core::ptr::write_volatile(t, 0x4D41_524B);
        core::ptr::write_volatile(t.add(1), milestone);
        core::ptr::write_volatile(t.add(2), MTICK);
    }
}

/// Detect/enum stage code, published in the JTAG mirror (`+0x920`) instead of
/// printed: on this port a `println!` is a blocking lend to the log server, and
/// a stalled logger wedges the caller. 1 = reset asserted, 2 = hold done,
/// 3 = connect wait entered, 4 = settled/about to enumerate, 5 = Enum,
/// 6 = Running.
static mut STAGE: u32 = 0;
fn set_stage(s: u32) {
    unsafe { STAGE = s };
}

impl UsbHost {
    /// Map the OTG-HS block, turn on clocks/PHY, reset the core and put it in
    /// host mode. Returns a driver in the `Boot` state.
    pub fn new() -> Option<Self> {
        log::info!("usb kbd: new enter");
        // One configuration only: the controller is initialized and polled.
        // (The `USB_ENABLED`/`HID_PERIODIC` kill switches used here during the
        // LCD regression hunt are gone; the display issue was never USB.)
        // OTGHS and PVT sit inside the loader's identity MMIO window
        // (0x2000_0000..0x2040_0000) - already mapped in every process
        // root, use the physical addresses directly.  Everything else
        // gets an explicit VA==PA map (MapMemory with virt=None returns
        // anonymous demand-paged heap VAs, never the hardware).
        // Every MMIO page is mapped explicitly through the kernel: the
        // process roots no longer carry identity L0s for the peripheral
        // window, so raw physical pointers fault (LPF at 0x2035_4064).
        let csr = mmap(OTGHS_BASE, "OTGHS");
        let pvt = mmap(0x2035_4000, "PVT");
        let cnnt = unsafe { mmap(0x2035_9000, "CNNT").add(0x30 / 4) }; // OTG20_CTRL reg
        let utmi = mmap(0x2038_0000, "UTMI");
        let clkrst = xous::syscall::map_memory(
            xous::MemoryAddress::new(CLKRST_BASE),
            Some(xous::MemoryAddress::new(CLKRST_BASE).unwrap()),
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map HP_SYS_CLKRST")
        .as_mut_ptr() as *mut u32;
        let alive = xous::syscall::map_memory(
            xous::MemoryAddress::new(ALIVE_BASE),
            Some(xous::MemoryAddress::new(ALIVE_BASE).unwrap()),
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map HP_ALIVE_SYS")
        .as_mut_ptr() as *mut u32;
        let pmu = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2070_4000),
            Some(xous::MemoryAddress::new(0x2070_4000).unwrap()),
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map PMU")
        .as_mut_ptr() as *mut u32;
        log::info!("usb kbd: new maps done");
        // --- PVT auto-dbias bring-up (port of esp-idf
        // components/esp_hw_support/port/esp32s31/pmu_pvt.c; constants
        // from port/esp32s31/include/soc/rtc.h).  esp-idf enables this at
        // boot; our minimal loader boot never did, leaving the HP rail at
        // an uncalibrated dbias - the digital core tolerates it but the
        // USB PHY's analog drivers end up marginal, so SETUPs draw
        // XACTERR (3x no-response) from an otherwise healthy device.
        {
            let rf = |o: usize| rd(pvt, o);
            let wf = |o: usize, v: u32| wr(pvt, o, v);
            // pvt_auto_dbias_init():
            setbits(clkrst, 0x14, 1 << 0); // PVT0 SYS_CLK_EN
            wf(0x64, rf(0x64) & !(1 << 31)); // TIMER_EN off while configuring
            // channel selects: ch0=33 [31:25], ch1=37 [24:18]
            let sel0 = (rf(0x34) & !((0x7f << 25) | (0x7f << 18))) | (33 << 25) | (37 << 18);
            wf(0x34, sel0);
            // channel configs (filter thresholds)
            wf(0x3c, (rf(0x3c) & !0x1_ffff) | 0x11fff);
            wf(0x40, (rf(0x40) & !0x1_ffff) | 0x17fff);
            wf(0x44, (rf(0x44) & !0x1_ffff) | 0x1_0000);
            // auto-adjust commands: pvt[10:0] (lp-hp gap bits stay 0)
            wf(0x50, (rf(0x50) & !0x7ff) | 0x24);
            wf(0x54, (rf(0x54) & !0x7ff) | 0x5);
            wf(0x58, (rf(0x58) & !0x7ff) | 0x427);
            // regulation cycle target
            wf(0x64, (rf(0x64) & !(0xffff << 15)) | (0xffff << 15));
            // function clock: divider 1, then enable
            wr(clkrst, 0x14, (rd(clkrst, 0x14) & !(0xff << 3)) | (1 << 3));
            setbits(clkrst, 0x14, 1 << 11); // PVT0_CLK_EN
            setbits(clkrst, 0x54, 0xf0); // PVT0 peripheral group clocks
            // monitor cells: edge mode, delay limits
            wf(0x198, (rf(0x198) & !3) | 1);
            wf(0xd8, (rf(0xd8) & !(0xff << 2)) | (151 << 2));
            wf(0xdc, (rf(0xdc) & !(0xff << 2)) | (141 << 2));
            wf(0xe0, (rf(0xe0) & !(0xff << 2)) | (134 << 2));
            // charge_pump_init()
            wf(0x2c, (rf(0x2c) & !(0x1f << 27)) | (1 << 27)); // channel code 1
            wf(0x14, 1 << 22); // pump monitor bitmap
            // pvt_func_enable(true)
            setbits(pmu, 0x0c, 1 << 3); // DIG_DBIAS_INIT: start calibration
            wf(0x30, rf(0x30) | (1 << 8)); // MONITOR_CLK_PVT_EN
            wf(0xd8, rf(0xd8) | 1); // monitor enable (unit0)
            for _ in 0..2000 {
                core::hint::spin_loop();
            } // ~10us
            clrbits(pmu, 0x0c, 1 << 14); // hand dbias control to the PVT
            clrbits(pmu, 0x0c, 1 << 3);
            wf(0x64, rf(0x64) | (1 << 31)); // TIMER_EN: auto-dbias active
            for _ in 0..8000 {
                core::hint::spin_loop();
            } // ~50us
            wf(0x28, rf(0x28) | (1 << 9)); // charge pump enable
        }

        log::info!("usb kbd: new pvt done");
        // --- clocks & resets (mirrors usb_utmi_ll.h) ---
        // HP_SYS_CLKRST: APB + core clock enables.
        {
            setbits(clkrst, 0xac, 0b11);
            // CNNT_SYS: UTMIFS + PHYREF clock enables (23, 27); then the reset
            // dance: assert all (29,30,31), de-assert PHY first, then the rest.
            setbits(cnnt, 0, (1 << 23) | (1 << 27));
            setbits(cnnt, 0, (1 << 29) | (1 << 30) | (1 << 31));
            clrbits(cnnt, 0, 1 << 29); // PHY out of reset first
            clrbits(cnnt, 0, (1 << 30) | (1 << 31));
            // PMU: the live demo holds HP_ACTIVE bits our boot never sets
            // - HP_SYS_CNTL.PD_TOP_PD_EN (PMU+0x18 bit31) and CK_POWER
            // XPD_CPLL_I2C (PMU+0x1c bit23).  Without them the PMU
            // anti-idle logic keeps re-asserting the CNNT USB resets and
            // the PHY never delivers CLK60 (frozen HFNUM, dead DMA).
            {
                setbits(pmu, 0x18, 1 << 31);
                setbits(pmu, 0x1c, 1 << 23);
            }
        }

        {
            // ALIVE 0xb0 = the enumerating demo's exact steady state
            // (JTAG ground truth): 0x2180 = OTG_SUSPENDM(7) +
            // REFCLK_MODE(8) + RO DTO(13).  PLL_EN=0 and
            // SUSPENDM_FORCE_EN=0: full automatic PHY control.  The
            // earlier PLL-force / scaledown / SPLL-gate experiments are
            // all reverted - the PHY works as-is once the controller
            // side is configured correctly.
            wr(alive, 0xb0, (1 << 7) | (1 << 8));
            // DP/DM 15k host pulldowns (ground truth: 0x0c).
            wr(alive, 0x24, (1 << 2) | (1 << 3));
        }

        log::info!("usb kbd: new clkreset done");
        {
            // UTMI: the hal only touches fc_06 (configure_ls), but
            // esp-idf's PHY init ALSO programs trims the hal never sees -
            // live-demo JTAG ground truth: fc_00=0x80, fc_01=0xf8,
            // fc_02=0x47, fc_03=0x05, fc_05=0xc1, fc_06=0x49 (bit6 comes
            // from the PHY data, not the hal).  fc_01 biases squelch/
            // DISCONNECT detection - running without these caused
            // phantom DISCONNINT, the port-enable drop and the frozen
            // frame engine.  (fc_07 stays 0: the old bit2 bypass was
            // wrong.)
            wr(utmi, 0x00, 0x80);
            wr(utmi, 0x04, 0xf8);
            wr(utmi, 0x08, 0x47);
            wr(utmi, 0x0c, 0x05);
            wr(utmi, 0x14, 0xc1);
            wr(utmi, 0x18, 0x49);
        }

        // NO core soft reset on this board: the hcd does one at install,
        // but here CSFTRST correlates exactly with the port dying - after
        // it, CURMOD flips to host, then silently reverts to device (the
        // OTG FSM with CONIDSTS=1/B-cable-ID unpins FHMOD) and every
        // host-register write (HPRT.Pwr, FIFOs) is swallowed.  The ROM
        // leaves the core in a state that works; keep it.  PCGCCTL stays
        // ungated regardless (soft reset wouldn't clear GateHclk anyway).
        wr(csr, 0xE00, 0);
        {
            // --- DWC2 core init, mirroring upstream esp-usb esp32s31
            // (usb_dwc_hal.c SOC_IS(ESP32S31) block) ---
            // GOTGCTL: the system boot forces BVALID low via the override
            // (anti-leakage measure); the vendor init CLEARS
            // BvalidOvEn so the HW session FSM detects session validity
            // itself.  Clear ALL session-override bits and the
            // debounce-bypass experiment - overrides break the FSM.
            clrbits(csr, GOTGCTL, (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5)
                | (1 << 6) | (1 << 7) | (1 << 15));
            // PCGCCTL.StopPclk = 0 (resume the PHY clock).
            clrbits(csr, 0xE00, 1 << 0);
            // GOTGCTL: NO session overrides (the hal clears BvalidOvEn
            // and leaves everything else clear; the working demo's
            // GOTGCTL holds only the RO ASESVLD/BSESVLD status bits).
            // The earlier force-valid experiment is reverted - natural
            // session detection latches connect via the reset edge.
            // GAHBCFG: RMW DMAEN(5) + GLBLINTRMSK(0) only - the hal's
            // en_dma_mode + en_global_intr preserve the reset defaults
            // (HBSTLEN/PTXFEMPLVL etc.); the old full write of 0x21
            // clobbered them.
            setbits(csr, GAHBCFG, (1 << 5) | (1 << 0));
            // GUSBCFG = the vendor's working value 0x3000140d:
            // FHMOD(29) | TXENDDELAY(28, reset default 1 - clearing it
            // breaks the UTMI transmit path) | USBTRDTIM=5 (13:10) |
            // PHYIF(3, 16-bit UTMI+) | TOUTCAL=5 (2:0 - zeroing this
            // breaks the UTMI timeout calibration).
            wr(csr, GUSBCFG, 0x3000_140d);
            // Wait for CURMOD to flip to HOST: host-mode registers
            // (HPRT/FIFOs/HCFG) appear to be mode-gated on this core -
            // programming them while CURMOD still reads device gets
            // swallowed (hprt stayed 0 after power-on writes).
            {
                let mut n = 50_000_000usize;
                while rd(csr, GINTSTS) & 1 == 0 && n != 0 {
                    n -= 1;
                }
                log::trace!(
                    "usb kbd: mode={:08x} gusbcfg={:08x} gotgctl={:08x}",
                    rd(csr, GINTSTS),
                    rd(csr, GUSBCFG),
                    rd(csr, GOTGCTL)
                );
            }
            // Clear stale W1C state (GINTSTS 0x014, GOTGINT 0x004).
            wr(csr, GINTSTS, 0xFFFF_FFFF);
            wr(csr, 0x004, 0xFFFF_FFFF);
        }

        {
            // FIFO sizing - balanced defaults of esp-usb's hcd for this
            // RX 0x200 words; non-periodic TX 0x100 words at 0x200;
            // periodic TX 0x80 words at 0x300.  (The earlier 0xf0/0xf0/
            // 0x80 values came from a halt-time junk read: a bare 0xf0 in
            // GNPTXFSIZ sets the NPTX depth to ZERO - the core can never
            // load a SETUP packet and armed channels freeze forever.)
            wr(csr, GRXFSIZ, 0x200);
            wr(csr, GNPTXFSIZ, 0x0100_0200);
            wr(csr, HPTXFSIZ, 0x0080_0300);
            setbits(csr, GRSTCTL, (0x10 << 6) | (1 << 5) | (1 << 4));
            let mut spin = 200_000;
            while rd(csr, GRSTCTL) & ((0x10 << 6) | (1 << 5) | (1 << 4)) != 0 && spin != 0 {
                spin -= 1;
            }
            // FRMCNTRRST (bit 2): restart the host frame counter.
            setbits(csr, GRSTCTL, 1 << 2);
            spin = 200_000;
            while rd(csr, GRSTCTL) & (1 << 2) != 0 && spin != 0 {
                spin -= 1;
            }
        }

        {
            // HCFG: DESCDMA (bit23) + RESVALID=2.  The periodic scheduler
            // is enabled LATER, after the frame list at scratch+0x800 has
            // valid contents (enabling it with a garbage list makes the
            // core try to fetch unprogrammed channels' QTD lists and
            // latches a global AHBERR into every active channel - the
            // demo memsets its list to zero before enabling).
            wr(csr, HCFG, 0x0080_0200);
            wr(csr, HFIR, 60_000);
            // HAINTMSK: channels 0 and 1.
            wr(csr, 0x418, 0x3);
            // GINTMSK = the live demo's 0xa3000000.
            wr(csr, 0x018, 0xa300_0000);

            // Port power ON: the hcd's _port_cmd_power_on.
            wr(csr, HPRT, (rd(csr, HPRT) & !HPRT_ENA) | HPRT_PWR);
        }

        // DMA scratch: one kernel-pool page, and the PHYSICAL address the
        // DWC2 AHB master needs is asked for explicitly. The previous scheme
        // - map HP-SRAM 0x2f07_e000 at an identity VA and hand that number to
        // HCDMA - silently fell apart: the page was re-backed by PSRAM
        // (virt_to_phys(0x2f07e400) = 0x5018f000), so the CPU wrote QTDs into
        // PSRAM while the core fetched uninitialized HP-SRAM. Every control
        // stage then died with AHBERR/XACTERR with the QTDs still marked
        // "not executed", and JTAG at 0x2f07e400 showed the garbage the core
        // was really seeing.
        log::info!("usb kbd: new utmi done");
        let dma = xous::syscall::map_memory(
            None,
            None,
            DMA_SCRATCH_SIZE,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map DMA scratch")
        .as_mut_ptr() as *mut u32;
        // A kernel-pool mapping is only backed once touched; materialize it
        // now so the physical page handed to the core is known up front.
        unsafe {
            let p = dma;
            for i in 0..(DMA_SCRATCH_SIZE / 4) {
                p.add(i).write_volatile(0);
            }
        }
        let dma_phys = xous::syscall::virt_to_phys(dma as usize).unwrap_or(0);
        // CACHE_L1 sync registers, for coherency around DMA transfers.
        log::info!("usb kbd: new scratch done");
        let cache = xous::syscall::map_memory(
            xous::MemoryAddress::new(CACHE_L1_BASE),
            Some(xous::MemoryAddress::new(CACHE_L1_BASE).unwrap()),
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map CACHE_L1")
        .as_mut_ptr() as *mut u32;
        // Nothing periodic is programmed here and PERSCHEDENA stays clear:
        // with a running scheduler and a phantom (never armed) channel 1 in
        // the list, the core holds the port in SE0 - HPRT never latches
        // ConSts and HFNUM freezes (regression vs the build that latched
        // hprt=0x21401).  The ring, the frame list and PERSCHEDENA are all
        // set together in poll_report()'s first arming pass.
        // Coherency A/B with ONE store per 64-byte cache line, so the result is
        // attributable to a single address form. +0x940 is pushed ONLY by a
        // VA-keyed write-back; +0x980 ONLY by a PA-keyed write-back. Whichever
        // "MARK" a JTAG read finds is the form this hardware accepts. +0x9c0 =
        // DONE timeouts for the VA form, +0x9c4 = for the PA form. (The previous
        // three-way probe put every store inside one line, so it proved the page
        // is cached write-back but said nothing about the form - and that also
        // means the earlier all-zero reads of the QTD/payload regions were
        // consistent with dirty-but-unflushed lines, not with unexecuted code.)
        mark_at(dma as usize, 0x940, 0x56);
        let f_va = cache_sync(cache, 1 << 3, dma as usize + 0x940, 16);
        mark_at(dma as usize, 0x980, 0x50);
        let f_pa = cache_sync(cache, 1 << 3, dma_phys + 0x980, 16);
        unsafe {
            let t = (dma as usize + 0x9c0) as *mut u32;
            core::ptr::write_volatile(t, f_va);
            core::ptr::write_volatile(t.add(1), f_pa);
        }
        let _ = cache_sync(cache, 1 << 3, dma_phys + 0x9c0, 16);
        mark_at(dma as usize, 0x910, 1);
        Some(Self {
            csr,
            dma,
            dma_phys,
            clkrst,
            alive,
            pmu,
            pvt,
            cnnt,
            utmi,
            cache,
            events: KeyRawStates::new(),
            state: State::Boot,
            step: EnumStep::DevDesc,
            spin: 0,
            dev_addr: 0,
            speed: Speed::Full,
            ep_mps: 8,
            ep_num: 1,
            iface: 0,
            interval: 10,
            hid_pid: 0,
            hid_next: HID_QTDS, // force an arm on the first poll
            prev: [0u8; 8],
            report: [0u8; 8],
            cfg: [0u8; 128],
            cfg_len: 0,
            seq: 0,
            reset_done: false,
        })
    }

    fn hcchar(&self, ch: usize) -> usize {
        HCCHAR + ch * 0x20
    }
    fn hcint(&self, ch: usize) -> usize {
        HCINT + ch * 0x20
    }

    /// Public milestone hook so the service can mark its own startup stages
    /// in the same uncached scratch page (see `mark_at`).
    pub fn mark(&self, milestone: u32) {
        mark_at(self.dma as usize, 0x910, milestone);
        // Push the marker's own line: the page is cached write-back, so an
        // unsynced marker is invisible over JTAG even when it was written.
        // Physical-address form, matching the kernel's flush_page_phys and
        // graphics-server's proven fb flush; the +0x940/+0x980 A/B probe
        // measures which form this hardware actually honors.
        let _ = cache_sync(self.cache, 1 << 3, self.dma_phys + 0x910, 16);
    }
    fn hctsiz(&self, ch: usize) -> usize {
        HCTSIZ + ch * 0x20
    }
    // (DFIFO slave path removed: this core is scatter/gather DMA only)
    fn hcdma(&self, ch: usize) -> usize {
        0x514 + ch * 0x20
    }

    /// Arm a channel for a Scatter/Gather transfer: HCDMA = QTD list base
    /// with the start index in [8:3], HCTSIZ = (NTD-1)<<8 | pid<<29, ChEn.
    /// `kind`: 0=control 2=bulk (interrupt EPs are queued as bulk so the
    /// non-periodic scheduler runs them without a periodic frame list).
    fn chan_arm(
        &self,
        ch: usize,
        list_off: usize,
        ntd: usize,
        idx: usize,
        dir_in: bool,
        pid: u32,
        kind: u32,
        ep: u8,
        mps: u16,
        sched: u32,
    ) {
        // The core can come back up in BUFFERED DMA mode with the reset-default
        // FIFOs: live dumps caught HCFG = 0x0000_0200 (DescDMA, bit 23, clear)
        // with GNPTXFSIZ = 0x0400_0200 / HPTXFSIZ = 0x0400_0800 on later
        // attempts, while we keep programming QTD lists. Re-assert S/G mode
        // before every activation and say so when we had to.
        if rd(self.csr, HCFG) & (1 << 23) == 0 {
            setbits(self.csr, HCFG, 1 << 23);
        }
        wr(self.csr, self.hcint(ch), 0xffff_ffff); // w1c
        let mut chchar = mps as u32 | (ep as u32) << 11;
        if dir_in {
            chchar |= 1 << 15; // EPDIR
        }
        chchar |= kind << 18 | (self.dev_addr as u32) << 22;
        wr(self.csr, self.hcchar(ch), chchar);
        // HCTSIZ: NTD-1 at [15:8], sched byte 0 for control channels. The S31
        // PID field is [30:29] and the HAL writes the value 2 there for DATA1
        // (0 for DATA0); pid<<30 with PID_DATA1 = 1 lands on exactly that bit,
        // which is what the stage completions need (bit29 = DATA0 hung the S/G
        // engine with the RX FIFO pulsing on a never-matching toggle).
        wr(
            self.csr,
            self.hctsiz(ch),
            sched | (((ntd - 1) as u32) << 8) | (pid << 30),
        );
        wr(
            self.csr,
            self.hcdma(ch),
            (self.dma_phys + list_off) as u32 | ((idx as u32) << 3),
        );
        // 12.54: writeback+invalidate the QTD list BEFORE ChEn. The scratch
        // page is CACHED at runtime (pma_cfg14=0xe), so the QTD writes sit in
        // the D-cache and the DMA reads stale descriptors - the SETUP then
        // halts at CHHLTD without XFERCOMPL and the driver retries ~100
        // times per stage (the ~70 s enumeration latency).
        let _ = cache_sync(self.cache, 1 << 3, self.dma_phys + list_off, 64);
        setbits(self.csr, self.hcchar(ch), 1 << 31); // ChEn
    }

    /// DWC2 requires the ChDis(30)/ChEn(31) handshake to complete before a
    /// channel is reprogrammed; after AHBERR the core can leave ChEn set
    /// (observed HCCHAR0 = 0x8000_0040), and the next activation then runs
    /// against a half-live channel. Request the halt and wait it out.
    fn force_halt(&self, ch: usize) {
        setbits(self.csr, self.hcchar(ch), 1 << 30); // ChDis
        let mut spin = 200_000u32;
        while spin != 0 {
            if self.chan_disabled(ch) {
                break;
            }
            spin -= 1;
            core::hint::spin_loop();
        }
        wr(self.csr, self.hcint(ch), 0xffff_ffff);
    }

    #[inline]
    fn chan_disabled(&self, ch: usize) -> bool {
        rd(self.csr, self.hcchar(ch)) & (1 << 31) == 0
    }

    /// Wait for the channel to halt (QTD EOL reached) or fail.  NAKs are
    /// retried by the core itself in S/G mode; stray ACK/XFERCOMPL bits are
    /// just cleared.
    fn wait_stage(&self, ch: usize, spin: u32) -> Result<(), ()> {
        let mut left = spin;
        // Line-state census: LNSTS (HPRT bits [11:10]) samples D+/D-.
        // J=01 (idle), K=10, SE0=00.  If our TX never drives the wire
        // the census stays all-J; a transmitting host shows K/SE0 hits.
        let mut ln_j = 0u32;
        let mut ln_k = 0u32;
        let mut ln_se0 = 0u32;
        let mut ln_other = 0u32;
        loop {
            let st = rd(self.csr, self.hcint(ch));
            if st & HCINT_ERRORS != 0 {
                wr(self.csr, self.hcint(ch), st);
                // No printing here: a `println!` from this service is a
                // StandardOutput lend to the log server, and that lend is what
                // parked the state machine. The failure signature goes into the
                // JTAG mirror's stage word instead (0x100 | HCINT bits). Full
                // channel state is always readable over JTAG: HCCHARn / HCINTn
                // / HCTSIZn / HCDMAn / HPRT / FIFO sizes.
                set_stage(0x100 | (st & 0x3ff));
                self.force_halt(ch);
                return Err(());
            }
            if st & HCINT_CHHLTD != 0 {
                wr(self.csr, self.hcint(ch), st);
                log::trace!(
                    "usb kbd: ch{} ok st={:08x} ln j={} k={} se0={} o={}",
                    ch, st, ln_j, ln_k, ln_se0, ln_other
                );
                return Ok(());
            }
            if st & HCINT_XFERCOMPL != 0 {
                // Short IN packet: XFERCOMPL arrives WITHOUT the halt
                // (only short interrupt-IN with HOC behaves this way) -
                // mirror the hal: force the halt with ChDis, then treat
                // the imminent CHHLTD as completion.  Clearing it as
                // noise made the data stage spin to timeout while the
                // device's data sat in the RX FIFO.
                wr(self.csr, self.hcint(ch), st);
                setbits(self.csr, self.hcchar(ch), 1 << 30); // ChDis
                continue;
            }
            if st != 0 {
                wr(self.csr, self.hcint(ch), st);
            }
            if left == 0 {
                log::trace!(
                    "usb kbd: ch{} timeout st={:08x} ln j={} k={} se0={} o={}",
                    ch, st, ln_j, ln_k, ln_se0, ln_other
                );
                self.force_halt(ch);
                return Err(());
            }
            left -= 1;
            match (rd(self.csr, HPRT) >> 10) & 3 {
                1 => ln_j += 1,
                2 => ln_k += 1,
                0 => ln_se0 += 1,
                _ => ln_other += 1,
            }
            unsafe { core::arch::asm!("nop") };
        }
    }

    /// Materialize the scratch mapping (a kernel-pool range is only backed
    /// once touched) and cache the physical page that the DWC2 AHB master
    /// must be given. Logs loudly whenever the kernel hands a different page
    /// than last time - that silent swap is what made HCDMA point at memory
    /// the CPU never wrote.
    fn scratch_back(&mut self) {
        // READ-only touch.  The page carries live QTD rings and the periodic
        // frame list while the core is scheduling from it, so a zeroing touch
        // here wipes descriptors the core has already been handed (observed:
        // every HID QTD stayed Active, HCDMA1 pinned at the list head, frame
        // list all zeros after the first control transfer following the arm).
        // One fault materializes the whole page; sample the page stride so a
        // partial mapping would still show up.
        unsafe {
            let p = self.dma as *const u32;
            for i in (0..DMA_SCRATCH_SIZE / 4).step_by(32) {
                let _ = core::ptr::read_volatile(p.add(i));
            }
        }
        let pa = xous::syscall::virt_to_phys(self.dma as usize).unwrap_or(0);
        if pa == 0 {
            log::info!("usb kbd: scratch va={:08x} has no physical backing", self.dma as usize);
        } else if pa != self.dma_phys {
            log::info!("usb kbd: scratch pa {:08x} -> {:08x}", self.dma_phys, pa);
            self.dma_phys = pa;
        }
    }

    /// Full control transfer via a 3-QTD list (setup/data/status), one channel
    /// activation per stage exactly like esp-usb's _buffer_exec /
    /// _buffer_exec_cont. Bounded spins per stage.
    fn control(
        &mut self,
        setup: &[u8; 8],
        data: Option<&mut [u8]>,
        data_len: usize,
    ) -> Result<usize, ()> {
        const CH: usize = 0;
        const NTD: usize = 3;
        let va = self.dma as usize;
        self.scratch_back();
        let data_in = setup[0] & 0x80 != 0;
        let has_data = data_len > 0 && data.is_some();
        // payload: setup packet, then OUT data (IN data lands here too)
        unsafe {
            core::ptr::copy_nonoverlapping(setup.as_ptr(), (va + DATA_OFF) as *mut u8, 8);
        }
        qtd_set(va + QTD_CTRL_OFF, self.dma_phys + DATA_OFF, 8, true, true);
        if has_data {
            if !data_in {
                if let Some(d) = data.as_ref() {
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            d.as_ptr(),
                            (va + DATA_OFF + 8) as *mut u8,
                            data_len,
                        );
                    }
                }
            }
            qtd_set(
                va + QTD_CTRL_OFF + 8,
                self.dma_phys + DATA_OFF + 8,
                data_len as u32,
                true,
                false,
            );
        } else {
            qtd_clear(va + QTD_CTRL_OFF + 8);
        }
        // status stage: zero-length, opposite direction (IN when skipped)
        qtd_set(va + QTD_CTRL_OFF + 16, 0, 0, true, false);
        // The core is given raw physical addresses, so the page backing this
        // mapping must not move underneath us. Re-check it on every control
        // activation and self-heal (with a loud log) if it did.
        let pa_now = xous::syscall::virt_to_phys(va).unwrap_or(0);
        if pa_now != 0 && pa_now != self.dma_phys {
            log::info!(
                "usb kbd: scratch remapped va={:08x} pa={:08x} (was {:08x})",
                va,
                pa_now,
                self.dma_phys
            );
            self.dma_phys = pa_now;
        }
        let syncfail = cache_sync(self.cache, 1 << 3, self.dma_phys, SCRATCH_SYNC);
        if syncfail != 0 {
            log::info!(
                "usb kbd: cache write-back missed {} lines at {:08x}",
                syncfail,
                va,
            );
        }
        // stage 0: SETUP is always OUT/DATA0
        self.chan_arm(CH, QTD_CTRL_OFF, NTD, 0, false, PID_DATA0, 0, 0, 64, 0);
        let st0 = rd(self.csr, self.hcint(CH));
        log::trace!("usb kbd: setup stage0 hcint={:08x} hcdma={:08x}", st0, rd(self.csr, self.hcdma(CH)));
        self.wait_stage(CH, 400_000)?;
        // stage 1: data
        let mut got = 0usize;
        if has_data {
            self.chan_arm(CH, QTD_CTRL_OFF, NTD, 1, data_in, PID_DATA1, 0, 0, 64, 0);
            self.wait_stage(CH, 400_000)?;
            cache_sync(self.cache, 1 << 0, self.dma_phys, SCRATCH_SYNC);
            let (executed, status, rem) = qtd_parse(va + QTD_CTRL_OFF + 8);
            log::trace!("usb kbd: data stage executed={} status={} rem={} got={}", executed, status, rem, got);
            if !executed || status != 0 {
                return Err(());
            }
            got = data_len.saturating_sub(rem);
            if let Some(sink) = data {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        (va + DATA_OFF + 8) as *const u8,
                        sink.as_mut_ptr(),
                        got.min(sink.len()),
                    );
                }
            }
        }
        // stage 2: status, DATA1, direction opposite the data stage
        let st_in = if has_data { !data_in } else { true };
        self.chan_arm(CH, QTD_CTRL_OFF, NTD, 2, st_in, PID_DATA1, 0, 0, 64, 0);
        self.wait_stage(CH, 400_000)?;
        Ok(got)
    }

    /// Advance the state machine and return key events accumulated so far.
    pub fn poll(&mut self) -> KeyRawStates {
        use crate::api::KeyRawStates;
        let events = core::mem::replace(&mut self.events, KeyRawStates::new());
        // JTAG-readable progress mirror - DISABLED for production (12.51).
        // The mirror wrote 10 words + ran a full CACHE_L1 sync (with a
        // 1<<16-spin DONE guard against the engine's flapping busy bit) on
        // EVERY poll; at the keyboard service's poll rate that is a
        // constant multi-million-spin/s MMIO churn - the spinner that made
        // the whole system slow and starved the LCD pixel FIFO (jumps).
        // Set true only for USB bring-up debugging.
        const TRACE_MIRROR: bool = false;
        if TRACE_MIRROR {
        const TRACE_OFF: usize = 0x900;
        unsafe {
            static mut POLLCNT: u32 = 0;
            POLLCNT = POLLCNT.wrapping_add(1);
            let phase = match self.state {
                State::Boot => 1,
                State::Detect => 2,
                State::Enum(_) => 3,
                State::Running => 4,
                State::Dormant => 5,
            };
            static mut PREV_PHASE: u32 = 0;
            if phase != PREV_PHASE {
                // One line per state-machine transition: spin-counter traces
                // only fire after 20 polls, and a single Detect pass can take
                // seconds, so a whole boot can hide every one of them.
                PREV_PHASE = phase;
            }
            let t = (self.dma as usize + TRACE_OFF) as *mut u32;
            core::ptr::write_volatile(t, 0x5452_4143);
            core::ptr::write_volatile(t.add(1), POLLCNT);
            core::ptr::write_volatile(t.add(2), phase);
            core::ptr::write_volatile(t.add(3), rd(self.csr, HPRT));
            core::ptr::write_volatile(t.add(4), rd(self.csr, GINTSTS));
            core::ptr::write_volatile(t.add(5), rd(self.csr, self.hcchar(0)));
            core::ptr::write_volatile(t.add(6), rd(self.csr, self.hcint(0)));
            core::ptr::write_volatile(t.add(7), self.spin);
            core::ptr::write_volatile(t.add(8), unsafe { STAGE });
            core::ptr::write_volatile(t.add(9), self.dma_phys as u32);
            let cf = cache_sync(self.cache, 1 << 3, self.dma_phys + TRACE_OFF, 32);
            if POLLCNT == 1 {
                // One-shot probe of the CACHE_L1 sync engine from a user
                // service: 0 means DONE asserts and the write-back path this
                // driver depends on actually works; non-zero means every QTD
                // we publish is invisible to the USB AHB master regardless of
                // address form, and coherency must be solved another way.
                core::ptr::write_volatile(t.add(10), cf); // DONE-timeout lines
            }
        }
        } // TRACE_MIRROR
        match self.state {
            State::Boot => {
                // ~2s of settle time at the service's 100 ms poll cadence.
                self.spin += 1;
                if self.spin > 20 {
                    self.spin = 0;
                    self.state = State::Detect;
                    set_stage(0);
                }
            }
            State::Detect => {
                let hprt = rd(self.csr, HPRT);
                log::trace!("usb kbd: detect hprt={:08x} reset_done={}", hprt, self.reset_done);
                self.spin += 1;
                if self.spin >= 20 {
                    self.spin = 0;
                }
                // Clear stale event bits (W1C) WITHOUT clobbering the
                // control bits - and crucially WITHOUT writing 1 to
                // PRTENA: on this core PrtEna is WRITE-ONE-TO-CLEAR
                // (usb_dwc_ll_hprt_port_dis sets it to 1 to DISABLE the
                // port!).  The old write-what-you-read and the manual
                // "enable" write were disabling the port the moment the
                // core enabled it after reset - which is why no channel
                // ever dispatched (ch0 timeout, HPRT stuck at 0x21401).
                // Mask bit2 out of every HPRT write; the hardware owns it.
                wr(self.csr, HPRT, hprt & !HPRT_ENA);
                if !self.reset_done {
                    // NO VBUS CYCLING: PrtPwr is hardwired on (schematic
                    // ties the port-power EN pin), and the toggle browns
                    // out the CP2102 console bridge that shares the power
                    // domain - the serial port disappears from the host
                    // every retry.  The bus-reset release below is the
                    // only edge the connect FSM needs.
                    // Bus reset with a GUARANTEED hold (>=10ms, USB TDRST):
                    // PRTRST self-clears instantly on this stepping, so a
                    // self-clear-wait degenerates to a microsecond blip and
                    // the dongle never sees a reset -> no SE0->J edge -> no
                    // ConSts.  VBUS is hardwired (schematic ties the dongle
                    // EN pin on), so this reset release is the ONLY edge
                    // the connect FSM can latch on.
                    wr(self.csr, HPRT, (rd(self.csr, HPRT) | HPRT_RST) & !HPRT_ENA);
                    set_stage(1);
                    {
                        let mut n = 20_000usize; // USB TDRST >=10 ms; each iteration is two
                                                // uncached MMIO reads, so 20k is already
                                                // ~50-100 ms of bus time on this SoC.
                        let mut samples = 0u32;
                        let mut mid = 0u32;
                        while n != 0 {
                            if n == 10_000 {
                                mid = rd(self.csr, HPRT); // is RST still set?
                            }
                            samples += (rd(self.csr, HPRT) & HPRT_RST != 0) as u32;
                            n -= 1;
                            core::hint::spin_loop();
                        }
                        set_stage(0x40 | (samples.min(0x3f) as u32));
                    }
                    set_stage(2);
                    wr(self.csr, HPRT, rd(self.csr, HPRT) & !(HPRT_RST | HPRT_ENA));
                    // Gate on the CONNECT STATUS / line state, not on
                    // PrtEna. The latched-good state this core reaches is
                    // HPRT=0x0002_1401 (ConSts | LNSTS=J | Pwr | PRTSPD=FS)
                    // with bit2 CLEAR even while SETUP transfers dispatched,
                    // so waiting for PrtEna deadlocks detection forever.
                    let mut conn = 0u32;
                    {
                        set_stage(3);
                        let mut n = 200_000usize; // bounded: ~0.3-0.6 s of HPRT polls
                        while n != 0 {
                            conn = rd(self.csr, HPRT);
                            if conn & HPRT_CONSTS != 0 || (conn >> 10) & 3 != 0 {
                                break;
                            }
                            n -= 1;
                        }
                    }
                    log::trace!("usb kbd: conn wait result={:08x}", conn);
                    if conn & HPRT_CONSTS == 0 {
                        // No device pull-up appeared after reset release. Do
                        // not hold the receiver in a continuous reset loop:
                        // wait in Dormant before trying another reset.
                        self.state = State::Dormant;
                        self.spin = 300;
                        return events;
                    }
                    self.reset_done = true;
                    // RE-ASSERT the PHY unsuspend: JTAG shows something
                    // (PMU anti-leakage logic reacting to the reset/VBUS
                    // cycle) rewrites ALIVE 0xb0 back to 0x104 -
                    // SUSPENDM_FORCE_EN=1 with OTG_SUSPENDM=0 = the PHY
                    // held IN SUSPEND: no CLK60, frozen HFNUM, dead DMA
                    // (the working demo holds 0x180).  Also clear the
                    // CNNT reset-assert bits that re-appear.
                    wr(self.alive, 0xb0, (1 << 7) | (1 << 8));
                    let cnnt = self.cnnt;
                    wr(cnnt, 0, rd(cnnt, 0) & !((1 << 29) | (1 << 30) | (1 << 31)));
                    // Settle: let a few SOF frames flow before the first
                    // SETUP (devices commonly ignore tokens until they
                    // have seen SOF after a reset - the XACTERR-on-first-
                    // attempt signature).
                    {
                        let mut n = 2_000_000usize; // spin-only settle: ~20 ms = ~20 SOF frames
                        while n != 0 {
                            n -= 1;
                            core::hint::spin_loop();
                        }
                    }
                    set_stage(4);
                    // Enumerate now: the port is enabled and SOF is on
                    // the wire; the device awaits its address.
                    self.speed = Speed::Full;
                    self.dev_addr = 0;
                    self.ep_mps = 8;
                    self.state = State::Enum(EnumStep::DevDesc);
                }
            }
            State::Enum(step) => {
                let r = self.run_enum(step);
                match r {
                    Ok(next) => {
                        if next == EnumStep::Done {
                            set_stage(5);
                            self.state = State::Running;
                            self.prev = [0u8; 8];
                            self.hid_next = HID_QTDS; // arm a fresh ring on the first poll
                        } else {
                            self.state = State::Enum(next);
                        }
                    }
                    Err(()) => {
                        // enumeration hiccup: restart detection after a pause
                        self.state = State::Dormant;
                        self.spin = 300;
                    }
                }
            }
            State::Running => {
                log::trace!("usb kbd: running, hid_next={}", self.hid_next);
                if self.hid_next == HID_QTDS {
                    set_stage(6);
                }
                if let Some(events) = self.poll_report() {
                    self.events = events;
                }
            }
            State::Dormant => {
                if self.spin != 0 {
                    self.spin -= 1;
                    return events;
                }

                // Re-init once per paced retry: JTAG caught the PMU wiping
                // the USB domain between attempts (CNNT resets re-asserted,
                // UTMI trims cleared, ALIVE suspended). Doing this on every
                // poll would itself keep the PHY in reset.
                let cnnt = self.cnnt;
                setbits(self.clkrst, 0xac, 0b11);
                setbits(cnnt, 0, (1 << 23) | (1 << 27));
                setbits(cnnt, 0, (1 << 29) | (1 << 30) | (1 << 31));
                clrbits(cnnt, 0, 1 << 29);
                clrbits(cnnt, 0, (1 << 30) | (1 << 31));
                wr(self.alive, 0xb0, (1 << 7) | (1 << 8));
                wr(self.alive, 0x24, (1 << 2) | (1 << 3));
                let utmi = self.utmi;
                wr(utmi, 0x00, 0x80);
                wr(utmi, 0x04, 0xf8);
                wr(utmi, 0x08, 0x47);
                wr(utmi, 0x0c, 0x05);
                wr(utmi, 0x14, 0xc1);
                wr(utmi, 0x18, 0x49);
                setbits(self.pmu, 0x18, 1 << 31);
                setbits(self.pmu, 0x1c, 1 << 23);
                clrbits(self.csr, 0xE00, 1 << 0);
                setbits(self.csr, GAHBCFG, (1 << 5) | (1 << 0));
                wr(self.csr, GUSBCFG, 0x3000_140d);
                wr(self.csr, GRXFSIZ, 0x200);
                wr(self.csr, GNPTXFSIZ, 0x0100_0200);
                wr(self.csr, HPTXFSIZ, 0x0080_0300);
                wr(self.csr, HCFG, 0x0080_0200);
                wr(self.csr, HFIR, 60_000);
                wr(self.csr, 0x018, 0xa300_0000);
                wr(self.csr, HPRT, (rd(self.csr, HPRT) & !HPRT_ENA) | HPRT_PWR);
                self.reset_done = false;
                self.dev_addr = 0;
                self.state = State::Detect;
            }
        }
        events
    }

    fn run_enum(&mut self, step: EnumStep) -> Result<EnumStep, ()> {
        Ok(match step {
            EnumStep::DevDesc => {
                log::trace!("usb kbd: devdesc start");
                // GET_DESCRIPTOR(Device, first 8 bytes only: mps at offset 7)
                let mut buf = [0u8; 8];
                let setup =
                    [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x08, 0x00];
                let r = self.control(&setup, Some(&mut buf), 8);
                log::trace!("usb kbd: devdesc control={:?}", r);
                let setup = setup;
                r?;
                self.ep_mps = buf[7] as u16;
                EnumStep::SetAddr
            }
            EnumStep::SetAddr => {
                log::trace!("usb kbd: setaddr start");
                let addr: u8 = 0x2a;
                let setup = [0x00, 0x05, addr, 0x00, 0x00, 0x00, 0x00, 0x00];
                let r = self.control(&setup, None, 0);
                log::trace!("usb kbd: setaddr control={:?}", r);
                r?;
                self.dev_addr = addr;
                EnumStep::CfgHead
            }
            EnumStep::CfgHead => {
                log::trace!("usb kbd: cfghead start");
                // GET_DESCRIPTOR(Config): header first (wTotalLength at 2..4)
                let mut buf = [0u8; 9];
                let setup = [0x80, 0x06, 0x00, 0x02, 0x00, 0x00, 0x09, 0x00];
                self.control(&setup, Some(&mut buf), 9)?;
                let total =
                    u16::from_le_bytes([buf[2], buf[3]]).min(self.cfg.len() as u16) as usize;
                self.cfg[..9].copy_from_slice(&buf);
                self.cfg_len = total;
                EnumStep::CfgFull
            }
            EnumStep::CfgFull => {
                log::trace!("usb kbd: cfgfull start");
                let len = self.cfg_len;
                let mut buf = [0u8; 128];
                let setup = [
                    0x80,
                    0x06,
                    0x00,
                    0x02,
                    0x00,
                    0x00,
                    (len & 0xff) as u8,
                    (len >> 8) as u8,
                ];
                let got = self.control(&setup, Some(&mut buf[..len]), len)?;
                self.cfg[..got].copy_from_slice(&buf[..got]);
                // walk descriptors: find HID boot keyboard interface + INT IN ep
                let mut i = 0usize;
                let mut in_iface = false;
                let mut found = false;
                self.iface = 0;
                while i + 1 < got {
                    let dlen = self.cfg[i] as usize;
                    if dlen < 2 {
                        break;
                    }
                    let dtype = self.cfg[i + 1];
                    if dtype == 0x04 {
                        // interface descriptor
                        let sub = self.cfg[i + 6];
                        let proto = self.cfg[i + 7];
                        in_iface = sub == 1 && proto == 1;
                        if in_iface {
                            self.iface = self.cfg[i + 2];
                        }
                    } else if dtype == 0x05 && in_iface {
                        // endpoint descriptor
                        let epaddr = self.cfg[i + 2];
                        let attr = self.cfg[i + 3];
                        if epaddr & 0x80 != 0 && attr & 3 == 3 {
                            self.ep_num = epaddr & 0x0f;
                            self.ep_mps =
                                u16::from_le_bytes([self.cfg[i + 4], self.cfg[i + 5]]);
                            self.interval = self.cfg[i + 6];
                            found = true;
                            // The FIRST boot-keyboard interface is the
                            // primary keyboard (the NuPhy dongle exposes
                            // a second boot-protocol HID whose vendor
                            // endpoints would otherwise overwrite this).
                            break;
                        }
                    }
                    i += dlen;
                }
                if !found {
                    set_stage(7);
                    return Err(());
                }
                set_stage(8);
                EnumStep::SetConfig
            }
            EnumStep::SetConfig => {
                let setup = [0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00];
                let r = self.control(&setup, None, 0);
                log::trace!("usb kbd: setaddr control={:?}", r);
                r?;
                EnumStep::SetProtocol
            }
            EnumStep::SetProtocol => {
                // SET_PROTOCOL(boot) on the keyboard interface
                let setup = [
                    0x21, 0x0b, 0x00, 0x00, self.iface, 0x00, 0x00, 0x00,
                ];
                if self.control(&setup, None, 0).is_err() {
                    // some dongles reject SET_PROTOCOL; the default report
                    // protocol matches the boot layout closely enough.
                }
                EnumStep::Done
            }
            EnumStep::Done => EnumStep::Done,
        })
    }

    /// Arm the interrupt channel for one report and check for completion.
    /// Returns events when a fresh report differs from the previous one.
    fn poll_report(&mut self) -> Option<KeyRawStates> {
        const CH: usize = 1; // HID IN on its own channel, queued as bulk
        let va = self.dma as usize;
        let mps = self.ep_mps.max(8);
        let st = rd(self.csr, self.hcint(CH));
        // Periodic-path telemetry, printed ONLY when something moves: the
        // console drops lines under a flood, and a per-poll line buries the
        // report lines that matter.  idx = the QTD the core is pointing at;
        // next = descriptors this driver has consumed.  Idle (device NAKing)
        // shows as both frozen; a keystroke advances both.
        unsafe {
            static mut POLLS: u32 = 0;
            static mut LAST_IDX: u32 = 0xFFFF_FFFF;
            POLLS = POLLS.wrapping_add(1);
            let dma = rd(self.csr, self.hcdma(CH));
            let idx = (dma >> 3) & 0x3f;
            if idx != LAST_IDX || st != 0 || POLLS % 400 == 0 {
                // q0/q0b are the ring's first descriptor AS THE CORE LAST
                // wrote it: an invalidate-only sync first, then the read, so a
                // write-back from the AHB master is visible. Active (bit31)
                // staying set with everything else unchanged means the core is
                // retrying a NAK; any change in q0 means it is executing the
                // descriptor.
                cache_sync(self.cache, 1 << 0, self.dma_phys + QTD_INTR_OFF, 8);
                let q0 = *(self.dma as *const u32).add(QTD_INTR_OFF / 4);
                let q0b = *(self.dma as *const u32).add(QTD_INTR_OFF / 4 + 1);
                log::info!(
                    "usb kbd: hid polls={} ch={:08x} dma={:08x} idx={} next={} int={:08x} sz={:08x} fl0={:08x} q0={:08x}/{:08x}",
                    POLLS,
                    rd(self.csr, self.hcchar(CH)),
                    dma,
                    idx,
                    self.hid_next,
                    st,
                    rd(self.csr, self.hctsiz(CH)),
                    *(self.dma as *const u32).add(0x800 / 4),
                    q0,
                    q0b,
                );
                LAST_IDX = idx;
            }
        }
        let mut result = None;
        if st != 0 {
            wr(self.csr, self.hcint(CH), st); // w1c
            if st & HCINT_ERRORS != 0 {
                set_stage(0x300 | (st & 0x3ff));
                self.hid_pid = PID_DATA0;
            }
        }
        // Drain every consumed QTD of the ring.  Each report lands in its
        // OWN descriptor slot, so a press+release pair that fits between
        // two polls is still captured in full: the device buffers only one
        // pending report, so a single-QTD re-arm at the service's ~10 Hz
        // cadence drops every tap shorter than the poll period.
        cache_sync(self.cache, 1 << 0, self.dma_phys, SCRATCH_SYNC);
        let mut keydowns: Vec<crate::api::RowCol> = Vec::new();
        let mut keyups: Vec<crate::api::RowCol> = Vec::new();
        let reports_start = self.hid_next;
        while self.hid_next < HID_QTDS {
            let qva = va + QTD_INTR_OFF + self.hid_next * 8;
            // A ring descriptor is consumed once its ACTIVE bit clears.
            // Unlike the control list (whose descriptors keep their
            // IOC/EOL flags in the writeback), a mid-ring QTD with no
            // flags writes back as an all-zero word - so "not executed"
            // is exactly "ACTIVE still set", not "w0 == 0".
            let w0 = unsafe { (qva as *const u32).read_volatile() };
            if w0 & QTD_ACTIVE != 0 {
                break;
            }
            let status = (w0 >> 28) & 3; // rx_status
            let rem = (w0 & 0x1_ffff) as usize;
            if status != 0 {
                // Advance past a failed descriptor: leaving hid_next parked on
                // it would stall the drain loop, and the ring would never be
                // rebuilt (see the re-arm gate below).
                self.hid_pid = PID_DATA0; // resync the data toggle
                self.hid_next += 1;
                break;
            }
            let got = (mps as usize).saturating_sub(rem).min(self.report.len());
            let slot = va + HID_BUF_OFF + self.hid_next * 8;
            unsafe {
                core::ptr::copy_nonoverlapping(
                    slot as *const u8,
                    self.report.as_mut_ptr(),
                    got,
                );
            }
            let mut events = self.diff_report();
            self.prev = self.report;
            self.hid_pid ^= 1; // data toggle per completed descriptor
            self.hid_next += 1;
            // debug, not info: at 115200 each console line costs ~13 ms of
            // serial time, and this fires for every HID report - i.e. on every
            // key and every autorepeat - which is directly in the typing path.
            // The periodic `hid polls=` line stays at info for idle-state
            // diagnosis (raise the log level to see these raw reports).
            log::debug!(
                "usb kbd: hid qtd{} len={} raw={:02x?} kd={} ku={}",
                self.hid_next - 1,
                got,
                &self.report[..got],
                events.keydowns.len(),
                events.keyups.len(),
            );
            keydowns.append(&mut events.keydowns);
            keyups.append(&mut events.keyups);
        }
        if self.hid_next != reports_start {
            // track_keys() consumes all keyups before all keydowns. Across a
            // drained burst that reordering could leave Shift stuck down after
            // a press/release sequence. Replace the batched modifier edges with
            // the latest report's absolute modifier byte, so the final latch
            // always matches the keyboard rather than the batch's event order.
            keydowns.retain(|rc| rc.r != 9 || !(0xe0..=0xe7).contains(&rc.c));
            keyups.retain(|rc| rc.r != 9 || !(0xe0..=0xe7).contains(&rc.c));
            for bit in 0..8 {
                let rc = crate::api::RowCol { r: 9, c: 0xe0 + bit };
                if self.report[0] & (1 << bit) != 0 {
                    keydowns.push(rc);
                } else {
                    keyups.push(rc);
                }
            }
        }
        if !keydowns.is_empty() || !keyups.is_empty() {
            let mut events = crate::api::KeyRawStates::new();
            events.keydowns = keydowns;
            events.keyups = keyups;
            result = Some(events);
        }
        // (Re-)arm whenever the channel is halted and there is something to
        // rebuild: the last QTD carries EOL, so a completed pass halts the
        // channel. hid_next is pre-set to HID_QTDS as an "arm me" sentinel on
        // the first pass and after enumeration.
        //
        // The previous gate additionally required hid_next == HID_QTDS, but the
        // drain loop legitimately stops early - the next descriptor is still
        // Active, or a QTD came back with an error status - leaving hid_next
        // short of the end forever. Measured consequence: `idx=61 next=61`
        // frozen across thousands of polls, i.e. the keyboard went permanently
        // dead after one burst of typing and never recovered without a reboot.
        // Gate on ChEn so an armed, silently NAK-retrying channel is never
        // re-armed mid-flight.
        if self.hid_next != 0 && rd(self.csr, self.hcchar(CH)) & (1 << 31) == 0 {
            self.hid_next = 0;
            // Reports have been parsed and the frame list is rebuilt below, so
            // it is safe to re-materialize (and re-check) the scratch page.
            self.scratch_back();
            for i in 0..HID_QTDS {
                qtd_set(
                    va + QTD_INTR_OFF + i * 8,
                    self.dma_phys + HID_BUF_OFF + i * 8,
                    mps as u32,
                    i == HID_QTDS - 1,
                    false,
                );
            }
            // Frame list + periodic scheduler, enabled exactly here: the
            // ch1 QTD ring below is real now, so the scheduler cannot
            // fetch a phantom list (that premature enable held the port
            // in SE0 and froze HFNUM).  SCHED_INFO must be non-zero even
            // on non-periodic channels: the core can freeze an armed
            // channel with xfersize[7:0]==0.  HCINTMSK1 only implements
            // three bits (XFERCOMPL|CHHLTD|AHBERR).
            unsafe {
                for i in 0..32usize {
                    // S31 periodic list entries are a per-frame CHANNEL
                    // BITMASK (esp-usb hal: periodic_frame_list[i] |= 1 <<
                    // chan), not DWC2's QTD pointers.  32 entries selected
                    // by HCFG.FRLISTEN=2 (S31 encodes 0=8,1=16,2=32,3=64).
                    (va as *mut u32).add(0x800 / 4 + i).write_volatile(1 << CH);
                }
            }
            // One write-back+invalidate over the whole page covers ring AND
            // frame list.  The frame list used to be written after this sync
            // and then "cleaned" with op=1<<1, which this cache engine
            // ignores (the ROM's Cache_WriteBack_Invalidate_Addr only ever
            // uses WRITEBACK_INV/INV): the core kept fetching a zeroed list
            // and never dispatched the periodic channel.
            let flfail = cache_sync(self.cache, 1 << 3, self.dma_phys, SCRATCH_SYNC);
            if flfail != 0 {
                log::info!("usb kbd: hid arm sync missed {} lines", flfail);
            }
            wr(self.csr, 0x41c, (self.dma_phys + 0x800) as u32); // HFLBADDR
            setbits(self.csr, HCFG, (1 << 26) | (2 << 24)); // PERSCHEDENA | FRLISTEN=32
            wr(self.csr, 0x52c, 0x7);
            self.chan_arm(
                CH,
                QTD_INTR_OFF,
                HID_QTDS,
                0,
                true,
                self.hid_pid,
                3, // interrupt: dispatched by the periodic scheduler
                self.ep_num,
                mps,
                0xff,
            );
        }
        result
    }

    /// Publish the fresh report bump the sequence so the keyboard service
    /// (which polls via a syscall) can detect changes.
    /// Diff the fresh boot report against the previous one, producing
    /// synthesized RowCol events at row 9, col = HID usage code.
    fn diff_report(&self) -> KeyRawStates {
        use crate::api::RowCol;
        let mut events = KeyRawStates::new();
        let mods = self.report[0];
        let pmods = self.prev[0];
        for b in 0..8 {
            let bit = 1 << b;
            let usage = 0xe0 + b as u8;
            // Modifiers are reported at LEVEL, not edge: the HID modifier
            // byte keeps its bit set in every report while the key is
            // held, and the service consumes a shift keydown per shifted
            // character - edge detection would shift only the first one.
            if mods & bit != 0 {
                events.keydowns.push(RowCol { r: 9, c: usage });
            } else if pmods & bit != 0 {
                events.keyups.push(RowCol { r: 9, c: usage });
            }
        }
        for k in 2..8 {
            let key = self.report[k];
            if key == 0 || (0x01..=0x03).contains(&key) {
                continue; // error rollover codes
            }
            if !self.prev[2..8].contains(&key) {
                events.keydowns.push(RowCol { r: 9, c: key });
            }
        }
        for k in 2..8 {
            let key = self.prev[k];
            if key == 0 || (0x01..=0x03).contains(&key) {
                continue;
            }
            if !self.report[2..8].contains(&key) {
                events.keyups.push(RowCol { r: 9, c: key });
            }
        }
        events
    }
}
