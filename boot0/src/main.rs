// SPDX-FileCopyrightText: 2026 Sean Cross <sean@xobs.io>
// SPDX-License-Identifier: Apache-2.0
//
//! ESP32-S31 (Korvo-1) second-stage boot stub.
//!
//! The in-package ROM bootloader loads this image from flash offset 0x2000
//! into IRAM and jumps to the entrypoint. All this stub does is:
//!
//!   1. Program the FLASH-MSPI MMU (64 KiB pages) so the flash XIP window
//!      0x4000_0000+ covers the loader and signed Xous image, and
//!   2. Un-shut the L1 cache buses for core 0, then
//!   3. Jump to the loader entrypoint at 0x4002_0000.
//!
//! Everything here is derived from Espressif's esp-idf esp32s31 HAL
//! (cache_ll.h / mmu_ll.h / spi_mem_c_reg.h / cache_reg.h):
//!
//!   * FLASH MMU registers live on the FLASH_SPI0 controller:
//!       0x2050_037c  SPI_MEM_C_MMU_ITEM_CONTENT_REG
//!       0x2050_0380  SPI_MEM_C_MMU_ITEM_INDEX_REG
//!       0x2050_0384  SPI_MEM_C_MMU_POWER_CTRL_REG, SPI_MMU_PAGE_SIZE [4:3]
//!                    (0=256K, 1=128K, 2=64K, 3=32K)
//!   * MMU entry content = (flash_offset >> 16) | SOC_MMU_FLASH_VALID(1<<12)
//!     (SOC_MMU_ACCESS_FLASH = 0). Entry N covers vaddr 0x4000_0000 + N*64K.
//!   * Cache bus gates:
//!       0x2C00_0000  CACHE_L1_ICACHE_CTRL_REG  (clear bit0 = un-shut IBUS0)
//!       0x2C00_0004  CACHE_L1_DCACHE_CTRL_REG  (clear bit0 = un-shut DBUS0)
//!
//! Watchdogs are left to the loader's early_init (see
//! loader/src/platform/esp32s31.rs); the time from ROM handoff to loader
//! entry is microseconds.

#![no_std]
#![no_main]

use core::arch::global_asm;

global_asm!(
    r#"
    .section .text.boot0, "ax"
    .globl _start
_start:
    # --- 1. FLASH MMU page size = 64 KiB -------------------------------
    li      t0, 0x20500384              # SPI_MEM_C_MMU_POWER_CTRL_REG
    lw      t1, 0(t0)
    andi    t1, t1, -25                 # clear bits [4:3] (0xFFFFFFE7)
    ori     t1, t1, 16                  # page size code 2 (64 KiB) << 3
    sw      t1, 0(t0)

    # --- 2. Map flash into the XIP window ------------------------------
    # Entry N: vaddr 0x4000_0000 + N*64 KiB -> flash offset N*64 KiB.
    # Entries 2..95 cover 0x4002_0000..0x405E_FFFF (flash 0x20000..0x5E0000,
    # ~5.75 MiB) - the loader plus generous xous.img headroom.
    li      t0, 0x20500380              # SPI_MEM_C_MMU_ITEM_INDEX_REG
    li      t2, 0x2050037c              # SPI_MEM_C_MMU_ITEM_CONTENT_REG
    li      t3, 2                       # first entry
    li      t4, 96                      # one past last entry
    li      t6, 0x1000                  # SOC_MMU_FLASH_VALID (bit 12)
1:
    sw      t3, 0(t0)
    or      t5, t3, t6                  # entry id (=offset>>16) | VALID
    sw      t5, 0(t2)
    addi    t3, t3, 1
    blt     t3, t4, 1b

    # --- 3. Un-shut the L1 cache buses for this core -------------------
    li      t0, 0x2C000000              # CACHE_L1_ICACHE_CTRL_REG
    lw      t1, 0(t0)
    andi    t1, t1, -2                  # clear SHUT_IBUS0
    sw      t1, 0(t0)
    li      t0, 0x2C000004              # CACHE_L1_DCACHE_CTRL_REG
    lw      t1, 0(t0)
    andi    t1, t1, -2                  # clear SHUT_DBUS0
    sw      t1, 0(t0)

    fence.i
    # --- 4. Jump to the loader, linked at its flash-XIP VMA ------------
    li      t0, 0x40020000
    jr      t0
"#
);

use core::panic::PanicInfo;
#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    loop {}
}
