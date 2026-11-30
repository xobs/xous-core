pub const BACKUP_ARGS_ADDR: usize = crate::platform::RAM_BASE + crate::platform::RAM_SIZE - 0x2000;

pub const USER_STACK_TOP: usize = 0x8000_0000;
pub const USER_STACK_PADDING: usize = 16;
pub const PAGE_TABLE_OFFSET: usize = 0xff40_0000;
pub const PAGE_TABLE_ROOT_OFFSET: usize = 0xff80_0000;
#[cfg(feature = "fpu_enabled")]
pub const CONTEXT_OFFSET: usize = 0xff80_5000;
#[cfg(not(feature = "fpu_enabled"))]
pub const CONTEXT_OFFSET: usize = 0xff80_1000;
pub const USER_AREA_END: usize = 0xff00_0000;

// All of the kernel structures must live within Megapage 1023,
// and therefore are limited to 4 MB.
pub const EXCEPTION_STACK_TOP: usize = 0xffff_0000;
// Kernel entry stack top: was 0x5032_0000, which sits inside .rodata
// (0x5031b324-0x50320658) of the identity-linked kernel and gets smashed
// by every stack frame.  Now in the free gap between .bss (0x5032a524)
// and the argument staging area (KERNEL_ARGUMENT_OFFSET 0x50340000):
// the one-page stack occupies 0x5033e000-0x5033f000, ~52 KB above .bss.
pub const KERNEL_STACK_TOP: usize = 0x5033_f000;
pub const KERNEL_LOAD_OFFSET: usize = 0xffd0_0000;
pub const KERNEL_STACK_PAGE_COUNT: usize = 1;
/// Where the kernel's argument structures are visible in BARE mode.
/// Must equal the physical staging address the loader memcpy's them to
/// (phase2 krn_struct_pa, esp32s31): with satp=0 the kernel reads
/// arg_offset directly as a PA, and the old 0x50312000 value landed inside
/// the identity-linked kernel .text - the kernel parsed its own code bytes
/// as boot arguments (garbage sram layout -> wild jumps).  0x50340000 sits
/// above .bss (0x5032a524) and below the structures' own extent cap
/// (0x50340000 + 0xD000), in the zone the init_size accounting excludes
/// from the kernel image.
pub const KERNEL_ARGUMENT_OFFSET: usize = 0x5034_0000;
/// High VA where the args/RPT/XPT block is mapped in the kernel superpage
/// (root[1023]) for the kernel's TRANSLATED reads (satp is never 0 in
/// S-mode, so there's no bare-mode kernel read).  Distinct from
/// KERNEL_ARGUMENT_OFFSET, which is the PHYSICAL staging address the
/// bare-mode M-mode loader memcpy's to / RPT-marks through.
pub const KERNEL_ARGUMENT_VA: usize = 0xffc0_0000;
