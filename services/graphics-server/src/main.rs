#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

mod backend;
use backend::XousDisplay;
use ux_api::minigfx::*;
use ux_api::minigfx::{self, op};
use ux_api::platform::{FB_LINES, FB_SIZE, FB_WIDTH_WORDS};
use ux_api::service::api;
use ux_api::service::api::*;

mod logo;
#[cfg(not(feature = "bao1x"))]
mod poweron;
#[cfg(feature = "bao1x")]
mod poweron_bt;
#[cfg(feature = "bao1x")]
use poweron_bt as poweron;
mod sleep_note;

#[cfg(all(target_os = "xous", feature = "esp32s31"))]
#[path = "../../../loader/src/fonts/bold.rs"]
mod bold;
#[cfg(all(target_os = "xous", feature = "esp32s31"))]
#[path = "../../../loader/src/fonts/emoji.rs"]
mod emoji;
#[cfg(all(target_os = "xous", feature = "esp32s31"))]
#[path = "../../../loader/src/fonts/mono.rs"]
mod mono;
#[cfg(all(target_os = "xous", feature = "esp32s31"))]
#[path = "../../../loader/src/fonts/regular.rs"]
mod regular;
#[cfg(all(target_os = "xous", feature = "esp32s31"))]
#[path = "../../../loader/src/fonts/small.rs"]
mod small;
#[cfg(all(target_os = "xous", feature = "esp32s31"))]
#[path = "../../../loader/src/fonts/tall.rs"]
mod tall;
use blitstr2::fontmap;
use xous_ipc::Buffer;

#[cfg(any(feature = "precursor", feature = "renode", feature = "bao1x"))]
// only install for hardware targets; hosted mode uses host's panic handler
mod panic;

use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(feature = "gfx-testing")]
mod testing;


#[cfg(any(feature = "precursor", feature = "renode"))]
fn map_fonts() -> xous::MemoryRange {
    log::trace!("mapping fonts");
    // this maps an extra page if the total length happens to fall on a 4096-byte boundary, but this is ok
    // because the reserved area is much larger
    let fontlen: u32 = ((fontmap::FONT_TOTAL_LEN as u32 + 8) & 0xFFFF_F000) + 0x1000;
    log::trace!("requesting map of length 0x{:08x} at 0x{:08x}", fontlen, fontmap::FONT_BASE);
    let fontregion = xous::syscall::map_memory(
        xous::MemoryAddress::new(fontmap::FONT_BASE),
        None,
        fontlen as usize,
        xous::MemoryFlags::R,
    )
    .expect("couldn't map fonts");
    log::info!(
        "font base at virtual 0x{:08x}, len of 0x{:08x}",
        fontregion.as_ptr() as usize,
        usize::from(fontregion.len())
    );

    log::trace!(
        "mapping regular font to 0x{:08x}",
        fontregion.as_ptr() as usize + fontmap::REGULAR_OFFSET as usize
    );
    blitstr2::fonts::bold::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::BOLD_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::emoji::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::EMOJI_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::ja::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::JA_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::kr::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::KR_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::mono::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::MONO_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::regular::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::REGULAR_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::small::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::SMALL_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::zh::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::ZH_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::tall::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::TALL_OFFSET as usize) as u32, Ordering::SeqCst);

    fontregion
}

#[cfg(any(feature = "bao1x"))]
fn map_fonts() -> xous::MemoryRange {
    log::trace!("mapping fonts");
    // this maps an extra page if the total length happens to fall on a 4096-byte boundary, but this is ok
    // because the reserved area is much larger
    let fontlen: u32 = ((fontmap::FONT_TOTAL_LEN as u32 + 8) & 0xFFFF_F000) + 0x1000;
    log::trace!("requesting map of length 0x{:08x} at 0x{:08x}", fontlen, fontmap::FONT_BASE);
    let fontregion = xous::syscall::map_memory(
        xous::MemoryAddress::new(fontmap::FONT_BASE),
        None,
        fontlen as usize,
        xous::MemoryFlags::R,
    )
    .expect("couldn't map fonts");
    log::info!(
        "font base at virtual 0x{:08x}, len of 0x{:08x}",
        fontregion.as_ptr() as usize,
        usize::from(fontregion.len())
    );

    log::trace!(
        "mapping tall font to 0x{:08x}",
        fontregion.as_ptr() as usize + fontmap::TALL_OFFSET as usize
    );
    blitstr2::fonts::bold::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::BOLD_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::emoji::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::EMOJI_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::mono::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::MONO_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::tall::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::TALL_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::regular::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::REGULAR_OFFSET as usize) as u32, Ordering::SeqCst);
    blitstr2::fonts::small::GLYPH_LOCATION
        .store((fontregion.as_ptr() as usize + fontmap::SMALL_OFFSET as usize) as u32, Ordering::SeqCst);

    fontregion
}

// ESP32-S31: keep the Latin+emoji glyphs in this service's own image.
// External PSRAM staging was overwritten by loader allocations and added
// a second large mapping that could collide with demand-paged pages.
#[cfg(all(target_os = "xous", feature = "esp32s31"))]
fn map_fonts() -> xous::MemoryRange {
    let regular = regular::REGULAR_GLYPHS.as_ptr();
    blitstr2::fonts::bold::GLYPH_LOCATION.store(bold::BOLD_GLYPHS.as_ptr() as u32, Ordering::SeqCst);
    blitstr2::fonts::emoji::GLYPH_LOCATION.store(emoji::EMOJI_GLYPHS.as_ptr() as u32, Ordering::SeqCst);
    blitstr2::fonts::mono::GLYPH_LOCATION.store(mono::MONO_GLYPHS.as_ptr() as u32, Ordering::SeqCst);
    blitstr2::fonts::small::GLYPH_LOCATION.store(small::SMALL_GLYPHS.as_ptr() as u32, Ordering::SeqCst);
    blitstr2::fonts::tall::GLYPH_LOCATION.store(tall::TALL_GLYPHS.as_ptr() as u32, Ordering::SeqCst);
    blitstr2::fonts::regular::GLYPH_LOCATION.store(regular as u32, Ordering::SeqCst);
    // CJK is not embedded on this memory-constrained target. Use the Latin
    // fallback rather than pointing at an unstaged external ROM.
    blitstr2::fonts::ja::GLYPH_LOCATION.store(regular as u32, Ordering::SeqCst);
    blitstr2::fonts::kr::GLYPH_LOCATION.store(regular as u32, Ordering::SeqCst);
    blitstr2::fonts::zh::GLYPH_LOCATION.store(regular as u32, Ordering::SeqCst);
    log::info!("fonts embedded at va={:08x}", regular as usize);
    unsafe {
        xous::MemoryRange::new(regular as usize, core::mem::size_of_val(&regular::REGULAR_GLYPHS))
            .expect("embedded font range")
    }
}

// Hosted-sim build: no font region is mapped (bao1x model).
#[cfg(not(target_os = "xous"))]
fn map_fonts() -> xous::MemoryRange {
    // does nothing
    let fontlen: u32 = ((fontmap::FONT_TOTAL_LEN as u32 + 8) & 0xFFFF_F000) + 0x1000;
    let fontregion = xous::syscall::map_memory(None, None, fontlen as usize, xous::MemoryFlags::R)
        .expect("couldn't map dummy memory for fonts");

    fontregion
}
fn main() -> ! {
    // Some operating systems and GUI frameworks don't allow creating an event
    // loop from a thread other than TID 1. Let the backend claim this thread
    // if this may be the case.
    #[allow(unreachable_code)]
    backend::claim_main_thread(move |main_thread_token| {
        #[cfg(not(feature = "ditherpunk"))]
        wrapped_main(main_thread_token);

        #[cfg(feature = "ditherpunk")]
        let stack_size = 1024 * 1024;
        #[cfg(feature = "ditherpunk")]
        std::thread::Builder::new()
            .stack_size(stack_size)
            .spawn(move || wrapped_main(main_thread_token))
            .unwrap()
            .join()
            .unwrap()
    })
}


/// Tiny stack buffer for the panic hook (no allocation inside the hook).
struct PanicBuf<'a> {
    buf: &'a mut [u8],
    offset: usize,
}
impl<'a> PanicBuf<'a> {
    fn new(buf: &'a mut [u8]) -> Self { PanicBuf { buf, offset: 0 } }
    fn as_slice(&self) -> &[u8] { &self.buf[..self.offset] }
}
impl<'a> core::fmt::Write for PanicBuf<'a> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let remainder = &mut self.buf[self.offset..];
        if remainder.len() < bytes.len() {
            return Err(core::fmt::Error);
        }
        remainder[..bytes.len()].copy_from_slice(bytes);
        self.offset += bytes.len();
        Ok(())
    }
}

/// Panic hook that writes straight to the kernel console (PlatformSpecific
/// 0xC0DE0001, handled inline by the kernel - never blocks). The default
/// hook routes through the log crate, which is a blocking lend to the log
/// server: a panic early in startup (e.g. an MMIO map failure) then wedges
/// silently instead of telling us what failed. Installed before anything
/// that can panic.
#[cfg(all(target_os = "xous", feature = "esp32s31"))]
fn install_console_panic_hook() {
    use core::fmt::Write;
    std::panic::set_hook(Box::new(|info| {
        // ONE formatted write into a stack buffer. (The earlier version
        // chained a second `write!` over the same borrow; the fmt glue
        // then dereferenced a stale stack pointer, and the hook itself
        // jumped wild - that self-inflicted crash inside the hook is what
        // showed up as ReservedFault(epc=fmt glue, tval=0x50000000) and
        // killed the kernel at pid6 startup.)
        let mut buf = [0u8; 192];
        let mut cur = PanicBuf::new(&mut buf);
        let _ = write!(cur, "GFX PANIC: {}\r\n{}", info, "\0");
        for chunk in cur.as_slice().chunks(24) {
            let mut words = [0usize; 7];
            words[0] = 0xC0DE_0001;
            for (wi, word) in chunk.chunks(4).enumerate() {
                let mut v = 0usize;
                for (bi, b) in word.iter().enumerate() {
                    v |= (*b as usize) << (bi * 8);
                }
                words[1 + wi] = v;
            }
            let _ = xous::arch::syscall(xous::SysCall::PlatformSpecific(
                words[0], words[1], words[2], words[3], words[4], words[5], words[6],
            ));
        }
    }));
}
#[cfg(not(all(target_os = "xous", feature = "esp32s31")))]
fn install_console_panic_hook() {}

fn wrapped_main(main_thread_token: backend::MainThreadToken) -> ! {
    backend::fb_mark(0x100); // wrapped_main entered
    install_console_panic_hook();
    log_server::init_wait().unwrap();
    backend::fb_mark(0x101); // log server connected
    log::set_max_level(log::LevelFilter::Info);
    log::info!("my PID is {}", xous::process::id());
    backend::canary_init();
    backend::fb_mark(0x102); // first INFO record delivered
    // esp32s31: register SERVER_NAME_GFX BEFORE the display/font init, and
    // retry until xous-names answers (the first attempt can hang when the
    // name server is congested).
    #[cfg(feature = "esp32s31")]
    let xns = xous_names::XousNames::new().unwrap();
    #[cfg(feature = "esp32s31")]
    let sid = loop {
        match xns.register_name(api::SERVER_NAME_GFX, Some(2)) {
            Ok(s) => break s,
            Err(_) => xous::yield_slice(),
        }
    };
    log::info!("gfx: sid={:?}", sid);
    log::info!("gfx: SERVER_NAME_GFX registered");


    let mut display = XousDisplay::new(main_thread_token);
    backend::fb_mark(0x103); // display + heap buffers up
    // Initialize glyphs before the first redraw. The ESP32-S31 starts
    // directly in the GAM UI rather than retaining a splash bitmap.
    let fontregion = map_fonts();
    backend::fb_mark(0x104); // fonts mapped + GLYPH_LOCATION live
    #[cfg(feature = "esp32s31")]
    {
        // 12.55: nothing on this port blits the poweron logo (cram-console,
        // which calls draw_boot_logo on other targets, is not in the image),
        // so the boot logo never appeared. Paint it as the first frame; the
        // GAM UI draws over it once it initializes.
        display.blit_screen(&poweron::LOGO_MAP);
        display.redraw();
        display.commit();
    }

    // install the graphical panic handler. It won't catch really early panics, or panics in this crate,
    // but it'll do the job 90% of the time and it's way better than having none at all.
    let is_panic = Arc::new(AtomicBool::new(false));
    #[cfg(any(feature = "precursor", feature = "renode"))]
    // only install for hardware targets; hosted mode uses host's panic handler
    {
        let (hwfb, control) = unsafe {
            // this is safe because we are extracting these for use in a Mutex-protected panic handler
            display.hw_regs()
        };
        panic::panic_handler_thread(is_panic.clone(), hwfb, control);
    }
    #[cfg(feature = "bao1x")]
    {
        // This is safe because the SPIM is finished with initialization, and the handler is
        // Mutex-protected.
        let hw_if = unsafe { display.hw_regs() };
        panic::panic_handler_thread(is_panic.clone(), hw_if);
    }

    let xns = xous_names::XousNames::new().unwrap();
    log::info!("gfx: xns up, registering SERVER_NAME_GFX");
    // these connections should be established:
    // - GAM
    // - keyrom (for verifying font maps)
    #[cfg(any(feature = "precursor", feature = "renode"))]
    let sid = xns.register_name(api::SERVER_NAME_GFX, Some(2)).expect("can't register server");
    #[cfg(not(target_os = "xous"))]
    let sid = xns.register_name(api::SERVER_NAME_GFX, Some(1)).expect("can't register server");
    #[cfg(feature = "bao1x")]
    let sid = {
        log::warn!(
            "Remember to notch the expected connections for graphics_server down to 1 after initial testing!"
        );
        // 2 for now -- one for GAM, one for testing
        xns.register_name(api::SERVER_NAME_GFX, Some(2)).expect("can't register server")
    };

    let screen_clip = Rectangle::new(Point::new(0, 0), display.screen_size());
    log::info!("gfx: first redraw done");

    display.redraw();
    display.commit();
    log::info!("gfx: redraw returned");
    backend::fb_mark(0x106); // first redraw pushed to the panel

    // register a suspend/resume listener
    #[cfg(not(feature = "bao1x"))]
    let sr_cid = xous::connect(sid).expect("couldn't create suspend callback connection");
    #[cfg(not(feature = "bao1x"))]
    let mut susres = {
        // ESP32-S31: susres (PID5) registers its name late in its own
        // startup; PID6 can win the race and get InternalError from
        // xous_names.  Retry briefly instead of panicking.
        let mut _attempt = 0usize;
        loop {
            match susres::Susres::new(
                Some(susres::SuspendOrder::Later),
                &xns,
                GfxOpcode::SuspendResume as u32,
                sr_cid,
            ) {
                Ok(s) => break s,
                Err(_) => {
                    // susres registers its name late in its own startup;
                    // retry indefinitely rather than panic (the only
                    // alternative is killing the graphics server anyway).
                    _attempt += 1;
                    let mut n = 12_000_000usize;
                    while n != 0 { n -= 1; core::hint::spin_loop(); }
                }
            }
        }
    };
    log::info!("gfx: susres listener up");

    log::info!("gfx: bulkread allocated");
    let mut bulkread = BulkRead::default(); // holding buffer for bulk reads; wastes ~8k when not in use, but saves a lot of copy/init for each iteration of the read

    // ESP32-S31: lazy ticktimer connection.  PID2's main thread creates
    // `ticktimer-server` late in boot, and a blocking Connect before that
    // parks this service in a retry-yield spin that starves PID2 out of
    // the scheduler entirely (deadlock; the LCD then never reaches the
    // per-frame pump and PCLK dies).  Try-connect on first use instead;
    // until the server exists, sleep by spinning.
    #[cfg(feature = "esp32s31")]
    let mut tt: Option<xous::CID> = None;
    #[cfg(feature = "esp32s31")]
    macro_rules! tt_conn { () => {{
        if tt.is_none() {
            tt = xous::try_connect(xous::SID::from_bytes(b"ticktimer-server").unwrap()).ok();
        }
        tt
    }}}
    #[cfg(feature = "esp32s31")]
    macro_rules! tt_sleep { ($ms:expr) => {{
        if let Some(conn) = tt_conn!() {
            let _ = xous::send_message(
                conn,
                xous::Message::new_blocking_scalar(
                    ticktimer_server::api::Opcode::SleepMs as usize, $ms, 0, 0, 0),
            );
        } else {
            // 12.53: 600k was ~10x too long (a nominal 125 ms sleep spun
            // ~1.2 s at 320 MHz, stalling the pump and every UI update).
            // At ~5 instructions/iteration on a 320 MHz core, 64k iterations
            // is 1 ms. Correct when the ticktimer connection is unavailable.
            let mut n = ($ms).min(500) * 64_000usize;
            while n != 0 { n -= 1; core::hint::spin_loop(); }
        }
    }}}
    #[cfg(feature = "esp32s31")]
    macro_rules! tt_elapsed { () => {{
        match tt_conn!() {
            Some(conn) => xous::send_message(
                conn,
                xous::Message::new_blocking_scalar(
                    ticktimer_server::api::Opcode::ElapsedMs as usize, 0, 0, 0, 0),
            )
            .map(|m| if let xous::Result::Scalar2(upper, lower) = m {
                upper as u64 | ((lower as u64) << 32)
            } else { 0 })
            .unwrap_or(0),
            None => 0,
        }
    }}}
    #[cfg(not(feature = "esp32s31"))]
    let ticktimer = ticktimer_server::Ticktimer::new().unwrap();
    #[cfg(not(feature = "esp32s31"))]
    macro_rules! tt_sleep { ($ms:expr) => { ticktimer.sleep_ms($ms).unwrap(); } }
    #[cfg(not(feature = "esp32s31"))]
    macro_rules! tt_elapsed { () => { ticktimer.elapsed_ms() } }

    #[cfg(feature = "gfx-testing")]
    testing::tests();
    log::info!("gfx: ticktimer elapsed={}", tt_elapsed!());
    let mut hb: u32 = 0;
    log::info!("gfx: entering main loop");
    loop {
        hb = hb.wrapping_add(1);
        if hb & 0xfff == 0 {
            // Pump counters only: NO blocking IPC here. A tt_elapsed!() probe
            // in this loop stalled the service for seconds at a time, and with
            // LCD next_frame_en clear a stalled pump means the panel goes
            // black. The refresh rate is fixed by the panel timing registers
            // ((vt+1)*(ht+1) pclk ~= 460k pclk ~= 28.7 ms ~= 35 Hz) and the
            // frame counter confirms the pump keeps up.
            let (frames, wd, underrun, ticks) = backend::pump_stats();
            log::info!(
                "gfx hb {} ticks={} pump frames={} wd_trips={} underruns={} vsync_irqs={}",
                hb,
                ticks,
                frames,
                wd,
                underrun,
                backend::vsync_irqs(),
            );
        }
        if hb & 0x3f == 0 {
            backend::fb_mark(0x110 | ((hb >> 6) & 0xf));
        }
        // Per-frame LCD DMA re-arm.  The AXI TX channel parks after each
        // ring pass; without this the LCD FIFO starves and PCLK dies.
        display.pump_tick();
        static mut TT_LOG: u32 = 0;
        unsafe {
            TT_LOG = TT_LOG.wrapping_add(1);
            if TT_LOG & 0x3f == 0 {
                log::info!("tt-elapsed {}", tt_elapsed!());
            }
        }
        if display.repaint_requested() {
            // 12.49: the deferred engine arm just happened; force a full
            // repaint so the panel's first visible frame carries the whole
            // UI (the engine was off during the boot paints).
            display.redraw();
            display.commit();
        }
        if !is_panic.load(Ordering::Relaxed) {
            let mut envelope = match xous::try_receive_message(sid) {
                Ok(Some(msg)) => msg,
                _ => {
                    // idle: yield so other services run, then loop back
                    // to the pump (keyboard uses this same pattern)
                    // tt_sleep!(3) blocked the main loop on this port
                    // (ticktimer's sleep response never arrives), starving
                    // every later client (modals/shellchat) of replies.
                    xous::yield_slice();
                    continue;
                }
            };
            let msg = &mut envelope;
            let op = num_traits::FromPrimitive::from_usize(msg.body.id()).unwrap_or(GfxOpcode::InvalidCall);
            log::trace!("gfx op {:?}", op);
            match op {
                #[cfg(not(feature = "bao1x"))]
                GfxOpcode::SuspendResume => {
                    if let Some(scalar) = msg.body.scalar_message() {
                        let token = scalar.arg1;
                        display.suspend();
                        susres.suspend_until_resume(token).expect("couldn't execute suspend/resume");
                        display.resume();
                    } else {
                        panic!("Incorrect message type");
                    }
                }
                GfxOpcode::DrawClipObject => {
                    minigfx::handlers::draw_clip_object(&mut display, msg);
                }
                GfxOpcode::DrawClipObjectList => {
                    minigfx::handlers::draw_clip_object_list(&mut display, msg);
                }
                GfxOpcode::DrawTextView => {
                    minigfx::handlers::draw_text_view(&mut display, msg);
                }
                GfxOpcode::Flush => {
                    log::trace!("***gfx flush*** redraw##");
                    display.redraw();
                }
                GfxOpcode::Clear => {
                    let mut r = Rectangle::full_screen();
                    r.style = DrawStyle::new(PixelColor::Light, PixelColor::Light, 0);
                    op::rectangle(&mut display, r, screen_clip.into(), false)
                }
                GfxOpcode::Line => {
                    minigfx::handlers::line(&mut display, screen_clip.into(), msg);
                }
                GfxOpcode::Rectangle => {
                    minigfx::handlers::rectangle(&mut display, screen_clip.into(), msg);
                }
                GfxOpcode::RoundedRectangle => {
                    minigfx::handlers::rounded_rectangle(&mut display, screen_clip.into(), msg);
                }
                #[cfg(feature = "ditherpunk")]
                GfxOpcode::Tile => {
                    minigfx::handlers::tile(&mut display, screen_clip.into(), msg);
                }
                GfxOpcode::Circle => {
                    minigfx::handlers::circle(&mut display, screen_clip.into(), msg);
                }
                GfxOpcode::ScreenSize => {
                    if let Some(scalar) = msg.body.scalar_message_mut() {
                        let pt = display.screen_size();
                        scalar.arg1 = pt.x as usize;
                        scalar.arg2 = pt.y as usize;
                    } else {
                        panic!("Incorrect message type");
                    }
                }
                GfxOpcode::QueryGlyphProps => {
                    minigfx::handlers::query_glyph_props(msg);
                }
                GfxOpcode::DrawSleepScreen => {
                    if let Some(_scalar) = msg.body.scalar_message() {
                        display.blit_screen(&logo::LOGO_MAP);
                        display.redraw();
                    } else {
                        panic!("Incorrect message type");
                    }
                }
                GfxOpcode::DrawBootLogo => {
                    if let Some(_scalar) = msg.body.scalar_message() {
                        display.blit_screen(&poweron::LOGO_MAP);
                        display.redraw();
                    } else {
                        panic!("Incorrect message type");
                    }
                }
                GfxOpcode::Devboot => {
                    if let Some(scalar) = msg.body.scalar_message() {
                        let ena = scalar.arg1;
                        if ena != 0 {
                            display.set_devboot(true);
                        } else {
                            display.set_devboot(false);
                        }
                    } else {
                        panic!("Incorrect message type");
                    }
                }
                GfxOpcode::RestartBulkRead => {
                    if let Some(scalar) = msg.body.scalar_message_mut() {
                        bulkread.from_offset = 0;
                        scalar.arg1 = 0;
                    } else {
                        panic!("Incorrect message type");
                    }
                }
                GfxOpcode::BulkReadFonts => {
                    // this also needs to reflect in root-keys/src/implementation.rs @ sign_loader()
                    let fontlen = fontmap::FONT_TOTAL_LEN as u32
                        + 16  // minver
                        + 16  // current ver
                        + 8; // sig ver + len
                    let mut buf =
                        unsafe { Buffer::from_memory_message_mut(msg.body.memory_message_mut().unwrap()) };
                    //let mut bulkread = buf.as_flat::<BulkRead, _>().unwrap(); // try to skip the copy/init
                    // step by using a persistent structure Safety: `u8` contains no
                    // undefined values
                    let fontslice = unsafe { fontregion.as_slice::<u8>() };
                    assert!(fontlen <= fontslice.len() as u32);
                    if bulkread.from_offset >= fontlen {
                        log::error!("BulkReadFonts attempt to read out of bound on the font area; ignoring!");
                        // no copy, but fall through so the caller still gets
                        // its (unmodified) buffer back - skipping the reply
                        // would leave the blocking sender stuck forever
                    } else {
                        let readlen = if bulkread.from_offset + bulkread.buf.len() as u32 > fontlen {
                            // returns what is readable of the last bit; anything longer than the fontlen is
                            // undefined/invalid
                            fontlen as usize - bulkread.from_offset as usize
                        } else {
                            bulkread.buf.len()
                        };
                        for (&src, dst) in fontslice
                            [bulkread.from_offset as usize..bulkread.from_offset as usize + readlen]
                            .iter()
                            .zip(bulkread.buf.iter_mut())
                        {
                            *dst = src;
                        }
                        bulkread.len = readlen as u32;
                        bulkread.from_offset += readlen as u32;
                    }
                    buf.replace(bulkread).unwrap();
                }
                GfxOpcode::TestPattern => {
                    if let Some(scalar) = msg.body.scalar_message_mut() {
                        let duration = scalar.arg1;
                        let mut stashmem = xous::syscall::map_memory(
                            None,
                            None,
                            ((FB_SIZE * 4) + 4096) & !4095,
                            xous::MemoryFlags::R | xous::MemoryFlags::W,
                        )
                        .expect("couldn't map stash frame buffer");
                        // Safety: `u8` contains no undefined values
                        let stash = unsafe { &mut stashmem.as_slice_mut()[..FB_SIZE] };
                        for (&src, dst) in display.as_slice().iter().zip(stash.iter_mut()) {
                            *dst = src;
                        }
                        for lines in 0..FB_LINES {
                            // mark all lines dirty
                            stash[lines * FB_WIDTH_WORDS + (FB_WIDTH_WORDS - 1)] |= 0x1_0000;
                        }

                        let start_time = tt_elapsed!();
                        let mut testmem = xous::syscall::map_memory(
                            None,
                            None,
                            ((FB_SIZE * 4) + 4096) & !4095,
                            xous::MemoryFlags::R | xous::MemoryFlags::W,
                        )
                        .expect("couldn't map stash frame buffer");
                        // Safety: `u8` contains no undefined values
                        let testpat = unsafe { &mut testmem.as_slice_mut()[..FB_SIZE] };
                        const DWELL: usize = 1000;
                        while tt_elapsed!() - start_time < duration as u64 {
                            // all black
                            for w in testpat.iter_mut() {
                                *w = 0;
                            }
                            for lines in 0..FB_LINES {
                                // mark dirty bits
                                testpat[lines * FB_WIDTH_WORDS + (FB_WIDTH_WORDS - 1)] |= 0x1_0000;
                            }
                            display.blit_screen(testpat);
                            display.redraw();
                            tt_sleep!(DWELL);

                            // all white
                            for w in testpat.iter_mut() {
                                *w = 0xFFFF_FFFF;
                            }
                            // dirty bits already set
                            display.blit_screen(testpat);
                            display.redraw();
                            tt_sleep!(DWELL);

                            // vertical bars
                            for lines in 0..FB_LINES {
                                for words in 0..FB_WIDTH_WORDS {
                                    testpat[lines * FB_WIDTH_WORDS + words] = 0xaaaa_aaaa;
                                }
                            }
                            display.blit_screen(testpat);
                            display.redraw();
                            tt_sleep!(DWELL);

                            for lines in 0..FB_LINES {
                                for words in 0..FB_WIDTH_WORDS {
                                    testpat[lines * FB_WIDTH_WORDS + words] = 0x5555_5555;
                                }
                            }
                            display.blit_screen(testpat);
                            display.redraw();
                            tt_sleep!(DWELL);

                            // horiz bars
                            for lines in 0..FB_LINES {
                                for words in 0..FB_WIDTH_WORDS {
                                    if lines % 2 == 0 {
                                        testpat[lines * FB_WIDTH_WORDS + words] = 0x0;
                                    } else {
                                        testpat[lines * FB_WIDTH_WORDS + words] = 0xffff_ffff;
                                    }
                                }
                                testpat[lines * FB_WIDTH_WORDS + (FB_WIDTH_WORDS - 1)] |= 0x1_0000;
                            }
                            display.blit_screen(testpat);
                            display.redraw();
                            tt_sleep!(DWELL);

                            for lines in 0..FB_LINES {
                                for words in 0..FB_WIDTH_WORDS {
                                    if lines % 2 == 1 {
                                        testpat[lines * FB_WIDTH_WORDS + words] = 0x0;
                                    } else {
                                        testpat[lines * FB_WIDTH_WORDS + words] = 0xffff_ffff;
                                    }
                                }
                                testpat[lines * FB_WIDTH_WORDS + (FB_WIDTH_WORDS - 1)] |= 0x1_0000;
                            }
                            display.blit_screen(testpat);
                            display.redraw();
                            tt_sleep!(DWELL);
                        }
                        display.blit_screen(stash);

                        scalar.arg1 = duration;
                    } else {
                        panic!("Incorrect message type");
                    }
                }
                GfxOpcode::Stash => {
                    display.stash();
                    if let Some(scalar) = msg.body.scalar_message_mut() {
                        // ack the message if it's a blocking scalar
                        scalar.arg1 = 1;
                    }
                    // no failure if it's not
                }
                GfxOpcode::Pop => {
                    display.pop();
                    if let Some(scalar) = msg.body.scalar_message_mut() {
                        // ack the message if it's a blocking scalar
                        scalar.arg1 = 1;
                    }
                    // no failure if it's not
                }
                GfxOpcode::AcquireModal | GfxOpcode::ReleaseModal | GfxOpcode::UnclippedObjectList => {
                    unimplemented!("{:?} is not supported for this target. Use the GAM instead.", op);
                }
                GfxOpcode::Quit => break,
                GfxOpcode::InvalidCall => {
                    log::error!("Received invalid GfxOpcode. Ignoring.");
                }
                _ => {
                    // This is perfectly normal because not all opcodes are handled by all platforms.
                    log::debug!("Invalid or unhandled opcode: {:?}", op);
                }
            }
            // Explicit reply for blocking scalar callers - replaces the
            // implicit reply that reply_and_receive_next used to perform.
            // (Memory lends are returned automatically by Envelope::drop;
            //  an explicit return_memory there would double-free.)
            if let xous::Message::BlockingScalar(s) = &envelope.body {
                if let Err(e) = xous::return_scalar5(
                    envelope.sender, s.id, s.arg1, s.arg2, s.arg3, s.arg4,
                ) {
                    log::error!("gfx: scalar reply failed: {:?}", e);
                }
            }
            // Single coalesced paint per handled message: the draw handlers
            // request redraws repeatedly for one logical update.
            display.commit();
        } else {
            // this is effectively an abort, because this is long enough for the WDT to fire and reboot the
            // system
            display.commit();
            tt_sleep!(10_000);
        }
    }
    log::trace!("main loop exit, destroying servers");
    xns.unregister_server(sid).unwrap();
    // safety: server must have no pending blocking messages or lent pages
    unsafe {
        xous::destroy_server(sid).unwrap();
    }
    log::trace!("quitting");
    xous::terminate_process(0)
}
