#![allow(unsafe_op_in_unsafe_fn)]
// DMA-capable, identity-mapped allocator for the prebuilt wireless libraries.
// All C-side allocations come from a reserved VA==PA HP-SRAM arena so
// descriptors and packet buffers are valid for the WiFi DMA engine.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering};

const ARENA_BASE: usize = 0x2f00_8000;
const ARENA_SIZE: usize = 68 * 1024;
const SMALL_ARENA_SIZE: usize = 8 * 1024;
const SMALL_ALLOC_MAX: usize = 512;
const STATIC_DMA_BASE: usize = 0x2f00_7000;
const EB_LIST_INIT: [u32; 55] = [
    0x00000000, 0x00000000, 0x00000000, 0x00000000, 0x00000000, 0x00000000,
    0x00002000, 0x00000001, 0x00000028, 0x00000020, 0x00000000, 0x00000000,
    0x00000002, 0x00000008, 0x00000020, 0x00000000, 0x00000000, 0x00000003,
    0x00000008, 0x00000020, 0x00000000, 0x00000000, 0x00000004, 0x00000008,
    0x00000020, 0x00000000, 0x00200000, 0x00040005, 0x00000000, 0x00000000,
    0x00000000, 0x00000000, 0x00000006, 0x00000000, 0x00000000, 0x00000000,
    0x00000000, 0x00000007, 0x00000000, 0x00000040, 0x00000000, 0x00000000,
    0x00000008, 0x00000000, 0x0000000a, 0x00000000, 0x00002000, 0x00000009,
    0x00000028, 0x00000000, 0x00000000, 0x00002000, 0x0000000a, 0x00000028,
    0x00000002,
];
const ALIGN: usize = 16;

#[repr(C)]
struct Block {
    size: usize,
    next: *mut Block,
    // Keep the returned payload 16-byte aligned for WiFi DMA descriptors.
    padding: [usize; 2],
}

static mut INITIALIZED: bool = false;
static mut RANGE: Option<xous::MemoryRange> = None;
static mut FREE_SMALL: *mut Block = core::ptr::null_mut();
static mut FREE_LARGE: *mut Block = core::ptr::null_mut();
static LOCK: AtomicBool = AtomicBool::new(false);

fn lock() {
    while LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        core::hint::spin_loop();
    }
}
fn unlock() { LOCK.store(false, Ordering::Release); }

/// Use an explicit VA==PA HP-SRAM mapping so CPU and DMA see the same
/// physical addresses.
pub fn init() -> Result<(), ()> {
    unsafe {
        let dma = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2034_8000),
            Some(xous::MemoryAddress::new(0x2034_8000).unwrap()),
            0x1000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        ).map_err(|e| { log::error!("esp-wifi: AXI DMA register map failed {:?}", e); })?;
        let regs = dma.as_mut_ptr() as *mut u32;
        // AXI_DMA_INTR_MEM_START/END and EXTR_MEM_START/END. Without these
        // writes the default range starts at 0x30100000 and excludes the
        // HP-SRAM arena, so scan traffic never reaches the CPU.
        for (offset, value) in [
            (0x27c, 0x2f00_0000usize),
            (0x280, 0x2f08_0000usize),
            (0x284, 0x5000_0000usize),
            (0x288, 0x5100_0000usize),
        ] {
            regs.add(offset / 4).write_volatile(value as u32);
        }
        if INITIALIZED {
            return Ok(());
        }
        let range = xous::syscall::map_memory(
            xous::MemoryAddress::new(ARENA_BASE),
            Some(xous::MemoryAddress::new(ARENA_BASE).unwrap()),
            ARENA_SIZE,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        ).map_err(|e| { log::error!("esp-wifi: dynamic DMA map failed {:?}", e); })?;
        RANGE = Some(range);
        xous::syscall::map_memory(
            xous::MemoryAddress::new(STATIC_DMA_BASE),
            Some(xous::MemoryAddress::new(STATIC_DMA_BASE).unwrap()),
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        ).map_err(|e| { log::error!("esp-wifi: static DMA map failed {:?}", e); })?;
        core::ptr::write_bytes(STATIC_DMA_BASE as *mut u8, 0, 4096);
        core::ptr::copy_nonoverlapping(EB_LIST_INIT.as_ptr(), (STATIC_DMA_BASE + 0x300) as *mut u32, EB_LIST_INIT.len());
        let small = ARENA_BASE as *mut Block;
        core::ptr::write(small, Block {
            size: SMALL_ARENA_SIZE - core::mem::size_of::<Block>(),
            next: core::ptr::null_mut(),
            padding: [0; 2],
        });
        let large = (ARENA_BASE as *mut u8).add(SMALL_ARENA_SIZE) as *mut Block;
        core::ptr::write(large, Block {
            size: ARENA_SIZE - SMALL_ARENA_SIZE - core::mem::size_of::<Block>(),
            next: core::ptr::null_mut(),
            padding: [0; 2],
        });
        INITIALIZED = true;
        FREE_SMALL = small;
        FREE_LARGE = large;
        log::info!("esp-wifi: DMA arena at {:08x} ({} KiB), va={:p}", ARENA_BASE, ARENA_SIZE / 1024, small);
        Ok(())
    }
}

pub fn arena_base() -> usize {
    ARENA_BASE
}

pub fn arena_size() -> usize { ARENA_SIZE }
pub fn static_base() -> usize { STATIC_DMA_BASE }

fn align_up(v: usize) -> usize { (v + ALIGN - 1) & !(ALIGN - 1) }

fn alloc(size: usize) -> *mut u8 {
    if size == 0 {
        return core::ptr::null_mut();
    }
    unsafe {
        if !INITIALIZED && init().is_err() {
            return core::ptr::null_mut();
        }
        lock();
        let needed = align_up(size);
        let primary = if needed <= SMALL_ALLOC_MAX { &raw mut FREE_SMALL } else { &raw mut FREE_LARGE };
        let fallback = if needed <= SMALL_ALLOC_MAX { &raw mut FREE_LARGE } else { core::ptr::null_mut() };
        for head in [primary, fallback] {
            if head.is_null() {
                continue;
            }
            let mut prev: *mut Block = core::ptr::null_mut();
            let mut cur = *head;
            while !cur.is_null() {
                let bsize = (*cur).size;
                if bsize >= needed {
                    let leftover = bsize - needed;
                    if leftover >= core::mem::size_of::<Block>() + ALIGN {
                        let split = (cur as *mut u8).add(core::mem::size_of::<Block>() + needed) as *mut Block;
                        core::ptr::write(split, Block {
                            size: leftover - core::mem::size_of::<Block>(),
                            next: (*cur).next,
                            padding: [0; 2],
                        });
                        if prev.is_null() { *head = split } else { (*prev).next = split }
                        (*cur).size = needed;
                    } else if prev.is_null() {
                        *head = (*cur).next;
                    } else {
                        (*prev).next = (*cur).next;
                    }
                    unlock();
                    return (cur as *mut u8).add(core::mem::size_of::<Block>());
                }
                prev = cur;
                cur = (*cur).next;
            }
        }
        unlock();
        core::ptr::null_mut()
    }
}

fn block_of(p: *mut u8) -> *mut Block { unsafe { (p as *mut Block).sub(1) } }

pub fn dealloc(p: *mut u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        lock();
        let b = block_of(p);
        let head = if (b as usize) < ARENA_BASE + SMALL_ARENA_SIZE {
            &raw mut FREE_SMALL
        } else {
            &raw mut FREE_LARGE
        };
        let mut prev: *mut Block = core::ptr::null_mut();
        let mut cur = *head;
        while !cur.is_null() && (cur as usize) < (b as usize) {
            prev = cur;
            cur = (*cur).next;
        }
        (*b).next = cur;
        if prev.is_null() { *head = b } else { (*prev).next = b }
        // Coalesce with the following block.
        if !cur.is_null() && (b as *mut u8).add(core::mem::size_of::<Block>() + (*b).size) == cur as *mut u8 {
            (*b).size += core::mem::size_of::<Block>() + (*cur).size;
            (*b).next = (*cur).next;
        }
        // Coalesce with the preceding block.
        if !prev.is_null() && (prev as *mut u8).add(core::mem::size_of::<Block>() + (*prev).size) == b as *mut u8 {
            (*prev).size += core::mem::size_of::<Block>() + (*b).size;
            (*prev).next = (*b).next;
        }
        unlock();
    }
}

fn free_total() -> usize {
    unsafe {
        let mut total = 0;
        for head in [&raw const FREE_SMALL, &raw const FREE_LARGE] {
            let mut cur = *head;
            while !cur.is_null() {
                total += (*cur).size;
                cur = (*cur).next;
            }
        }
        total
    }
}

#[no_mangle]
pub extern "C" fn malloc(size: usize) -> *mut c_void {
    let p = alloc(size) as *mut c_void;
    if p.is_null() {
        log::error!("esp-wifi: DMA allocation failed size={} free={}", size, free_total());
    }
    p
}

#[no_mangle]
pub extern "C" fn free(p: *mut c_void) { dealloc(p as *mut u8) }

#[no_mangle]
pub extern "C" fn calloc(n: usize, size: usize) -> *mut c_void {
    let p = alloc(n.saturating_mul(size));
    if p.is_null() {
        log::error!("esp-wifi: DMA calloc failed size={} free={}", n.saturating_mul(size), free_total());
    } else {
        unsafe { core::ptr::write_bytes(p, 0, n.saturating_mul(size)) };
    }
    p as *mut c_void
}

#[no_mangle]
pub extern "C" fn realloc(p: *mut c_void, size: usize) -> *mut c_void {
    if p.is_null() {
        return malloc(size);
    }
    if size == 0 {
        dealloc(p as *mut u8);
        return core::ptr::null_mut();
    }
    let np = alloc(size);
    if !np.is_null() {
        unsafe {
            let old = block_of(p as *mut u8);
            let copy = (*old).size.min(size);
            core::ptr::copy_nonoverlapping(p as *const u8, np, copy);
        }
        dealloc(p as *mut u8);
    }
    np as *mut c_void
}

#[no_mangle]
pub extern "C" fn _malloc_internal(size: usize) -> *mut c_void { malloc(size) }
#[no_mangle]
pub extern "C" fn _calloc_internal(n: usize, size: usize) -> *mut c_void { calloc(n, size) }
#[no_mangle]
pub extern "C" fn _zalloc_internal(size: usize) -> *mut c_void { calloc(1, size) }
#[no_mangle]
pub extern "C" fn _realloc_internal(p: *mut c_void, size: usize) -> *mut c_void { realloc(p, size) }
#[no_mangle]
pub extern "C" fn _wifi_malloc(size: usize) -> *mut c_void { malloc(size) }
#[no_mangle]
pub extern "C" fn _wifi_calloc(n: usize, size: usize) -> *mut c_void { calloc(n, size) }
#[no_mangle]
pub extern "C" fn _wifi_zalloc(size: usize) -> *mut c_void { calloc(1, size) }
#[no_mangle]
pub extern "C" fn _wifi_realloc(p: *mut c_void, size: usize) -> *mut c_void { realloc(p, size) }

#[no_mangle]
pub extern "C" fn _get_free_heap_size() -> u32 { free_total() as u32 }

#[no_mangle]
pub unsafe extern "C" fn memcpy(dst: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    let d = dst as *mut u8;
    let s = src as *const u8;
    // The S31 WiFi key table does not implement byte-write semantics.
    // Preserve whole registers for aligned word copies.
    if (d as usize) >= 0x2010_5800 && (d as usize) < 0x2010_5a00
        && (d as usize) & 3 == 0 && n & 3 == 0
    {
        let mut offset = 0;
        while offset < n {
            core::ptr::write_volatile(
                d.add(offset) as *mut u32,
                core::ptr::read_unaligned(s.add(offset) as *const u32),
            );
            offset += 4;
        }
        return dst;
    }
    for i in 0..n {
        core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dst: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    let d = dst as *mut u8;
    let s = src as *const u8;
    if (d as usize) <= (s as usize) {
        for i in 0..n {
            core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
        }
    } else {
        for i in (0..n).rev() {
            core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
        }
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memset(dst: *mut c_void, c: i32, n: usize) -> *mut c_void {
    let d = dst as *mut u8;
    for i in 0..n {
        core::ptr::write_volatile(d.add(i), c as u8);
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    let aa = core::slice::from_raw_parts(a as *const u8, n);
    let bb = core::slice::from_raw_parts(b as *const u8, n);
    for i in 0..n {
        if aa[i] != bb[i] {
            return aa[i] as i32 - bb[i] as i32;
        }
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
    let mut n = 0;
    while *s.add(n) != 0 { n += 1; }
    n
}

#[no_mangle]
pub unsafe extern "C" fn strnlen(s: *const u8, max: usize) -> usize {
    let mut n = 0;
    while n < max && *s.add(n) != 0 { n += 1; }
    n
}

#[no_mangle]
pub unsafe extern "C" fn strcmp(a: *const u8, b: *const u8) -> i32 {
    let mut i = 0;
    loop {
        let x = *a.add(i);
        let y = *b.add(i);
        if x != y { return x as i32 - y as i32; }
        if x == 0 { return 0; }
        i += 1;
    }
}

#[no_mangle]
pub unsafe extern "C" fn strncmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    for i in 0..n {
        let x = *a.add(i);
        let y = *b.add(i);
        if x != y { return x as i32 - y as i32; }
        if x == 0 { return 0; }
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn strcpy(dst: *mut u8, src: *const u8) -> *mut u8 {
    let mut i = 0;
    loop {
        let c = *src.add(i);
        *dst.add(i) = c;
        if c == 0 { break; }
        i += 1;
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn strncpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let mut i = 0;
    while i < n {
        let c = *src.add(i);
        *dst.add(i) = c;
        i += 1;
        if c == 0 { break; }
    }
    while i < n {
        *dst.add(i) = 0;
        i += 1;
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn strcat(dst: *mut u8, src: *const u8) -> *mut u8 {
    let end = dst.add(strlen(dst));
    strcpy(end, src);
    dst
}

#[no_mangle]
pub unsafe extern "C" fn strchr(s: *const u8, c: i32) -> *mut u8 {
    let mut i = 0;
    loop {
        let x = *s.add(i);
        if x == c as u8 { return s.add(i) as *mut u8; }
        if x == 0 { break; }
        i += 1;
    }
    if c == 0 { return s.add(i) as *mut u8; }
    core::ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn strrchr(s: *const u8, c: i32) -> *mut u8 {
    let mut found = core::ptr::null_mut();
    let mut i = 0;
    loop {
        let x = *s.add(i);
        if x == c as u8 { found = s.add(i) as *mut u8; }
        if x == 0 { break; }
        i += 1;
    }
    found
}

#[no_mangle]
pub unsafe extern "C" fn strstr(hay: *const u8, needle: *const u8) -> *mut u8 {
    let n = strlen(needle);
    if n == 0 { return hay as *mut u8; }
    let h = strlen(hay);
    for i in 0..=h.saturating_sub(n) {
        if memcmp(hay.add(i) as *const c_void, needle as *const c_void, n) == 0 {
            return hay.add(i) as *mut u8;
        }
    }
    core::ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn strcasecmp(a: *const u8, b: *const u8) -> i32 {
    let mut i = 0;
    loop {
        let x = *a.add(i);
        let y = *b.add(i);
        let lx = x.to_ascii_lowercase();
        let ly = y.to_ascii_lowercase();
        if lx != ly { return lx as i32 - ly as i32; }
        if x == 0 { return 0; }
        i += 1;
    }
}

#[no_mangle]
pub unsafe extern "C" fn strtol(s: *const u8, end: *mut *mut u8, base: i32) -> i64 {
    let mut i = 0;
    while *s.add(i) == b' ' || *s.add(i) == b'\t' { i += 1; }
    let mut neg = false;
    if *s.add(i) == b'-' { neg = true; i += 1; }
    let mut v = 0i64;
    while i < 256 {
        let c = *s.add(i);
        let d = match c {
            b'0'..=b'9' => (c - b'0') as i32,
            b'a'..=b'z' => (c - b'a' + 10) as i32,
            b'A'..=b'Z' => (c - b'A' + 10) as i32,
            _ => break,
        };
        if d >= base { break; }
        v = v * base as i64 + d as i64;
        i += 1;
    }
    if !end.is_null() { *end = s.add(i) as *mut u8; }
    if neg { -v } else { v }
}

#[no_mangle]
pub extern "C" fn __assert_func(_file: *const u8, _line: i32, _func: *const u8, _expr: *const u8) -> ! {
    xous::terminate_process(1)
}

