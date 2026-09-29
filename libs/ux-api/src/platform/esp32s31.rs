// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xous.io>
// SPDX-License-Identifier: Apache-2.0

//! Screen constants for the ESP32-S31 Korvo-1 LCD sub-board.
//!
//! PROVISIONAL (M0): the panel on the J14 sub-board has not yet been
//! identified (18-bit RGB + SPI init + I2C touch @0x14). 480x480 is a
//! placeholder so the graphics stack compiles; M3 (video bring-up) confirms
//! the real resolution/timings from the panel and corrects these constants.
//!
//! The soft framebuffer is 1bpp packed, one bit per pixel, with one spare
//! word per line carrying the line-dirty flags in its upper 16 bits (same
//! convention as the precursor/bao1x targets). The RGB565 expansion for the
//! parallel panel happens in the display driver flush (M3).

pub const LINES: isize = 480;
pub const WIDTH: isize = 480;
pub const HEIGHT: isize = LINES;

/// Packed 1bpp words per line, plus one spare word for the line-dirty flags.
pub const FB_WIDTH_WORDS: usize = WIDTH as usize / 32 + 1;
pub const FB_WIDTH_PIXELS: usize = WIDTH as usize;
pub const FB_LINES: usize = LINES as usize;
pub const FB_SIZE: usize = FB_WIDTH_WORDS * FB_LINES; // 64 bytes by 480 lines

// For passing frame buffer references
pub type FbRaw = [u32];
