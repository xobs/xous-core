MEMORY
{
  /* IRAM slot for the stub. Chosen just below the XPRIV mailbox (0x2F06A000)
   * and below the ROM bootloader's own footprint (ESP-IDF's second-stage
   * loader starts at 0x2F06CFB0). The ROM copies this image out of the
   * 0x2000 flash boot image into IRAM before jumping to the entrypoint. */
  IRAM : ORIGIN = 0x2F069000, LENGTH = 4k
}

SECTIONS
{
  .text : { *(.text.boot0) *(.text*) } > IRAM
  .data : { *(.data*) *(.rodata*) *(.srodata*) } > IRAM
  .bss : { *(.bss*) *(.sbss*) } > IRAM
}
