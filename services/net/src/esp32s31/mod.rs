pub mod backend;
pub mod calibration;
pub mod com_shim;
pub mod dma;
pub mod ffi;
pub mod os;
pub mod sha1;
pub mod support;

core::arch::global_asm!(include_str!("rom_symbols.S"));
core::arch::global_asm!(include_str!("ftm_tables.S"));
core::arch::global_asm!(include_str!("phy_init_data.S"));
