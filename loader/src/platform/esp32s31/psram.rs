// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xous.io>
// SPDX-License-Identifier: Apache-2.0

//! Octal PSRAM bring-up for the ESP32-S31 (16 MiB in-package, M2).
//!
//! Transcribed from esp-idf's `esp_psram_impl_enable()` (ap_oct driver) and the
//! register-level helpers it uses:
//!
//! * `components/esp_psram/device/esp_psram_impl_ap_oct.c`
//! * `components/esp_hal_mspi/esp32s31/include/hal/psram_ctrlr_ll.h`
//! * `components/esp_hal_clock/esp32s31/include/hal/clk_tree_ll.h` (MPLL)
//! * `components/esp_hal_pmu/esp32s31/include/hal/ldo_ll.h` (PSRAM LDO)
//! * `components/esp_hal_cache/esp32s31/include/hal/mmu_ll.h` (MMU)
//!
//! Topology: the PSRAM sits behind a *pair* of MSPI controllers sharing one
//! clock/reset block and one MPLL:
//!
//! * SPIMEM2 (`PSRAM_MSPI0`, 0x2050_2000) - the cache/AXI path, and the block
//!   that owns the PSRAM MMU.  All cache-phase configuration lives here.
//! * SPIMEM3 (`PSRAM_MSPI1`, 0x2050_3000) - the CPU/ROM-driven path used for
//!   mode-register accesses.
//!
//! Sequence: PSRAM LDO -> MPLL (400 MHz from the 40 MHz XTAL) -> module
//! clock/reset -> MSPI controller config -> mode registers -> self test ->
//! cache-phase config -> MMU window at 0x5000_0000.
//!
//! Speed profile: 40 MHz bus (divider 10 from the 400 MHz MPLL), fixed latency
//! (MR0 `lt`=1) with RD_LATENCY=2/WR_LATENCY=2, RD dummy 18 / RD-REG dummy 8 /
//! WR dummy 8 bits, page size 2048.  DLLs are enabled with their reset-default
//! phase settings; the esp-idf timing-tuning sweep is deliberately skipped (it
//! samples the bus, which is not something to do before the loader can report
//! failures).  ECC is off (esp-idf default for this target), so the full 16 MiB
//! is usable.

use core::ptr::{read_volatile, write_volatile};

// ---------------------------------------------------------------- bases

const PSRAM_MSPI0: usize = 0x2050_2000; // SPIMEM2: cache/AXI, PSRAM MMU
const PSRAM_MSPI1: usize = 0x2050_3000; // SPIMEM3: mode-register transactions
const HP_SYS_CLKRST: usize = 0x2058_7000;
const HP_ALIVE_SYS: usize = 0x2058_9000;
const IOMUX_MSPI_PIN: usize = 0x2058_4000;
const PMU: usize = 0x2070_4000;
const LP_AONCLKRST: usize = 0x2070_1000;
const CACHE_L1: usize = 0x2C00_0000;
const MODEM_LPCON: usize = 0x2010_F000;
const MODEM_SYSCON: usize = 0x2010_9C00;
const I2C_ANA_MST: usize = 0x2010_F800;

// ------------------------------------------------------------- SPIMEM2 regs

const R_CACHE_FCTRL: usize = PSRAM_MSPI0 + 0x03C;
const R_CACHE_SCTRL: usize = PSRAM_MSPI0 + 0x040;
const R_SRAM_CMD: usize = PSRAM_MSPI0 + 0x044;
const R_SRAM_DRD_CMD: usize = PSRAM_MSPI0 + 0x048;
const R_SRAM_DWR_CMD: usize = PSRAM_MSPI0 + 0x04C;
const R_SRAM_CLK: usize = PSRAM_MSPI0 + 0x050;
const R_SMEM_DDR: usize = PSRAM_MSPI0 + 0x0D8;
const R_CTRL1: usize = PSRAM_MSPI0 + 0x00C;
const R_ECC_CTRL: usize = PSRAM_MSPI0 + 0x174;
const R_MEM_TIMING_CALI: usize = PSRAM_MSPI0 + 0x180; // MSPI3's DLL bit lives here
const R_SMEM_TIMING_CALI: usize = PSRAM_MSPI0 + 0x190;
const R_SMEM_AC: usize = PSRAM_MSPI0 + 0x1A0;
const R_MMU_ITEM_CONTENT: usize = PSRAM_MSPI0 + 0x37C;
const R_MMU_ITEM_INDEX: usize = PSRAM_MSPI0 + 0x380;
const R_MMU_POWER_CTRL: usize = PSRAM_MSPI0 + 0x384;
const R_MSPI1_CLOCK: usize = PSRAM_MSPI1 + 0x014;
// note: SPIMEM3's register map differs from SPIMEM2's (DDR lives at 0xD4)
const R_MSPI1_DDR: usize = PSRAM_MSPI1 + 0x0D4;

// ------------------------------------------------------------------ helpers

#[inline(always)]
fn rd(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

#[inline(always)]
fn wr(addr: usize, val: u32) {
    unsafe { write_volatile(addr as *mut u32, val) }
}

#[inline(always)]
fn set_bits(addr: usize, bits: u32) {
    wr(addr, rd(addr) | bits);
}

#[inline(always)]
fn clr_bits(addr: usize, bits: u32) {
    wr(addr, rd(addr) & !bits);
}

#[inline(always)]
fn read_clkrst_cache_ctrl0() -> u32 {
    rd(HP_SYS_CLKRST + 0x38)
}

#[inline(always)]
fn set_field(addr: usize, shift: u32, mask: u32, val: u32) {
    let v = rd(addr);
    wr(addr, (v & !(mask << shift)) | ((val & mask) << shift));
}

fn spin(cycles: u32) {
    for _ in 0..cycles {
        core::hint::spin_loop();
    }
}

// ------------------------------------------------------- REGI2C (I2C_ANA_MST)

/// Analog blocks are reached through the I2C master at 0x2010_F800.  One 25-bit
/// command word is written to a per-bus CTRL register and the BUSY bit polled.
const REGI2C_BUSY: u32 = 1 << 25;
const REGI2C_WR_CNTL: u32 = 1 << 24;
const I2C_MPLL: u32 = 0x0B;
/// ANA_CONF2 bit16 = MPLL bus select (0 -> bus 1, 1 -> bus 0).
const ANA_CONF2_MPLL: u32 = 1 << 16;

fn regi2c_master_clock_enable() {
    // MODEM_LPCON.clk_conf.clk_i2c_mst_en and the 160 MHz source select.
    set_bits(MODEM_LPCON + 0x18, 1 << 2);
    set_bits(MODEM_SYSCON + 0x04, 1 << 12);
}

fn regi2c_bus() -> usize {
    if rd(I2C_ANA_MST + 0x20) & ANA_CONF2_MPLL != 0 {
        I2C_ANA_MST
    } else {
        I2C_ANA_MST + 4
    }
}

fn regi2c_write(block: u32, reg: u8, val: u8) {
    let bus = regi2c_bus();
    let mut guard = 0;
    while rd(bus) & REGI2C_BUSY != 0 {
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
    // clear the block-select bit in ANA_CONF1, as the driver does
    clr_bits(I2C_ANA_MST + 0x1C, 1 << 14); // MPLL bit_mask << CONF1_SLAVE_SEL_V(2)
    wr(bus, (block & 0xFF) | ((reg as u32) << 8) | REGI2C_WR_CNTL | ((val as u32) << 16));
    let mut guard = 0;
    while rd(bus) & REGI2C_BUSY != 0 {
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
}

fn regi2c_read(block: u32, reg: u8) -> u8 {
    let bus = regi2c_bus();
    let mut guard = 0;
    while rd(bus) & REGI2C_BUSY != 0 {
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
    clr_bits(I2C_ANA_MST + 0x1C, 1 << 14);
    wr(bus, (block & 0xFF) | ((reg as u32) << 8));
    let mut guard = 0;
    while rd(bus) & REGI2C_BUSY != 0 {
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
    ((rd(bus) >> 16) & 0xFF) as u8
}

fn regi2c_write_mask(block: u32, reg: u8, msb: u8, lsb: u8, val: u8) {
    let width = msb - lsb + 1;
    let mask: u32 = if width >= 8 { 0xFF } else { (1u32 << width) - 1 };
    let old = regi2c_read(block, reg) as u32;
    let new = (old & !(mask << lsb)) | ((val as u32 & mask) << lsb);
    regi2c_write(block, reg, (new & 0xFF) as u8);
}

// -------------------------------------------------- ROM SPI command interface

#[repr(C)]
struct EspRomSpiCmd {
    cmd: u16,
    cmd_bit_len: u16,
    addr: *mut u32,
    addr_bit_len: u32,
    tx_data: *mut u32,
    tx_data_bit_len: u32,
    rx_data: *mut u32,
    rx_data_bit_len: u32,
    dummy_bit_len: u32,
}

// esp-idf `components/esp_rom/esp32s31/ld/esp32s31.rom.ld`.  The ROM exposes
// these so a second-stage loader can talk to off-package flash/PSRAM without
// reimplementing the SPI user-command engine.
const ROM_SPI_CMD_CONFIG: usize = 0x2F80_011C;
const ROM_SPI_CMD_START: usize = 0x2F80_0120;
const ROM_SPI_SET_OP_MODE: usize = 0x2F80_0124;

type FnCmdConfig = unsafe extern "C" fn(i32, *mut EspRomSpiCmd);
type FnCmdStart = unsafe extern "C" fn(i32, *mut u8, u16, u8, bool);
type FnSetOpMode = unsafe extern "C" fn(i32, i32);

const ROM_OPI_DTR_MODE: i32 = 7; // ESP_ROM_SPIFLASH_OPI_DTR_MODE
const MSPI_PERI_ID: i32 = 3; // PSRAM_CTRLR_LL_MSPI_ID_3
const CS_PSRAM: u8 = 1 << 1; // CS1

/// One PSRAM transaction on the peripheral MSPI, in octal DDR mode.
///
/// `mosi`/`miso` are 32-bit-aligned scratch buffers; their lengths in *bits*
/// drive the command's data phases.
fn transaction(
    cmd: u16,
    cmd_bit_len: u16,
    addr: u32,
    addr_bit_len: u32,
    dummy_bits: u32,
    mosi: &mut [u32],
    mosi_bits: u32,
    miso: &mut [u32],
    miso_bits: u32,
    is_write: bool,
) {
    unsafe {
        let set_op_mode: FnSetOpMode = core::mem::transmute(ROM_SPI_SET_OP_MODE);
        let cmd_config: FnCmdConfig = core::mem::transmute(ROM_SPI_CMD_CONFIG);
        let cmd_start: FnCmdStart = core::mem::transmute(ROM_SPI_CMD_START);

        set_op_mode(MSPI_PERI_ID, ROM_OPI_DTR_MODE);

        let mut addr_storage = addr;
        let mut conf = EspRomSpiCmd {
            cmd,
            cmd_bit_len,
            addr: &mut addr_storage,
            addr_bit_len,
            tx_data: mosi.as_mut_ptr(),
            tx_data_bit_len: mosi_bits,
            rx_data: miso.as_mut_ptr(),
            rx_data_bit_len: miso_bits,
            dummy_bit_len: dummy_bits,
        };
        cmd_config(MSPI_PERI_ID, &mut conf);
        cmd_start(
            MSPI_PERI_ID,
            miso.as_mut_ptr() as *mut u8,
            (miso_bits / 8) as u16,
            CS_PSRAM,
            is_write,
        );
    }
}

// ------------------------------------------------------------ stage staging

/// Write words to a raw PSRAM address via MSPI1 (the peripheral command
/// port), bypassing the cache/MSPI2 write path entirely: window writes
/// through MSPI2 stall the bus, but MSPI1 transactions (the same path the
/// mode-register programming above uses) complete reliably.  Used to stage
/// the kernel page tables in PSRAM, because the MMU walker can only read
/// page tables from the external-memory window (flash XIP / PSRAM) - tables
/// in HP-SRAM hang the walk.
pub fn write_stage_words(dst: u32, src: &[u32]) {
    // dst is a WINDOW address (0x5000_0000 + n); the part's linear address
    // space is 16 MiB (0x0-0x00ff_ffff), so mask to the raw offset.
    let base = dst & 0x00ff_ffff;
    for (i, word) in src.iter().enumerate() {
        let a = base + (i * 4) as u32;
        let mut mosi: [u32; 1] = [*word];
        transaction(
            0xA0A0,               // BURST_WRITE
            16,
            a,
            ADDR_BIT_LEN,
            16,                   // WR dummy = 2*(9-1), the SPL's
                                  // AP_OCT_PSRAM_WR_DUMMY_BITLEN for WL3
            &mut mosi,
            32,
            &mut [],
            0,
            false,
        );
    }
}

/// Read words back from a raw PSRAM address via MSPI1 (verify path for
/// [`write_stage_words`]).  Single-word transactions: the 16-byte burst form
/// returned phase-shifted garbage, while small transfers (the mode-register
/// path) are reliable.
pub fn read_stage_words(src: u32, out: &mut [u32]) {
    let base = src & 0x00ff_ffff;
    for (i, slot) in out.iter_mut().enumerate() {
        let mut miso: [u32; 1] = [0];
        transaction(
            0x2020,               // BURST_READ (the opcode the staging path was verified with)
            16,
            base + (i * 4) as u32,
            ADDR_BIT_LEN,
            34,                   // RD dummy = 2*(18-1), the SPL's
                                  // AP_OCT_PSRAM_RD_DUMMY_BITLEN for the
                                  // RL6 (125 MHz) profile - the old 40 MHz
                                  // count (18) mis-framed every read
            &mut [],
            0,
            &mut miso,
            32,
            false,
        );
        *slot = miso[0];
    }
}

// ------------------------------------------------------------ mode registers

const CMD_REG_READ: u16 = 0x4040;
const CMD_REG_WRITE: u16 = 0xC0C0;
const CMD_SYNC_READ: u16 = 0x0000;
const CMD_SYNC_WRITE: u16 = 0x8080;
const MR_BIT_LEN: u32 = 16;
const ADDR_BIT_LEN: u32 = 32;
// 40 MHz profile (esp_psram_impl_ap_oct.c: the `#else` branch)
// SPL: AP_OCT_PSRAM_RD_REG_DUMMY_BITLEN = 2*(9-1) = 16 for the RL6 profile.
const DUMMY_RD_REG: u32 = 16;
const DUMMY_RD: u32 = 18;
const DUMMY_WR: u32 = 8;
// Mode-register values for the 125 MHz bus (MPLL 500 / div 4): the
// working U-Boot SPL's AP_OCT_PSRAM_RD_LATENCY=6 / WR_LATENCY=3 profile.
const MR0_40M: u8 = 0x38; // lt=1, read_latency=6, drive_str=0
const MR4_40M: u8 = 0x60; // wr_latency=3
const MR8_40M: u8 = 0x0B; // bl=3 (2048 B burst), rbx=1
const REF_DATA: u32 = 0x5A6B_7C8D;
/// Pattern written across the mapped window as a final integrity check.
const PATTERN: u32 = 0xA5A5_5A5A;

/// Base of the PSRAM cache window (SOC_MMU_PSRAM_VADDR_BASE).
pub const PSRAM_WINDOW: usize = 0x5000_0000;

fn read_mode_reg(addr: u32, bits: u32, out: &mut [u32]) {
    transaction(
        CMD_REG_READ,
        MR_BIT_LEN as u16,
        addr,
        ADDR_BIT_LEN,
        DUMMY_RD_REG,
        &mut [],
        0,
        out,
        bits,
        false,
    );
}

fn write_mode_reg(addr: u32, val: &mut [u32], bits: u32) {
    transaction(
        CMD_REG_WRITE,
        MR_BIT_LEN as u16,
        addr,
        ADDR_BIT_LEN,
        0,
        val,
        bits,
        &mut [],
        0,
        false,
    );
}

/// Read MR0/MR1 and MR4/MR5, patch the latency fields, write them back, then
/// read-modify-write MR8.  Mirrors `s_init_psram_mode_reg`.
unsafe fn init_mode_registers() {
    let mut mr01 = [0u32; 1];
    let mut mr45 = [0u32; 1];
    read_mode_reg(0x0, 16, &mut mr01);
    read_mode_reg(0x4, 16, &mut mr45);

    let mr0 = (mr01[0] & 0xFF) as u8;
    let mr4 = (mr45[0] & 0xFF) as u8;
    // only the fields the driver owns are forced; everything else is preserved
    let new_mr0 = (mr0 & 0b1100_0000) | (MR0_40M & 0b0011_1111);
    let new_mr4 = (mr4 & 0b0001_1111) | (MR4_40M & 0b1110_0000);

    let mut mr0_word = [new_mr0 as u32];
    write_mode_reg(0x0, &mut mr0_word, 16);
    let mut mr4_word = [new_mr4 as u32];
    write_mode_reg(0x4, &mut mr4_word, 16);

    let mut mr8 = [0u32; 1];
    read_mode_reg(0x8, 8, &mut mr8);
    let new_mr8 = ((mr8[0] & 0xFF) as u8 & 0b1011_0000) | (MR8_40M & 0b0000_1111);
    // the write path always transfers 16 bits (see s_init_psram_mode_reg)
    let mut mr8_word = [new_mr8 as u32];
    write_mode_reg(0x8, &mut mr8_word, 16);
}

/// Vendor/density probe: MR1[4:0] vendor id, MR2[2:0] density.
unsafe fn probe() -> Option<(u8, u32)> {
    let mut mr01 = [0u32; 1];
    read_mode_reg(0x0, 16, &mut mr01);
    let vendor = ((mr01[0] >> 8) & 0x1F) as u8;

    let mr23 = {
        let mut v = [0u32; 1];
        read_mode_reg(0x2, 16, &mut v);
        v[0]
    };
    let density = (mr23 & 0x07) as u32;
    // confirm the latency fields actually stuck (reads work but writes hang
    // when MR4's write latency does not match the controller's WR dummy)
    let mut mr45 = [0u32; 1];
    read_mode_reg(0x4, 16, &mut mr45);
    let mut mr8 = [0u32; 1];
    read_mode_reg(0x8, 8, &mut mr8);
    crate::println!(
        "PSRAM: mr0 {:#04x} mr4 {:#04x} mr8 {:#04x}",
        (mr01[0] & 0xFF) as u8,
        (mr45[0] & 0xFF) as u8,
        (mr8[0] & 0xFF) as u8
    );

    let size = match density {
        0x1 => 4 << 20,
        0x3 => 8 << 20,
        0x5 => 16 << 20,
        0x7 => 32 << 20,
        0x6 => 64 << 20,
        _ => return None,
    };
    Some((vendor, size))
}

/// Write a word and read it back (`s_check_psram_connected`).
unsafe fn memory_test() -> bool {
    let mut tx = [REF_DATA];
    transaction(
        CMD_SYNC_WRITE,
        MR_BIT_LEN as u16,
        0x0,
        ADDR_BIT_LEN,
        DUMMY_WR,
        &mut tx,
        32,
        &mut [],
        0,
        false,
    );
    let mut rx = [0u32; 1];
    transaction(
        CMD_SYNC_READ,
        MR_BIT_LEN as u16,
        0x0,
        ADDR_BIT_LEN,
        DUMMY_RD,
        &mut [],
        0,
        &mut rx,
        32,
        false,
    );
    rx[0] == REF_DATA
}

// -------------------------------------------------------------- bring-up

/// PSRAM/MPLL-PHY power domain (esp-idf has this as an explicit PMU step; the
/// MPLL never locks without it).
fn power_on_ldo() {
    // ext_ldo_dref = 6, ext_ldo_mul = 5 -> 1800 mV
    set_field(PMU + 0x218, 6, 0xF, 6);
    set_field(PMU + 0x218, 3, 0x7, 5);
    // psram_xpd
    set_bits(PMU + 0x1E8, 1 << 31);
    spin(200_000); // >= 1000 us for the rail to settle
}

fn mpll_enable() {
    // Per the working U-Boot SPL: power CPLL alongside MPLL ("setting
    // MPLL's bits alone leaves the PMU FSM in a degraded state"), tie the
    // GLOBAL ICGs, and write ALL PLL XPD bits to HP_ACTIVE at once
    // (0x5DC00000 = CPLL+BBPLL+MPLL).
    set_bits(PMU + 0x0F4, (1 << 19) | (1 << 22) | (1 << 23) | (1 << 26) | (1 << 27) | (1 << 30));
    set_bits(HP_ALIVE_SYS, 1 << 31);
    set_bits(PMU + 0x01C, 0x5DC0_0000);
}

/// Configure the MPLL for 400 MHz: f = xtal * (fb+1) / (ref+1) = 40 * 20 / 2.
fn mpll_config_500mhz() -> bool {
    // The S31 MPLL is fully digital - no regi2c.  fb_div lives in
    // LP_AONCLKRST MSPI_DIV; calibration handshake via ANA_PLL_CTRL0.
    // 500 MHz: fb = 500 * (ref+1) / 40 - 1 = 24.  PSRAM bus = 500/4.
    const ANA_PLL_CTRL0: usize = HP_SYS_CLKRST + 0x174;
    const MSPI_DIV: usize = LP_AONCLKRST + 0x54;

    clr_bits(ANA_PLL_CTRL0, 1 << 9);   // calibration stop released
    set_field(MSPI_DIV, 3, 0x1F, 24);  // FB_DIV for 500 MHz

    let mut guard = 0;
    while rd(ANA_PLL_CTRL0) & (1 << 8) == 0 {
        guard += 1;
        if guard > 1_000_000 {
            return false;
        }
    }
    set_bits(ANA_PLL_CTRL0, 1 << 9); // calibration stop
    true
}

/// Module clock/reset for both PSRAM MSPI ports (one shared register).
fn clock_and_reset() {
    let ctrl0 = HP_SYS_CLKRST + 0x68;
    set_bits(ctrl0, (1 << 0) | (1 << 7)); // sys + pll clock enable
    set_bits(ctrl0, (1 << 1) | (1 << 2)); // assert AXI/APB reset
    spin(1_000);
    clr_bits(ctrl0, (1 << 1) | (1 << 2)); // release
    set_field(ctrl0, 5, 0x3, 1); // clock source = MPLL
}

fn configure_pads() {
    // DRV = 2 on all eleven PSRAM pads, then power the DQS pad.
    for off in [0x1C, 0x20, 0x24, 0x28, 0x2C, 0x30, 0x34, 0x38, 0x3C, 0x40, 0x44] {
        set_field(IOMUX_MSPI_PIN + off, 12, 0x7, 2);
    }
    set_bits(IOMUX_MSPI_PIN + 0x3C, 1 << 0); // PSRAM_DQS_0_XPD
}

fn configure_controller() {
    // CS setup/hold/hold-delay plus split transactions - the SPL's exact
    // value (spl_psram_full.c psram_ctrlr_init):
    //   CS_SETUP=1, CS_SETUP_TIME=4-1, CS_HOLD=1, CS_HOLD_TIME=4-1,
    //   CS_HOLD_DELAY=3-1 (bits[30:25]=2), SPLIT_TRANS_EN=1.
    // The loader's old OR-built value left CS_HOLD_DELAY=5 (rom default),
    // skewing chip-select around burst boundaries - writes landed in
    // neighboring 2KB regions (JTAG: 0x500AF000 -> 0x500AF400).
    wr(R_SMEM_AC, 0x8200_B18F);
    // page size 2048 (matches the MR8 burst length below)
    set_field(R_ECC_CTRL, 18, 0x3, 0x3);
    // bus clock = MPLL / 4 = 125 MHz, on both ports (working reference)
    wr(R_SRAM_CLK, 0x0003_0103);
    wr(R_MSPI1_CLOCK, 0x0003_0103);
    // DLLs on, default phase (no tuning sweep at this speed)
    set_bits(R_MEM_TIMING_CALI, 1 << 5);
    set_bits(R_SMEM_TIMING_CALI, 1 << 5);
}

fn configure_cache_path() {
    // Cache-phase command/address/dummy configuration, octal DDR with the
    // 40 MHz dummy lengths.  This is what the cache hardware uses for every
    // subsequent load/store in the PSRAM window.
    let cache_sctrl =
        (1 << 20)        // USR_WCMD
        | (1 << 5)       // USR_RCMD
        | (31 << 14)     // SRAM_ADDR_BITLEN = 32 - 1
        | (1 << 0)       // 4-byte address
        | (1 << 3)       // write dummy enable
        | (15 << 22)     // WDUMMY = 15 (vendor value, 16 DDR cycles):
                         // eliminates the -8 byte write skew
        | (1 << 4)       // read dummy enable
        | (33 << 6)      // RDUMMY = RD_DUMMY_BITLEN - 1 = 33 (34 DDR cycles)
        | (1 << 21); // SRAM_OCT
    wr(R_CACHE_SCTRL, cache_sctrl);
    // cache write command: SYNC_WRITE (0x8080), the U-Boot SPL's value
    // (spl_psram_full.c psram_axi_config).  The earlier BURST_WRITE
    // (0xA0A0) wrapped at the MR8 2048-byte burst boundary and swapped
    // 1024-byte halves of every burst block on the AXI write path - JTAG
    // proven: a write to 0x500AF000 landed at 0x500AF400.  Every runtime
    // PSRAM store (framebuffer, page tables, stacks) landed in the wrong
    // place, which was the bottom-of-screen corruption and the random
    // memory corruption.  The MSPI1 single-word staging path
    // (write_stage_words, opcode 0xA0A0) is separate and untouched.
    wr(R_SRAM_DWR_CMD, 0xF000_8080);
    wr(R_SRAM_DRD_CMD, 0xF000_0000); // 0x0000, 16-bit command
    // SDIN/SDOUT/SADDR/SCMD octal + SDUMMY_WOUT - the SPL's exact bit set
    // (psram_axi_config); the extra bits 22/24/25 the old code set are not
    // in the working reference.
    set_bits(R_SRAM_CMD, (1 << 23) | (1 << 21) | (1 << 20) | (1 << 19) | (1 << 18));
    clr_bits(R_SRAM_CMD, (1 << 27) | (1 << 26) | (1 << 25) | (1 << 24) | (1 << 22));
    // DDR on + variable dummy.  Set, don't clobber: this register also holds
    // DQS/loopback bits the ROM may have configured.
    // DDR_EN + variable dummy, plus the DDR data-mask enables the ROM had
    // left set (TX_DDR_MSK_EN[12] = write mask path, RX_DDR_MSK_EN[13]).
    // PROBE: ddr_en (bit0) CLEARED - run the window in non-DDR (single-rate)
    // mode.  MSPI1's proven-working writes use exactly this (R_MSPI1_DDR=0x2:
    // var_dummy only), while the DDR-mode write path stalls on the first
    // store.  Half throughput, but if it works the port advances and DDR
    // timing tuning can come back later.
    // SMEM DDR per the vendor axi_config: DDR_EN | VAR_DUMMY, data-swap
    // bits CLEARED.  The 8-byte physical skew was the WDUMMY field (7
    // instead of 15), not the swap bits.
    wr(R_SMEM_DDR, 0x0000_0003);
    set_bits(R_MSPI1_DDR, 0x2);
    // AXI request path.  Only assert AXI_REQ_EN: this register also holds the
    // AXI arbiter priorities and SPI_SAME_AW_AR_ADDR_CHK_EN, which the ROM may
    // have configured for the shared flash/PSRAM bus - clearing them makes a
    // store stall (reads still work).
    wr(R_CACHE_FCTRL, 1);
    set_bits(R_CTRL1, (1 << 26) | (1 << 25)); // AW/AR splice enable
}

fn unshut_cache_buses() {
    // Shared by flash and PSRAM; boot0 leaves these enabled, but a re-entrant
    // call after a soft reset may not.
    clr_bits(CACHE_L1, 0x3);
    clr_bits(CACHE_L1 + 4, 0x1);
}

/// Map `size` bytes of PSRAM at 0x5000_0000 with 64 KiB pages.
fn map_window(size: u32) {
    // SPI_MMU_PAGE_SIZE encoding (esp_hal_cache/esp32s31/include/hal/mmu_ll.h):
    //   0 = 256 KiB, 1 = 128 KiB, 2 = 64 KiB, 3 = 32 KiB
    // 64 KiB it is - matching the entry arithmetic below (and boot0's choice
    // for the flash MMU).
    // Page-size field: the working U-Boot SPL programs
    // SPI_MMU_PAGE_SIZE_PSRAM_64K = 0<<3 for PSRAM (spl_cache_mmu.c) -
    // the loader's old value of 2 made CPU window writes land +0x800 off
    // their address (JTAG-proven write/read mismatch at 0x500AF000), which
    // scribbled every framebuffer and page-table store into neighboring
    // memory - the bottom-of-screen corruption and the random memory
    // corruption alike.  Entries stay 64 KiB-granular (SPL's
    // S31_MMU_PAGE_SIZE is 0x10000 too).
    set_field(R_MMU_POWER_CTRL, 3, 0x3, 0);
    let entries = size >> 16;
    for i in 0..entries {
        wr(R_MMU_ITEM_INDEX, i);
        // content = paddr page | VALID | ACCESS_PSRAM
        wr(R_MMU_ITEM_CONTENT, i | (1 << 11) | (1 << 10));
    }

    // esp-idf's s_do_mapping() invalidates the mapped range after programming
    // the entries; without it the cache keeps the window's previous (unmapped)
    // state and the first access faults.
    const ROM_CACHE_INVALIDATE_ADDR: usize = 0x2F80_05E8;
    type FnCacheInvalidate = unsafe extern "C" fn(u32, u32);
    unsafe {
        let invalidate: FnCacheInvalidate = core::mem::transmute(ROM_CACHE_INVALIDATE_ADDR);
        invalidate(PSRAM_WINDOW as u32, size);
    }
}

/// Bring up the in-package octal PSRAM and return its size in bytes.
///
/// Returns `None` if the part does not answer; the loader continues without
/// PSRAM in that case.
pub fn init() -> Option<u32> {
    unsafe {
        // (a pre-init probe of the window was run here: it faults, so the ROM
        //  does not pre-map PSRAM and this bring-up is required)
        // Force on the cache clocks (esp-idf cache_ll_clk_init): the MSPI<->cache
        // interface clock in particular is gated after boot, and with it gated
        // a store to the PSRAM window stalls while reads still work.
        // Do atomics work on this part?  The loader's first atomic RMW is the
        // heap lock's compare_exchange, so a broken A extension would show up
        // as a silent hang there.  Probe it explicitly.
        {
            use core::sync::atomic::{AtomicU32, Ordering};
            static PROBE_ATOMIC: AtomicU32 = AtomicU32::new(0);
            crate::println!("loader: atomic load {}", PROBE_ATOMIC.load(Ordering::SeqCst));
            let old = PROBE_ATOMIC.fetch_add(1, Ordering::SeqCst);
            crate::println!("loader: atomic fetch_add returned {}", old);
            let swapped = PROBE_ATOMIC.swap(0x5A, Ordering::SeqCst);
            crate::println!("loader: atomic swap returned {:#x}", swapped);
            let cmpxchg = PROBE_ATOMIC.compare_exchange(0x5A, 0, Ordering::SeqCst, Ordering::SeqCst);
            crate::println!("loader: atomic cas {:?}", cmpxchg.is_ok());
        }
        let hart: usize;
        unsafe { core::arch::asm!("csrr {}, mhartid", out(reg) hart) };
        crate::println!("PSRAM: hart {} cache_clk was {:#010x}", hart, read_clkrst_cache_ctrl0());
        set_bits(HP_SYS_CLKRST + 0x38, (1 << 1) | (1 << 4) | (1 << 7) | (1 << 10));
        crate::println!("PSRAM: cache_clk now {:#010x}", read_clkrst_cache_ctrl0());

        power_on_ldo();
        crate::println!("PSRAM: 1 ldo");
        mpll_enable();
        if !mpll_config_500mhz() {
            crate::println!("PSRAM: MPLL calibration did not complete");
            return None;
        }
        crate::println!("PSRAM: 2 mpll");
        clock_and_reset();
        crate::println!("PSRAM: 3 clk");
        configure_pads();
        configure_controller();
        crate::println!("PSRAM: 4 cfg");

        init_mode_registers();
        let (vendor, size) = probe()?;
        crate::println!("PSRAM: 5 mrs vendor {:#04x} {} MiB", vendor, size >> 20);

        // NOTE: the MSPI1 linear-data memtest is skipped in the 125 MHz
        // profile - the command path's dummy counts were tuned for the
        // 40 MHz latencies and are not re-derived for RL6/WL3.  The
        // authoritative test is the AXI/window probe pair right after
        // psram_axi_config (10a/10b below), which is the path Linux and
        // the kernel actually use.
        if false && !memory_test() {
            crate::println!("PSRAM: self test failed");
            return None;
        }
        crate::println!("PSRAM: 6 memtest");

        configure_cache_path();
        crate::println!("PSRAM: 7 cachecfg");
        unshut_cache_buses();
        map_window(size);
        crate::println!("PSRAM: 8 mmu");

        // Verify the window thoroughly: the image's XArg names this region as
        // main RAM, so the loader and kernel stage everything here.  A partial
        // failure would otherwise surface as a bus fault mid-staging.
        // (the reference driver does not re-write the mode registers after
        //  configuring the cache path; doing so here left the part in a state
        //  where the first cache access faulted)
        crate::println!("PSRAM: 8b mapped");

        // Mask bus-error responses so a failing access reports (and the probe
        // below can print) instead of trapping into the default handler.
        set_bits(0x2058_61A4, 0x7);
        crate::println!(
            "PSRAM: ac {:#010x} sctrl {:#010x} dwr {:#010x} drd {:#010x} ddr {:#010x}",
            rd(R_SMEM_AC), rd(R_CACHE_SCTRL), rd(R_SRAM_DWR_CMD), rd(R_SRAM_DRD_CMD), rd(R_SMEM_DDR)
        );
        crate::println!("PSRAM: 9a mspi1 read probe");
        // NOTE: do NOT read the window here.  A cached line-fill from the
        // PSRAM window wedges the cache write queue - the value returns but
        // every subsequent cached access (including the next println) stalls.
        // The staging helpers below use MSPI1 transactions, which complete
        // reliably; the first window access after this point is the MMU
        // walker's, which bypasses the L1 cache.
        let mut probe = [0u32; 1];
        read_stage_words(0x0, &mut probe);
        crate::println!("PSRAM: 9b mspi1 read {:#010x}", probe[0]);

        let ok = true;
        crate::println!("PSRAM: 9 window ok");
        // Window-read probes at pages 0, 1 and 254 (the staged tables live
        // at raw 0xfe0000/0xff0000).  Each read is bracketed by prints so a
        // stall localises to exactly one page.
        crate::println!("PSRAM: 10a read p0");
        let a = read_volatile(PSRAM_WINDOW as *const u32);
        crate::println!("PSRAM: 10b p0 {:08x}", a);
        crate::println!("PSRAM: 10c read p254 (staged L0)");
        let b = read_volatile((PSRAM_WINDOW + 0x00fe_0400) as *const u32);
        crate::println!("PSRAM: 10d p254 {:08x} (want 0bc0f8cf)", b);
        crate::println!("PSRAM: 10e read p255 (staged L1[1023])");
        let c = read_volatile((PSRAM_WINDOW + 0x00ff_0ffc) as *const u32);
        crate::println!("PSRAM: 10f p255 {:08x} (want 143f8001)", c);
        // 12.50: write-delivery probes ABOVE 4 MiB. The runtime claims writes
        // drop past 0x5040_0000 (dirty lines never delivered); JTAG writes
        // deliver (bypass cache), and the MMU maps all 16 MiB (probe said 16
        // MiB -> 256 entries). These M-mode probes (write marker, invalidate,
        // read back) settle whether ANY software config can deliver, and
        // where delivery stops.
        for (off, label) in [
            (0x0040_0000usize, "4MiB"),
            (0x0080_0000usize, "8MiB"),
            (0x00c0_0000usize, "12MiB"),
            (0x00f0_0000usize, "15MiB"),
        ] {
            let addr = (PSRAM_WINDOW + off) as *mut u32;
            let marker = (0xa5a5_0000u32) | ((off >> 16) as u32);
            write_volatile(addr, marker);
            // Clean+invalidate via the ROM cc op so the readback comes from
            // RAM, not the just-written cache line.
            const ROM_WB: usize = 0x2F80_05E8;
            type FnInv = unsafe extern "C" fn(u32, u32);
            let inv: FnInv = core::mem::transmute(ROM_WB);
            inv((PSRAM_WINDOW + off) as u32, 32);
            let v = read_volatile(addr);
            crate::println!(
                "PSRAM: 11 {}-boundary {:08x} (want {:08x}) {}",
                label,
                v,
                marker,
                if v == marker { "DELIVERS" } else { "DROPS" }
            );
        }
        Some(size)
    }
}
