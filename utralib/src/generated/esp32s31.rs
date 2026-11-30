
#![cfg_attr(rustfmt, rustfmt_skip)] // don't format generated files
#![allow(dead_code)]
use core::convert::TryInto;
#[cfg(feature="std")]
use core::sync::atomic::AtomicPtr;
#[cfg(feature="std")]
use std::sync::Arc;

#[derive(Debug, Copy, Clone)]
pub struct Register {
    /// Offset of this register within this CSR
    offset: usize,
    /// Mask of SVD-specified bits for the register
    mask: usize,
}
impl Register {
    pub const fn new(offset: usize, mask: usize) -> Register {
        Register { offset, mask }
    }
    pub const fn offset(&self) -> usize { self.offset }
    pub const fn mask(&self) -> usize { self.mask }
}
#[derive(Debug, Copy, Clone)]
pub struct Field {
    /// A bitmask we use to AND to the value, unshifted.
    /// E.g. for a width of `3` bits, this mask would be 0b111.
    mask: usize,
    /// Offset of the first bit in this field
    offset: usize,
    /// A copy of the register address that this field
    /// is a member of. Ideally this is optimized out by the
    /// compiler.
    register: Register,
}
impl Field {
    /// Define a new CSR field with the given width at a specified
    /// offset from the start of the register.
    pub const fn new(width: usize, offset: usize, register: Register) -> Field {
        let mask = if width < 32 { (1 << width) - 1 } else {0xFFFF_FFFF};
        Field {
            mask,
            offset,
            register,
        }
    }
    pub const fn offset(&self) -> usize { self.offset }
    pub const fn mask(&self) -> usize { self.mask }
    pub const fn register(&self) -> Register { self.register }
}
#[derive(Debug, Copy, Clone)]
pub struct CSR<T> {
    base: *mut T,
}
impl<T> CSR<T>
where
    T: core::convert::TryFrom<usize> + core::convert::TryInto<usize> + core::default::Default,
{
    pub fn new(base: *mut T) -> Self {
        CSR { base }
    }
    /// Retrieve the raw pointer used as the base of the CSR. This is unsafe because the copied
    /// value can be used to do all kinds of awful shared mutable operations (like creating
    /// another CSR accessor owned by another thread). However, sometimes this is unavoidable
    /// because hardware is in fact shared mutable state.
    pub unsafe fn base(&self) -> *mut T {
        self.base
    }
    /// Read the contents of this register
    pub fn r(&self, reg: Register) -> T {
        // prevent re-ordering
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);

        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base) };
        unsafe { usize_base.add(reg.offset).read_volatile() }
            .try_into()
            .unwrap_or_default()
    }
    /// Read a field from this CSR
    pub fn rf(&self, field: Field) -> T {
        // prevent re-ordering
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);

        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base) };
        ((unsafe { usize_base.add(field.register.offset).read_volatile() } >> field.offset)
            & field.mask)
            .try_into()
            .unwrap_or_default()
    }
    /// Read-modify-write a given field in this CSR
    pub fn rmwf(&mut self, field: Field, value: T) {
        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base) };
        let value_as_usize: usize = value.try_into().unwrap_or_default() << field.offset;
        let previous =
            unsafe { usize_base.add(field.register.offset).read_volatile() } & !(field.mask << field.offset);
        unsafe {
            usize_base
                .add(field.register.offset)
                .write_volatile(previous | value_as_usize)
        };
        // prevent re-ordering
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
    /// Write a given field without reading it first
    pub fn wfo(&mut self, field: Field, value: T) {
        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base) };
        let value_as_usize: usize = (value.try_into().unwrap_or_default() & field.mask) << field.offset;
        unsafe {
            usize_base
                .add(field.register.offset)
                .write_volatile(value_as_usize)
        };
        // Ensure the compiler doesn't re-order the write.
        // We use `SeqCst`, because `Acquire` only prevents later accesses from being reordered before
        // *reads*, but this method only *writes* to the locations.
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
    /// Write the entire contents of a register without reading it first
    pub fn wo(&mut self, reg: Register, value: T) {
        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base) };
        let value_as_usize: usize = value.try_into().unwrap_or_default();
        unsafe { usize_base.add(reg.offset).write_volatile(value_as_usize) };
        // Ensure the compiler doesn't re-order the write.
        // We use `SeqCst`, because `Acquire` only prevents later accesses from being reordered before
        // *reads*, but this method only *writes* to the locations.
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
    /// Zero a field from a provided value
    pub fn zf(&self, field: Field, value: T) -> T {
        let value_as_usize: usize = value.try_into().unwrap_or_default();
        (value_as_usize & !(field.mask << field.offset))
            .try_into()
            .unwrap_or_default()
    }
    /// Shift & mask a value to its final field position
    pub fn ms(&self, field: Field, value: T) -> T {
        let value_as_usize: usize = value.try_into().unwrap_or_default();
        ((value_as_usize & field.mask) << field.offset)
            .try_into()
            .unwrap_or_default()
    }
}

#[derive(Debug)]
#[cfg(feature="std")]
pub struct AtomicCsr<T> {
    base: Arc::<AtomicPtr<T>>,
}
#[cfg(feature="std")]
impl<T> AtomicCsr<T>
where
    T: core::convert::TryFrom<usize> + core::convert::TryInto<usize> + core::default::Default,
{
    /// AtomicCsr wraps the CSR in an Arc + AtomicPtr, so that write operations don't require
    /// a mutable reference. This allows us to stick CSR accesses into APIs that require
    /// non-mutable references to hardware state (such as certain "standardized" USB APIs).
    /// Hiding the fact that you're tweaking hardware registers behind Arc/AtomicPtr seems a little
    /// scary, but, it does make for nicer Rust semantics.
    pub fn new(base: *mut T) -> Self {
        AtomicCsr {
            base: Arc::new(AtomicPtr::new(base))
        }
    }
    pub unsafe fn base(&self) -> *mut T {
        self.base.load(core::sync::atomic::Ordering::SeqCst) as *mut T
    }
    pub fn clone(&self) -> Self {
        AtomicCsr {
            base: self.base.clone()
        }
    }
    /// Read the contents of this register
    pub fn r(&self, reg: Register) -> T {
        // prevent re-ordering
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);

        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base.load(core::sync::atomic::Ordering::SeqCst)) };
        unsafe { usize_base.add(reg.offset).read_volatile() }
            .try_into()
            .unwrap_or_default()
    }
    /// Read a field from this CSR
    pub fn rf(&self, field: Field) -> T {
        // prevent re-ordering
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);

        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base.load(core::sync::atomic::Ordering::SeqCst)) };
        ((unsafe { usize_base.add(field.register.offset).read_volatile() } >> field.offset)
            & field.mask)
            .try_into()
            .unwrap_or_default()
    }
    /// Read-modify-write a given field in this CSR
    pub fn rmwf(&self, field: Field, value: T) {
        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base.load(core::sync::atomic::Ordering::SeqCst)) };
        let value_as_usize: usize = value.try_into().unwrap_or_default() << field.offset;
        let previous =
            unsafe { usize_base.add(field.register.offset).read_volatile() } & !(field.mask << field.offset);
        unsafe {
            usize_base
                .add(field.register.offset)
                .write_volatile(previous | value_as_usize)
        };
        // prevent re-ordering
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
    /// Write a given field without reading it first
    pub fn wfo(&self, field: Field, value: T) {
        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base.load(core::sync::atomic::Ordering::SeqCst)) };
        let value_as_usize: usize = (value.try_into().unwrap_or_default() & field.mask) << field.offset;
        unsafe {
            usize_base
                .add(field.register.offset)
                .write_volatile(value_as_usize)
        };
        // Ensure the compiler doesn't re-order the write.
        // We use `SeqCst`, because `Acquire` only prevents later accesses from being reordered before
        // *reads*, but this method only *writes* to the locations.
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
    /// Write the entire contents of a register without reading it first
    pub fn wo(&self, reg: Register, value: T) {
        let usize_base: *mut usize = unsafe { core::mem::transmute(self.base.load(core::sync::atomic::Ordering::SeqCst)) };
        let value_as_usize: usize = value.try_into().unwrap_or_default();
        unsafe { usize_base.add(reg.offset).write_volatile(value_as_usize) };
        // Ensure the compiler doesn't re-order the write.
        // We use `SeqCst`, because `Acquire` only prevents later accesses from being reordered before
        // *reads*, but this method only *writes* to the locations.
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
    /// Zero a field from a provided value
    pub fn zf(&self, field: Field, value: T) -> T {
        let value_as_usize: usize = value.try_into().unwrap_or_default();
        (value_as_usize & !(field.mask << field.offset))
            .try_into()
            .unwrap_or_default()
    }
    /// Shift & mask a value to its final field position
    pub fn ms(&self, field: Field, value: T) -> T {
        let value_as_usize: usize = value.try_into().unwrap_or_default();
        ((value_as_usize & field.mask) << field.offset)
            .try_into()
            .unwrap_or_default()
    }
}
// Physical base addresses of memory regions
pub const HW_SRAM_MEM:     usize = 0x2f000000;
pub const HW_SRAM_MEM_LEN: usize = 393216;
pub const HW_FLASH_MEM:     usize = 0x40000000;
pub const HW_FLASH_MEM_LEN: usize = 16777216;
pub const HW_EXTRAM_MEM:     usize = 0x50000000;
pub const HW_EXTRAM_MEM_LEN: usize = 16777216;

// Physical base addresses of registers
pub const HW_UART0_BASE :   usize = 0x2038a000;
pub const HW_SYSTIMER_BASE :   usize = 0x20399000;
pub const HW_CLIC_BASE :   usize = 0x10800000;
pub const HW_INTRMATRIX_BASE :   usize = 0x20585000;
pub const HW_HP_SYS_CLKRST_BASE :   usize = 0x20587000;
pub const HW_XPRIV_BASE :   usize = 0x2f060000;
pub const HW_LCD_CAM_BASE :   usize = 0x20396000;


pub mod utra {

    pub mod uart0 {
        pub const UART0_NUMREGS: usize = 2;

        pub const FIFO: crate::Register = crate::Register::new(0, 0xff);
        pub const FIFO_RXFIFO_RD_BYTE: crate::Field = crate::Field::new(8, 0, FIFO);
        pub const FIFO_TXFIFO_WR_BYTE: crate::Field = crate::Field::new(8, 0, FIFO);

        pub const STATUS: crate::Register = crate::Register::new(7, 0xff03ff);
        pub const STATUS_RXFIFO_CNT: crate::Field = crate::Field::new(10, 0, STATUS);
        pub const STATUS_TXFIFO_CNT: crate::Field = crate::Field::new(8, 16, STATUS);

        pub const HW_UART0_BASE: usize = 0x2038a000;
    }

    pub mod systimer {
        pub const SYSTIMER_NUMREGS: usize = 13;

        pub const CONF: crate::Register = crate::Register::new(0, 0xc1000000);
        pub const CONF_TARGET0_WORK_EN: crate::Field = crate::Field::new(1, 24, CONF);
        pub const CONF_UNIT0_WORK_EN: crate::Field = crate::Field::new(1, 30, CONF);
        pub const CONF_CLK_EN: crate::Field = crate::Field::new(1, 31, CONF);

        pub const UNIT0_OP: crate::Register = crate::Register::new(1, 0x60000000);
        pub const UNIT0_OP_VALUE_VALID: crate::Field = crate::Field::new(1, 29, UNIT0_OP);
        pub const UNIT0_OP_UPDATE: crate::Field = crate::Field::new(1, 30, UNIT0_OP);

        pub const UNIT0_LOAD_HI: crate::Register = crate::Register::new(3, 0xfffff);
        pub const UNIT0_LOAD_HI_LOAD_HI: crate::Field = crate::Field::new(20, 0, UNIT0_LOAD_HI);

        pub const UNIT0_LOAD_LO: crate::Register = crate::Register::new(4, 0xffffffff);
        pub const UNIT0_LOAD_LO_LOAD_LO: crate::Field = crate::Field::new(32, 0, UNIT0_LOAD_LO);

        pub const UNIT0_VALUE_HI: crate::Register = crate::Register::new(16, 0xfffff);
        pub const UNIT0_VALUE_HI_VALUE_HI: crate::Field = crate::Field::new(20, 0, UNIT0_VALUE_HI);

        pub const UNIT0_VALUE_LO: crate::Register = crate::Register::new(17, 0xffffffff);
        pub const UNIT0_VALUE_LO_VALUE_LO: crate::Field = crate::Field::new(32, 0, UNIT0_VALUE_LO);

        pub const TARGET0_HI: crate::Register = crate::Register::new(7, 0xfffff);
        pub const TARGET0_HI_TARGET_HI: crate::Field = crate::Field::new(20, 0, TARGET0_HI);

        pub const TARGET0_LO: crate::Register = crate::Register::new(8, 0xffffffff);
        pub const TARGET0_LO_TARGET_LO: crate::Field = crate::Field::new(32, 0, TARGET0_LO);

        pub const TARGET0_CONF: crate::Register = crate::Register::new(13, 0xc3ffffff);
        pub const TARGET0_CONF_PERIOD: crate::Field = crate::Field::new(26, 0, TARGET0_CONF);
        pub const TARGET0_CONF_PERIOD_MODE: crate::Field = crate::Field::new(1, 30, TARGET0_CONF);
        pub const TARGET0_CONF_TIMER_UNIT_SEL: crate::Field = crate::Field::new(1, 31, TARGET0_CONF);

        pub const COMP0_LOAD: crate::Register = crate::Register::new(20, 0x1);
        pub const COMP0_LOAD_LOAD: crate::Field = crate::Field::new(1, 0, COMP0_LOAD);

        pub const INT_ENA: crate::Register = crate::Register::new(25, 0x7);
        pub const INT_ENA_TARGET0: crate::Field = crate::Field::new(1, 0, INT_ENA);
        pub const INT_ENA_TARGET1: crate::Field = crate::Field::new(1, 1, INT_ENA);
        pub const INT_ENA_TARGET2: crate::Field = crate::Field::new(1, 2, INT_ENA);

        pub const INT_CLR: crate::Register = crate::Register::new(27, 0x7);
        pub const INT_CLR_TARGET0: crate::Field = crate::Field::new(1, 0, INT_CLR);
        pub const INT_CLR_TARGET1: crate::Field = crate::Field::new(1, 1, INT_CLR);
        pub const INT_CLR_TARGET2: crate::Field = crate::Field::new(1, 2, INT_CLR);

        pub const INT_ST: crate::Register = crate::Register::new(28, 0x7);
        pub const INT_ST_TARGET0: crate::Field = crate::Field::new(1, 0, INT_ST);
        pub const INT_ST_TARGET1: crate::Field = crate::Field::new(1, 1, INT_ST);
        pub const INT_ST_TARGET2: crate::Field = crate::Field::new(1, 2, INT_ST);

        pub const HW_SYSTIMER_BASE: usize = 0x20399000;
    }

    pub mod clic {
        pub const CLIC_NUMREGS: usize = 7;

        pub const INT_CONFIG: crate::Register = crate::Register::new(0, 0x7f);
        pub const INT_CONFIG_NMBITS: crate::Field = crate::Field::new(2, 5, INT_CONFIG);
        pub const INT_CONFIG_MNLBITS: crate::Field = crate::Field::new(4, 1, INT_CONFIG);
        pub const INT_CONFIG_NVBITS: crate::Field = crate::Field::new(1, 0, INT_CONFIG);

        pub const INT_INFO: crate::Register = crate::Register::new(1, 0x1fff);
        pub const INT_INFO_NUM_INT: crate::Field = crate::Field::new(13, 0, INT_INFO);

        pub const INT_THRESH: crate::Register = crate::Register::new(2, 0xff000000);
        pub const INT_THRESH_THRESH: crate::Field = crate::Field::new(8, 24, INT_THRESH);

        pub const INT_CTRL0: crate::Register = crate::Register::new(1024, 0xffc70101);
        pub const INT_CTRL0_CTL: crate::Field = crate::Field::new(8, 24, INT_CTRL0);
        pub const INT_CTRL0_ATTR_MODE: crate::Field = crate::Field::new(2, 22, INT_CTRL0);
        pub const INT_CTRL0_TRIG: crate::Field = crate::Field::new(2, 17, INT_CTRL0);
        pub const INT_CTRL0_SHV: crate::Field = crate::Field::new(1, 16, INT_CTRL0);
        pub const INT_CTRL0_IE: crate::Field = crate::Field::new(1, 8, INT_CTRL0);
        pub const INT_CTRL0_IP: crate::Field = crate::Field::new(1, 0, INT_CTRL0);

        pub const INT_CTRL1: crate::Register = crate::Register::new(1025, 0xff000101);
        pub const INT_CTRL1_CTL: crate::Field = crate::Field::new(8, 24, INT_CTRL1);
        pub const INT_CTRL1_IE: crate::Field = crate::Field::new(1, 8, INT_CTRL1);
        pub const INT_CTRL1_IP: crate::Field = crate::Field::new(1, 0, INT_CTRL1);

        pub const INT_CTRL2: crate::Register = crate::Register::new(1026, 0xff000101);
        pub const INT_CTRL2_CTL: crate::Field = crate::Field::new(8, 24, INT_CTRL2);
        pub const INT_CTRL2_IE: crate::Field = crate::Field::new(1, 8, INT_CTRL2);
        pub const INT_CTRL2_IP: crate::Field = crate::Field::new(1, 0, INT_CTRL2);

        pub const INT_CTRL3: crate::Register = crate::Register::new(1027, 0xff000101);
        pub const INT_CTRL3_CTL: crate::Field = crate::Field::new(8, 24, INT_CTRL3);
        pub const INT_CTRL3_IE: crate::Field = crate::Field::new(1, 8, INT_CTRL3);
        pub const INT_CTRL3_IP: crate::Field = crate::Field::new(1, 0, INT_CTRL3);

        pub const HW_CLIC_BASE: usize = 0x10800000;
    }

    pub mod intrmatrix {
        pub const INTRMATRIX_NUMREGS: usize = 3;

        pub const UART0_MAP: crate::Register = crate::Register::new(9, 0x3f);
        pub const UART0_MAP_MAP: crate::Field = crate::Field::new(6, 0, UART0_MAP);

        pub const SYSTIMER_TARGET0_MAP: crate::Register = crate::Register::new(33, 0x3f);
        pub const SYSTIMER_TARGET0_MAP_MAP: crate::Field = crate::Field::new(6, 0, SYSTIMER_TARGET0_MAP);

        pub const SYSTIMER_TARGET2_MAP: crate::Register = crate::Register::new(35, 0x3f);
        pub const SYSTIMER_TARGET2_MAP_MAP: crate::Field = crate::Field::new(6, 0, SYSTIMER_TARGET2_MAP);

        pub const HW_INTRMATRIX_BASE: usize = 0x20585000;
    }

    pub mod hp_sys_clkrst {
        pub const HP_SYS_CLKRST_NUMREGS: usize = 1;

        pub const SYSTIMER_CTRL0: crate::Register = crate::Register::new(72, 0x1f);
        pub const SYSTIMER_CTRL0_APB_CLK_EN: crate::Field = crate::Field::new(1, 0, SYSTIMER_CTRL0);
        pub const SYSTIMER_CTRL0_RST_EN: crate::Field = crate::Field::new(1, 1, SYSTIMER_CTRL0);
        pub const SYSTIMER_CTRL0_FORCE_NORST: crate::Field = crate::Field::new(1, 2, SYSTIMER_CTRL0);
        pub const SYSTIMER_CTRL0_CLK_SRC_SEL: crate::Field = crate::Field::new(1, 3, SYSTIMER_CTRL0);
        pub const SYSTIMER_CTRL0_CLK_EN: crate::Field = crate::Field::new(1, 4, SYSTIMER_CTRL0);

        pub const HW_HP_SYS_CLKRST_BASE: usize = 0x20587000;
    }

    pub mod xpriv {
        pub const XPRIV_NUMREGS: usize = 3;

        pub const MASK: crate::Register = crate::Register::new(0, 0xffffffff);
        pub const MASK_MASK: crate::Field = crate::Field::new(32, 0, MASK);

        pub const PENDING: crate::Register = crate::Register::new(1, 0xffffffff);
        pub const PENDING_PENDING: crate::Field = crate::Field::new(32, 0, PENDING);

        pub const MSTACK: crate::Register = crate::Register::new(256, 0xffffffff);
        pub const MSTACK_RESERVED: crate::Field = crate::Field::new(32, 0, MSTACK);

        pub const HW_XPRIV_BASE: usize = 0x2f060000;
    }

    pub mod lcd_cam {
        pub const LCD_CAM_NUMREGS: usize = 19;

        pub const CLOCK: crate::Register = crate::Register::new(0, 0x7fffffff);
        pub const CLOCK_CLKCNT_N: crate::Field = crate::Field::new(6, 0, CLOCK);
        pub const CLOCK_CLK_EQU_SYSCLK: crate::Field = crate::Field::new(1, 6, CLOCK);
        pub const CLOCK_CK_IDLE_EDGE: crate::Field = crate::Field::new(1, 7, CLOCK);
        pub const CLOCK_CK_OUT_EDGE: crate::Field = crate::Field::new(1, 8, CLOCK);
        pub const CLOCK_CLKM_DIV_NUM: crate::Field = crate::Field::new(8, 9, CLOCK);
        pub const CLOCK_CLKM_DIV_B: crate::Field = crate::Field::new(6, 17, CLOCK);
        pub const CLOCK_CLKM_DIV_A: crate::Field = crate::Field::new(6, 23, CLOCK);
        pub const CLOCK_CLK_SEL: crate::Field = crate::Field::new(2, 29, CLOCK);

        pub const RGB_YUV: crate::Register = crate::Register::new(4, 0xffffffe0);
        pub const RGB_YUV_CONV_HOR_PIXEL_NUM: crate::Field = crate::Field::new(11, 5, RGB_YUV);
        pub const RGB_YUV_CONV_MEM_CLK_EN: crate::Field = crate::Field::new(1, 16, RGB_YUV);
        pub const RGB_YUV_CONV_8BITS_DATA_INV: crate::Field = crate::Field::new(1, 17, RGB_YUV);
        pub const RGB_YUV_CONV_TXTORX: crate::Field = crate::Field::new(1, 18, RGB_YUV);
        pub const RGB_YUV_CONV_RGB_MODE: crate::Field = crate::Field::new(1, 19, RGB_YUV);
        pub const RGB_YUV_CONV_RGB2RGB_MODE: crate::Field = crate::Field::new(2, 20, RGB_YUV);
        pub const RGB_YUV_CONV_YUV2YUV_MODE: crate::Field = crate::Field::new(2, 22, RGB_YUV);
        pub const RGB_YUV_CONV_YUV_MODE: crate::Field = crate::Field::new(2, 24, RGB_YUV);
        pub const RGB_YUV_CONV_PROTOCOL_MODE: crate::Field = crate::Field::new(1, 26, RGB_YUV);
        pub const RGB_YUV_CONV_DATA_OUT_MODE: crate::Field = crate::Field::new(1, 27, RGB_YUV);
        pub const RGB_YUV_CONV_DATA_IN_MODE: crate::Field = crate::Field::new(1, 28, RGB_YUV);
        pub const RGB_YUV_CONV_MODE_8BITS_ON: crate::Field = crate::Field::new(1, 29, RGB_YUV);
        pub const RGB_YUV_CONV_TRANS_MODE: crate::Field = crate::Field::new(1, 30, RGB_YUV);
        pub const RGB_YUV_CONV_ENABLE: crate::Field = crate::Field::new(1, 31, RGB_YUV);

        pub const USER: crate::Register = crate::Register::new(5, 0xffffffff);
        pub const USER_DOUT_CYCLELEN: crate::Field = crate::Field::new(13, 0, USER);
        pub const USER_ALWAYS_OUT_EN: crate::Field = crate::Field::new(1, 13, USER);
        pub const USER_DOUT_BYTE_SWIZZLE_MODE: crate::Field = crate::Field::new(3, 14, USER);
        pub const USER_DOUT_BYTE_SWIZZLE_ENABLE: crate::Field = crate::Field::new(1, 17, USER);
        pub const USER_DOUT_BIT_ORDER: crate::Field = crate::Field::new(1, 18, USER);
        pub const USER_BYTE_MODE: crate::Field = crate::Field::new(2, 19, USER);
        pub const USER_UPDATE_REG: crate::Field = crate::Field::new(1, 21, USER);
        pub const USER_BIT_ORDER: crate::Field = crate::Field::new(1, 22, USER);
        pub const USER_BYTE_ORDER: crate::Field = crate::Field::new(1, 23, USER);
        pub const USER_DOUT: crate::Field = crate::Field::new(1, 24, USER);
        pub const USER_DUMMY: crate::Field = crate::Field::new(1, 25, USER);
        pub const USER_CMD: crate::Field = crate::Field::new(1, 26, USER);
        pub const USER_START: crate::Field = crate::Field::new(1, 27, USER);
        pub const USER_RESET: crate::Field = crate::Field::new(1, 28, USER);
        pub const USER_DUMMY_CYCLELEN: crate::Field = crate::Field::new(2, 29, USER);
        pub const USER_CMD_2_CYCLE_EN: crate::Field = crate::Field::new(1, 31, USER);

        pub const MISC: crate::Register = crate::Register::new(6, 0xfffffff8);
        pub const MISC_RGB_MODE_EN: crate::Field = crate::Field::new(1, 3, MISC);
        pub const MISC_WIRE_MODE: crate::Field = crate::Field::new(2, 4, MISC);
        pub const MISC_VFK_CYCLELEN: crate::Field = crate::Field::new(6, 6, MISC);
        pub const MISC_VBK_CYCLELEN: crate::Field = crate::Field::new(13, 12, MISC);
        pub const MISC_NEXT_FRAME_EN: crate::Field = crate::Field::new(1, 25, MISC);
        pub const MISC_BK_EN: crate::Field = crate::Field::new(1, 26, MISC);
        pub const MISC_AFIFO_RESET: crate::Field = crate::Field::new(1, 27, MISC);
        pub const MISC_CD_DATA_SET: crate::Field = crate::Field::new(1, 28, MISC);
        pub const MISC_CD_DUMMY_SET: crate::Field = crate::Field::new(1, 29, MISC);
        pub const MISC_CD_CMD_SET: crate::Field = crate::Field::new(1, 30, MISC);
        pub const MISC_CD_IDLE_EDGE: crate::Field = crate::Field::new(1, 31, MISC);

        pub const RGB_VERTICAL: crate::Register = crate::Register::new(7, 0xffffffff);
        pub const RGB_VERTICAL_VA_HEIGHT: crate::Field = crate::Field::new(16, 0, RGB_VERTICAL);
        pub const RGB_VERTICAL_VT_HEIGHT: crate::Field = crate::Field::new(16, 16, RGB_VERTICAL);

        pub const RGB_HORIZONTAL: crate::Register = crate::Register::new(8, 0xffffffff);
        pub const RGB_HORIZONTAL_HA_WIDTH: crate::Field = crate::Field::new(16, 0, RGB_HORIZONTAL);
        pub const RGB_HORIZONTAL_HT_WIDTH: crate::Field = crate::Field::new(16, 16, RGB_HORIZONTAL);

        pub const RGB_BLANK: crate::Register = crate::Register::new(9, 0xffffffff);
        pub const RGB_BLANK_HB_FRONT: crate::Field = crate::Field::new(16, 0, RGB_BLANK);
        pub const RGB_BLANK_VB_FRONT: crate::Field = crate::Field::new(16, 16, RGB_BLANK);

        pub const RGB_CTRL: crate::Register = crate::Register::new(10, 0xffff1fff);
        pub const RGB_CTRL_VSYNC_WIDTH: crate::Field = crate::Field::new(10, 0, RGB_CTRL);
        pub const RGB_CTRL_VSYNC_IDLE_POL: crate::Field = crate::Field::new(1, 10, RGB_CTRL);
        pub const RGB_CTRL_DE_IDLE_POL: crate::Field = crate::Field::new(1, 11, RGB_CTRL);
        pub const RGB_CTRL_HS_BLANK_EN: crate::Field = crate::Field::new(1, 12, RGB_CTRL);
        pub const RGB_CTRL_HSYNC_WIDTH: crate::Field = crate::Field::new(7, 16, RGB_CTRL);
        pub const RGB_CTRL_HSYNC_IDLE_POL: crate::Field = crate::Field::new(1, 23, RGB_CTRL);
        pub const RGB_CTRL_HSYNC_POSITION: crate::Field = crate::Field::new(8, 24, RGB_CTRL);

        pub const FIRST_CMD_VAL: crate::Register = crate::Register::new(11, 0xffffffff);
        pub const FIRST_CMD_VAL_FIRST_CMD_VALUE: crate::Field = crate::Field::new(32, 0, FIRST_CMD_VAL);

        pub const LATTER_CMD_VAL: crate::Register = crate::Register::new(12, 0xffffffff);
        pub const LATTER_CMD_VAL_LATTER_CMD_VALUE: crate::Field = crate::Field::new(32, 0, LATTER_CMD_VAL);

        pub const DLY_MODE_CFG1: crate::Register = crate::Register::new(13, 0xff0000);
        pub const DLY_MODE_CFG1_CD_MODE: crate::Field = crate::Field::new(2, 16, DLY_MODE_CFG1);
        pub const DLY_MODE_CFG1_DE_MODE: crate::Field = crate::Field::new(2, 18, DLY_MODE_CFG1);
        pub const DLY_MODE_CFG1_HSYNC_MODE: crate::Field = crate::Field::new(2, 20, DLY_MODE_CFG1);
        pub const DLY_MODE_CFG1_VSYNC_MODE: crate::Field = crate::Field::new(2, 22, DLY_MODE_CFG1);

        pub const DLY_MODE_CFG2: crate::Register = crate::Register::new(14, 0x0);

        pub const TRANS_BUFF_CFG: crate::Register = crate::Register::new(15, 0x1);
        pub const TRANS_BUFF_CFG_TRANS_BUFFER_ENA: crate::Field = crate::Field::new(1, 0, TRANS_BUFF_CFG);

        pub const DATA_DBG: crate::Register = crate::Register::new(16, 0x1ffffff);
        pub const DATA_DBG_DBG_DATA_RELPACE_ENA: crate::Field = crate::Field::new(1, 0, DATA_DBG);
        pub const DATA_DBG_DBG_DATA: crate::Field = crate::Field::new(24, 1, DATA_DBG);

        pub const BW_MONITOR_DBG: crate::Register = crate::Register::new(17, 0xffffffff);
        pub const BW_MONITOR_DBG_BW_MONITORE_ENA: crate::Field = crate::Field::new(1, 0, BW_MONITOR_DBG);
        pub const BW_MONITOR_DBG_INVALID_RD_NUMBER: crate::Field = crate::Field::new(31, 1, BW_MONITOR_DBG);

        pub const INT_ENA: crate::Register = crate::Register::new(25, 0x13);
        pub const INT_ENA_VSYNC_INT_ENA: crate::Field = crate::Field::new(1, 0, INT_ENA);
        pub const INT_ENA_TRANS_DONE_INT_ENA: crate::Field = crate::Field::new(1, 1, INT_ENA);
        pub const INT_ENA_UNDERRUN_INT_ENA: crate::Field = crate::Field::new(1, 4, INT_ENA);

        pub const INT_RAW: crate::Register = crate::Register::new(26, 0x13);
        pub const INT_RAW_VSYNC_INT_RAW: crate::Field = crate::Field::new(1, 0, INT_RAW);
        pub const INT_RAW_TRANS_DONE_INT_RAW: crate::Field = crate::Field::new(1, 1, INT_RAW);
        pub const INT_RAW_UNDERRUN_INT_RAW: crate::Field = crate::Field::new(1, 4, INT_RAW);

        pub const INT_ST: crate::Register = crate::Register::new(27, 0x13);
        pub const INT_ST_VSYNC_INT_ST: crate::Field = crate::Field::new(1, 0, INT_ST);
        pub const INT_ST_TRANS_DONE_INT_ST: crate::Field = crate::Field::new(1, 1, INT_ST);
        pub const INT_ST_UNDERRUN_INT_ST: crate::Field = crate::Field::new(1, 4, INT_ST);

        pub const INT_CLR: crate::Register = crate::Register::new(28, 0x13);
        pub const INT_CLR_VSYNC_INT_CLR: crate::Field = crate::Field::new(1, 0, INT_CLR);
        pub const INT_CLR_TRANS_DONE_INT_CLR: crate::Field = crate::Field::new(1, 1, INT_CLR);
        pub const INT_CLR_UNDERRUN_INT_CLR: crate::Field = crate::Field::new(1, 4, INT_CLR);

        pub const HW_LCD_CAM_BASE: usize = 0x20396000;
    }
}

// Litex auto-generated constants


#[cfg(test)]
mod tests {

    #[test]
    #[ignore]
    fn compile_check_uart0_csr() {
        use super::*;
        let mut uart0_csr = CSR::new(HW_UART0_BASE as *mut u32);

        let foo = uart0_csr.r(utra::uart0::FIFO);
        uart0_csr.wo(utra::uart0::FIFO, foo);
        let bar = uart0_csr.rf(utra::uart0::FIFO_RXFIFO_RD_BYTE);
        uart0_csr.rmwf(utra::uart0::FIFO_RXFIFO_RD_BYTE, bar);
        let mut baz = uart0_csr.zf(utra::uart0::FIFO_RXFIFO_RD_BYTE, bar);
        baz |= uart0_csr.ms(utra::uart0::FIFO_RXFIFO_RD_BYTE, 1);
        uart0_csr.wfo(utra::uart0::FIFO_RXFIFO_RD_BYTE, baz);
        let bar = uart0_csr.rf(utra::uart0::FIFO_TXFIFO_WR_BYTE);
        uart0_csr.rmwf(utra::uart0::FIFO_TXFIFO_WR_BYTE, bar);
        let mut baz = uart0_csr.zf(utra::uart0::FIFO_TXFIFO_WR_BYTE, bar);
        baz |= uart0_csr.ms(utra::uart0::FIFO_TXFIFO_WR_BYTE, 1);
        uart0_csr.wfo(utra::uart0::FIFO_TXFIFO_WR_BYTE, baz);

        let foo = uart0_csr.r(utra::uart0::STATUS);
        uart0_csr.wo(utra::uart0::STATUS, foo);
        let bar = uart0_csr.rf(utra::uart0::STATUS_RXFIFO_CNT);
        uart0_csr.rmwf(utra::uart0::STATUS_RXFIFO_CNT, bar);
        let mut baz = uart0_csr.zf(utra::uart0::STATUS_RXFIFO_CNT, bar);
        baz |= uart0_csr.ms(utra::uart0::STATUS_RXFIFO_CNT, 1);
        uart0_csr.wfo(utra::uart0::STATUS_RXFIFO_CNT, baz);
        let bar = uart0_csr.rf(utra::uart0::STATUS_TXFIFO_CNT);
        uart0_csr.rmwf(utra::uart0::STATUS_TXFIFO_CNT, bar);
        let mut baz = uart0_csr.zf(utra::uart0::STATUS_TXFIFO_CNT, bar);
        baz |= uart0_csr.ms(utra::uart0::STATUS_TXFIFO_CNT, 1);
        uart0_csr.wfo(utra::uart0::STATUS_TXFIFO_CNT, baz);
  }

    #[test]
    #[ignore]
    fn compile_check_systimer_csr() {
        use super::*;
        let mut systimer_csr = CSR::new(HW_SYSTIMER_BASE as *mut u32);

        let foo = systimer_csr.r(utra::systimer::CONF);
        systimer_csr.wo(utra::systimer::CONF, foo);
        let bar = systimer_csr.rf(utra::systimer::CONF_TARGET0_WORK_EN);
        systimer_csr.rmwf(utra::systimer::CONF_TARGET0_WORK_EN, bar);
        let mut baz = systimer_csr.zf(utra::systimer::CONF_TARGET0_WORK_EN, bar);
        baz |= systimer_csr.ms(utra::systimer::CONF_TARGET0_WORK_EN, 1);
        systimer_csr.wfo(utra::systimer::CONF_TARGET0_WORK_EN, baz);
        let bar = systimer_csr.rf(utra::systimer::CONF_UNIT0_WORK_EN);
        systimer_csr.rmwf(utra::systimer::CONF_UNIT0_WORK_EN, bar);
        let mut baz = systimer_csr.zf(utra::systimer::CONF_UNIT0_WORK_EN, bar);
        baz |= systimer_csr.ms(utra::systimer::CONF_UNIT0_WORK_EN, 1);
        systimer_csr.wfo(utra::systimer::CONF_UNIT0_WORK_EN, baz);
        let bar = systimer_csr.rf(utra::systimer::CONF_CLK_EN);
        systimer_csr.rmwf(utra::systimer::CONF_CLK_EN, bar);
        let mut baz = systimer_csr.zf(utra::systimer::CONF_CLK_EN, bar);
        baz |= systimer_csr.ms(utra::systimer::CONF_CLK_EN, 1);
        systimer_csr.wfo(utra::systimer::CONF_CLK_EN, baz);

        let foo = systimer_csr.r(utra::systimer::UNIT0_OP);
        systimer_csr.wo(utra::systimer::UNIT0_OP, foo);
        let bar = systimer_csr.rf(utra::systimer::UNIT0_OP_VALUE_VALID);
        systimer_csr.rmwf(utra::systimer::UNIT0_OP_VALUE_VALID, bar);
        let mut baz = systimer_csr.zf(utra::systimer::UNIT0_OP_VALUE_VALID, bar);
        baz |= systimer_csr.ms(utra::systimer::UNIT0_OP_VALUE_VALID, 1);
        systimer_csr.wfo(utra::systimer::UNIT0_OP_VALUE_VALID, baz);
        let bar = systimer_csr.rf(utra::systimer::UNIT0_OP_UPDATE);
        systimer_csr.rmwf(utra::systimer::UNIT0_OP_UPDATE, bar);
        let mut baz = systimer_csr.zf(utra::systimer::UNIT0_OP_UPDATE, bar);
        baz |= systimer_csr.ms(utra::systimer::UNIT0_OP_UPDATE, 1);
        systimer_csr.wfo(utra::systimer::UNIT0_OP_UPDATE, baz);

        let foo = systimer_csr.r(utra::systimer::UNIT0_LOAD_HI);
        systimer_csr.wo(utra::systimer::UNIT0_LOAD_HI, foo);
        let bar = systimer_csr.rf(utra::systimer::UNIT0_LOAD_HI_LOAD_HI);
        systimer_csr.rmwf(utra::systimer::UNIT0_LOAD_HI_LOAD_HI, bar);
        let mut baz = systimer_csr.zf(utra::systimer::UNIT0_LOAD_HI_LOAD_HI, bar);
        baz |= systimer_csr.ms(utra::systimer::UNIT0_LOAD_HI_LOAD_HI, 1);
        systimer_csr.wfo(utra::systimer::UNIT0_LOAD_HI_LOAD_HI, baz);

        let foo = systimer_csr.r(utra::systimer::UNIT0_LOAD_LO);
        systimer_csr.wo(utra::systimer::UNIT0_LOAD_LO, foo);
        let bar = systimer_csr.rf(utra::systimer::UNIT0_LOAD_LO_LOAD_LO);
        systimer_csr.rmwf(utra::systimer::UNIT0_LOAD_LO_LOAD_LO, bar);
        let mut baz = systimer_csr.zf(utra::systimer::UNIT0_LOAD_LO_LOAD_LO, bar);
        baz |= systimer_csr.ms(utra::systimer::UNIT0_LOAD_LO_LOAD_LO, 1);
        systimer_csr.wfo(utra::systimer::UNIT0_LOAD_LO_LOAD_LO, baz);

        let foo = systimer_csr.r(utra::systimer::UNIT0_VALUE_HI);
        systimer_csr.wo(utra::systimer::UNIT0_VALUE_HI, foo);
        let bar = systimer_csr.rf(utra::systimer::UNIT0_VALUE_HI_VALUE_HI);
        systimer_csr.rmwf(utra::systimer::UNIT0_VALUE_HI_VALUE_HI, bar);
        let mut baz = systimer_csr.zf(utra::systimer::UNIT0_VALUE_HI_VALUE_HI, bar);
        baz |= systimer_csr.ms(utra::systimer::UNIT0_VALUE_HI_VALUE_HI, 1);
        systimer_csr.wfo(utra::systimer::UNIT0_VALUE_HI_VALUE_HI, baz);

        let foo = systimer_csr.r(utra::systimer::UNIT0_VALUE_LO);
        systimer_csr.wo(utra::systimer::UNIT0_VALUE_LO, foo);
        let bar = systimer_csr.rf(utra::systimer::UNIT0_VALUE_LO_VALUE_LO);
        systimer_csr.rmwf(utra::systimer::UNIT0_VALUE_LO_VALUE_LO, bar);
        let mut baz = systimer_csr.zf(utra::systimer::UNIT0_VALUE_LO_VALUE_LO, bar);
        baz |= systimer_csr.ms(utra::systimer::UNIT0_VALUE_LO_VALUE_LO, 1);
        systimer_csr.wfo(utra::systimer::UNIT0_VALUE_LO_VALUE_LO, baz);

        let foo = systimer_csr.r(utra::systimer::TARGET0_HI);
        systimer_csr.wo(utra::systimer::TARGET0_HI, foo);
        let bar = systimer_csr.rf(utra::systimer::TARGET0_HI_TARGET_HI);
        systimer_csr.rmwf(utra::systimer::TARGET0_HI_TARGET_HI, bar);
        let mut baz = systimer_csr.zf(utra::systimer::TARGET0_HI_TARGET_HI, bar);
        baz |= systimer_csr.ms(utra::systimer::TARGET0_HI_TARGET_HI, 1);
        systimer_csr.wfo(utra::systimer::TARGET0_HI_TARGET_HI, baz);

        let foo = systimer_csr.r(utra::systimer::TARGET0_LO);
        systimer_csr.wo(utra::systimer::TARGET0_LO, foo);
        let bar = systimer_csr.rf(utra::systimer::TARGET0_LO_TARGET_LO);
        systimer_csr.rmwf(utra::systimer::TARGET0_LO_TARGET_LO, bar);
        let mut baz = systimer_csr.zf(utra::systimer::TARGET0_LO_TARGET_LO, bar);
        baz |= systimer_csr.ms(utra::systimer::TARGET0_LO_TARGET_LO, 1);
        systimer_csr.wfo(utra::systimer::TARGET0_LO_TARGET_LO, baz);

        let foo = systimer_csr.r(utra::systimer::TARGET0_CONF);
        systimer_csr.wo(utra::systimer::TARGET0_CONF, foo);
        let bar = systimer_csr.rf(utra::systimer::TARGET0_CONF_PERIOD);
        systimer_csr.rmwf(utra::systimer::TARGET0_CONF_PERIOD, bar);
        let mut baz = systimer_csr.zf(utra::systimer::TARGET0_CONF_PERIOD, bar);
        baz |= systimer_csr.ms(utra::systimer::TARGET0_CONF_PERIOD, 1);
        systimer_csr.wfo(utra::systimer::TARGET0_CONF_PERIOD, baz);
        let bar = systimer_csr.rf(utra::systimer::TARGET0_CONF_PERIOD_MODE);
        systimer_csr.rmwf(utra::systimer::TARGET0_CONF_PERIOD_MODE, bar);
        let mut baz = systimer_csr.zf(utra::systimer::TARGET0_CONF_PERIOD_MODE, bar);
        baz |= systimer_csr.ms(utra::systimer::TARGET0_CONF_PERIOD_MODE, 1);
        systimer_csr.wfo(utra::systimer::TARGET0_CONF_PERIOD_MODE, baz);
        let bar = systimer_csr.rf(utra::systimer::TARGET0_CONF_TIMER_UNIT_SEL);
        systimer_csr.rmwf(utra::systimer::TARGET0_CONF_TIMER_UNIT_SEL, bar);
        let mut baz = systimer_csr.zf(utra::systimer::TARGET0_CONF_TIMER_UNIT_SEL, bar);
        baz |= systimer_csr.ms(utra::systimer::TARGET0_CONF_TIMER_UNIT_SEL, 1);
        systimer_csr.wfo(utra::systimer::TARGET0_CONF_TIMER_UNIT_SEL, baz);

        let foo = systimer_csr.r(utra::systimer::COMP0_LOAD);
        systimer_csr.wo(utra::systimer::COMP0_LOAD, foo);
        let bar = systimer_csr.rf(utra::systimer::COMP0_LOAD_LOAD);
        systimer_csr.rmwf(utra::systimer::COMP0_LOAD_LOAD, bar);
        let mut baz = systimer_csr.zf(utra::systimer::COMP0_LOAD_LOAD, bar);
        baz |= systimer_csr.ms(utra::systimer::COMP0_LOAD_LOAD, 1);
        systimer_csr.wfo(utra::systimer::COMP0_LOAD_LOAD, baz);

        let foo = systimer_csr.r(utra::systimer::INT_ENA);
        systimer_csr.wo(utra::systimer::INT_ENA, foo);
        let bar = systimer_csr.rf(utra::systimer::INT_ENA_TARGET0);
        systimer_csr.rmwf(utra::systimer::INT_ENA_TARGET0, bar);
        let mut baz = systimer_csr.zf(utra::systimer::INT_ENA_TARGET0, bar);
        baz |= systimer_csr.ms(utra::systimer::INT_ENA_TARGET0, 1);
        systimer_csr.wfo(utra::systimer::INT_ENA_TARGET0, baz);
        let bar = systimer_csr.rf(utra::systimer::INT_ENA_TARGET1);
        systimer_csr.rmwf(utra::systimer::INT_ENA_TARGET1, bar);
        let mut baz = systimer_csr.zf(utra::systimer::INT_ENA_TARGET1, bar);
        baz |= systimer_csr.ms(utra::systimer::INT_ENA_TARGET1, 1);
        systimer_csr.wfo(utra::systimer::INT_ENA_TARGET1, baz);
        let bar = systimer_csr.rf(utra::systimer::INT_ENA_TARGET2);
        systimer_csr.rmwf(utra::systimer::INT_ENA_TARGET2, bar);
        let mut baz = systimer_csr.zf(utra::systimer::INT_ENA_TARGET2, bar);
        baz |= systimer_csr.ms(utra::systimer::INT_ENA_TARGET2, 1);
        systimer_csr.wfo(utra::systimer::INT_ENA_TARGET2, baz);

        let foo = systimer_csr.r(utra::systimer::INT_CLR);
        systimer_csr.wo(utra::systimer::INT_CLR, foo);
        let bar = systimer_csr.rf(utra::systimer::INT_CLR_TARGET0);
        systimer_csr.rmwf(utra::systimer::INT_CLR_TARGET0, bar);
        let mut baz = systimer_csr.zf(utra::systimer::INT_CLR_TARGET0, bar);
        baz |= systimer_csr.ms(utra::systimer::INT_CLR_TARGET0, 1);
        systimer_csr.wfo(utra::systimer::INT_CLR_TARGET0, baz);
        let bar = systimer_csr.rf(utra::systimer::INT_CLR_TARGET1);
        systimer_csr.rmwf(utra::systimer::INT_CLR_TARGET1, bar);
        let mut baz = systimer_csr.zf(utra::systimer::INT_CLR_TARGET1, bar);
        baz |= systimer_csr.ms(utra::systimer::INT_CLR_TARGET1, 1);
        systimer_csr.wfo(utra::systimer::INT_CLR_TARGET1, baz);
        let bar = systimer_csr.rf(utra::systimer::INT_CLR_TARGET2);
        systimer_csr.rmwf(utra::systimer::INT_CLR_TARGET2, bar);
        let mut baz = systimer_csr.zf(utra::systimer::INT_CLR_TARGET2, bar);
        baz |= systimer_csr.ms(utra::systimer::INT_CLR_TARGET2, 1);
        systimer_csr.wfo(utra::systimer::INT_CLR_TARGET2, baz);

        let foo = systimer_csr.r(utra::systimer::INT_ST);
        systimer_csr.wo(utra::systimer::INT_ST, foo);
        let bar = systimer_csr.rf(utra::systimer::INT_ST_TARGET0);
        systimer_csr.rmwf(utra::systimer::INT_ST_TARGET0, bar);
        let mut baz = systimer_csr.zf(utra::systimer::INT_ST_TARGET0, bar);
        baz |= systimer_csr.ms(utra::systimer::INT_ST_TARGET0, 1);
        systimer_csr.wfo(utra::systimer::INT_ST_TARGET0, baz);
        let bar = systimer_csr.rf(utra::systimer::INT_ST_TARGET1);
        systimer_csr.rmwf(utra::systimer::INT_ST_TARGET1, bar);
        let mut baz = systimer_csr.zf(utra::systimer::INT_ST_TARGET1, bar);
        baz |= systimer_csr.ms(utra::systimer::INT_ST_TARGET1, 1);
        systimer_csr.wfo(utra::systimer::INT_ST_TARGET1, baz);
        let bar = systimer_csr.rf(utra::systimer::INT_ST_TARGET2);
        systimer_csr.rmwf(utra::systimer::INT_ST_TARGET2, bar);
        let mut baz = systimer_csr.zf(utra::systimer::INT_ST_TARGET2, bar);
        baz |= systimer_csr.ms(utra::systimer::INT_ST_TARGET2, 1);
        systimer_csr.wfo(utra::systimer::INT_ST_TARGET2, baz);
  }

    #[test]
    #[ignore]
    fn compile_check_clic_csr() {
        use super::*;
        let mut clic_csr = CSR::new(HW_CLIC_BASE as *mut u32);

        let foo = clic_csr.r(utra::clic::INT_CONFIG);
        clic_csr.wo(utra::clic::INT_CONFIG, foo);
        let bar = clic_csr.rf(utra::clic::INT_CONFIG_NMBITS);
        clic_csr.rmwf(utra::clic::INT_CONFIG_NMBITS, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CONFIG_NMBITS, bar);
        baz |= clic_csr.ms(utra::clic::INT_CONFIG_NMBITS, 1);
        clic_csr.wfo(utra::clic::INT_CONFIG_NMBITS, baz);
        let bar = clic_csr.rf(utra::clic::INT_CONFIG_MNLBITS);
        clic_csr.rmwf(utra::clic::INT_CONFIG_MNLBITS, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CONFIG_MNLBITS, bar);
        baz |= clic_csr.ms(utra::clic::INT_CONFIG_MNLBITS, 1);
        clic_csr.wfo(utra::clic::INT_CONFIG_MNLBITS, baz);
        let bar = clic_csr.rf(utra::clic::INT_CONFIG_NVBITS);
        clic_csr.rmwf(utra::clic::INT_CONFIG_NVBITS, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CONFIG_NVBITS, bar);
        baz |= clic_csr.ms(utra::clic::INT_CONFIG_NVBITS, 1);
        clic_csr.wfo(utra::clic::INT_CONFIG_NVBITS, baz);

        let foo = clic_csr.r(utra::clic::INT_INFO);
        clic_csr.wo(utra::clic::INT_INFO, foo);
        let bar = clic_csr.rf(utra::clic::INT_INFO_NUM_INT);
        clic_csr.rmwf(utra::clic::INT_INFO_NUM_INT, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_INFO_NUM_INT, bar);
        baz |= clic_csr.ms(utra::clic::INT_INFO_NUM_INT, 1);
        clic_csr.wfo(utra::clic::INT_INFO_NUM_INT, baz);

        let foo = clic_csr.r(utra::clic::INT_THRESH);
        clic_csr.wo(utra::clic::INT_THRESH, foo);
        let bar = clic_csr.rf(utra::clic::INT_THRESH_THRESH);
        clic_csr.rmwf(utra::clic::INT_THRESH_THRESH, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_THRESH_THRESH, bar);
        baz |= clic_csr.ms(utra::clic::INT_THRESH_THRESH, 1);
        clic_csr.wfo(utra::clic::INT_THRESH_THRESH, baz);

        let foo = clic_csr.r(utra::clic::INT_CTRL0);
        clic_csr.wo(utra::clic::INT_CTRL0, foo);
        let bar = clic_csr.rf(utra::clic::INT_CTRL0_CTL);
        clic_csr.rmwf(utra::clic::INT_CTRL0_CTL, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL0_CTL, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL0_CTL, 1);
        clic_csr.wfo(utra::clic::INT_CTRL0_CTL, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL0_ATTR_MODE);
        clic_csr.rmwf(utra::clic::INT_CTRL0_ATTR_MODE, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL0_ATTR_MODE, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL0_ATTR_MODE, 1);
        clic_csr.wfo(utra::clic::INT_CTRL0_ATTR_MODE, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL0_TRIG);
        clic_csr.rmwf(utra::clic::INT_CTRL0_TRIG, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL0_TRIG, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL0_TRIG, 1);
        clic_csr.wfo(utra::clic::INT_CTRL0_TRIG, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL0_SHV);
        clic_csr.rmwf(utra::clic::INT_CTRL0_SHV, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL0_SHV, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL0_SHV, 1);
        clic_csr.wfo(utra::clic::INT_CTRL0_SHV, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL0_IE);
        clic_csr.rmwf(utra::clic::INT_CTRL0_IE, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL0_IE, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL0_IE, 1);
        clic_csr.wfo(utra::clic::INT_CTRL0_IE, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL0_IP);
        clic_csr.rmwf(utra::clic::INT_CTRL0_IP, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL0_IP, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL0_IP, 1);
        clic_csr.wfo(utra::clic::INT_CTRL0_IP, baz);

        let foo = clic_csr.r(utra::clic::INT_CTRL1);
        clic_csr.wo(utra::clic::INT_CTRL1, foo);
        let bar = clic_csr.rf(utra::clic::INT_CTRL1_CTL);
        clic_csr.rmwf(utra::clic::INT_CTRL1_CTL, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL1_CTL, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL1_CTL, 1);
        clic_csr.wfo(utra::clic::INT_CTRL1_CTL, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL1_IE);
        clic_csr.rmwf(utra::clic::INT_CTRL1_IE, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL1_IE, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL1_IE, 1);
        clic_csr.wfo(utra::clic::INT_CTRL1_IE, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL1_IP);
        clic_csr.rmwf(utra::clic::INT_CTRL1_IP, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL1_IP, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL1_IP, 1);
        clic_csr.wfo(utra::clic::INT_CTRL1_IP, baz);

        let foo = clic_csr.r(utra::clic::INT_CTRL2);
        clic_csr.wo(utra::clic::INT_CTRL2, foo);
        let bar = clic_csr.rf(utra::clic::INT_CTRL2_CTL);
        clic_csr.rmwf(utra::clic::INT_CTRL2_CTL, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL2_CTL, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL2_CTL, 1);
        clic_csr.wfo(utra::clic::INT_CTRL2_CTL, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL2_IE);
        clic_csr.rmwf(utra::clic::INT_CTRL2_IE, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL2_IE, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL2_IE, 1);
        clic_csr.wfo(utra::clic::INT_CTRL2_IE, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL2_IP);
        clic_csr.rmwf(utra::clic::INT_CTRL2_IP, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL2_IP, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL2_IP, 1);
        clic_csr.wfo(utra::clic::INT_CTRL2_IP, baz);

        let foo = clic_csr.r(utra::clic::INT_CTRL3);
        clic_csr.wo(utra::clic::INT_CTRL3, foo);
        let bar = clic_csr.rf(utra::clic::INT_CTRL3_CTL);
        clic_csr.rmwf(utra::clic::INT_CTRL3_CTL, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL3_CTL, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL3_CTL, 1);
        clic_csr.wfo(utra::clic::INT_CTRL3_CTL, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL3_IE);
        clic_csr.rmwf(utra::clic::INT_CTRL3_IE, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL3_IE, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL3_IE, 1);
        clic_csr.wfo(utra::clic::INT_CTRL3_IE, baz);
        let bar = clic_csr.rf(utra::clic::INT_CTRL3_IP);
        clic_csr.rmwf(utra::clic::INT_CTRL3_IP, bar);
        let mut baz = clic_csr.zf(utra::clic::INT_CTRL3_IP, bar);
        baz |= clic_csr.ms(utra::clic::INT_CTRL3_IP, 1);
        clic_csr.wfo(utra::clic::INT_CTRL3_IP, baz);
  }

    #[test]
    #[ignore]
    fn compile_check_intrmatrix_csr() {
        use super::*;
        let mut intrmatrix_csr = CSR::new(HW_INTRMATRIX_BASE as *mut u32);

        let foo = intrmatrix_csr.r(utra::intrmatrix::UART0_MAP);
        intrmatrix_csr.wo(utra::intrmatrix::UART0_MAP, foo);
        let bar = intrmatrix_csr.rf(utra::intrmatrix::UART0_MAP_MAP);
        intrmatrix_csr.rmwf(utra::intrmatrix::UART0_MAP_MAP, bar);
        let mut baz = intrmatrix_csr.zf(utra::intrmatrix::UART0_MAP_MAP, bar);
        baz |= intrmatrix_csr.ms(utra::intrmatrix::UART0_MAP_MAP, 1);
        intrmatrix_csr.wfo(utra::intrmatrix::UART0_MAP_MAP, baz);

        let foo = intrmatrix_csr.r(utra::intrmatrix::SYSTIMER_TARGET0_MAP);
        intrmatrix_csr.wo(utra::intrmatrix::SYSTIMER_TARGET0_MAP, foo);
        let bar = intrmatrix_csr.rf(utra::intrmatrix::SYSTIMER_TARGET0_MAP_MAP);
        intrmatrix_csr.rmwf(utra::intrmatrix::SYSTIMER_TARGET0_MAP_MAP, bar);
        let mut baz = intrmatrix_csr.zf(utra::intrmatrix::SYSTIMER_TARGET0_MAP_MAP, bar);
        baz |= intrmatrix_csr.ms(utra::intrmatrix::SYSTIMER_TARGET0_MAP_MAP, 1);
        intrmatrix_csr.wfo(utra::intrmatrix::SYSTIMER_TARGET0_MAP_MAP, baz);

        let foo = intrmatrix_csr.r(utra::intrmatrix::SYSTIMER_TARGET2_MAP);
        intrmatrix_csr.wo(utra::intrmatrix::SYSTIMER_TARGET2_MAP, foo);
        let bar = intrmatrix_csr.rf(utra::intrmatrix::SYSTIMER_TARGET2_MAP_MAP);
        intrmatrix_csr.rmwf(utra::intrmatrix::SYSTIMER_TARGET2_MAP_MAP, bar);
        let mut baz = intrmatrix_csr.zf(utra::intrmatrix::SYSTIMER_TARGET2_MAP_MAP, bar);
        baz |= intrmatrix_csr.ms(utra::intrmatrix::SYSTIMER_TARGET2_MAP_MAP, 1);
        intrmatrix_csr.wfo(utra::intrmatrix::SYSTIMER_TARGET2_MAP_MAP, baz);
  }

    #[test]
    #[ignore]
    fn compile_check_hp_sys_clkrst_csr() {
        use super::*;
        let mut hp_sys_clkrst_csr = CSR::new(HW_HP_SYS_CLKRST_BASE as *mut u32);

        let foo = hp_sys_clkrst_csr.r(utra::hp_sys_clkrst::SYSTIMER_CTRL0);
        hp_sys_clkrst_csr.wo(utra::hp_sys_clkrst::SYSTIMER_CTRL0, foo);
        let bar = hp_sys_clkrst_csr.rf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_APB_CLK_EN);
        hp_sys_clkrst_csr.rmwf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_APB_CLK_EN, bar);
        let mut baz = hp_sys_clkrst_csr.zf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_APB_CLK_EN, bar);
        baz |= hp_sys_clkrst_csr.ms(utra::hp_sys_clkrst::SYSTIMER_CTRL0_APB_CLK_EN, 1);
        hp_sys_clkrst_csr.wfo(utra::hp_sys_clkrst::SYSTIMER_CTRL0_APB_CLK_EN, baz);
        let bar = hp_sys_clkrst_csr.rf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_RST_EN);
        hp_sys_clkrst_csr.rmwf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_RST_EN, bar);
        let mut baz = hp_sys_clkrst_csr.zf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_RST_EN, bar);
        baz |= hp_sys_clkrst_csr.ms(utra::hp_sys_clkrst::SYSTIMER_CTRL0_RST_EN, 1);
        hp_sys_clkrst_csr.wfo(utra::hp_sys_clkrst::SYSTIMER_CTRL0_RST_EN, baz);
        let bar = hp_sys_clkrst_csr.rf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_FORCE_NORST);
        hp_sys_clkrst_csr.rmwf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_FORCE_NORST, bar);
        let mut baz = hp_sys_clkrst_csr.zf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_FORCE_NORST, bar);
        baz |= hp_sys_clkrst_csr.ms(utra::hp_sys_clkrst::SYSTIMER_CTRL0_FORCE_NORST, 1);
        hp_sys_clkrst_csr.wfo(utra::hp_sys_clkrst::SYSTIMER_CTRL0_FORCE_NORST, baz);
        let bar = hp_sys_clkrst_csr.rf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_SRC_SEL);
        hp_sys_clkrst_csr.rmwf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_SRC_SEL, bar);
        let mut baz = hp_sys_clkrst_csr.zf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_SRC_SEL, bar);
        baz |= hp_sys_clkrst_csr.ms(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_SRC_SEL, 1);
        hp_sys_clkrst_csr.wfo(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_SRC_SEL, baz);
        let bar = hp_sys_clkrst_csr.rf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_EN);
        hp_sys_clkrst_csr.rmwf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_EN, bar);
        let mut baz = hp_sys_clkrst_csr.zf(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_EN, bar);
        baz |= hp_sys_clkrst_csr.ms(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_EN, 1);
        hp_sys_clkrst_csr.wfo(utra::hp_sys_clkrst::SYSTIMER_CTRL0_CLK_EN, baz);
  }

    #[test]
    #[ignore]
    fn compile_check_xpriv_csr() {
        use super::*;
        let mut xpriv_csr = CSR::new(HW_XPRIV_BASE as *mut u32);

        let foo = xpriv_csr.r(utra::xpriv::MASK);
        xpriv_csr.wo(utra::xpriv::MASK, foo);
        let bar = xpriv_csr.rf(utra::xpriv::MASK_MASK);
        xpriv_csr.rmwf(utra::xpriv::MASK_MASK, bar);
        let mut baz = xpriv_csr.zf(utra::xpriv::MASK_MASK, bar);
        baz |= xpriv_csr.ms(utra::xpriv::MASK_MASK, 1);
        xpriv_csr.wfo(utra::xpriv::MASK_MASK, baz);

        let foo = xpriv_csr.r(utra::xpriv::PENDING);
        xpriv_csr.wo(utra::xpriv::PENDING, foo);
        let bar = xpriv_csr.rf(utra::xpriv::PENDING_PENDING);
        xpriv_csr.rmwf(utra::xpriv::PENDING_PENDING, bar);
        let mut baz = xpriv_csr.zf(utra::xpriv::PENDING_PENDING, bar);
        baz |= xpriv_csr.ms(utra::xpriv::PENDING_PENDING, 1);
        xpriv_csr.wfo(utra::xpriv::PENDING_PENDING, baz);

        let foo = xpriv_csr.r(utra::xpriv::MSTACK);
        xpriv_csr.wo(utra::xpriv::MSTACK, foo);
        let bar = xpriv_csr.rf(utra::xpriv::MSTACK_RESERVED);
        xpriv_csr.rmwf(utra::xpriv::MSTACK_RESERVED, bar);
        let mut baz = xpriv_csr.zf(utra::xpriv::MSTACK_RESERVED, bar);
        baz |= xpriv_csr.ms(utra::xpriv::MSTACK_RESERVED, 1);
        xpriv_csr.wfo(utra::xpriv::MSTACK_RESERVED, baz);
  }

    #[test]
    #[ignore]
    fn compile_check_lcd_cam_csr() {
        use super::*;
        let mut lcd_cam_csr = CSR::new(HW_LCD_CAM_BASE as *mut u32);

        let foo = lcd_cam_csr.r(utra::lcd_cam::CLOCK);
        lcd_cam_csr.wo(utra::lcd_cam::CLOCK, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::CLOCK_CLKCNT_N);
        lcd_cam_csr.rmwf(utra::lcd_cam::CLOCK_CLKCNT_N, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::CLOCK_CLKCNT_N, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::CLOCK_CLKCNT_N, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::CLOCK_CLKCNT_N, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::CLOCK_CLK_EQU_SYSCLK);
        lcd_cam_csr.rmwf(utra::lcd_cam::CLOCK_CLK_EQU_SYSCLK, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::CLOCK_CLK_EQU_SYSCLK, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::CLOCK_CLK_EQU_SYSCLK, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::CLOCK_CLK_EQU_SYSCLK, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::CLOCK_CK_IDLE_EDGE);
        lcd_cam_csr.rmwf(utra::lcd_cam::CLOCK_CK_IDLE_EDGE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::CLOCK_CK_IDLE_EDGE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::CLOCK_CK_IDLE_EDGE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::CLOCK_CK_IDLE_EDGE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::CLOCK_CK_OUT_EDGE);
        lcd_cam_csr.rmwf(utra::lcd_cam::CLOCK_CK_OUT_EDGE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::CLOCK_CK_OUT_EDGE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::CLOCK_CK_OUT_EDGE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::CLOCK_CK_OUT_EDGE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::CLOCK_CLKM_DIV_NUM);
        lcd_cam_csr.rmwf(utra::lcd_cam::CLOCK_CLKM_DIV_NUM, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::CLOCK_CLKM_DIV_NUM, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::CLOCK_CLKM_DIV_NUM, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::CLOCK_CLKM_DIV_NUM, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::CLOCK_CLKM_DIV_B);
        lcd_cam_csr.rmwf(utra::lcd_cam::CLOCK_CLKM_DIV_B, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::CLOCK_CLKM_DIV_B, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::CLOCK_CLKM_DIV_B, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::CLOCK_CLKM_DIV_B, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::CLOCK_CLKM_DIV_A);
        lcd_cam_csr.rmwf(utra::lcd_cam::CLOCK_CLKM_DIV_A, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::CLOCK_CLKM_DIV_A, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::CLOCK_CLKM_DIV_A, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::CLOCK_CLKM_DIV_A, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::CLOCK_CLK_SEL);
        lcd_cam_csr.rmwf(utra::lcd_cam::CLOCK_CLK_SEL, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::CLOCK_CLK_SEL, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::CLOCK_CLK_SEL, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::CLOCK_CLK_SEL, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::RGB_YUV);
        lcd_cam_csr.wo(utra::lcd_cam::RGB_YUV, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_HOR_PIXEL_NUM);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_HOR_PIXEL_NUM, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_HOR_PIXEL_NUM, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_HOR_PIXEL_NUM, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_HOR_PIXEL_NUM, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_MEM_CLK_EN);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_MEM_CLK_EN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_MEM_CLK_EN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_MEM_CLK_EN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_MEM_CLK_EN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_8BITS_DATA_INV);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_8BITS_DATA_INV, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_8BITS_DATA_INV, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_8BITS_DATA_INV, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_8BITS_DATA_INV, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_TXTORX);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_TXTORX, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_TXTORX, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_TXTORX, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_TXTORX, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_RGB_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_RGB_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_RGB_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_RGB_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_RGB_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_RGB2RGB_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_RGB2RGB_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_RGB2RGB_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_RGB2RGB_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_RGB2RGB_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_YUV2YUV_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_YUV2YUV_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_YUV2YUV_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_YUV2YUV_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_YUV2YUV_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_YUV_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_YUV_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_YUV_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_YUV_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_YUV_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_PROTOCOL_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_PROTOCOL_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_PROTOCOL_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_PROTOCOL_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_PROTOCOL_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_DATA_OUT_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_DATA_OUT_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_DATA_OUT_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_DATA_OUT_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_DATA_OUT_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_DATA_IN_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_DATA_IN_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_DATA_IN_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_DATA_IN_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_DATA_IN_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_MODE_8BITS_ON);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_MODE_8BITS_ON, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_MODE_8BITS_ON, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_MODE_8BITS_ON, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_MODE_8BITS_ON, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_TRANS_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_TRANS_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_TRANS_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_TRANS_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_TRANS_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_YUV_CONV_ENABLE);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_YUV_CONV_ENABLE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_YUV_CONV_ENABLE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_YUV_CONV_ENABLE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_YUV_CONV_ENABLE, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::USER);
        lcd_cam_csr.wo(utra::lcd_cam::USER, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_DOUT_CYCLELEN);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_DOUT_CYCLELEN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_DOUT_CYCLELEN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_DOUT_CYCLELEN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_DOUT_CYCLELEN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_ALWAYS_OUT_EN);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_ALWAYS_OUT_EN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_ALWAYS_OUT_EN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_ALWAYS_OUT_EN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_ALWAYS_OUT_EN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_ENABLE);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_ENABLE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_ENABLE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_ENABLE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_DOUT_BYTE_SWIZZLE_ENABLE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_DOUT_BIT_ORDER);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_DOUT_BIT_ORDER, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_DOUT_BIT_ORDER, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_DOUT_BIT_ORDER, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_DOUT_BIT_ORDER, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_BYTE_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_BYTE_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_BYTE_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_BYTE_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_BYTE_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_UPDATE_REG);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_UPDATE_REG, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_UPDATE_REG, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_UPDATE_REG, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_UPDATE_REG, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_BIT_ORDER);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_BIT_ORDER, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_BIT_ORDER, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_BIT_ORDER, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_BIT_ORDER, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_BYTE_ORDER);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_BYTE_ORDER, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_BYTE_ORDER, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_BYTE_ORDER, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_BYTE_ORDER, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_DOUT);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_DOUT, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_DOUT, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_DOUT, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_DOUT, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_DUMMY);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_DUMMY, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_DUMMY, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_DUMMY, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_DUMMY, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_CMD);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_CMD, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_CMD, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_CMD, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_CMD, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_START);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_START, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_START, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_START, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_START, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_RESET);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_RESET, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_RESET, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_RESET, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_RESET, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_DUMMY_CYCLELEN);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_DUMMY_CYCLELEN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_DUMMY_CYCLELEN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_DUMMY_CYCLELEN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_DUMMY_CYCLELEN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::USER_CMD_2_CYCLE_EN);
        lcd_cam_csr.rmwf(utra::lcd_cam::USER_CMD_2_CYCLE_EN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::USER_CMD_2_CYCLE_EN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::USER_CMD_2_CYCLE_EN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::USER_CMD_2_CYCLE_EN, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::MISC);
        lcd_cam_csr.wo(utra::lcd_cam::MISC, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_RGB_MODE_EN);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_RGB_MODE_EN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_RGB_MODE_EN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_RGB_MODE_EN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_RGB_MODE_EN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_WIRE_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_WIRE_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_WIRE_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_WIRE_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_WIRE_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_VFK_CYCLELEN);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_VFK_CYCLELEN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_VFK_CYCLELEN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_VFK_CYCLELEN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_VFK_CYCLELEN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_VBK_CYCLELEN);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_VBK_CYCLELEN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_VBK_CYCLELEN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_VBK_CYCLELEN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_VBK_CYCLELEN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_NEXT_FRAME_EN);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_NEXT_FRAME_EN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_NEXT_FRAME_EN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_NEXT_FRAME_EN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_NEXT_FRAME_EN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_BK_EN);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_BK_EN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_BK_EN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_BK_EN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_BK_EN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_AFIFO_RESET);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_AFIFO_RESET, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_AFIFO_RESET, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_AFIFO_RESET, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_AFIFO_RESET, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_CD_DATA_SET);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_CD_DATA_SET, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_CD_DATA_SET, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_CD_DATA_SET, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_CD_DATA_SET, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_CD_DUMMY_SET);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_CD_DUMMY_SET, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_CD_DUMMY_SET, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_CD_DUMMY_SET, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_CD_DUMMY_SET, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_CD_CMD_SET);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_CD_CMD_SET, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_CD_CMD_SET, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_CD_CMD_SET, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_CD_CMD_SET, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::MISC_CD_IDLE_EDGE);
        lcd_cam_csr.rmwf(utra::lcd_cam::MISC_CD_IDLE_EDGE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::MISC_CD_IDLE_EDGE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::MISC_CD_IDLE_EDGE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::MISC_CD_IDLE_EDGE, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::RGB_VERTICAL);
        lcd_cam_csr.wo(utra::lcd_cam::RGB_VERTICAL, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_VERTICAL_VA_HEIGHT);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_VERTICAL_VA_HEIGHT, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_VERTICAL_VA_HEIGHT, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_VERTICAL_VA_HEIGHT, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_VERTICAL_VA_HEIGHT, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_VERTICAL_VT_HEIGHT);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_VERTICAL_VT_HEIGHT, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_VERTICAL_VT_HEIGHT, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_VERTICAL_VT_HEIGHT, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_VERTICAL_VT_HEIGHT, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::RGB_HORIZONTAL);
        lcd_cam_csr.wo(utra::lcd_cam::RGB_HORIZONTAL, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_HORIZONTAL_HA_WIDTH);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_HORIZONTAL_HA_WIDTH, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_HORIZONTAL_HA_WIDTH, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_HORIZONTAL_HA_WIDTH, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_HORIZONTAL_HA_WIDTH, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_HORIZONTAL_HT_WIDTH);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_HORIZONTAL_HT_WIDTH, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_HORIZONTAL_HT_WIDTH, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_HORIZONTAL_HT_WIDTH, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_HORIZONTAL_HT_WIDTH, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::RGB_BLANK);
        lcd_cam_csr.wo(utra::lcd_cam::RGB_BLANK, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_BLANK_HB_FRONT);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_BLANK_HB_FRONT, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_BLANK_HB_FRONT, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_BLANK_HB_FRONT, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_BLANK_HB_FRONT, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_BLANK_VB_FRONT);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_BLANK_VB_FRONT, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_BLANK_VB_FRONT, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_BLANK_VB_FRONT, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_BLANK_VB_FRONT, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::RGB_CTRL);
        lcd_cam_csr.wo(utra::lcd_cam::RGB_CTRL, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_CTRL_VSYNC_WIDTH);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_CTRL_VSYNC_WIDTH, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_CTRL_VSYNC_WIDTH, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_CTRL_VSYNC_WIDTH, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_CTRL_VSYNC_WIDTH, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_CTRL_VSYNC_IDLE_POL);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_CTRL_VSYNC_IDLE_POL, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_CTRL_VSYNC_IDLE_POL, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_CTRL_VSYNC_IDLE_POL, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_CTRL_VSYNC_IDLE_POL, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_CTRL_DE_IDLE_POL);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_CTRL_DE_IDLE_POL, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_CTRL_DE_IDLE_POL, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_CTRL_DE_IDLE_POL, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_CTRL_DE_IDLE_POL, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_CTRL_HS_BLANK_EN);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_CTRL_HS_BLANK_EN, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_CTRL_HS_BLANK_EN, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_CTRL_HS_BLANK_EN, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_CTRL_HS_BLANK_EN, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_CTRL_HSYNC_WIDTH);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_CTRL_HSYNC_WIDTH, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_CTRL_HSYNC_WIDTH, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_CTRL_HSYNC_WIDTH, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_CTRL_HSYNC_WIDTH, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_CTRL_HSYNC_IDLE_POL);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_CTRL_HSYNC_IDLE_POL, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_CTRL_HSYNC_IDLE_POL, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_CTRL_HSYNC_IDLE_POL, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_CTRL_HSYNC_IDLE_POL, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::RGB_CTRL_HSYNC_POSITION);
        lcd_cam_csr.rmwf(utra::lcd_cam::RGB_CTRL_HSYNC_POSITION, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::RGB_CTRL_HSYNC_POSITION, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::RGB_CTRL_HSYNC_POSITION, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::RGB_CTRL_HSYNC_POSITION, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::FIRST_CMD_VAL);
        lcd_cam_csr.wo(utra::lcd_cam::FIRST_CMD_VAL, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::FIRST_CMD_VAL_FIRST_CMD_VALUE);
        lcd_cam_csr.rmwf(utra::lcd_cam::FIRST_CMD_VAL_FIRST_CMD_VALUE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::FIRST_CMD_VAL_FIRST_CMD_VALUE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::FIRST_CMD_VAL_FIRST_CMD_VALUE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::FIRST_CMD_VAL_FIRST_CMD_VALUE, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::LATTER_CMD_VAL);
        lcd_cam_csr.wo(utra::lcd_cam::LATTER_CMD_VAL, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::LATTER_CMD_VAL_LATTER_CMD_VALUE);
        lcd_cam_csr.rmwf(utra::lcd_cam::LATTER_CMD_VAL_LATTER_CMD_VALUE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::LATTER_CMD_VAL_LATTER_CMD_VALUE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::LATTER_CMD_VAL_LATTER_CMD_VALUE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::LATTER_CMD_VAL_LATTER_CMD_VALUE, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::DLY_MODE_CFG1);
        lcd_cam_csr.wo(utra::lcd_cam::DLY_MODE_CFG1, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::DLY_MODE_CFG1_CD_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::DLY_MODE_CFG1_CD_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::DLY_MODE_CFG1_CD_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::DLY_MODE_CFG1_CD_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::DLY_MODE_CFG1_CD_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::DLY_MODE_CFG1_DE_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::DLY_MODE_CFG1_DE_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::DLY_MODE_CFG1_DE_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::DLY_MODE_CFG1_DE_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::DLY_MODE_CFG1_DE_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::DLY_MODE_CFG1_HSYNC_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::DLY_MODE_CFG1_HSYNC_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::DLY_MODE_CFG1_HSYNC_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::DLY_MODE_CFG1_HSYNC_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::DLY_MODE_CFG1_HSYNC_MODE, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::DLY_MODE_CFG1_VSYNC_MODE);
        lcd_cam_csr.rmwf(utra::lcd_cam::DLY_MODE_CFG1_VSYNC_MODE, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::DLY_MODE_CFG1_VSYNC_MODE, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::DLY_MODE_CFG1_VSYNC_MODE, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::DLY_MODE_CFG1_VSYNC_MODE, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::DLY_MODE_CFG2);
        lcd_cam_csr.wo(utra::lcd_cam::DLY_MODE_CFG2, foo);

        let foo = lcd_cam_csr.r(utra::lcd_cam::TRANS_BUFF_CFG);
        lcd_cam_csr.wo(utra::lcd_cam::TRANS_BUFF_CFG, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::TRANS_BUFF_CFG_TRANS_BUFFER_ENA);
        lcd_cam_csr.rmwf(utra::lcd_cam::TRANS_BUFF_CFG_TRANS_BUFFER_ENA, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::TRANS_BUFF_CFG_TRANS_BUFFER_ENA, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::TRANS_BUFF_CFG_TRANS_BUFFER_ENA, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::TRANS_BUFF_CFG_TRANS_BUFFER_ENA, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::DATA_DBG);
        lcd_cam_csr.wo(utra::lcd_cam::DATA_DBG, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::DATA_DBG_DBG_DATA_RELPACE_ENA);
        lcd_cam_csr.rmwf(utra::lcd_cam::DATA_DBG_DBG_DATA_RELPACE_ENA, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::DATA_DBG_DBG_DATA_RELPACE_ENA, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::DATA_DBG_DBG_DATA_RELPACE_ENA, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::DATA_DBG_DBG_DATA_RELPACE_ENA, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::DATA_DBG_DBG_DATA);
        lcd_cam_csr.rmwf(utra::lcd_cam::DATA_DBG_DBG_DATA, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::DATA_DBG_DBG_DATA, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::DATA_DBG_DBG_DATA, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::DATA_DBG_DBG_DATA, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::BW_MONITOR_DBG);
        lcd_cam_csr.wo(utra::lcd_cam::BW_MONITOR_DBG, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::BW_MONITOR_DBG_BW_MONITORE_ENA);
        lcd_cam_csr.rmwf(utra::lcd_cam::BW_MONITOR_DBG_BW_MONITORE_ENA, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::BW_MONITOR_DBG_BW_MONITORE_ENA, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::BW_MONITOR_DBG_BW_MONITORE_ENA, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::BW_MONITOR_DBG_BW_MONITORE_ENA, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::BW_MONITOR_DBG_INVALID_RD_NUMBER);
        lcd_cam_csr.rmwf(utra::lcd_cam::BW_MONITOR_DBG_INVALID_RD_NUMBER, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::BW_MONITOR_DBG_INVALID_RD_NUMBER, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::BW_MONITOR_DBG_INVALID_RD_NUMBER, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::BW_MONITOR_DBG_INVALID_RD_NUMBER, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::INT_ENA);
        lcd_cam_csr.wo(utra::lcd_cam::INT_ENA, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_ENA_VSYNC_INT_ENA);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_ENA_VSYNC_INT_ENA, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_ENA_VSYNC_INT_ENA, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_ENA_VSYNC_INT_ENA, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_ENA_VSYNC_INT_ENA, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_ENA_TRANS_DONE_INT_ENA);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_ENA_TRANS_DONE_INT_ENA, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_ENA_TRANS_DONE_INT_ENA, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_ENA_TRANS_DONE_INT_ENA, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_ENA_TRANS_DONE_INT_ENA, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_ENA_UNDERRUN_INT_ENA);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_ENA_UNDERRUN_INT_ENA, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_ENA_UNDERRUN_INT_ENA, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_ENA_UNDERRUN_INT_ENA, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_ENA_UNDERRUN_INT_ENA, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::INT_RAW);
        lcd_cam_csr.wo(utra::lcd_cam::INT_RAW, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_RAW_VSYNC_INT_RAW);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_RAW_VSYNC_INT_RAW, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_RAW_VSYNC_INT_RAW, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_RAW_VSYNC_INT_RAW, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_RAW_VSYNC_INT_RAW, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_RAW_TRANS_DONE_INT_RAW);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_RAW_TRANS_DONE_INT_RAW, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_RAW_TRANS_DONE_INT_RAW, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_RAW_TRANS_DONE_INT_RAW, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_RAW_TRANS_DONE_INT_RAW, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_RAW_UNDERRUN_INT_RAW);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_RAW_UNDERRUN_INT_RAW, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_RAW_UNDERRUN_INT_RAW, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_RAW_UNDERRUN_INT_RAW, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_RAW_UNDERRUN_INT_RAW, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::INT_ST);
        lcd_cam_csr.wo(utra::lcd_cam::INT_ST, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_ST_VSYNC_INT_ST);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_ST_VSYNC_INT_ST, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_ST_VSYNC_INT_ST, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_ST_VSYNC_INT_ST, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_ST_VSYNC_INT_ST, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_ST_TRANS_DONE_INT_ST);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_ST_TRANS_DONE_INT_ST, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_ST_TRANS_DONE_INT_ST, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_ST_TRANS_DONE_INT_ST, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_ST_TRANS_DONE_INT_ST, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_ST_UNDERRUN_INT_ST);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_ST_UNDERRUN_INT_ST, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_ST_UNDERRUN_INT_ST, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_ST_UNDERRUN_INT_ST, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_ST_UNDERRUN_INT_ST, baz);

        let foo = lcd_cam_csr.r(utra::lcd_cam::INT_CLR);
        lcd_cam_csr.wo(utra::lcd_cam::INT_CLR, foo);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_CLR_VSYNC_INT_CLR);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_CLR_VSYNC_INT_CLR, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_CLR_VSYNC_INT_CLR, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_CLR_VSYNC_INT_CLR, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_CLR_VSYNC_INT_CLR, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_CLR_TRANS_DONE_INT_CLR);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_CLR_TRANS_DONE_INT_CLR, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_CLR_TRANS_DONE_INT_CLR, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_CLR_TRANS_DONE_INT_CLR, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_CLR_TRANS_DONE_INT_CLR, baz);
        let bar = lcd_cam_csr.rf(utra::lcd_cam::INT_CLR_UNDERRUN_INT_CLR);
        lcd_cam_csr.rmwf(utra::lcd_cam::INT_CLR_UNDERRUN_INT_CLR, bar);
        let mut baz = lcd_cam_csr.zf(utra::lcd_cam::INT_CLR_UNDERRUN_INT_CLR, bar);
        baz |= lcd_cam_csr.ms(utra::lcd_cam::INT_CLR_UNDERRUN_INT_CLR, 1);
        lcd_cam_csr.wfo(utra::lcd_cam::INT_CLR_UNDERRUN_INT_CLR, baz);
  }
}
