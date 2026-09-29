// Screen constants for the ESP32-S31 Korvo-1 LCD sub-board.
// PROVISIONAL (M0): the panel on the J14 sub-board has not yet been
// identified (18-bit RGB + SPI init + I2C touch controller). These
// values mirror the 1bpp packed-1bpp constants in
// libs/ux-api/src/platform/esp32s31.rs; the RGB565 panel mapping
// happens in the display driver (M3).
pub const LINES: isize = 480;
pub const WIDTH: isize = 480;
// one spare word per line carries the line-dirty flags in its upper 16 bits
pub const WORDS_PER_LINE: usize = WIDTH as usize / 32 + 1;
pub type FrBuf = [u32];
pub const FB_SIZE: usize = WORDS_PER_LINE * LINES as usize;
