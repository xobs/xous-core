//! # Display backend for the ESP32-S31 target (ST7262E43 RGB panel)
//!
//! The drawing framebuffer is the packed-1bpp soft framebuffer shared with
//! the rest of Xous (see `libs/ux-api/src/platform/esp32s31.rs`): 15 words by
//! 480 lines = 7200 words (~29 KiB).  The panel is a dumb 800x480 RGB565
//! sync-mode panel (ESP32-S3-LCD-EV-Board-SUB3 / ST7262E43) driven by the
//! LCD_CAM controller's RGB dot-clock mode: a descriptor ring in PSRAM
//! feeds the AXI DMA and continuously refreshes a 768 KiB RGB565
//! framebuffer.  Contrary to the earlier "free-runs without CPU"
//! assumption, the AXI TX channel PARKS after one pass through the ring
//! (AXI_DMA OUTLINK_PARK bit3 observed set on the live system; the demo's
//! GDMA stays mid-ring only because esp-idf's bounce-buffer driver re-arms
//! it every frame).  Without a per-frame re-arm the LCD FIFO starves, the
//! sync FSM stalls, and PCLK/HSYNC/VSYNC all die.  `pump_loop` (spawned
//! below) re-arms the channel on every VSYNC, mirroring the esp-idf
//! VSYNC_END path.
//!
//! `redraw()` expands dirty 1bpp lines into that framebuffer (centered
//! horizontally: the Xous console is 480 px wide inside the 800 px panel)
//! and writes them back through the cache.
//!
//! Wiring (GPIO33/34 = LCD_R4/R5 are intentionally left alone: they are
//! shared with the USB-JTAG probe, so the red channel loses its two middle
//! bits - invisible on the 1bpp black/white UI this port renders).
//!
//! Line-dirty tracking follows the bao1x convention: the upper 16 bits of
//! the last word of each line are set by the drawing code to request a
//! redraw of that line.

use ux_api::minigfx::{ColorNative, FrameBuffer, Point};
use ux_api::platform::{self, FB_LINES, FB_SIZE, FB_WIDTH_PIXELS, FB_WIDTH_WORDS};

// ---------------------------------------------------------------------------
// Hardware blocks (S31 physical addresses)
// ---------------------------------------------------------------------------
const LCD_CAM: usize = 0x2039_6000;
const AXI_DMA: usize = 0x2034_8000;
// CACHE_L1: D-cache maintenance block (loader PMA5, 0x2C000000 window).
// The D-cache is writeback; the DMA engines read physical memory
// directly, so every CPU write into a DMA buffer must be cleaned here
// before the engine reads it (esp-idf Cache_WriteBack_Addr recipe).
const CACHE_L1: usize = 0x2C00_0000;
const CACHE_SYNC_CTRL: usize = 0x9c; // bit2 writeback, bit4 DONE (RO)
const CACHE_SYNC_MAP: usize = 0xa0;
const CACHE_SYNC_ADDR: usize = 0xa4;
const CACHE_SYNC_SIZE: usize = 0xa8;
const CACHE_MAP_L1_DCACHE: u32 = 1 << 4;
const CACHE_LINE: u32 = 64;
const GPIO: usize = 0x2058_3000;
const IO_MUX: usize = 0x2058_2000;
const CLKRST: usize = 0x2058_7000;
// (CACHE_L1 base + sync offsets are defined above with the other blocks)

// PSRAM framebuffer: 800x480x2 = 768000 bytes at the base of the 16 MiB
// PSRAM window (0x5000_0000).  The first 768 KiB of the window is the one
// contiguous region that is (a) ROM-MSPI-backed - JTAG write/read verified
// - where pages above the 4 MiB pool are void reads (0addbad0) with
// silently dropped writes, (b) exclusively ours: the loader marks the
// pages owner-1 in the RPT so the demand pager never hands them out, and
// (c) uncached - loader PMA[3] (lower index than the pool's cached PMA[7],
// first match wins) so CPU stores land in RAM for the AXI DMA.  The
// 480-entry descriptor ring follows the framebuffer inside the same map.
const FB_PHYS: usize = 0x5000_0000;
// PSRAM uncached mirror (SOC_NON_CACHEABLE_OFFSET_PSRAM = 0x2000_0000):
// same physical cells as 0x5000_0000, hardwired bypass-DRAM on the T-Head
// PMA (proven recipe: the loader's trampoline stack at 0x7000_8000). The
// cached window's D-cache + the writeback/sync engine are the failure
// path: redraw()'s 768 KiB of stores saturate the CACHE_SYNC engine
// (its DONE-poll guard silently breaks), the fb's dirty lines are never
// written back, and the panel dies the moment real content replaces the
// boot frame. fb16/descriptors/mark go through this mirror instead:
// stores reach DRAM directly, no flush ever needed. The AXI DMA keeps
// reading FB_PHYS (physical is identical either way).
const FB_NC: usize = 0x7000_0000;
const FB_MAP: usize = 0xC_0000; // RGB565 framebuffer + descriptor ring
// DMA reads descriptors + pixels via the NORMAL PSRAM window (the only
// configuration that produces VSYNC). The CPU writes them via the
// NON-CACHEABLE ALIAS (FB_NC) instead, so no dirty cache lines exist for
// the fb/ring - a dirty-line write-back under LCD DMA load is the
// remaining way PSRAM-resident memory outside the fb can be corrupted.
const DESC_PHYS: usize = FB_PHYS + 0xB_C000;
const LINE_PHYS: usize = 0x2f07_2000; // (unused) earlier HP-line test
// Software (1bpp) framebuffers.
// FB_SIZE words = 16 words/line * 480 lines = 7680 words = 0x7800 bytes.
// The 1bpp fb/srfb are anonymous kernel-pool boxes (see XousDisplay::new):
// pinned PSRAM addresses are not usable for them (raw-VA stores through
// loader identity-L0 PTEs wedge the CPU; map_memory's page claim hits
// phantom ownership - MemoryInUse on every in-window page tried).
const PANEL_W: usize = 800;
const PANEL_H: usize = 480;
const LINE_BYTES: usize = PANEL_W * 2;
// Horizontal phase of the scan relative to the frame buffer.
//
// DISPLAY_PHASE_PX is the fb column that the panel samples as its own leftmost
// active pixel. The engine begins consuming the DMA byte stream a fixed distance
// into the frame, so fb content renders DISPLAY_PHASE_PX to the LEFT of where its
// fb coordinates suggest; the composite offsets by the same amount to land the
// console in the middle of the glass.
//
// The ring rotation in `descriptors()` (ROT_BYTES = 1120) removes the bulk of the
// effect - it must move in 32 B bursts (16 px), so it cannot finish the job - and
// this constant absorbs the rest with arbitrary precision, because fb content
// placement has no alignment constraint.
//
// Measured from a clean photo (no tape over the bezel) of the colour-stripe
// ruler: stripe boundaries land at fb columns 0,100,...,800 with a uniform
// 1.33 img px/fb px, the glass spans ~815 fb px, and fb column 0 sits ~9 px
// inside the glass edge. That agrees with the rotation model - B ~ 234 px plus
// ROT_BYTES/2 = 560 px puts the sampled edge column at 794, i.e. fb column 0 at
// screen x ~ 6 - so the model and the measurement corroborate each other.
//
// Photo hygiene, learned the hard way: anchor on the stripes, not the bezel (the
// protective tape hides 30-40 fb px at each edge); detect boundaries by chroma
// change rather than naming hues (the panel's blue cast makes magenta read as red
// and green as yellow); and compute fb<->image addresses in code, since two
// "paint failures" here were my own base+offset arithmetic.
//
// Re-measure after changing the start ordering, the porches, or the dot clock.
const DISPLAY_PHASE_PX: usize = 4; // keep EVEN: the redraw expansion writes
                                    // paired u32s into fb16, which requires
                                    // XOFF (160 + this) to stay 4-byte aligned.
                                    // 12.47: with ROT_BYTES=0 the residue is
                                    // ~4-12B, so XOFF=164 centers the console
                                    // (glass 160..639); residual 2-6px seam
                                    // sits at glass cols ~794..799 inside the
                                    // white right margin.
const XOFF: usize = (PANEL_W - FB_WIDTH_PIXELS) / 2 + DISPLAY_PHASE_PX; // center the console

// GPIO matrix signal indices (S31 gpio_sig_map.h)
const SIG_PCLK: u32 = 149;
const SIG_DE: u32 = 151; // "LCD_H_ENABLE" on the schematics
const SIG_HSYNC: u32 = 152;
const SIG_VSYNC: u32 = 153;
const SIG_D0: u32 = 154; // DATA_OUT0..15 = 154..169

/// (gpio, matrix-signal) pairs.  D12/D13 (LCD_R4/R5, GPIO33/34) are omitted:
/// those pins are wire-wrapped to the USB-JTAG probe.
const PINMAP: &[(u32, u32)] = &[
    // data bus: D0..D11 = B3..B7, G2..G7, R3
    (8, SIG_D0 + 0),
    (9, SIG_D0 + 1),
    (10, SIG_D0 + 2),
    (11, SIG_D0 + 3),
    (12, SIG_D0 + 4),
    (13, SIG_D0 + 5),
    (14, SIG_D0 + 6),
    (15, SIG_D0 + 7),
    (16, SIG_D0 + 8),
    (17, SIG_D0 + 9),
    (18, SIG_D0 + 10),
    (19, SIG_D0 + 11),
    // D12, D13 on GPIO35/36 (ground-truthed from the live esp-idf RGB
    // demo: signals 166/167; GPIO33/34's D12/D13 assignment in the
    // schematic is not what the working demo drives)
    (35, SIG_D0 + 12),
    (36, SIG_D0 + 13),
    (40, SIG_PCLK),
    (43, SIG_DE),
    (44, SIG_HSYNC),
    (45, SIG_VSYNC),
];

// ST7262E43 / SUB3 800x480 panel. Timings verified live on this board by
// the esp-idf RGB demo (see constants below); pclk active on the negative
// edge, source PLL160M through the group + internal clkm dividers.
const HSW: u32 = 4;
const HBP: u32 = 8;
const HACT: u32 = PANEL_H as u32 * 0 + 800; // horizontal active = 800 px
const HFP: u32 = 8;
const VSW: u32 = 4;
const VBP: u32 = 8;
const VACT: u32 = 480;
const VFP: u32 = 8;

// register offsets inside LCD_CAM
const LCD_CLOCK: usize = 0x00;
const LCD_USER: usize = 0x14;
const LCD_MISC: usize = 0x18;
const LCD_RGB_VERTICAL: usize = 0x1c;
const LCD_RGB_HORIZONTAL: usize = 0x20;
const LCD_RGB_BLANK: usize = 0x24;
const LCD_RGB_CTRL: usize = 0x28;
// bits
const USER_DOUT: u32 = 1 << 24; // data phase enable
const USER_ALWAYS_OUT: u32 = 1 << 13;
const USER_BYTE_MODE_16: u32 = 1 << 19; // byte_mode[20:19] = 1
const USER_UPDATE: u32 = 1 << 21;
const USER_START: u32 = 1 << 27;

// AXI DMA OUT channel 0 register offsets (memory -> peripheral = LCD).
// The LCD data sink is a TX peripheral: the OUT channel feeds it, the IN
// channel would be for camera-style RX.  Offsets from axi_dma_reg.h.
const DMA_OUT_CONF0: usize = 0x148;
const DMA_OUT_CONF1: usize = 0x14c;
const DMA_OUT_LINK1: usize = 0x158;
const DMA_OUT_LINK2: usize = 0x15c;
const DMA_OUT_DSCR: usize = 0x16c; // AXI_DMA_OUT_DSCR_CH0: current descriptor addr
const DMA_OUTFIFO_STATUS: usize = 0x150; // AXI_DMA_OUTFIFO_STATUS_CH0; L3_CNT[7:2] = bytes in L3 Tx FIFO
const DMA_OUT_PERI_SEL: usize = 0x17c;
const DMA_MISC_CONF: usize = 0x2a8; // module reg clock, bit4 clk_en
const LCD_LC_INT_RAW: usize = 0x68;
const LCD_LC_INT_ENA: usize = 0x64;
const LCD_LC_INT_CLR: usize = 0x70;
/// CLIC id the loader routes matrix source 13 (ETS_LCD_CAM_INTR_SOURCE) to,
/// with IE armed (loader/src/platform/esp32s31.rs::irq::LCD_CAM). It has to be
/// >= 16: ids 0-15 are reserved for software interrupts and their CLIC cells
/// are not implemented, so a source routed there can never be enabled.
/// Claiming it in the kernel sets the MASK bit that makes the M-mode
/// trampoline forward the event to this process.
const LCD_IRQ: usize = 16;
/// OUT_CONF0 for the LCD's TX channel. burst_size_sel[7:5]: 0..4 = 8/16/32/
/// 64/128 B beats; bit10 = outdscr_burst_en (INCR burst for descriptor reads).
/// 0x020 = sel 1 (16 B) is the historical value; it also caps how fast the
/// engine can be fed, which is what starves the async FIFO when the dot clock
/// is raised (measured: /5 divider = 11.3 Hz with underruns=0, /1 = ~54 Hz with
/// an underrun latched on EVERY poll, /2 = ~25 Hz also starved, panel showing
/// vertical static).
/// 0x460 = sel 3 (64 B) + descriptor burst is what the live esp-idf
/// reference runs (JTAG dump, 2026-10-30), and every other LCD/DMA register
/// matches it byte-for-byte - but re-testing 0x460 AND plain 0x060 (sel 3
/// only) in the full Xous system reproducibly panics PID 8 with "yielded
/// when no parent context was present" (a kernel IPC-envelope corruption
/// signature), while sel 1 has been clean across many boots. The isolated
/// esp-idf demo tolerates 64 B bursts because it has no concurrent PSRAM
/// IPC traffic; Xous's kernel messages share the port, and the 64 B DMA
/// read burst path corrupts them. THIS is the true mechanism behind the
/// old "wider burst corrupts memory" observation - the conclusion was
/// right, the framing was wrong. Stay on sel 1 (16 B).
const DMA_OUT_BURST: u32 = 0x020;
/// LC_DMA_INT_* bits: 0 = LCD_VSYNC, 1 = LCD_TRANS_DONE, 4 = LCD_UNDERRUN.
const LCD_INT_FRAME_BITS: u32 = 0x13;
const LCD_TRANS_BUFF_CFG: usize = 0x3c; // bit0: lcd_trans_buffer_ena
const HP_SYS: usize = 0x2058_6000; // LCDCAM mem low-power ctrl at +0x264

// HP_SYS_CLKRST offsets
const CLK_AXI_PDMA: usize = 0x78;
const CLK_LCDCAM: usize = 0x14c;
const CLK_LCD_PCLK: usize = 0x150;
const CLK_LCDCAM_CORE: usize = 0x154;

#[inline]
unsafe fn rd(base: *mut u32, off: usize) -> u32 {
    base.add(off / 4).read_volatile()
}
#[inline]
unsafe fn wr(base: *mut u32, off: usize, v: u32) {
    base.add(off / 4).write_volatile(v)
}
#[inline]
unsafe fn setbits(base: *mut u32, off: usize, bits: u32) {
    let p = base.add(off / 4);
    p.write_volatile(p.read_volatile() | bits);
}
#[inline]
unsafe fn clrbits(base: *mut u32, off: usize, bits: u32) {
    let p = base.add(off / 4);
    p.write_volatile(p.read_volatile() & !bits);
}

pub struct MainThreadToken(());

pub enum Never {}

#[inline]
pub fn claim_main_thread(f: impl FnOnce(MainThreadToken) -> Never + Send + 'static) -> ! {
    // Just call the closure - this backend will work on any thread
    #[allow(unreachable_code)] // false positive
    match f(MainThreadToken(())) {}
}

struct LcdHw {
    lcd: *mut u32,
    dma: *mut u32,
    gpio: *mut u32,
    iomux: *mut u32,
    clkrst: *mut u32,
    cache: *mut u32,
    hpsys: *mut u32,
    /// RGB565 framebuffer, identity-mapped PSRAM (uncached PMA window)
    fb16: *mut u16,
    running: bool,
}

/// Map `phys` at a kernel-chosen per-process VA (NOT identity).  The fb16 and
/// descriptor ring are reached by the AXI DMA via their PHYSICAL addresses
/// (DMA_OUT_LINK2 = DESC_PHYS; descriptor buf/next = FB_PHYS/..), and the
/// fb16 claim-bypass (mem.rs) keys on the PA range - so VA == PA is not
/// required.  Pinning VA == PA landed the U=1 PTEs in the loader's SHARED
/// slot-320 identity L0, which leaked the framebuffer into every process
/// root; a kernel-chosen VA (mem_default_base region, a per-process slot)
/// keeps the map private to this process.
fn map(phys: usize, len: usize, what: &str) -> *mut u32 {
    // VA == PA for everything (MMIO and the PSRAM fb/font window).
    // Attempts measured on this port:
    // - virt=None: unbacked - the fb self-test wrote 0xdeadbeef and read
    //   0x0, and fb stores never reached PSRAM;
    // - virt=PA+0x2000_0000: the kernel still returned VA==PA, same result;
    // - virt=PA: fb_mark values DID land at 0x500B_BA70 (JTAG-verified in
    //   an earlier build). The crash that followed it was the LCD INT_ENA
    //   interrupt storm, now masked - so identity is the shape to re-test.
    let virt = phys;
    match xous::syscall::map_memory(
        xous::MemoryAddress::new(virt),
        Some(xous::MemoryAddress::new(phys).unwrap()),
        len,
        xous::MemoryFlags::R | xous::MemoryFlags::W,
    ) {
        Ok(r) => r.as_mut_ptr() as *mut u32,
        Err(e) => panic!("lcd: cannot map {} at {:08x}: {:?}", what, phys, e),
    }
}

/// Progress marker written into the framebuffer itself and read back via
/// JTAG (mdw 0x500BBA70 1).  The CP2102 console drops bytes under the
/// kernel log flood and the log server never routes graphics-server
/// records, so neither log::info nor raw UART writes are reliable bring-up
/// instrumentation.  The FB is uncached (loader PMA[3]): every store is
/// immediately visible to the debugger.
static mut FB_BASE: usize = 0;

/// The ONE framebuffer mapping. A second map of the same PA at a new VA is
/// rejected with ShareViolation, so fb_mark and LcdHw must share this.
pub fn fb_base() -> usize {
    unsafe {
        if FB_BASE == 0 {
            FB_BASE = map(FB_PHYS, FB_MAP, "framebuffer") as usize;
        }
        FB_BASE
    }
}

pub fn fb_mark(_step: u32) {
    // Retired: the bring-up markers used a `static mut` base later observed
    // as 0x100, sending the marker store to 0x000b_bb70 and killing pid6.
    // The LcdHw self-test + JTAG fb dumps give the evidence without it.
}

/// TEMPORARY diagnostic: paint a known pattern directly into fb16
/// (16-line red/blue bands, white markers at lines 0/120/240/360) so a
/// visual check can decode the engine's line mapping.  When true,
/// redraw() repaints this instead of expanding the 1bpp fb.
static TEST_PATTERN: bool = false; // calibration border lives in draw_test_pattern (12.44); true only during JTAG zeroing

unsafe fn draw_test_pattern(fb16: *mut u16) {
    // Calibration border (12.44): red 4px rectangle at the fb outer edges on
    // black, with a white 12px square at the TOP-LEFT corner so the
    // direction of any phase shift is unambiguous on the glass. Iterate the
    // offset with the user: ring rotation (ROT_BYTES, 32 B = 16 px steps,
    // 1600 B = one line) + DISPLAY_PHASE_PX for the sub-16 px remainder.
    for line in 0..PANEL_H {
        for x in 0..PANEL_W {
            let border = line < 4 || line >= PANEL_H - 4 || x < 4 || x >= PANEL_W - 4;
            let corner_mark = line < 12 && x < 12;
            let color = if corner_mark {
                0xFFFF // white top-left mark
            } else if border {
                0xF800 // red border
            } else {
                0x0000 // black
            };
            fb16.add(line * PANEL_W + x).write_volatile(color);
        }
    }
}

/// Startup test card: 16-line red/blue bands with white marker lines at
/// 0/120/240/360 plus a scrolling green tick pattern. Painted directly
/// into fb16 from the main loop (no fonts, no 1bpp expansion, no heap),
/// one band row per call, so the first seconds of boot visibly prove the
/// content -> framebuffer -> AXI DMA -> panel chain while staying
/// responsive to the DMA pump and IPC.
static mut PATTERN_ROW: usize = 0;

unsafe fn paint_pattern_row(fb16: *mut u16) {
    let line = PATTERN_ROW % PANEL_H;
    if line == 0 {
        // fresh card: blank first so a mid-paint frame stays consistent
        core::ptr::write_bytes(fb16, 0, PANEL_W * PANEL_H * 2);
        PATTERN_ROW = 0;
    }
    let color = match line {
        0 | 120 | 240 | 360 => 0xFFFF,
        _ if (line / 16) % 2 == 0 => 0xF800, // red band
        _ => 0x001F,                        // blue band
    };
    let dst = fb16.add(line * PANEL_W);
    for x in 0..PANEL_W {
        let px = match x {
            0..=80 => color,
            _ if ((x + PATTERN_ROW) / 32) % 2 == 0 => 0x07E0,
            _ => 0x0000,
        };
        dst.add(x).write_volatile(px);
    }
    cache_flush(FB_PHYS + line * LINE_BYTES, LINE_BYTES);
    PATTERN_ROW += 1;
}

/// Write back a physical address range through the CACHE_L1 sync block
/// (esp-idf Cache_WriteBack_Addr recipe: MAP/ADDR/SIZE, trigger
/// writeback, poll DONE; done twice as the ROM does).
fn cache_flush(phys: usize, len: usize) {
    static mut BASE: *mut u32 = core::ptr::null_mut();
    let base = unsafe {
        if BASE.is_null() {
            BASE = map(CACHE_L1, 4096, "CACHE_L1");
        }
        BASE
    };
    let mut addr = (phys as u32) & !(CACHE_LINE - 1);
    let end = ((phys + len) as u32 + CACHE_LINE - 1) & !(CACHE_LINE - 1);
    unsafe {
        wr(base, CACHE_SYNC_MAP, CACHE_MAP_L1_DCACHE);
        while addr < end {
            // chunk by 1 MiB so the size register never wraps past a
            // 32-bit count of lines
            let chunk = (end - addr).min(1 << 20);
            wr(base, CACHE_SYNC_ADDR, addr);
            wr(base, CACHE_SYNC_SIZE, chunk);
            for _ in 0..2 {
                wr(base, CACHE_SYNC_CTRL, 1 << 2); // WRITEBACK_ENA
                let mut guard = 0u32;
                while rd(base, CACHE_SYNC_CTRL) & (1 << 4) == 0 {
                    guard += 1;
                    if guard > 1 << 20 {
                        // The unbounded poll was stalling the gfx main loop
                        // on its first iteration; proceed and keep the UI
                        // alive (the fb is uncached under the loader PMA
                        // anyway, so a missed sync is not fatal).
                        static mut WARNED: bool = false;
                        if !WARNED {
                            WARNED = true;
                            log::info!("lcd: cache_sync TIMEOUT at {:08x}", addr);
                        }
                        break;
                    }
                    core::hint::spin_loop();
                }
            }
            addr += chunk;
        }
    }
}

/// 4 source bits -> 4 RGB565 pixels. A SET bit is Light (white); gam's
/// blitstr2 rasterizes glyphs by CLEARING bits, so a CLEAR bit is ink. The old
/// mapping (1 -> black) made every textview invisible.
const fn pix_lut() -> [[u16; 4]; 16] {
    let mut t = [[0u16; 4]; 16];
    let mut i = 0;
    while i < 16 {
        let mut j = 0;
        while j < 4 {
            t[i][j] = if (i >> j) & 1 != 0 { 0xFFFF } else { 0 };
            j += 1;
        }
        i += 1;
    }
    t
}
/// Deferred engine start (12.41 boot-transient bypass): the esp-idf
/// start_transmission order, run from pump_tick once the system is quiet so
/// the first frames do not underrun and freeze the phase at a random spot.
/// `lcd`/`dma` are the backend's mapped register bases (same values the
/// deferred start() captured). Idempotent: caller clears ARM_PENDING first.
unsafe fn arm_engine(lcd: *mut u32, dma: *mut u32) {
    clrbits(lcd, LCD_USER, USER_START);
    setbits(lcd, LCD_USER, USER_UPDATE);
    // NEXT_FRAME_EN (LCD_MISC bit25): free-running frames.
    setbits(lcd, LCD_MISC, 1 << 25);
    setbits(lcd, LCD_USER, 1 << 28); // lcd_reset: frame counter to idle
    clrbits(lcd, LCD_USER, 1 << 28);
    setbits(lcd, LCD_MISC, 1 << 27); // lcd_afifo_reset: FIFO empty
    clrbits(lcd, LCD_MISC, 1 << 27);
    // pump_frame(): reset + arm + start the channel AFTER the FIFO is empty.
    wr(dma, DMA_OUT_PERI_SEL, 0);
    setbits(dma, DMA_OUT_CONF0, 1 << 0);
    clrbits(dma, DMA_OUT_CONF0, 1 << 0);
    wr(dma, DMA_OUT_CONF0, DMA_OUT_BURST);
    wr(dma, DMA_OUT_CONF1, 0); // no owner check
    wr(dma, DMA_OUT_LINK2, DESC_PHYS as u32);
    wr(dma, DMA_OUT_LINK1, 1 << 1);
    // Prime to a FIXED DESCRIPTOR POSITION, not a fixed time (12.52): the
    // old fifo_prime_delay (500 NOPs) made the arm state depend on the
    // flash/cache timing of the surrounding code, so EVERY rebuild landed
    // the phase differently - the root cause of the repeated hand-tunings.
    // The TX prefetch advances a couple of descriptors then stalls on the
    // not-yet-started LCD's back-pressure; waiting for the head to reach
    // descriptor #PRIME makes the arm state a function of the position
    // alone, identical on every boot of every build.
    const PRIME_DESCRIPTORS: u32 = 2; // observed natural prefetch stall depth
    let target = (DESC_PHYS + PRIME_DESCRIPTORS as usize * 16) as u32;
    let mut guard = 0u32;
    while rd(dma, DMA_OUT_DSCR) != target {
        guard = guard.wrapping_add(1);
        if guard > 10_000_000 {
            break; // the head never reached #PRIME; arm with what we have
        }
    }
    wr(lcd, LCD_USER, USER_DOUT | USER_ALWAYS_OUT | USER_BYTE_MODE_16 | USER_UPDATE);
    setbits(lcd, LCD_USER, USER_START);
    ENGINE_STARTED = true;
    log::info!(
        "lcd: engine started (deferred) lvl={} dscr={:08x}",
        (rd(dma, DMA_OUTFIFO_STATUS) >> 2) & 0x3F,
        rd(dma, DMA_OUT_DSCR)
    );
    // 12.49: the panel was OFF during the boot paints (this deferral), and
    // the pool churn in that window can clobber the 1bpp fb (its pages
    // reclaimed and zeroed - observed as a blank white panel that only
    // typing fixed). A legit canvas is 0xFF-seeded, so zeros mean wiped:
    // restore from srfb (the stash survives), then ask the main loop for a
    // full repaint (DONE_FIRST=false forces expansion of every line).
    unsafe {
        let fb = SWFB_FB;
        let srfb = SWFB_SRFB;
        if !fb.is_null() && !srfb.is_null() && *fb == 0 && *fb.add(64) == 0 {
            core::ptr::copy_nonoverlapping(srfb, fb, FB_SIZE);
            log::info!("lcd: arm repaired 1bpp fb from srfb (pool churn wipe)");
        }
        DONE_FIRST = false;
        REPAINT_AT_ARM = true;
    }
}

/// 12.52: one-shot write-path benchmark, logged at init. The typing lag is
/// dominated by fb16 write throughput; measure the candidate paths before
/// changing anything else. Times off CLIC mtime (fixed 16 MHz).
fn write_path_benchmark() {
    const BYTES: usize = 64 * 1024;
    // SYSTIMER UNIT0: PA 0x2039_9000, LO at +0x44 (the same counter the
    // kernel's rand.rs uses; NOT the CLIC-mtime guess that hung init).
    // Timebase: the LCD frame engine's own VSYNC latch. Every software
    // counter on this chip is dead for our purposes (SYSTIMER frozen,
    // ticktimer ElapsedMs=0 because its IRQ is never enabled, and the frame
    // counter can't advance while init is blocked). But LC_INT_RAW bit0
    // latches at every hardware frame boundary (~9-11 Hz) regardless of what
    // the CPU is doing, so polling it across the loop measures real time.
    let rd = || {
        static mut FRAMES: u32 = 0;
        unsafe {
            let raw = core::ptr::read_volatile((LCD_CAM + LCD_LC_INT_RAW) as *const u32);
            if raw & 1 != 0 {
                core::ptr::write_volatile((LCD_CAM + LCD_LC_INT_CLR) as *mut u32, 1);
                FRAMES += 1;
            }
            FRAMES
        }
    };
    let fb16 = 0x5000_0000usize as *mut u32;
    unsafe {
        let t0 = rd();
        for _ in 0..256 {
            for i in 0..BYTES / 4 {
                core::ptr::write_volatile(fb16.add(i & 0x3fff), i as u32);
            }
        }
        let t1 = rd();
        log::info!(
            "lcd: bench fb16-direct {} B in {} ticks = {} B/s",
            BYTES * 256,
            t1.wrapping_sub(t0),
            (BYTES as u64 * 256).saturating_mul(16_000_000) / t1.wrapping_sub(t0).max(1) as u64
        );
        let buf = xous::syscall::map_memory(
            xous::MemoryAddress::new(0),
            None,
            BYTES,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("bench alloc");
        let b = buf.as_mut_ptr() as *mut u32;
        let t2 = rd();
        for _ in 0..256 {
            for i in 0..BYTES / 4 {
                core::ptr::write_volatile(b.add(i), i as u32);
            }
        }
        let t3 = rd();
        let pa = xous::syscall::virt_to_phys(b as usize).unwrap_or(0);
        cache_flush(pa, BYTES);
        let t4 = rd();
        log::info!(
            "lcd: bench cached-write {} B in {} ticks (+flush {} ticks) = {} B/s",
            BYTES * 256,
            t3.wrapping_sub(t2),
            t4.wrapping_sub(t3),
            (BYTES as u64 * 256).saturating_mul(16_000_000) / t3.wrapping_sub(t2).max(1) as u64
        );
        xous::syscall::unmap_memory(buf).ok();
    }
}

/// Release the PSRAM port for `iters` MMIO reads (~150 ns each, side-effect
/// free) so the LCD's pixel DMA can refill the AFIFO mid-burst. The uncached
/// fb16 expansion stores otherwise monopolize the port and the AFIFO runs
/// dry at frame boundaries (lcd: fifo@vsync min=0, 12.41).
fn bus_release_gap(iters: usize) {
    for _ in 0..iters {
        unsafe { core::ptr::read_volatile((LCD_CAM + LCD_LC_INT_RAW) as *const u32) };
    }
}

static PIX_LUT: [[u16; 4]; 16] = pix_lut();

/// Frame pacing is entirely in hardware; this loop is only a watchdog.
///
/// The AXI TX chain is self-looping: `auto_after_eof` (DMA_OUT_LINK1 bit0) makes
/// the channel reload its descriptor from OUT_LINK2 (the ring head) when it
/// reaches EOF, and `LCDCAM_LCD_NEXT_FRAME_EN` (LCD_MISC bit25) lets the timing
/// FSM chain frames without a restart command. That is the vendor's own
/// arrangement for this target - esp-idf's `GDMA_FINAL_LINK_TO_DEFAULT` behind a
/// free-running engine, with `RGB_LCD_NEEDS_SEPARATE_RESTART_LINK = 0` on S31.
///
/// This replaces the earlier scheme of stopping the channel, resetting the frame
/// counter and async FIFO, and re-asserting USER_START once per pass from the
/// message loop. That put the CPU scheduler directly into the frame timing path:
/// the FIFO was drained to a variable depth between the reset and the restart,
/// so the byte offset the engine began a frame at moved with load - visible as
/// the picture jumping sideways and vertically while typing or when other
/// services got busy. With the chain running free, the FIFO settles to a fixed
/// occupancy, the phase is established once at start, and `ROT_BYTES` below stays
/// valid across boots without re-derivation.
///
/// `INT_ENA` stays zero: frame boundaries are counted by reading `LC_INT_RAW`,
/// never by an interrupt (an armed but uncleared frame latch storming the CLIC
/// is documented in 12.71).
static mut PUMP_FRAMES: u32 = 0;
static mut PUMP_WD: u32 = 0;
static mut PUMP_UNDERRUN: u32 = 0;
static mut PUMP_TICKS: u32 = 0;
// fifo@vsync low-water probe (12.51, re-enabled for the post-pool-move jump).
static mut FIFO_MIN: u32 = 0xFFFF;
static mut FIFO_SAMPLES: u32 = 0;
// Full-expansion pass control for do_redraw: false until the first pass
// paints the letterbox margins; arm_engine (12.49) clears it again so the
// deferred engine start is followed by a complete repaint of the current
// 1bpp state (the panel was off during the boot paints).
static mut DONE_FIRST: bool = false;
// The 1bpp software fb/srfb pair, stashed at XousDisplay::new so arm_engine
// (which has no &self) can repair the fb from srfb when the pool churn
// clobbered it during the deferral window (12.49).
static mut SWFB_FB: *mut u32 = core::ptr::null_mut();
static mut SWFB_SRFB: *mut u32 = core::ptr::null_mut();
// Set by arm_engine once, consumed by the main loop (via take_repaint_request)
// to run a full repaint right after the deferred engine start: the panel was
// off during the boot paints, so its first visible frame must be forced.
static mut REPAINT_AT_ARM: bool = false;

pub fn take_repaint_request() -> bool {
    unsafe { core::mem::replace(&mut REPAINT_AT_ARM, false) }
}
// Deferred engine arm (12.41 boot-transient bypass): set in start(),
// consumed by pump_tick once the post-boot churn has quieted, so the first
// frames do not underrun and slip the phase.
static mut ARM_PENDING: bool = false;
static mut ARM_AT_TICK: u32 = 0;
static mut ENGINE_STARTED: bool = false;

/// (frames completed, watchdog trips, latched LCD_UNDERRUN observations,
/// total pump iterations) since boot - the main loop logs these to derive the
/// real refresh rate and the FIFO-starvation rate.
pub fn pump_stats() -> (u32, u32, u32, u32) {
    unsafe { (PUMP_FRAMES, PUMP_WD, PUMP_UNDERRUN, PUMP_TICKS) }
}
// The ISR needs the LCD register block, but this process maps peripherals at
// kernel-chosen VAs (map() below), NOT identity - so the physical LCD_CAM
// address is not a valid pointer here and using it in the handler would fault
// inside the ISR. Hand the mapped base over in a static instead.
static mut ISR_LCD: *mut u32 = core::ptr::null_mut();
static mut VSYNC_IRQS: u32 = 0;

pub fn vsync_irqs() -> u32 {
    unsafe { VSYNC_IRQS }
}

/// VSYNC interrupt handler, invoked by the kernel as a callback into this
/// process (arch::syscall::invoke with ra = RETURN_FROM_ISR): it runs on this
/// process's page tables, with interrupts disabled, on the process stack. It
/// must not log, do IPC, allocate, or block - and it must not fault, because
/// the return path is itself an instruction page fault at the sentinel page
/// 0xff80_2000 (kernel/src/arch/riscv/process.rs::RETURN_FROM_ISR).
///
/// All it does is clear the LCD frame bit - which drops the level-triggered
/// CLIC line so the M-mode trampoline cannot re-forward the same event - and
/// count the frame. Work stays in the main loop; the ISR only closes the
/// timing loop that polling could not: the frame edge is observed in
/// microseconds instead of whenever the service happens to be scheduled.
pub fn lcd_vsync_isr(_irq: usize, _arg: *mut usize) {
    unsafe {
        let lcd = ISR_LCD;
        if lcd.is_null() {
            return;
        }
        wr(lcd, LCD_LC_INT_CLR, 0x1); // LCD_VSYNC_INT, bit0
        VSYNC_IRQS = VSYNC_IRQS.wrapping_add(1);
    }
}

pub fn pump_tick(lcd: *mut u32, dma: *mut u32) {
    static mut STUCK: u32 = 0;
    static mut LAST_DSCR: u32 = 0;
    // Liveness is the descriptor pointer, not a frame budget. With the chain
    // self-looping, OUT_DSCR always advances, so a pointer that has not moved
    // for this many iterations means the channel parked or the sync FSM stalled.
    // ~273 loop iterations/s against ~11 Hz frames: 600 iterations is a couple
    // of seconds of genuinely frozen DMA.
    const STUCK_ITERS: u32 = 600;
    unsafe {
        PUMP_TICKS = PUMP_TICKS.wrapping_add(1);
        // Run the write-path benchmark only once the engine is live (the
        // deferred arm has started the frame engine, so the VSYNC timebase
        // actually advances).

        // Deferred engine arm (12.41 boot-transient bypass): start the panel
        // once the post-boot demand-paging churn has quieted, so the first
        // frames do not underrun and freeze the phase at a random offset.
        if ARM_PENDING && PUMP_TICKS >= ARM_AT_TICK {
            ARM_PENDING = false;
            arm_engine(lcd, dma);
        }
        let raw = rd(lcd, LCD_LC_INT_RAW);
        if raw & 0x10 != 0 {
            // FIFO underrun: the DMA could not keep the pixel pipe fed.
            PUMP_UNDERRUN += 1;
            wr(lcd, LCD_LC_INT_CLR, 0x10);
        }
        if raw & 0x1 != 0 {
            // LCD_VSYNC_INT_RAW (bit0): the per-frame event in stream mode.
            PUMP_FRAMES += 1;
            let lvl = (rd(dma, DMA_OUTFIFO_STATUS) >> 2) & 0x3F;
            if lvl < FIFO_MIN {
                FIFO_MIN = lvl;
            }
            FIFO_SAMPLES += 1;
            if FIFO_SAMPLES >= 8 {
                log::info!(
                    "lcd: fifo@vsync min={} cur={} frames={} underruns={} wd={}",
                    FIFO_MIN,
                    lvl,
                    PUMP_FRAMES,
                    PUMP_UNDERRUN,
                    PUMP_WD
                );
                FIFO_MIN = 0xFFFF;
                FIFO_SAMPLES = 0;
            }
            wr(lcd, LCD_LC_INT_CLR, 0x1);
        }
        let dscr = rd(dma, DMA_OUT_DSCR);
        // No liveness/rescue checks before the deferred arm: the channel is
        // intentionally idle (dscr static) until arm_engine() runs.
        if ENGINE_STARTED {
            if dscr == LAST_DSCR {
                STUCK += 1;
                if STUCK > STUCK_ITERS {
                    PUMP_WD += 1;
                    log::info!(
                        "lcd pump: rescue dscr={:08x} raw={:08x} user={:08x} link1={:08x} frames={} wd={} iters={}",
                        dscr,
                        raw,
                        rd(lcd, LCD_USER),
                        rd(dma, DMA_OUT_LINK1),
                        PUMP_FRAMES,
                        PUMP_WD,
                        STUCK
                    );
                    rearm(lcd, dma);
                    STUCK = 0;
                }
            } else {
                STUCK = 0;
            }
        }
        if PUMP_TICKS == 256 {
            log::info!("lcd: real VSYNC ticks={} vsync_irqs={}", PUMP_TICKS, VSYNC_IRQS);
        }
        LAST_DSCR = dscr;
    }
}

unsafe fn rearm(lcd: *mut u32, dma: *mut u32) {
    // Rescue path: rebuild the same deterministic phase the boot start
    // establishes - engine stopped, frame counter parked, FIFO emptied while the
    // channel is idle, then the channel armed and the engine released after a
    // short prime.
    wr(lcd, LCD_LC_INT_CLR, LCD_INT_FRAME_BITS); // vsync + done + underrun
    clrbits(lcd, LCD_USER, USER_START);
    setbits(lcd, LCD_USER, USER_UPDATE);
    setbits(lcd, LCD_USER, 1 << 28); // lcd_reset: frame counter to idle
    clrbits(lcd, LCD_USER, 1 << 28);
    setbits(lcd, LCD_MISC, 1 << 27); // lcd_afifo_reset: FIFO empty
    clrbits(lcd, LCD_MISC, 1 << 27);
    setbits(dma, DMA_OUT_CONF0, 1 << 0); // out_rst
    clrbits(dma, DMA_OUT_CONF0, 1 << 0);
    wr(dma, DMA_OUT_CONF0, DMA_OUT_BURST);
    wr(dma, DMA_OUT_LINK2, DESC_PHYS as u32); // ring head
    wr(dma, DMA_OUT_LINK1, 1 << 1); // outlink_start (bit1, WT); bit0 is STOP
    fifo_prime_delay();
    setbits(lcd, LCD_USER, USER_UPDATE);
    setbits(lcd, LCD_USER, USER_START);
}

/// Give the channel a moment to push pixels into the FIFO before the engine is
/// released, exactly as esp-idf does (`esp_rom_delay_us(1)` in
/// lcd_rgb_panel_start_transmission).
///
/// The length is not a phase-control knob and does not have to be accurate: the
/// FIFO is reset empty immediately before the channel is armed, so the channel
/// pushes fb pixel 0 first, and when the FIFO fills the LCD handshake stalls the
/// channel instead of dropping data. Anything from ~0 to "a lot" therefore leaves
/// fb pixel 0 at the FIFO head; the delay only avoids starting the engine
/// against a completely empty FIFO, which would underrun line 0.
///
/// This replaces the old prefill(), which waited for DMA_OUT_DSCR to advance
/// past descriptor 0 (i.e. let the channel consume a whole node of pixels) and
/// then spun 40k nops. That is what left the FIFO head deep inside the frame at
/// an arbitration-dependent byte offset - the random per-boot horizontal shift.
/// Its note claiming the phase "needs the GDMA hardware link-switch event" was
/// wrong: that path (TX_LINK_SWITCH) is esp-idf's frame-completion *callback*
/// hook on this target, and the FIFO-preserve restart link it pairs with is an
/// ESP32-S3 erratum workaround (`RGB_LCD_NEEDS_SEPARATE_RESTART_LINK` is 0 for
/// the S31). The S31 driver simply runs a self-looping chain
/// (`GDMA_FINAL_LINK_TO_DEFAULT`) behind a free-running engine.
unsafe fn fifo_prime_delay() {
    for _ in 0..500 {
        core::arch::asm!("nop");
    }
}

/// PVT auto-dbias calibration (port of esp-idf pmu_pvt.c, same constants as
/// the keyboard driver's copy). esp-idf runs this at BOOT; Xous never did,
/// so the HP rail sat at an uncalibrated dbias. The digital core tolerates
/// that at idle, but the LCD's sustained AXI load is exactly the kind of
/// current step a marginal rail fails - candidate mechanism for the
/// memory corruption that only appears once the LCD engine runs.
unsafe fn pvt_auto_dbias(pvt: *mut u32, clkrst: *mut u32, pmu: *mut u32) {
    let rf = |o: usize| rd(pvt, o);
    let wf = |o: usize, v: u32| wr(pvt, o, v);
    setbits(clkrst, 0x14, 1 << 0); // PVT0 SYS_CLK_EN
    wf(0x64, rf(0x64) & !(1 << 31)); // TIMER_EN off while configuring
    let sel0 = (rf(0x34) & !((0x7f << 25) | (0x7f << 18))) | (33 << 25) | (37 << 18);
    wf(0x34, sel0);
    wf(0x3c, (rf(0x3c) & !0x1_ffff) | 0x11fff);
    wf(0x40, (rf(0x40) & !0x1_ffff) | 0x17fff);
    wf(0x44, (rf(0x44) & !0x1_ffff) | 0x1_0000);
    wf(0x50, (rf(0x50) & !0x7ff) | 0x24);
    wf(0x54, (rf(0x54) & !0x7ff) | 0x5);
    wf(0x58, (rf(0x58) & !0x7ff) | 0x427);
    wf(0x64, (rf(0x64) & !(0xffff << 15)) | (0xffff << 15));
    wr(clkrst, 0x14, (rd(clkrst, 0x14) & !(0xff << 3)) | (1 << 3));
    setbits(clkrst, 0x14, 1 << 11); // PVT0_CLK_EN
    setbits(clkrst, 0x54, 0xf0); // PVT0 peripheral group clocks
    wf(0x198, (rf(0x198) & !3) | 1);
    wf(0xd8, (rf(0xd8) & !(0xff << 2)) | (151 << 2));
    wf(0xdc, (rf(0xdc) & !(0xff << 2)) | (141 << 2));
    wf(0xe0, (rf(0xe0) & !(0xff << 2)) | (134 << 2));
    wf(0x2c, (rf(0x2c) & !(0x1f << 27)) | (1 << 27)); // charge pump channel 1
    wf(0x14, 1 << 22); // pump monitor bitmap
    setbits(pmu, 0x0c, 1 << 3); // DIG_DBIAS_INIT: start calibration
    wf(0x30, rf(0x30) | (1 << 8)); // MONITOR_CLK_PVT_EN
    wf(0xd8, rf(0xd8) | 1); // monitor enable (unit0)
    for _ in 0..2000 {
        core::hint::spin_loop();
    }
    clrbits(pmu, 0x0c, 1 << 14); // hand dbias control to the PVT
    clrbits(pmu, 0x0c, 1 << 3);
    wf(0x64, rf(0x64) | (1 << 31)); // TIMER_EN: auto-dbias active
    for _ in 0..8000 {
        core::hint::spin_loop();
    }
    wf(0x28, rf(0x28) | (1 << 9)); // charge pump enable
    log::info!("lcd: PVT auto-dbias calibrated");
}

impl LcdHw {
    fn new() -> Option<LcdHw> {
        fb_mark(1);
        // All MMIO through real maps: whether the loader's APB identity L0
        // is mounted in this process root is not something to assume - an
        // unmapped access would fault into a demand-paged fake page and
        // every register write would vanish (observed as DMA OUT_LINK
        // never arming).
        let lcd = map(LCD_CAM, 4096, "LCD_CAM");
        let dma = map(AXI_DMA, 4096, "AXI_DMA");
        let gpio = map(GPIO, 4096, "GPIO");
        let iomux = map(IO_MUX, 4096, "IO_MUX");
        let clkrst = map(CLKRST, 4096, "CLKRST");
        let cache = map(CACHE_L1, 4096, "CACHE_L1");
        let hpsys = map(HP_SYS, 4096, "HP_SYS");
        // Calibrate the rail BEFORE the LCD's AXI load starts.
        let pvt = map(0x2035_4000, 4096, "PVT");
        let pmu = map(0x2070_4000, 4096, "PMU");
        unsafe { pvt_auto_dbias(pvt, clkrst, pmu) };
        // FB via a real map_memory(phys) claim: the loader RPT-marks the
        // window owner-1 (demand pager stays out), the kernel's explicit-phys
        // claim path re-owns the pages to us (verified live: RPT entries
        // 0..191 = our pid), and the returned VA is a kernel-chosen private
        // slot - the AXI DMA is fed the raw PHYSICAL addresses (descriptor
        // buf/next, DMA_OUT_LINK2), so VA placement is irrelevant and the
        // map stays invisible to every other process.
        let fb = fb_base() as *mut u32;
        fb_mark(2);
        // Bring-up self-test: prove the CPU-side mapping independently of
        // the LCD/DMA path. read-back must equal the store; the VA tells us
        // whether the kernel honored the requested alias slot.
        unsafe {
            (fb as *mut u32).write_volatile(0xDEAD_BEEF);
            let rb = (fb as *const u32).read_volatile();
            log::info!("lcd: fb selftest va={:08x} wrote=deadbeef read={:08x}", fb as usize, rb);
        }
        // The FB region sits under an UNCACHED PMA window (loader
        // pma_cfg3): CPU stores land in PSRAM immediately, so the AXI
        // DMA reads exactly what the CPU wrote - no cache_sync, no
        // uncached alias needed.
        log::trace!("lcd: fb va={:08x}", fb as usize);
        let mut hw = LcdHw {
            lcd,
            dma,
            gpio,
            iomux,
            clkrst,
            cache,
            hpsys,
            fb16: fb as *mut u16,
            running: false,
        };
        unsafe { hw.init() };
        Some(hw)
    }

    unsafe fn init(&mut self) {
        fb_mark(3);
        log::info!("lcd: init begin");
        self.pins();
        canary_verify();
        fb_mark(4);
        self.clocks();
        canary_verify();
        // LCDCAM SRAM comes up in low-power shut-down (reset value of
        // HP_SYSTEM.sys_lcdcam_mem_lp_ctrl = 0x6): force it awake.
        fb_mark(0x41);
        wr(self.hpsys, 0x264, 0);
        fb_mark(0x42);
        // AXI DMA module register clock (not the per-channel group clock in
        // CLKRST - this is the dev clock gate inside the AXI_DMA block).
        setbits(self.dma, DMA_MISC_CONF, 1 << 4);
        fb_mark(0x43);
        // Black the framebuffer, then build the descriptor ring.  Both
        // live under the loader's uncached PMA window (pma_cfg12), so
        // these stores are already in PSRAM for the DMA engine.
        fb_mark(0x44);
        // Full-screen solid RED (0xF800): an unambiguous test of the
        // AXI-DMA -> LCD -> panel path. (The old black fill plus a 2-row
        // band pattern read as "panel is dark" and proved nothing.)
        // Full-screen red in PSRAM; the DESCRIPTOR RING stays in HP-SRAM so
        // the DMA's only PSRAM traffic is pixel READS (all write-backs to
        // the ring land in HP-SRAM).
        for i in 0..(PANEL_W * PANEL_H) {
            self.fb16.add(i).write_volatile(0xF800);
        }
        fb_mark(0x45);
        fb_mark(5);
        self.descriptors();
        log::info!("lcd: descriptors built");
        canary_verify();
        fb_mark(6);
        self.lcd_regs();
        ISR_LCD = self.lcd;
        if let Err(e) = xous::claim_interrupt(LCD_IRQ, lcd_vsync_isr, core::ptr::null_mut()) {
            log::error!("lcd: VSYNC interrupt claim failed: {:?}", e);
        } else {
            log::info!("lcd: VSYNC interrupt claimed");
        }
        // Clean the D-cache over the framebuffer + descriptor ring: the
        // CPU wrote them through a cached VA, and the AXI DMA reads
        // physical memory directly - without this the engine follows
        // stale descriptor contents (observed: OUT_STATE descriptor
        // pointer wandering into HP-SRAM garbage).
        cache_flush(FB_PHYS, 0xC_0000);
        log::info!("lcd: cache flushed");
        canary_verify();
        // The engine-start sequence (esp-idf's lcd_rgb_panel_start_transmission
        // order: stop the engine, park the frame counter, EMPTY THE ASYNC FIFO
        // while the DMA channel is still idle, and only then start the
        // channel) runs LATER, from pump_tick via arm_engine() - see the
        // defer block below (12.41 boot-transient bypass).
        unsafe {
            ARM_PENDING = true;
            // ~2s: late enough for the worst boot churn to pass (the
            // position-primed arm (12.52) makes the head deterministic, so
            // the residual risk is only first-frame underruns slipping the
            // lock), early enough that the panel lights during the UI's own
            // startup paints instead of after them - the user sees the
            // boot sequence instead of a blank canvas (12.49).
            ARM_AT_TICK = PUMP_TICKS + 16;
        }
        log::info!("lcd: engine arm deferred until tick {} (boot-transient bypass)", unsafe { ARM_AT_TICK });
        // The interrupt is claimed above and the resident M trampoline is
        // installed, so real frame boundaries can drive the U-mode callback.
        wr(self.lcd, LCD_LC_INT_CLR, LCD_INT_FRAME_BITS);
        wr(self.lcd, LCD_LC_INT_ENA, 1);
        canary_verify();
        fb_mark(8);
        // The AXI TX channel parks after each pass through the ring, so the
        // DMA must be re-armed every frame or the engine starves and the
        // sync FSM stalls (observed: OUTLINK_PARK set, PCLK dead).
        // std::thread::spawn wedges on this port (12.44), so the pump runs
        // from the main loop instead - see pump_tick.
        fb_mark(9);
        self.running = true;
        log::trace!(
            "lcd: started (user={:08x} misc={:08x} ctrl={:08x})",
            rd(self.lcd, LCD_USER),
            rd(self.lcd, LCD_MISC),
            rd(self.lcd, LCD_RGB_CTRL)
        );
        // Ground-truth readback: verify the clock-tree + BBPLL power
        // writes actually landed (maps in the 0x2058xxxx/0x2070xxxx
        // regions can silently void stores - the panel is black if any
        // of these reads back wrong).
        let pmu_act = map(0x2070_4000, 4096, "PMU");
        let alive0 = map(0x2058_9000, 4096, "ALIVE_SYS");
        log::trace!(
            "lcd: clocks axi_pdma={:08x} lcdcam={:08x} lcd_pclk={:08x} core={:08x} pmu_act={:08x} pmu_imm={:08x} alive0={:08x}",
            rd(self.clkrst, CLK_AXI_PDMA),
            rd(self.clkrst, CLK_LCDCAM),
            rd(self.clkrst, CLK_LCD_PCLK),
            rd(self.clkrst, CLK_LCDCAM_CORE),
            rd(pmu_act, 0x1c),
            rd(pmu_act, 0xf4),
            rd(alive0, 0x0),
        );
        log::info!("lcd: init complete");
    }

    /// Route the LCD_CAM signals to their pads through the GPIO matrix and
    /// IO_MUX.  MCU_SEL=1 is the GPIO function on S31.
    unsafe fn pins(&mut self) {
        for &(gpio, sig) in PINMAP {
            let enable_reg = if gpio < 32 { 0x34 } else { 0x40 };
            setbits(self.gpio, enable_reg, 1 << (gpio % 32));
            wr(self.gpio, 0xaf4 + (gpio as usize) * 4, sig);
            // Byte-identical to the working esp-idf RGB demo's per-pin
            // IO_MUX state (ground truth, /tmp/lcd-truth): mcu_sel and
            // drive fields live in the LOW half of the register on S31,
            // not [14:12] as previously assumed - the old value left the
            // pins in their peripheral-default function, which is why the
            // panel never saw a pixel under Xous.
            wr(self.iomux, (gpio as usize) * 4, 0x0000_1a02);
        }
    }

    unsafe fn clocks(&mut self) {
        // AXI PDMA: enable the group clock and pulse its reset
        setbits(self.clkrst, CLK_AXI_PDMA, 1 << 0);
        setbits(self.clkrst, CLK_AXI_PDMA, 1 << 1);
        clrbits(self.clkrst, CLK_AXI_PDMA, 1 << 1);
        // LCDCAM bus clocks + reset pulse
        setbits(self.clkrst, CLK_LCDCAM, (1 << 0) | (1 << 2));
        setbits(self.clkrst, CLK_LCDCAM, (1 << 1) | (1 << 3));
        clrbits(self.clkrst, CLK_LCDCAM, (1 << 1) | (1 << 3));
        // LCD_CAM core clock: PLL120M (sel=1) / 2
        wr(self.clkrst, CLK_LCDCAM_CORE, 1 | (1 << 2) | (1 << 3));
        // LCD group clock (HP_SYS_CLKRST LCD_CTRL0): sel[1:0]=1, en(bit2),
        // div_num[10:3] (field = divisor-1), div_a[18:11], div_b[26:19]. The
        // demo value 0x0010_0025 has div_num field 4 (divide by 5) and div_a=0,
        // which makes div_b inert - the old "denominator=8" note was wrong.
        // Measured consequence of that chain, with LCDCAM's own clkcnt_n=1
        // (divide by 2): dot clock ~4.63 MHz, so 820 x 500 clocks per frame
        // gives 11.3 Hz (frames=339 over ticks=8191 at ~273 iterations/s).
        // div_num field 0 (divide by 1) scales the dot clock 5x to ~23.2 MHz,
        // i.e. ~56 Hz with the same timing - inside the 23-33 MHz pixel-clock
        // window an 800x480 RGB panel is specified for.
        // div_num field 1 = divide by 2. Measured ladder on this board, all
        // with the same 820 x 500 timing:
        //   field 4 (/5, dot ~4.63 MHz)  -> 11.3 Hz, underruns=0
        //   field 0 (/1, dot ~23.2 MHz)  -> ~54 Hz, underruns == every poll
        //                                 (FIFO permanently starved: the panel
        //                                 fb is at 0x5000_0000, the same PSRAM
        //                                 the kernel executes from, so the AXI
        //                                 DMA and instruction fetch contend)
        // /2 (~11.6 MHz, ~28 Hz) is the midpoint being measured now.
        // bits: sel=1(bit0) | clk_en(bit2) | div_num field<<3 | div_b<<19.
        // Restored to the known-healthy /5 after /2 produced vertical static all
        // over the panel: the LCD AXI path (8-byte bursts, OUT_CONF0=0x20) tops
        // out well below 22 MB/s, so raising the dot clock starves the FIFO
        // rather than speeding the panel. Any future refresh work has to raise
        // the DMA burst size (or move the fb out of the kernel-execution PSRAM
        // window) first - see the ladder above.
        wr(self.clkrst, CLK_LCD_PCLK, 0x0010_0025);
        fb_mark(0x40);
    }

    /// Ring over the frame buffer as ONE continuous byte stream, optionally
    /// rotated by ROT_BYTES to cancel the residual horizontal phase.
    ///
    /// The engine slices a continuous byte stream into 800 px lines, so the
    /// pixel it presents at column 0 depends on the stream position at the
    /// moment the frame starts - which is set by async-FIFO occupancy at
    /// engine start. With a free-running ring that occupancy varies per boot
    /// (measured: 60% of full width one boot, 90% the next), so the offset is
    /// RANDOM until the phase is re-established. Software cannot re-establish
    /// it: a ~273 Hz poll lands at an arbitrary point inside a ~35 us line, and
    /// re-arming on VSYNC self-triggers (observed: black panel). The phase lock
    /// must come from the AXI GDMA link-switch event (S31 supports it:
    /// AXI_DMA_LL_SUPPORT_TX_LINK_SWITCH, GDMA_LL_EVENT_TX_LINK_SWITCH), which
    /// is also what esp-idf uses - its restart link deliberately begins
    /// LCD_LL_FIFO_DEPTH + 1 pixels into the frame for this reason.
    ///
    /// Rotation preserves the total stream length (one frame of bytes), so the
    /// frame rate and vertical alignment are unaffected; only the chunk
    /// boundaries move. The value below is a ruler measurement, not a guess.
    unsafe fn descriptors(&mut self) {
        // Horizontal phase compensation, closed-loop from photographs of the
        // JTAG colour-stripe ruler (calib_stripes.tcl: 100 px stripes, each a
        // distinct colour, painted into the live panel fb while the core is
        // halted - the graphics server composites over anything written while it
        // runs, and `puts` from a sourced OpenOCD tcl file goes to the server
        // stdout, so confirm the paint by reading fb words back over JTAG).
        //
        // The engine begins consuming the byte stream a fixed distance B into the
        // frame, so fb column 0 lands B px right of the glass edge; rotating the
        // ring by R bytes moves it by R/2 px, i.e. the edge shows fb column
        // (B + R/2) mod 800. B measured from two photos with different R:
        //   R =  800 (400 px) -> col 641 at the glass edge  => B ~ 241
        //   R =  480 (240 px) -> col 467 at the glass edge  => B ~ 227
        // consistent within measurement error, and confirming unit slope.
        //
        // R must be a multiple of the 32 B AXI burst: R = 1012 B was verified in
        // the ring over JTAG (descriptor 0 buf = 0x500003f4) yet moved the phase
        // not at all - the channel cannot start mid-burst. That is why esp-idf's
        // ordinary link mounts enforce buffer_alignment.
        //
        // With B ~ 234: R/2 = 800 - 234 = 566 px -> R = 1132 B, so the closest
        // legal value is 1120 B = 35 bursts, predicting the last ~6 px of the
        // grey stripe wrapping to the left edge. Any small residual is absorbed
        // by XOFF (console placement inside the fb), which has no alignment
        // constraint.
        // Calibration (12.46/12.47): live measurement (JTAG measure pattern:
        // fb-col-0 line at glass ~10 + row-0 line wrapped to the bottom)
        // pinned s = 1580 at ROT=1568; with the earlier s=1124 at ROT=1120
        // the relation is s = ROT + 4 (mod 1600). ROT=0 gives s=4 bytes:
        // no roll, 2px seam at glass cols 798..799 (white margin), console
        // centered via DISPLAY_PHASE_PX. The old 1120 rotation compensated
        // boot-transient slop that the deferred arm (12.41) eliminated.
        const ROT_BYTES: usize = 0;
        const FB_BYTES: usize = PANEL_H * LINE_BYTES;
        // CPU writes go through the mapped VA; the ring's buffer/next
        // pointers carry PSRAM physical addresses for the DMA engine.
        // AXI GDMA requires 8-byte-aligned descriptors, so the stride is
        // 16 bytes (esp-idf's link list pads the 12-byte item the same way).
        // CPU writes through the cached fb mapping (same physical cells as
        // DESC_PHYS, which the DMA fetches via the uncached alias).
        let desc = (self.fb16 as usize + 0xB_C000) as *mut u32;
        // Chunks stay <= one line so each item fits the 12-bit length field;
        // the rotation splits the stream into FB_BYTES-ROT_BYTES of tail
        // followed by the first ROT_BYTES bytes.
        let mut offsets: [usize; PANEL_H + 2] = [0; PANEL_H + 2];
        let mut lengths: [usize; PANEL_H + 2] = [0; PANEL_H + 2];
        let mut count = 0usize;
        let mut pos = ROT_BYTES;
        while pos < FB_BYTES {
            let len = if FB_BYTES - pos < LINE_BYTES { FB_BYTES - pos } else { LINE_BYTES };
            offsets[count] = pos;
            lengths[count] = len;
            count += 1;
            pos += len;
        }
        let mut pos = 0usize;
        while pos < ROT_BYTES {
            let len = if ROT_BYTES - pos < LINE_BYTES { ROT_BYTES - pos } else { LINE_BYTES };
            offsets[count] = pos;
            lengths[count] = len;
            count += 1;
            pos += len;
        }
        for i in 0..count {
            let dw0 = (lengths[i] as u32 & 0xfff) // size
                | ((lengths[i] as u32 & 0xfff) << 12) // length
                | (1 << 31); // owner = DMA
            // No EOF here: the chain closes through `next` below and the channel
            // never ends its transfer, which is the vendor's arrangement on S31
            // (self-looping ring, owner check off, ALWAYS_ON + NEXT_FRAME_EN).
            // Marking an EOF would terminate the buffer and make the engine
            // re-fetch, and OUT_LINK1 bit0 is STOP, not an auto-reload.
            let buf = (FB_PHYS + offsets[i]) as u32; // DMA: cached window
            let next = (DESC_PHYS + ((i + 1) % count) * 16) as u32;
            desc.add(i * 4).write_volatile(dw0);
            desc.add(i * 4 + 1).write_volatile(buf);
            desc.add(i * 4 + 2).write_volatile(next);
            desc.add(i * 4 + 3).write_volatile(0);
        }
        log::info!("lcd: ring {} items, rotated {} bytes", count, ROT_BYTES);
    }

    unsafe fn lcd_regs(&mut self) {
        // Values ground-truthed from a live esp-idf RGB demo on this board
        // (JTAG dump): internal clkm divider path (equ_sysclk=0, div=4,
        // clkcnt_n=1, ck_out_edge), converter mem clk on, group clock
        // PLL160M / 5 (0x20587150), DMA burst 32 + descriptor burst.
        wr(self.lcd, LCD_CLOCK, 0x0000_0901);
        wr(self.lcd, 0x10, 0x00E1_0000); // RGB_YUV: conv mem clk + field defaults
        // FIFO between the AXI DMA and the LCD shift engine must be on
        wr(self.lcd, LCD_TRANS_BUFF_CFG, 1);
        // Keep VSYNC masked until claim_interrupt() has registered the
        // process callback; init() enables the real source after the claim.
        wr(self.lcd, LCD_LC_INT_ENA, 0);
        // vertical: va=VACT-1, vt=vsw+vbp+VACT+vfp-1
        wr(
            self.lcd,
            LCD_RGB_VERTICAL,
            (VACT - 1) | ((VSW + VBP + VACT + VFP - 1) << 16),
        );
        // horizontal: ha=HACT-1, ht=hsw+hbp+HACT+hfp-1
        wr(
            self.lcd,
            LCD_RGB_HORIZONTAL,
            (HACT - 1) | ((HSW + HBP + HACT + HFP - 1) << 16),
        );
        // blank (front porches, encoded as porch+pulse-1)
        wr(self.lcd, LCD_RGB_BLANK, (HBP + HSW - 1) | ((VBP + VSW - 1) << 16));
        // sync pulse widths, idle polarities (syncs idle high), HSYNC in
        // vertical blank lines, position 0
        wr(
            self.lcd,
            LCD_RGB_CTRL,
            (VSW - 1)
                | (1 << 10) // vsync idle high
                | (1 << 12) // hs_blank_en
                | ((HSW - 1) << 16)
                | (1 << 23), // hsync idle high
        );
        // RGB mode, 16-bit bus, blank region enabled. next_frame_en (bit 25)
        // is DELIBERATELY CLEAR: with it set the timing FSM free-runs into the
        // next frame, which can start while the afifo is empty (the AXI TX
        // channel parks after one ring pass) - that is the "first line jumps
        // down the panel with a black band above it" artifact. Without it the
        // FSM goes idle at the end of each frame and pump_tick starts the
        // next one from line 0 with the ring freshly armed.
        wr(
            self.lcd,
            LCD_MISC,
            (1 << 3) // rgb_mode_en
                | (1 << 4) // wire_mode = 16 bit
                | (1 << 26), // bk_en: blank region enabled
        );
    }

    /// Arm the AXI DMA TX channel on the self-looping descriptor ring.
    ///
    /// `OUT_LINK1` on this block is `STOP[0] / START[1] / RESTART[2] / PARK[3]`
    /// (axi_dma_reg.h:2946-2978) - there is no auto-reload bit. Continuation comes
    /// from the ring: the tail's `next` points at the head, `OUT_CONF1` leaves the
    /// owner check off, `LCD_MISC` carries `NEXT_FRAME_EN` and `LCD_USER` carries
    /// `ALWAYS_ON`, so one arming at start drives frames indefinitely. Writing
    /// bit0 stops the link, which aborts the running scan and moves the phase.
    unsafe fn pump_frame(&mut self) {
        wr(self.dma, DMA_OUT_PERI_SEL, 0); // LCD peripheral select
        setbits(self.dma, DMA_OUT_CONF0, 1 << 0); // out_rst
        clrbits(self.dma, DMA_OUT_CONF0, 1 << 0);
        // burst sel 3 + descriptor burst (esp-idf demo value)
        wr(self.dma, DMA_OUT_CONF0, DMA_OUT_BURST);
        wr(self.dma, DMA_OUT_CONF1, 0); // no owner check: the ring is static
        wr(self.dma, DMA_OUT_LINK2, DESC_PHYS as u32); // ring head
        wr(self.dma, DMA_OUT_LINK1, 1 << 1); // outlink_start (bit1, WT)
    }
    unsafe fn stop(&mut self) {
        clrbits(self.lcd, LCD_USER, USER_START);
        setbits(self.lcd, LCD_USER, USER_UPDATE);
        self.running = false;
    }

    unsafe fn start(&mut self) {
        if !self.running {
            setbits(self.lcd, LCD_USER, USER_UPDATE);
            setbits(self.lcd, LCD_USER, USER_START);
            self.running = true;
        }
    }
}

// PSRAM integrity canary: filled once, verified every pump tick while the
// LCD engine drives sustained AXI traffic. A mismatch proves bus-level
// read errors (untuned PSRAM timing) rather than a kernel/context bug.
static mut CANARY: [u32; 1024] = [0; 1024];
static mut CANARY_FAILED: bool = false;

pub fn canary_init() {
    unsafe {
        for i in 0..1024usize {
            CANARY[i] = (i as u32).wrapping_mul(0x9E37_79B1);
        }
    }
}

pub fn canary_verify() {
    unsafe {
        if CANARY_FAILED {
            return;
        }
        for i in 0..1024usize {
            let exp = (i as u32).wrapping_mul(0x9E37_79B1);
            if CANARY[i] != exp {
                CANARY_FAILED = true;
                log::info!("PSRAM canary MISMATCH i={} exp={:08x} got={:08x}", i, exp, CANARY[i]);
                return;
            }
        }
    }
}

// Static 1bpp fb+srfb (60 KiB): avoids the heap-growth hang that stalled
// XousDisplay::new before the main loop ever started.
static mut FBMEM: [u32; 2 * FB_SIZE] = [0; 2 * FB_SIZE];

pub struct XousDisplay {
    fb: *mut u32,
    srfb: *mut u32,
    // Owners for the two raw pointers above: the boxes live as long as
    // the display and are freed on drop.
    _fbmem: &'static mut [u32],
    devboot: bool,
    hw: Option<LcdHw>,
    pending: bool,
}

impl XousDisplay {
    /// Re-arm the LCD DMA ring if a VSYNC has elapsed since the last call.
    /// The gfx main loop calls this on every iteration so the AXI TX
    /// channel never sits parked (a parked channel starves the LCD FIFO
    /// and the sync FSM stalls - dead PCLK).
    pub fn pump_tick(&mut self) {
        canary_verify();
        if let Some(hw) = self.hw.as_mut() {
            pump_tick(hw.lcd, hw.dma);
        }
    }

    /// True once after the deferred engine arm (12.49): the main loop should
    /// run redraw()+commit() so the panel's first visible frame is a complete
    /// repaint of the current 1bpp state (it was off during the boot paints).
    pub fn repaint_requested(&mut self) -> bool {
        take_repaint_request()
    }

    pub fn new(_main_thread_token: MainThreadToken) -> XousDisplay {
        // Claim the PSRAM FB window BEFORE any heap allocation: LcdHw::new
        // RPT-claims the pixel window so the demand pager skips it.
        let hw = LcdHw::new();
        // The 1bpp fb/srfb are anonymous kernel-pool boxes (VA in the
        // 0x6000_0000 demand-paged heap region).  Pinned PSRAM addresses
        // are NOT usable here: raw-VA stores through the loader's
        // identity-L0 PTEs wedge the CPU, and map_memory's physical-page
        // claim hits phantom ownership on every in-window page tried
        // (MemoryInUse even without loader RPT marks).  The boxes are
        // CPU-cache-coherent for the expansion loop (write-then-read via
        // the same D-cache), and the visual stripe artifact is handled by
        // the fb16 black-init plus the mark-all-dirty first redraw, which
        // paints every row from these white-initialized boxes.
        // LcdHw::new ran FIRST above, so the pixel window is RPT-claimed
        // before the allocator walks the pool.
        // ONE contiguous allocation for both 1bpp buffers (30 KiB each).
        // Two back-to-back 30 KiB vectors drive the dlmalloc growth path
        // twice at startup; that path died on this port (jump through a
        // bss cell inside malloc). One 60 KiB block = one arena growth.
        let fbmem = unsafe { &mut FBMEM };
        let fb = fbmem.as_ptr() as *mut u32;
        let srfb = unsafe { fb.add(FB_SIZE) };
        // Zero-filled .bss reads as all-Dark (black) under the 1bpp
        // convention; the UI assumes an all-Light canvas (blitstr2 draws ink
        // by clearing bits), so seed both buffers to ones.
        unsafe {
            core::ptr::write_bytes(fb as *mut u8, 0xFF, 2 * FB_SIZE * 4);
        }
        log::info!("swfb alloc fbmem={:08x} fb={:08x} srfb={:08x}", fbmem.as_ptr() as usize, fb as usize, srfb as usize);
        canary_init();
        fb_mark(10);
        fb_mark(11);
        unsafe {
            SWFB_FB = fb;
            SWFB_SRFB = srfb;
        }
        let display = XousDisplay { fb, srfb, _fbmem: fbmem, devboot: false, hw, pending: false };
        let pa_fb = xous::syscall::virt_to_phys(fb as usize).unwrap_or(0);
        let pa_srfb = xous::syscall::virt_to_phys(srfb as usize).unwrap_or(0);
        log::info!("swfb pa fb={:08x} srfb={:08x}", pa_fb, pa_srfb);
        // mark every line dirty so the first flush pushes a full frame
        unsafe {
            for line in 0..FB_LINES {
                let last = fb.add(line * FB_WIDTH_WORDS + (FB_WIDTH_WORDS - 1));
                last.write_volatile(last.read_volatile() | 0x1_0000);
            }
        }
        fb_mark(12);
        // DIAGNOSTIC: confirm the fb16 identity mapping resolves.
        let v2p = |p: *const u32| xous::syscall::virt_to_phys(p as usize)
            .map(|pa| format!("{:08x}", pa))
            .unwrap_or_else(|_| "?".to_string());
        log::trace!(
            "lcd: fb va={:08x} srfb va={:08x} fb16={}",
            display.fb as usize,
            display.srfb as usize,
            v2p(display.hw.as_ref().map(|h| h.fb16 as *const u32).unwrap_or(core::ptr::null()))
        );
        display
    }

    pub fn stash(&mut self) {
        unsafe { core::ptr::copy_nonoverlapping(self.fb, self.srfb, FB_SIZE) };
        unsafe {
            for line in 0..FB_LINES {
                // set the dirty bits prior to stashing the frame buffer
                let last = self.srfb.add(line * FB_WIDTH_WORDS + (FB_WIDTH_WORDS - 1));
                last.write_volatile(last.read_volatile() | 0x1_0000);
            }
        }
    }

    pub fn pop(&mut self) {
        // skip copying the status bar, so that the status info is not overwritten by the pop.
        // this is "fixed" at 34 pixels high (2 * Tall glyph height hint) per line 79 in gam/src/main.rs
        // Chunked with PSRAM port releases: one monolithic copy starves the
        // pixel DMA mid-burst (12.41, see bus_release_gap).
        unsafe {
            let chunk = FB_WIDTH_WORDS * 16; // 16 lines at a time
            let total = FB_SIZE - FB_WIDTH_WORDS * 34;
            let mut off = 0;
            while off < total {
                let n = if total - off < chunk { total - off } else { chunk };
                core::ptr::copy_nonoverlapping(
                    self.srfb.add(FB_WIDTH_WORDS * 34 + off),
                    self.fb.add(FB_WIDTH_WORDS * 34 + off),
                    n,
                );
                off += n;
                bus_release_gap(350);
            }
        };
        self.redraw();
    }

    #[allow(dead_code)]
    pub fn suspend(&mut self) {
        if let Some(hw) = self.hw.as_mut() {
            unsafe { hw.stop() };
        }
        log::trace!("gfx suspend");
    }

    #[allow(dead_code)]
    pub fn resume(&mut self) {
        if let Some(hw) = self.hw.as_mut() {
            unsafe { hw.start() };
        }
        log::trace!("gfx resume");
    }

    pub fn screen_size(&self) -> Point { Point::new(FB_WIDTH_PIXELS as isize, FB_LINES as isize) }

    /// Requests a repaint. The expensive expansion runs at most once per
    /// main-loop iteration, via commit(): the draw handlers call this from 12+
    /// sites for a single logical update, and each pass costs milliseconds
    /// (measured: 137 ms for a full-frame pass, ~4-6 ms once incremental).
    pub fn redraw(&mut self) {
        self.pending = true;
    }

    /// Performs the pending expansion/writeback, if any was requested.
    pub fn commit(&mut self) {
        if !core::mem::take(&mut self.pending) {
            return;
        }
        self.do_redraw();
    }

    fn do_redraw(&mut self) {
        // 12.54: redraw timing instrumentation (key-to-screen latency).
        let conn = xous::try_connect(xous::SID::from_bytes(b"ticktimer-server").unwrap()).unwrap();
        let now = || {
            match xous::send_message(
                conn,
                xous::Message::new_blocking_scalar(ticktimer_server::api::Opcode::ElapsedMs as usize, 0, 0, 0, 0),
            ) {
                Ok(xous::Result::Scalar2(lo, _)) => lo,
                _ => 0,
            }
        };
        let t_start = now();
        let hw = match self.hw.as_ref() {
            Some(hw) => hw,
            None => return,
        };
        if TEST_PATTERN {
            unsafe {
                draw_test_pattern(hw.fb16);
                cache_flush(FB_PHYS, 0xC_0000);
            }
            return;
        }
        let fb32 = self.fb;
        // Incremental expansion. Each 32-bit source word covers 32 console
        // pixels; a word is re-expanded only when its bits changed since the
        // last pass, and the writeback is limited to the span of lines that
        // actually changed. The previous pass expanded all 800 columns of all
        // 480 lines with a per-pixel branch and a volatile store, then wrote
        // back the whole 768 KB - measured at 143 ms per redraw.
        //
        // This replaces the abandoned dirty-LINE tag scheme (GAM's Light-clear
        // never re-marked lines, which left stale background on screen): the
        // diff here is computed from the pixels themselves, so it is correct
        // regardless of how the upper layers tag their draws.
        // Per-line fingerprint, not a per-word shadow: 4 bytes per line. A
        // per-word shadow array (28.8 KB of BSS) blew this service's memory
        // budget - the kernel refused the process stack with
        // "couldn't reserve stack: ShareViolation" and the boot died in a
        // BADRESUME loop, so keep the bookkeeping small.
        static mut LINE_SIG: [u32; FB_LINES] = [0; FB_LINES];
        let first = unsafe { !DONE_FIRST };
        if first {
            unsafe { DONE_FIRST = true };
            // Letterbox margins never change: write them once instead of on
            // every pass (they were 40% of the per-pixel work).
            for line in 0..PANEL_H {
                unsafe {
                    let d = hw.fb16.add(line * PANEL_W);
                    for x in 0..XOFF {
                        d.add(x).write(0xFFFFu16);
                    }
                    for x in (XOFF + FB_WIDTH_PIXELS)..PANEL_W {
                        d.add(x).write(0xFFFFu16);
                    }
                }
            }
        }
        let mut lo = usize::MAX;
        let mut hi = 0usize;
        let mut touched = 0usize;
        for line in 0..FB_LINES {
            let last = line * FB_WIDTH_WORDS + (FB_WIDTH_WORDS - 1);
            let mut line_dirty = false;
            // Read the line's words once, fingerprint them, and only re-expand
            // the line when the fingerprint changed (or on the first pass).
            let mut bits_w: [u32; FB_WIDTH_WORDS] = [0; FB_WIDTH_WORDS];
            let mut sig: u32 = 0x811c_9dc5;
            // Plain reads, not read_volatile: this framebuffer is ordinary
            // cached memory written by this same service, and volatile reads
            // defeated the cache - the fingerprint pass alone cost 4 ms per
            // redraw even when nothing had changed.
            for w in 0..FB_WIDTH_WORDS {
                let v = unsafe { *fb32.add(line * FB_WIDTH_WORDS + w) };
                bits_w[w] = v;
                sig = (sig ^ v).wrapping_mul(0x0100_0193);
            }
            let changed = {
                let lsig = unsafe { &mut LINE_SIG[line] };
                if first || *lsig != sig {
                    *lsig = sig;
                    true
                } else {
                    false
                }
            };
            if changed {
                // Expand only the real console pixels: FB_WIDTH_PIXELS is
                // exactly 15 words (480px); word 15 is stride padding and
                // must NOT be expanded - it maps to fb16 cols XOFF+480..
                // XOFF+512, inside the letterbox margin, and any non-white
                // content there (e.g. a JTAG scribble on the swfb buffer)
                // shows as a 32px black stripe at the console's right
                // (observed 12.47). The letterbox paints those cols white.
                let expand_words = FB_WIDTH_PIXELS / 32;
                for w in 0..expand_words {
                    let bits = bits_w[w];
                    // XOFF is even, so each 4-pixel group is 4-byte aligned.
                    // Paired u32 stores halve the uncached transactions: each
                    // u16 store cost a PSRAM controller read-modify-write
                    // (full-frame pass ran at 5.6 MB/s); the gap after each
                    // line keeps the pixel DMA fed (12.41).
                    let dst = unsafe { hw.fb16.add(line * PANEL_W + XOFF + w * 32) as *mut u32 };
                    for c in 0..8 {
                        let row = &PIX_LUT[((bits >> (c * 4)) & 0xF) as usize];
                        unsafe {
                            dst.add(c * 2)
                                .write((row[0] as u32) | ((row[1] as u32) << 16));
                            dst.add(c * 2 + 1)
                                .write((row[2] as u32) | ((row[3] as u32) << 16));
                        }
                    }
                }
                // ~50us PSRAM port release per expanded line: without it the
                // AFIFO hits empty at frame boundaries under typing load
                // (fifo@vsync min=0), shifting the whole frame.
                bus_release_gap(350);
                line_dirty = true;
            }
            // clear the dirty request (bit 16 of the last word tags the line)
            unsafe { fb32.add(last).write_volatile(fb32.add(last).read_volatile() & 0xFFFF) };
            if line_dirty {
                if line < lo {
                    lo = line;
                }
                if line > hi {
                    hi = line;
                }
                touched += 1;
            }
        }
        if hi >= lo {
            // Write back only the changed span of the console strip: the DMA
            // reads physical RAM and the D-cache is writeback.
            let from = lo * LINE_BYTES + XOFF * 2;
            let len = (hi - lo + 1) * LINE_BYTES;
            cache_flush(FB_PHYS + from, len);
        }
        log::trace!("gfx: redraw touched {} lines, fb16[0]={:04x} fb16[400]={:04x}",
            touched, unsafe { hw.fb16.read() }, unsafe { hw.fb16.add(400).read() });
        // 12.54: end timestamp for the key-to-screen latency measurement.
        log::info!("redraw start={} end={} ({} lines)", t_start, now(), touched);
    }

    pub fn native_buffer(&mut self) -> &mut [u32; FB_SIZE] {
        unsafe { &mut *(self.fb as *mut [u32; FB_SIZE]) }
    }

    pub fn blit_screen(&mut self, bmp: &[u32]) {
        // The shared logo maps (poweron/sleep) are packed for the
        // Precursor's 336-px-wide console: 11 words per line, line L at
        // bmp[L*11].  This fb is 480 px wide (15 words/line), so a raw
        // copy_from_slice both mis-strides every line and overwrites
        // bmp.len()/15 rows at the top - the "corrupted logo filling the
        // top half" artifact.  Re-stride instead: center the 336-px image
        // in the 480-px line (72 px white margin each side) and take the
        // middle 480 lines of the (taller) source.
        const SRC_W_WORDS: usize = 11; // 336 px + 16 padding bits
        const SRC_W_BITS: usize = 336;
        let src_lines = bmp.len() / SRC_W_WORDS;
        let yoff = if src_lines > FB_LINES { (src_lines - FB_LINES) / 2 } else { 0 };
        let lines = src_lines.min(FB_LINES);
        const XOFF_BITS: usize = (FB_WIDTH_PIXELS - SRC_W_BITS) / 2; // 72
        for line in 0..lines {
            let src_base = (line + yoff) * SRC_W_WORDS;
            for b in 0..SRC_W_BITS {
                let bit = (bmp[src_base + b / 32] >> (b % 32)) & 1;
                let x = XOFF_BITS + b;
                let idx = line * FB_WIDTH_WORDS + x / 32;
                let sh = x % 32;
                unsafe {
                    if bit != 0 {
                        *self.fb.add(idx) |= 1 << sh;
                    } else {
                        *self.fb.add(idx) &= !(1 << sh);
                    }
                }
            }
        }
        // redraw() only expands lines with the dirty tag set; a raw blit
        // never sets it, so without this the boot logo would never land
        // in the RGB565 framebuffer.
        unsafe {
            for line in 0..FB_LINES {
                let last = self.fb.add(line * FB_WIDTH_WORDS + (FB_WIDTH_WORDS - 1));
                last.write_volatile(last.read_volatile() | 0x1_0000);
            }
        }
    }

    pub fn as_slice(&self) -> &[u32] {
        // Safety: the pinned fb is exactly FB_SIZE words
        unsafe { core::slice::from_raw_parts(self.fb, FB_SIZE) }
    }

    pub fn set_devboot(&mut self, ena: bool) {
        // one-way door (set-only)
        if ena {
            self.devboot = ena;
        }
    }
}

impl FrameBuffer for XousDisplay {
    fn put_pixel(&mut self, p: Point, color: ColorNative) {
        if p.x >= 0 && p.y >= 0 && (p.x as usize) < FB_WIDTH_PIXELS && (p.y as usize) < FB_LINES {
            unsafe { self.put_pixel_unchecked(p, color) }
        }
    }

    unsafe fn put_pixel_unchecked(&mut self, p: Point, on: ColorNative) {
        // Xous 1bpp convention (matches the Precursor backend and blitstr2):
        // bit SET = PixelColor::Light (background), bit CLEAR = Dark (ink).
        // blitstr2 rasterizes glyphs by CLEARING bits, so an inverted mapping
        // here makes all textview text invisible against its own Light fills.
        let word = p.y as usize * FB_WIDTH_WORDS + (p.x as usize) / 32;
        let bit = (p.x as usize) % 32;
        if on.0 == 0 {
            *self.fb.add(word) |= 1 << bit;
        } else {
            *self.fb.add(word) &= !(1 << bit);
        }
    }

    fn get_pixel(&self, p: Point) -> Option<ColorNative> {
        if p.x >= 0 && p.y >= 0 && (p.x as usize) < FB_WIDTH_PIXELS && (p.y as usize) < FB_LINES {
            let word = p.y as usize * FB_WIDTH_WORDS + (p.x as usize) / 32;
            // raw bit -> ColorNative: 1 = Light(0), 0 = Dark(1)
            let raw = (unsafe { self.fb.add(word).read_volatile() } >> ((p.x as usize) % 32)) & 1;
            Some(ColorNative(if raw == 1 { 0 } else { 1 }))
        } else {
            None
        }
    }

    fn xor_pixel(&mut self, p: Point) {
        if p.x >= 0 && p.y >= 0 && (p.x as usize) < FB_WIDTH_PIXELS && (p.y as usize) < FB_LINES {
            let word = p.y as usize * FB_WIDTH_WORDS + (p.x as usize) / 32;
            unsafe { *self.fb.add(word) ^= 1 << ((p.x as usize) % 32) };
        }
    }

    fn draw(&mut self) -> Result<(), xous::Error> {
        self.redraw();
        Ok(())
    }

    fn clear(&mut self) {
        // all Light (bit set), per the 1bpp convention above
        unsafe { core::ptr::write_bytes(self.fb, 0xFF, FB_SIZE * 4) };
    }

    fn dimensions(&self) -> Point { self.screen_size() }

    unsafe fn raw_mut(&mut self) -> &mut platform::FbRaw {
        // Safety: the pinned fb is exactly FB_SIZE words long
        core::slice::from_raw_parts_mut(self.fb, FB_SIZE)
    }
}
