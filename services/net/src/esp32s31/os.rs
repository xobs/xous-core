#![allow(unsafe_op_in_unsafe_fn)]
// Rust OS adaptation for the prebuilt ESP32-S31 WiFi libraries.

use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::thread::{self, ThreadId};

use super::ffi::*;

const MODEM_SYSCON: usize = 0x2010_9C00;
const MODEM_LPCON_CLK_CONF: usize = 0x2010_F018;
const MODEM_LPCON_POWER_ST: usize = 0x2010_F020;
const MODEM_LPCON_RST_CONF: usize = 0x2010_F024;
const MODEM_SYSCON_POWER_ST: usize = 0x0c;
const CLK_CONF1: usize = 0x14;
const MODEM_RST_CONF: usize = 0x10;
const WIFI_CLK_BITS: u32 = 0x0038_e7ff;

fn modem() -> *mut u32 { MODEM_SYSCON as *mut u32 }

unsafe fn rmw(reg: *mut u32, set: u32, clear: u32) {
    let v = core::ptr::read_volatile(reg);
    core::ptr::write_volatile(reg, (v & !clear) | set);
}

fn now_ms() -> u64 {
    monotonic_ms()
}

fn wait_ms(ms: u32) {
    if ms == OSI_FUNCS_TIME_BLOCKING {
        loop {
            std::thread::yield_now();
        }
    } else if ms != 0 {
        let start = now_ms();
        while now_ms().saturating_sub(start) < ms as u64 {
            std::thread::yield_now();
        }
    } else {
        std::thread::yield_now();
    }
}

pub fn rand32() -> u32 {
    static TRNG_PAGE: AtomicUsize = AtomicUsize::new(0);
    let mut page = TRNG_PAGE.load(Ordering::Relaxed);
    if page == 0 {
        page = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2081_4000),
            Some(xous::MemoryAddress::new(0x2081_4000).unwrap()),
            4096,
            xous::MemoryFlags::R,
        )
        .expect("couldn't map TRNG CSR range")
        .as_ptr() as usize;
        TRNG_PAGE.store(page, Ordering::Relaxed);
    }
    unsafe { core::ptr::read_volatile((page + 0x48) as *const u32) }
}

// --------------------------------------------------------------------------
// Recursive mutexes and spinlocks

struct RMutex {
    state: Mutex<(Option<ThreadId>, usize)>,
}
impl RMutex {
    const fn new() -> Self {
        Self { state: Mutex::new((None, 0)) }
    }
    fn lock(&self) -> i32 {
        let id = thread::current().id();
        let mut waited = false;
        loop {
            let mut state = self.state.lock().unwrap();
            match *state {
                (None, _) => {
                    *state = (Some(id), 1);
                    if waited { log::info!("esp-wifi: mutex acquired {:08x} {:?}", self as *const RMutex as usize, id); }
                    return 1;
                }
                (Some(owner), count) if owner == id => {
                    *state = (Some(owner), count + 1);
                    if waited { log::info!("esp-wifi: mutex acquired {:08x} {:?}", self as *const RMutex as usize, id); }
                    return 1;
                }
                _ => {
                    if !waited { log::info!("esp-wifi: mutex wait {:08x} {:?}", self as *const RMutex as usize, id); }
                    waited = true;
                    drop(state);
                    std::thread::yield_now();
                }
            }
        }
    }
    fn unlock(&self) -> i32 {
        let id = thread::current().id();
        let mut state = self.state.lock().unwrap();
        match *state {
            (Some(owner), count) if owner == id => {
                *state = if count == 1 { (None, 0) } else { (Some(owner), count - 1) };
                1
            }
            _ => 0,
        }
    }
}

unsafe extern "C" fn mutex_new() -> *mut c_void { Box::into_raw(Box::new(RMutex::new())) as *mut c_void }
unsafe extern "C" fn mutex_delete(p: *mut c_void) {
    if !p.is_null() {
        drop(Box::from_raw(p as *mut RMutex));
    }
}
unsafe extern "C" fn mutex_lock(p: *mut c_void) -> i32 { (*(p as *mut RMutex)).lock() }
unsafe extern "C" fn mutex_unlock(p: *mut c_void) -> i32 { (*(p as *mut RMutex)).unlock() }

// --------------------------------------------------------------------------
// Counting semaphores

struct Sem {
    count: Mutex<usize>,
    max: usize,
}
unsafe extern "C" fn sem_create(max: u32, init: u32) -> *mut c_void {
    log::info!("esp-wifi: sem_create max={} init={}", max, init);
    Box::into_raw(Box::new(Sem { count: Mutex::new(init as usize), max: max as usize })) as *mut c_void
}
unsafe extern "C" fn sem_delete(p: *mut c_void) {
    if !p.is_null() {
        drop(Box::from_raw(p as *mut Sem));
    }
}
unsafe extern "C" fn sem_take(p: *mut c_void, block: u32) -> i32 {
    let s = &*(p as *mut Sem);
    let start = now_ms();
    loop {
        {
            let mut count = s.count.lock().unwrap();
            if *count > 0 {
                *count -= 1;
                return 1;
            }
        }
        if block == 0 {
            return 0;
        }
        if block != OSI_FUNCS_TIME_BLOCKING && now_ms().saturating_sub(start) >= block.saturating_mul(10) as u64 {
            return 0;
        }
        std::thread::yield_now();
    }
}
unsafe extern "C" fn sem_give(p: *mut c_void) -> i32 {
    let s = &*(p as *mut Sem);
    let mut count = s.count.lock().unwrap();
    if *count < s.max {
        *count += 1;
        1
    } else {
        0
    }
}
unsafe extern "C" fn wifi_thread_semphr_get() -> *mut c_void {
    static SEMS: Mutex<Option<HashMap<std::thread::ThreadId, usize>>> = Mutex::new(None);
    let mut guard = SEMS.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    let id = std::thread::current().id();
    let sem = *map.entry(id).or_insert_with(|| sem_create(0xffff_ffff, 0) as usize) as *mut c_void;
    sem
}

// --------------------------------------------------------------------------
// Queues

struct Queue {
    q: Mutex<VecDeque<Vec<u8>>>,
    capacity: usize,
    item_size: usize,
}
impl Queue {
    fn send(&self, item: *const c_void, front: bool, block: u32) -> i32 {
        let start = now_ms();
        loop {
            if self.q.lock().unwrap().len() < self.capacity {
                let data = unsafe { core::slice::from_raw_parts(item as *const u8, self.item_size) }.to_vec();
                if front { self.q.lock().unwrap().push_front(data) } else { self.q.lock().unwrap().push_back(data) };
                return 1;
            }
            if block == 0 {
                return 0;
            }
            if block != OSI_FUNCS_TIME_BLOCKING && now_ms().saturating_sub(start) >= block.saturating_mul(10) as u64 {
                return 0;
            }
            std::thread::yield_now();
        }
    }
    fn recv(&self, item: *mut c_void, block: u32) -> i32 {
        let start = now_ms();
        loop {
            if let Some(data) = self.q.lock().unwrap().pop_front() {
                unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), item as *mut u8, self.item_size) };
                return 1;
            }
            if block == 0 {
                return 0;
            }
            if block != OSI_FUNCS_TIME_BLOCKING && now_ms().saturating_sub(start) >= block.saturating_mul(10) as u64 {
                return 0;
            }
            std::thread::yield_now();
        }
    }
}

unsafe extern "C" fn queue_create(len: u32, item_size: u32) -> *mut c_void {
    log::info!("esp-wifi: queue_create len={} item={}", len, item_size);
    Box::into_raw(Box::new(Queue { q: Mutex::new(VecDeque::new()), capacity: len as usize, item_size: item_size as usize }))
        as *mut c_void
}
unsafe extern "C" fn queue_delete(p: *mut c_void) {
    if !p.is_null() {
        drop(Box::from_raw(p as *mut Queue));
    }
}
unsafe extern "C" fn queue_send(q: *mut c_void, item: *const c_void, block: u32) -> i32 {
    (*(q as *mut Queue)).send(item, false, block)
}
unsafe extern "C" fn queue_send_from_isr(q: *mut c_void, item: *const c_void, _hptw: *mut c_void) -> i32 {
    (*(q as *mut Queue)).send(item, false, 0)
}
unsafe extern "C" fn queue_send_to_back(q: *mut c_void, item: *const c_void, block: u32) -> i32 {
    (*(q as *mut Queue)).send(item, false, block)
}
unsafe extern "C" fn queue_send_to_front(q: *mut c_void, item: *const c_void, block: u32) -> i32 {
    (*(q as *mut Queue)).send(item, true, block)
}
unsafe extern "C" fn queue_recv(q: *mut c_void, item: *mut c_void, block: u32) -> i32 {
    (*(q as *mut Queue)).recv(item, block)
}
unsafe extern "C" fn queue_msg_waiting(q: *mut c_void) -> u32 { (*(q as *mut Queue)).q.lock().unwrap().len() as u32 }
#[repr(C)]
struct WifiQueue {
    handle: *mut c_void,
    storage: *mut c_void,
}

unsafe extern "C" fn wifi_create_queue(len: i32, item_size: i32) -> *mut c_void {
    let handle = queue_create(len as u32, item_size as u32);
    if handle.is_null() {
        return core::ptr::null_mut();
    }
    Box::into_raw(Box::new(WifiQueue { handle, storage: core::ptr::null_mut() })) as *mut c_void
}
unsafe extern "C" fn wifi_delete_queue(queue: *mut c_void) {
    if !queue.is_null() {
        let wrapper = Box::from_raw(queue as *mut WifiQueue);
        queue_delete(wrapper.handle);
    }
}

// --------------------------------------------------------------------------
// Event groups

struct EventGroup {
    bits: Mutex<u32>,
}
unsafe extern "C" fn event_group_create() -> *mut c_void { Box::into_raw(Box::new(EventGroup { bits: Mutex::new(0) })) as *mut c_void }
unsafe extern "C" fn event_group_delete(p: *mut c_void) {
    if !p.is_null() {
        drop(Box::from_raw(p as *mut EventGroup));
    }
}
unsafe extern "C" fn event_group_set_bits(p: *mut c_void, bits: u32) -> u32 {
    let g = &*(p as *mut EventGroup);
    let mut b = g.bits.lock().unwrap();
    *b |= bits;
    *b
}
unsafe extern "C" fn event_group_clear_bits(p: *mut c_void, bits: u32) -> u32 {
    let g = &*(p as *mut EventGroup);
    let mut b = g.bits.lock().unwrap();
    let previous = *b;
    *b &= !bits;
    previous
}
unsafe extern "C" fn event_group_wait_bits(p: *mut c_void, mask: u32, clear: i32, all: i32, block: u32) -> u32 {
    let g = &*(p as *mut EventGroup);
    let start = now_ms();
    loop {
        let current = *g.bits.lock().unwrap();
        let matched = if all != 0 { current & mask == mask } else { current & mask != 0 };
        if matched {
            if clear != 0 {
                event_group_clear_bits(p, mask);
            }
            return current;
        }
        if block == 0 {
            return current;
        }
        if block != OSI_FUNCS_TIME_BLOCKING && now_ms().saturating_sub(start) >= block.saturating_mul(10) as u64 {
            return current;
        }
        std::thread::yield_now();
    }
}

// --------------------------------------------------------------------------
// Tasks and timers

static TASK_HANDLES: Mutex<Option<HashMap<ThreadId, usize>>> = Mutex::new(None);

unsafe extern "C" fn task_create(func: FnPtr, _name: *const u8, _depth: u32, arg: *mut c_void, _prio: u32, handle: *mut c_void) -> i32 {
    log::info!("esp-wifi: task create {:08x}", func as usize);
    let f: unsafe extern "C" fn(*mut c_void) = core::mem::transmute(func);
    let arg = arg as usize;
    let (id_tx, id_rx) = std::sync::mpsc::channel();
    let task = thread::spawn(move || {
        id_tx.send(thread::current().id()).unwrap();
        f(arg as *mut c_void)
    });
    let task_id = id_rx.recv().unwrap();
    let task_handle = Box::into_raw(Box::new(task)) as usize;
    if !handle.is_null() {
        *(handle as *mut *mut c_void) = task_handle as *mut c_void;
    }
    TASK_HANDLES.lock().unwrap().get_or_insert_with(HashMap::new).insert(task_id, task_handle);
    1
}
unsafe extern "C" fn task_create_pinned(func: FnPtr, name: *const u8, depth: u32, arg: *mut c_void, prio: u32, handle: *mut c_void, _core: u32) -> i32 {
    task_create(func, name, depth, arg, prio, handle)
}
unsafe extern "C" fn task_delete(handle: *mut c_void) {
    if !handle.is_null() {
        let handle_value = handle as usize;
        if let Some(tasks) = TASK_HANDLES.lock().unwrap().as_mut() {
            tasks.retain(|_, value| *value != handle_value);
        }
        drop(Box::from_raw(handle as *mut thread::JoinHandle<()>));
    }
}
unsafe extern "C" fn task_delay(ticks: u32) { wait_ms(ticks.saturating_mul(10)) }
unsafe extern "C" fn task_ms_to_tick(ms: u32) -> i32 { (ms / 10) as i32 }
unsafe extern "C" fn task_get_current_task() -> *mut c_void {
    TASK_HANDLES.lock().unwrap().as_ref()
        .and_then(|tasks| tasks.get(&std::thread::current().id()).copied())
        .unwrap_or(0) as *mut c_void
}
unsafe extern "C" fn task_get_max_priority() -> i32 { 24 }
unsafe extern "C" fn task_yield_from_isr() { xous::yield_slice(); }

struct TimerSpec {
    id: usize,
    cb: usize,
    arg: usize,
    deadline: u64,
    period_ms: u64,
}
static TIMERS: Mutex<Vec<TimerSpec>> = Mutex::new(Vec::new());

pub fn poll_timers() {
    let now = now_ms();
    let mut fire = Vec::new();
    {
        let mut timers = TIMERS.lock().unwrap();
        let mut i = 0;
        while i < timers.len() {
            if timers[i].deadline <= now {
                if timers[i].cb == 0 {
                    i += 1;
                    continue;
                }
                let spec = &timers[i];
                fire.push((spec.cb, spec.arg));
                if spec.period_ms != 0 {
                    timers[i].deadline = now + spec.period_ms;
                    i += 1;
                } else {
                    timers[i].deadline = u64::MAX;
                    i += 1;
                }
            } else {
                i += 1;
            }
        }
    }
    for (cb, arg) in fire {
        if cb == 0 {
            continue;
        }
        let f: unsafe extern "C" fn(*mut c_void) = unsafe { core::mem::transmute(cb) };
        unsafe { f(arg as *mut c_void) };
    }
}

fn timer_thread() {
    log::info!("esp-wifi: timer thread started");
    loop {
        runtime_poll();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

unsafe extern "C" fn timer_setfn(ptimer: *mut c_void, cb: FnPtr, arg: *mut c_void) {
    let id = ptimer as usize;
    let mut timers = TIMERS.lock().unwrap();
    if let Some(t) = timers.iter_mut().find(|t| t.id == id) {
        t.cb = cb as usize;
        t.arg = arg as usize;
    } else {
        timers.push(TimerSpec { id, cb: cb as usize, arg: arg as usize, deadline: u64::MAX, period_ms: 0 });
    }
}
unsafe extern "C" fn timer_arm(ptimer: *mut c_void, timeout: u32, repeat: bool) {
    timer_arm_us(ptimer, timeout.saturating_mul(1000), repeat)
}
fn start_timer_thread() {
    static START: AtomicUsize = AtomicUsize::new(0);
    if START.fetch_add(1, Ordering::Relaxed) == 0 {
        thread::spawn(timer_thread);
    }
}

pub fn init_timers() { start_timer_thread() }

unsafe extern "C" fn timer_arm_us(ptimer: *mut c_void, timeout_us: u32, repeat: bool) {
    let id = ptimer as usize;
    let delay_ms = (timeout_us as u64).saturating_add(999) / 1000;
    let period = if repeat { delay_ms.max(1) } else { 0 };
    let deadline = now_ms() + delay_ms.max(1);
    super::support::scan_trace_pub(*b"TA0\n");
    let mut timers = TIMERS.lock().unwrap();
    if let Some(t) = timers.iter_mut().find(|t| t.id == id) {
        t.deadline = deadline;
        t.period_ms = period;
    } else {
        timers.push(TimerSpec { id, cb: 0, arg: 0, deadline, period_ms: period });
    }
    start_timer_thread();
}
unsafe extern "C" fn timer_disarm(ptimer: *mut c_void) {
    super::support::scan_trace_pub(*b"TD0\n");
    let id = ptimer as usize;
    let mut timers = TIMERS.lock().unwrap();
    if let Some(timer) = timers.iter_mut().find(|timer| timer.id == id) {
        timer.deadline = u64::MAX;
        timer.period_ms = 0;
    }
    drop(timers);
    super::support::scan_trace_pub(*b"TD1\n");
}
unsafe extern "C" fn timer_done(ptimer: *mut c_void) {
    let id = ptimer as usize;
    TIMERS.lock().unwrap().retain(|t| t.id != id);
}
unsafe extern "C" fn esp_timer_get_time() -> i64 { (now_ms() * 1000) as i64 }

pub fn timer_setfn_pub(ptimer: *mut c_void, cb: usize, arg: *mut c_void) {
    unsafe { timer_setfn(ptimer, cb as FnPtr, arg) }
}

pub fn mcycle() -> u32 {
    let value: u32;
    unsafe {
        core::arch::asm!(
            "li a7, 0x0c0de005",
            ".short 0x9002",
            out("a0") value,
            out("a7") _,
            options(nostack),
        );
    }
    value
}

pub fn monotonic_ticks() -> u64 {
    let base = 0x2039_9000usize as *mut u32;
    unsafe {
        core::ptr::write_volatile(base.add(0x4 / 4), 1 << 30);
        while core::ptr::read_volatile(base.add(0x4 / 4)) & (1 << 29) == 0 {}
        let hi = core::ptr::read_volatile(base.add(0x40 / 4)) as u64;
        let lo = core::ptr::read_volatile(base.add(0x44 / 4)) as u64;
        (hi << 32) | lo
    }
}

pub fn monotonic_ms() -> u64 { monotonic_ticks() / 16_000 }

// --------------------------------------------------------------------------
// Interrupts

static ISR_DEPTH: AtomicUsize = AtomicUsize::new(0);
static RUNTIME_LOCK: Mutex<()> = Mutex::new(());
static WIFI_CRITICAL: AtomicUsize = AtomicUsize::new(0);
static mut ISR_HANDLERS: [Option<(usize, usize)>; 32] = [None; 32];

pub fn isr_handler(irq: usize) -> Option<(usize, usize)> {
    unsafe { ISR_HANDLERS.get(irq).copied().flatten() }
}

fn isr_trampoline(irq: usize, _arg: *mut usize) {
    ISR_DEPTH.fetch_add(1, Ordering::AcqRel);
    if let Some((func, arg)) = isr_handler(irq) {
        let f: unsafe extern "C" fn(*mut c_void) = unsafe { core::mem::transmute(func) };
        unsafe { f(arg as *mut c_void) };
    }
    ISR_DEPTH.fetch_sub(1, Ordering::AcqRel);
}

pub fn runtime_poll() {
    let _runtime = RUNTIME_LOCK.lock().unwrap();
    let pending = unsafe { core::ptr::read_volatile(0x2010_4c48 as *const u32) }
        & unsafe { core::ptr::read_volatile(0x2010_4c40 as *const u32) };
    if WIFI_CRITICAL.load(Ordering::Acquire) == 0 && pending != 0 {
        super::backend::sync_dma();
        if let Some((func, arg)) = isr_handler(17) {
            ISR_DEPTH.fetch_add(1, Ordering::AcqRel);
            let f: unsafe extern "C" fn(*mut c_void) = unsafe { core::mem::transmute(func) };
            unsafe { f(arg as *mut c_void) };
            ISR_DEPTH.fetch_sub(1, Ordering::AcqRel);
        }
    }
    poll_timers();
}

unsafe extern "C" fn set_isr(n: i32, f: FnPtr, arg: *mut c_void) {
    log::info!("esp-wifi: set ISR {}", n);
    let irq = n as usize;
    unsafe { ISR_HANDLERS[irq] = Some((f as usize, arg as usize)) };
    // CLIC 17 stays on the raw-pending path: direct and deferred user
    // callbacks both fail to complete the vendor FIQ.
    if irq != 17 {
        if let Err(e) = xous::claim_interrupt(irq, isr_trampoline, core::ptr::null_mut()) {
            log::warn!("esp-wifi: interrupt claim {} failed: {:?}", irq, e);
        }
    }
}
unsafe extern "C" fn clear_intr(_source: u32, _num: u32) {
    // ESP-IDF's clear_intr wrapper is a no-op. Removing the registration here
    // permanently disconnects wDev_ProcessFiq from later MAC events.
}
pub fn route_intr(cpu: i32, source: u32, num: u32) {
    let base = if cpu == 0 { 0x2058_5000usize } else { 0x2058_5800usize };
    unsafe { core::ptr::write_volatile((base + source as usize * 4) as *mut u32, num + 16) };
}

unsafe extern "C" fn set_intr(cpu: i32, source: u32, num: u32, _prio: i32) {
    log::info!("esp-wifi: set intr source={} num={}", source, num);
    route_intr(cpu, source, num);
}
unsafe extern "C" fn ints_on(mask: u32) {
    log::info!("esp-wifi: interrupts on {:08x}", mask);
    for irq in 0..32usize {
        if mask & (1 << irq) != 0 && irq != 17 {
            if let Some((func, arg)) = isr_handler(irq) {
                let f: unsafe extern "C" fn(*mut c_void) = core::mem::transmute(func);
                let _ = (f, arg);
                let result = xous::claim_interrupt(irq, isr_trampoline, arg as *mut usize);
        log::info!("esp-wifi: claim irq {} -> {:?}", irq, result);
            }
        }
    }
}
unsafe extern "C" fn ints_off(mask: u32) {
    log::info!("esp-wifi: interrupts off {:08x}", mask);
    for irq in 0..32usize {
        if mask & (1 << irq) != 0 && irq != 17 {
            xous::rsyscall(xous::SysCall::FreeInterrupt(irq)).ok();
        }
    }
}
unsafe extern "C" fn is_from_isr() -> bool { ISR_DEPTH.load(Ordering::Acquire) != 0 }
unsafe extern "C" fn wifi_int_disable(_mux: *mut c_void) -> u32 {
    WIFI_CRITICAL.fetch_add(1, Ordering::AcqRel) as u32
}

unsafe extern "C" fn wifi_int_restore(_mux: *mut c_void, _state: u32) {
    let previous = WIFI_CRITICAL.load(Ordering::Acquire);
    assert!(previous > 0);
    WIFI_CRITICAL.fetch_sub(1, Ordering::AcqRel);
}

// --------------------------------------------------------------------------
// Clock, PHY, NVS, logging, and small adapters

unsafe extern "C" fn wifi_clock_enable() {
    log::info!("esp-wifi: clock enable");
    unsafe extern "C" { fn modem_clock_module_enable(module: u32); }
    modem_clock_module_enable(5);
    let m = modem();
    rmw(m.add(CLK_CONF1 / 4), 0x003b_e000, 0);
    log::info!(
        "esp-wifi: modem clocks {:08x}/{:08x} {:08x}/{:08x}",
        core::ptr::read_volatile(MODEM_LPCON_CLK_CONF as *const u32),
        core::ptr::read_volatile(MODEM_LPCON_POWER_ST as *const u32),
        core::ptr::read_volatile(m.add(CLK_CONF1 / 4)),
        core::ptr::read_volatile(m.add(MODEM_SYSCON_POWER_ST / 4)),
    );
}
unsafe extern "C" fn wifi_clock_disable() {
    unsafe extern "C" { fn modem_clock_module_disable(module: u32); }
    modem_clock_module_disable(5);
}
unsafe extern "C" fn wifi_reset_mac() {
    log::info!("esp-wifi: MAC reset");
    unsafe extern "C" { fn modem_clock_module_mac_reset(module: u32); }
    unsafe extern "C" { static mut g_wdev_last_desc_reset_ptr: *mut u8; }
    unsafe extern "C" { fn hal_mac_rx_disable(); }
    modem_clock_module_mac_reset(5);
    unsafe {
        core::ptr::write_volatile(g_wdev_last_desc_reset_ptr, 1);
        hal_mac_rx_disable();
    }
    log::info!("esp-wifi: MAC reset done");
}
unsafe extern "C" fn phy_enable() {
    log::info!("esp-wifi: PHY enable");
    wifi_clock_enable();
    esp_phy_enable(1); // PHY_MODEM_WIFI
    log::info!("esp-wifi: PHY core enabled");
    phy_wifi_enable_set(1);
    log::info!("esp-wifi: PHY Wi-Fi enabled");
    set_bb_wdg(true, false, 0x18, 0xaa, false, false, false);
    log::info!("esp-wifi: PHY watchdog set");
}
unsafe extern "C" fn phy_disable() {
    phy_wifi_enable_set(0);
    esp_phy_disable(1);
}
unsafe extern "C" fn phy_update_country_info(country: *const u8) -> i32 {
    log::info!("esp-wifi: update country");
    unsafe extern "C" { fn esp_phy_update_country_info(country: *const u8) -> i32; }
    esp_phy_update_country_info(country)
}
unsafe extern "C" fn read_mac(mac: *mut u8, ifx: u32) -> i32 {
    log::info!("esp-wifi: read MAC interface {}", ifx);
    esp_read_mac(mac, ifx)
}
unsafe extern "C" fn wifi_rtc_enable_iso() {}
unsafe extern "C" fn wifi_rtc_disable_iso() {}
static WIFI_PM_SLEEP_LOCKS: AtomicUsize = AtomicUsize::new(0);
unsafe extern "C" fn wifi_pm_sleep_lock_acquire() {
    WIFI_PM_SLEEP_LOCKS.fetch_add(1, Ordering::AcqRel);
}
unsafe extern "C" fn wifi_pm_sleep_lock_release() {
    let previous = WIFI_PM_SLEEP_LOCKS.fetch_sub(1, Ordering::AcqRel);
    assert!(previous != 0, "unbalanced WiFi sleep-lock release");
}
unsafe extern "C" fn dport_access_stall_other_cpu_start_wrap() {}
unsafe extern "C" fn dport_access_stall_other_cpu_end_wrap() {}
unsafe extern "C" fn env_is_chip() -> bool { true }
unsafe extern "C" fn slowclk_cal_get() -> u32 {
    unsafe extern "C" { fn esp_clk_slowclk_cal_get() -> u32; }
    let value = esp_clk_slowclk_cal_get() >> 7;
    log::info!("esp-wifi: slowclk={}", value);
    value
}
unsafe extern "C" fn wifi_disable_ac_ax() -> bool {
    log::info!("esp-wifi: disable ac/ax");
    false
}
unsafe extern "C" fn retention_attach() -> i32 {
    1 // MAC/BB power-down retention is not configured in this WiFi-only runtime
}
unsafe extern "C" fn retention_detach() -> i32 {
    1
}
unsafe extern "C" fn regdma_link_set_write_wait_content(link: *mut c_void, value: u32, mask: u32) {
    if link.is_null() {
        return;
    }
    let head = unsafe { core::ptr::read_volatile(link as *const u32) };
    let mode = (head >> 16) & 0xf;
    if mode != 2 && mode != 3 { // REGDMA_LINK_MODE_WRITE / WAIT
        return;
    }
    // `link` points at head. Non-branch bodies begin with next/backup;
    // S31 branch bodies begin with five next pointers followed by backup.
    let value_offset = if head & (1 << 28) != 0 { 28 } else { 12 };
    unsafe {
        core::ptr::write_volatile((link as *mut u8).add(value_offset) as *mut u32, value);
        core::ptr::write_volatile((link as *mut u8).add(value_offset + 4) as *mut u32, mask);
    }
}
unsafe extern "C" fn sleep_retention_find_link_by_id(_id: i32) -> *mut c_void {
    log::info!("esp-wifi: retention find link");
    core::ptr::null_mut()
}

unsafe extern "C" fn log_write(level: u32, tag: *const u8, format: *const u8) {
    let tag = if tag.is_null() { "wifi" } else { core::ffi::CStr::from_ptr(tag).to_str().unwrap_or("wifi") };
    let format = if format.is_null() {
        ""
    } else {
        core::ffi::CStr::from_ptr(format).to_str().unwrap_or("<invalid format>")
    };
    log::info!("esp-wifi[{}] {}", tag, format);
}
unsafe extern "C" fn log_writev(level: u32, tag: *const u8, format: *const u8, args: *mut c_void) {
    unsafe extern "C" {
        fn vsnprintf(buf: *mut u8, size: usize, format: *const u8, args: *mut c_void) -> i32;
    }
    let mut buf = [0u8; 256];
    if !format.is_null() {
        vsnprintf(buf.as_mut_ptr(), buf.len(), format, args);
        log_write(level, tag, buf.as_ptr());
    }
}
unsafe extern "C" fn log_timestamp() -> u32 { now_ms() as u32 }

#[repr(C)]
struct TimeVal {
    tv_sec: i32,
    tv_usec: i32,
}
unsafe extern "C" fn get_time(t: *mut TimeVal) -> i32 {
    log::info!("esp-wifi: get_time");
    if !t.is_null() {
        let ms = now_ms();
        (*t).tv_sec = (ms / 1000) as i32;
        (*t).tv_usec = ((ms % 1000) * 1000) as i32;
    }
    0
}
unsafe extern "C" fn get_random(buf: *mut u8, len: usize) -> i32 {
    for i in 0..len {
        *buf.add(i) = rand32() as u8;
    }
    0
}
const ESP_ERR_NVS_NOT_FOUND: i32 = 0x1102;
const ESP_ERR_NVS_TYPE_MISMATCH: i32 = 0x1103;
const ESP_ERR_NVS_READ_ONLY: i32 = 0x1104;
const ESP_ERR_NVS_INVALID_HANDLE: i32 = 0x1107;
const ESP_ERR_NVS_INVALID_LENGTH: i32 = 0x110c;

#[derive(Clone)]
enum NvsValue {
    I8(i8),
    U8(u8),
    U16(u16),
    Blob(Vec<u8>),
}
#[derive(Clone)]
struct NvsHandle {
    namespace: Vec<u8>,
    read_only: bool,
}
#[derive(Default)]
struct NvsStore {
    handles: HashMap<u32, NvsHandle>,
    values: HashMap<(Vec<u8>, Vec<u8>), NvsValue>,
}
static NVS_STORE: Mutex<Option<NvsStore>> = Mutex::new(None);
static NEXT_NVS_HANDLE: AtomicU32 = AtomicU32::new(1);

unsafe fn nvs_key(key: *const u8) -> Vec<u8> {
    if key.is_null() { Vec::new() } else { core::ffi::CStr::from_ptr(key).to_bytes().to_vec() }
}
fn nvs_get_value(handle: u32, key: *const u8) -> Result<NvsValue, i32> {
    let mut guard = NVS_STORE.lock().unwrap();
    let store = guard.get_or_insert_with(NvsStore::default);
    let handle = store.handles.get(&handle).ok_or(ESP_ERR_NVS_INVALID_HANDLE)?;
    let key = unsafe { nvs_key(key) };
    store.values.get(&(handle.namespace.clone(), key)).cloned().ok_or(ESP_ERR_NVS_NOT_FOUND)
}
fn nvs_set_value(handle: u32, key: *const u8, value: NvsValue) -> i32 {
    let mut guard = NVS_STORE.lock().unwrap();
    let store = guard.get_or_insert_with(NvsStore::default);
    let Some(handle) = store.handles.get(&handle) else { return ESP_ERR_NVS_INVALID_HANDLE };
    if handle.read_only { return ESP_ERR_NVS_READ_ONLY; }
    let namespace = handle.namespace.clone();
    let key = unsafe { nvs_key(key) };
    store.values.insert((namespace, key), value);
    0
}
unsafe extern "C" fn nvs_open(name: *const u8, mode: u32, out_handle: *mut u32) -> i32 {
    if name.is_null() || out_handle.is_null() { return -1; }
    let handle = NEXT_NVS_HANDLE.fetch_add(1, Ordering::AcqRel);
    let namespace = core::ffi::CStr::from_ptr(name).to_bytes().to_vec();
    NVS_STORE.lock().unwrap().get_or_insert_with(NvsStore::default).handles.insert(
        handle,
        NvsHandle { namespace, read_only: mode == 0 },
    );
    *out_handle = handle;
    0
}
unsafe extern "C" fn nvs_close(handle: u32) {
    if let Some(store) = NVS_STORE.lock().unwrap().as_mut() {
        store.handles.remove(&handle);
    }
}
unsafe extern "C" fn nvs_commit(handle: u32) -> i32 {
    let guard = NVS_STORE.lock().unwrap();
    if guard.as_ref().and_then(|s| s.handles.get(&handle)).is_some() { 0 } else { ESP_ERR_NVS_INVALID_HANDLE }
}
unsafe extern "C" fn nvs_erase_key(handle: u32, key: *const u8) -> i32 {
    let mut guard = NVS_STORE.lock().unwrap();
    let store = guard.get_or_insert_with(NvsStore::default);
    let Some(handle) = store.handles.get(&handle) else { return ESP_ERR_NVS_INVALID_HANDLE };
    if handle.read_only { return ESP_ERR_NVS_READ_ONLY; }
    let key = (handle.namespace.clone(), nvs_key(key));
    if store.values.remove(&key).is_some() { 0 } else { ESP_ERR_NVS_NOT_FOUND }
}
unsafe extern "C" fn nvs_set_i8(handle: u32, key: *const u8, value: i8) -> i32 {
    nvs_set_value(handle, key, NvsValue::I8(value))
}
unsafe extern "C" fn nvs_set_u8(handle: u32, key: *const u8, value: u8) -> i32 {
    nvs_set_value(handle, key, NvsValue::U8(value))
}
unsafe extern "C" fn nvs_set_u16(handle: u32, key: *const u8, value: u16) -> i32 {
    nvs_set_value(handle, key, NvsValue::U16(value))
}
unsafe extern "C" fn nvs_get_i8(handle: u32, key: *const u8, out: *mut i8) -> i32 {
    match nvs_get_value(handle, key) {
        Ok(NvsValue::I8(value)) if !out.is_null() => { *out = value; 0 }
        Ok(_) => ESP_ERR_NVS_TYPE_MISMATCH,
        Err(error) => error,
    }
}
unsafe extern "C" fn nvs_get_u8(handle: u32, key: *const u8, out: *mut u8) -> i32 {
    match nvs_get_value(handle, key) {
        Ok(NvsValue::U8(value)) if !out.is_null() => { *out = value; 0 }
        Ok(_) => ESP_ERR_NVS_TYPE_MISMATCH,
        Err(error) => error,
    }
}
unsafe extern "C" fn nvs_get_u16(handle: u32, key: *const u8, out: *mut u16) -> i32 {
    match nvs_get_value(handle, key) {
        Ok(NvsValue::U16(value)) if !out.is_null() => { *out = value; 0 }
        Ok(_) => ESP_ERR_NVS_TYPE_MISMATCH,
        Err(error) => error,
    }
}
unsafe extern "C" fn nvs_set_blob(handle: u32, key: *const u8, data: *const c_void, length: usize) -> i32 {
    if data.is_null() && length != 0 { return -1; }
    let bytes = if length == 0 { Vec::new() } else { core::slice::from_raw_parts(data as *const u8, length).to_vec() };
    nvs_set_value(handle, key, NvsValue::Blob(bytes))
}
unsafe extern "C" fn nvs_get_blob(handle: u32, key: *const u8, out: *mut c_void, length: *mut usize) -> i32 {
    if length.is_null() { return -1; }
    match nvs_get_value(handle, key) {
        Ok(NvsValue::Blob(bytes)) => {
            if out.is_null() || *length < bytes.len() {
                *length = bytes.len();
                return if out.is_null() { 0 } else { ESP_ERR_NVS_INVALID_LENGTH };
            }
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
            *length = bytes.len();
            0
        }
        Ok(_) => ESP_ERR_NVS_TYPE_MISMATCH,
        Err(error) => error,
    }
}

pub fn coex_init_pub() -> i32 {
    unsafe { coex_init() }
}

unsafe extern "C" fn coex_init() -> i32 {
    log::info!("esp-wifi: coex init");
    unsafe extern "C" { fn coex_init_impl() -> i32; }
    let rc = coex_init_impl();
    log::info!("esp-wifi: coex init rc={}", rc);
    rc
}
unsafe extern "C" fn coex_deinit() {
    unsafe extern "C" { fn coex_deinit(); }
    coex_deinit();
}
unsafe extern "C" fn coex_enable() -> i32 {
    unsafe extern "C" { fn coex_enable() -> i32; }
    coex_enable()
}
unsafe extern "C" fn coex_disable() {
    unsafe extern "C" { fn coex_disable(); }
    coex_disable();
}
unsafe extern "C" fn coex_status_get() -> u32 {
    unsafe extern "C" { fn coex_status_get(kind: u32) -> u32; }
    coex_status_get(1) // COEX_STATUS_GET_WIFI_BITMAP
}
unsafe extern "C" fn coex_condition_set(_type: u32, _dissatisfy: bool) {
    // Not present in the linked S31 archive.
}
unsafe extern "C" fn coex_request(event: u32, latency: u32, duration: u32) -> i32 {
    unsafe extern "C" { fn coex_wifi_request(event: u32, latency: u32, duration: u32) -> i32; }
    coex_wifi_request(event, latency, duration)
}
unsafe extern "C" fn coex_release(event: u32) -> i32 {
    unsafe extern "C" { fn coex_wifi_release(event: u32) -> i32; }
    coex_wifi_release(event)
}
unsafe extern "C" fn coex_wifi_channel_set(primary: u8, secondary: u8) -> i32 {
    unsafe extern "C" { fn coex_wifi_channel_set(primary: u8, secondary: u8) -> i32; }
    coex_wifi_channel_set(primary, secondary)
}
unsafe extern "C" fn coex_event_duration_get(event: u32, duration: *mut u32) -> i32 {
    unsafe extern "C" { fn coex_event_duration_get(event: u32, duration: *mut u32) -> i32; }
    coex_event_duration_get(event, duration)
}
#[no_mangle]
unsafe extern "C" fn coex_pti_get(event: u32, pti: *mut u8) -> i32 {
    unsafe extern "C" { fn coex_pti_get_impl(event: u32, pti: *mut u8) -> i32; }
    coex_pti_get_impl(event, pti)
}
unsafe extern "C" fn coex_status_bit_clear(kind: u32, status: u32) {
    unsafe extern "C" { fn coex_schm_status_bit_clear(kind: u32, status: u32); }
    coex_schm_status_bit_clear(kind, status)
}
unsafe extern "C" fn coex_status_bit_set(kind: u32, status: u32) {
    unsafe extern "C" { fn coex_schm_status_bit_set(kind: u32, status: u32); }
    coex_schm_status_bit_set(kind, status)
}
unsafe extern "C" fn coex_interval_set(interval: u32) -> i32 {
    unsafe extern "C" { fn coex_schm_interval_set(interval: u32) -> i32; }
    coex_schm_interval_set(interval)
}
unsafe extern "C" fn coex_interval_get() -> u32 {
    unsafe extern "C" { fn coex_schm_interval_get() -> u32; }
    coex_schm_interval_get()
}
unsafe extern "C" fn coex_curr_period_get() -> u8 {
    unsafe extern "C" { fn coex_schm_curr_period_get() -> u8; }
    coex_schm_curr_period_get()
}
unsafe extern "C" fn coex_curr_phase_get() -> *mut c_void {
    unsafe extern "C" { fn coex_schm_curr_phase_get() -> *mut c_void; }
    coex_schm_curr_phase_get()
}
unsafe extern "C" fn coex_process_restart() -> i32 {
    unsafe extern "C" { fn coex_schm_process_restart() -> i32; }
    coex_schm_process_restart()
}
unsafe extern "C" fn coex_register_cb(kind: i32, cb: FnPtr) -> i32 {
    unsafe extern "C" { fn coex_schm_register_callback(kind: i32, cb: FnPtr) -> i32; }
    coex_schm_register_callback(kind, cb)
}
unsafe extern "C" fn coex_register_start(cb: FnPtr) -> i32 {
    unsafe extern "C" { fn coex_register_start_cb(cb: FnPtr) -> i32; }
    coex_register_start_cb(cb)
}
unsafe extern "C" fn coex_flexible_period_set(period: u8) -> i32 {
    unsafe extern "C" { fn coex_schm_flexible_period_set(period: u8) -> i32; }
    coex_schm_flexible_period_set(period)
}
unsafe extern "C" fn coex_flexible_period_get() -> u8 {
    unsafe extern "C" { fn coex_schm_flexible_period_get() -> u8; }
    coex_schm_flexible_period_get()
}
unsafe extern "C" fn coex_get_phase_by_idx(index: i32) -> *mut c_void {
    unsafe extern "C" { fn coex_schm_get_phase_by_idx(index: i32) -> *mut c_void; }
    coex_schm_get_phase_by_idx(index)
}
unsafe extern "C" fn coex_configure_preemption_end(register: bool, cb: FnPtr) -> i32 {
    unsafe extern "C" { fn esp_coex_configure_iso_end_wifi_cb(register: bool, cb: FnPtr) -> i32; }
    esp_coex_configure_iso_end_wifi_cb(register, cb)
}

unsafe extern "C" fn event_post(base: *const u8, id: i32, data: *const c_void, _size: usize, _wait: u32) -> i32 {
    log::info!("esp-wifi: event post {}", id);
    super::backend::event_handler(core::ptr::null_mut(), base, id, data as *mut c_void);
    ESP_OK
}

pub fn set_intr_pub(cpu: i32, source: u32, num: u32, prio: i32) {
    unsafe { set_intr(cpu, source, num, prio) }
}

// --------------------------------------------------------------------------

#[no_mangle]
pub static mut OSI_FUNCS: WifiOsiFuncs = WifiOsiFuncs {
    _version: WIFI_OS_ADAPTER_VERSION,
    _env_is_chip: env_is_chip as FnPtr,
    _set_intr: set_intr as FnPtr,
    _clear_intr: clear_intr as FnPtr,
    _set_isr: set_isr as FnPtr,
    _ints_on: ints_on as FnPtr,
    _ints_off: ints_off as FnPtr,
    _is_from_isr: is_from_isr as FnPtr,
    _spin_lock_create: mutex_new as FnPtr,
    _spin_lock_delete: mutex_delete as FnPtr,
    _wifi_int_disable: wifi_int_disable as FnPtr,
    _wifi_int_restore: wifi_int_restore as FnPtr,
    _task_yield_from_isr: task_yield_from_isr as FnPtr,
    _semphr_create: sem_create as FnPtr,
    _semphr_delete: sem_delete as FnPtr,
    _semphr_take: sem_take as FnPtr,
    _semphr_give: sem_give as FnPtr,
    _wifi_thread_semphr_get: wifi_thread_semphr_get as FnPtr,
    _mutex_create: mutex_new as FnPtr,
    _recursive_mutex_create: mutex_new as FnPtr,
    _mutex_delete: mutex_delete as FnPtr,
    _mutex_lock: mutex_lock as FnPtr,
    _mutex_unlock: mutex_unlock as FnPtr,
    _queue_create: queue_create as FnPtr,
    _queue_delete: queue_delete as FnPtr,
    _queue_send: queue_send as FnPtr,
    _queue_send_from_isr: queue_send_from_isr as FnPtr,
    _queue_send_to_back: queue_send_to_back as FnPtr,
    _queue_send_to_front: queue_send_to_front as FnPtr,
    _queue_recv: queue_recv as FnPtr,
    _queue_msg_waiting: queue_msg_waiting as FnPtr,
    _event_group_create: event_group_create as FnPtr,
    _event_group_delete: event_group_delete as FnPtr,
    _event_group_set_bits: event_group_set_bits as FnPtr,
    _event_group_clear_bits: event_group_clear_bits as FnPtr,
    _event_group_wait_bits: event_group_wait_bits as FnPtr,
    _task_create_pinned_to_core: task_create_pinned as FnPtr,
    _task_create: task_create as FnPtr,
    _task_delete: task_delete as FnPtr,
    _task_delay: task_delay as FnPtr,
    _task_ms_to_tick: task_ms_to_tick as FnPtr,
    _task_get_current_task: task_get_current_task as FnPtr,
    _task_get_max_priority: task_get_max_priority as FnPtr,
    _malloc: super::dma::malloc as FnPtr,
    _free: super::dma::free as FnPtr,
    _event_post: event_post as FnPtr,
    _get_free_heap_size: super::dma::_get_free_heap_size as FnPtr,
    _rand: rand32 as FnPtr,
    _dport_access_stall_other_cpu_start_wrap: dport_access_stall_other_cpu_start_wrap as FnPtr,
    _dport_access_stall_other_cpu_end_wrap: dport_access_stall_other_cpu_end_wrap as FnPtr,
    _wifi_pm_sleep_lock_acquire: wifi_pm_sleep_lock_acquire as FnPtr,
    _wifi_pm_sleep_lock_release: wifi_pm_sleep_lock_release as FnPtr,
    _phy_disable: phy_disable as FnPtr,
    _phy_enable: phy_enable as FnPtr,
    _phy_update_country_info: phy_update_country_info as FnPtr,
    _read_mac: read_mac as FnPtr,
    _timer_arm: timer_arm as FnPtr,
    _timer_disarm: timer_disarm as FnPtr,
    _timer_done: timer_done as FnPtr,
    _timer_setfn: timer_setfn as FnPtr,
    _timer_arm_us: timer_arm_us as FnPtr,
    _wifi_reset_mac: wifi_reset_mac as FnPtr,
    _wifi_clock_enable: wifi_clock_enable as FnPtr,
    _wifi_clock_disable: wifi_clock_disable as FnPtr,
    _wifi_rtc_enable_iso: wifi_rtc_enable_iso as FnPtr,
    _wifi_rtc_disable_iso: wifi_rtc_disable_iso as FnPtr,
    _esp_timer_get_time: esp_timer_get_time as FnPtr,
    _nvs_set_i8: nvs_set_i8 as FnPtr,
    _nvs_get_i8: nvs_get_i8 as FnPtr,
    _nvs_set_u8: nvs_set_u8 as FnPtr,
    _nvs_get_u8: nvs_get_u8 as FnPtr,
    _nvs_set_u16: nvs_set_u16 as FnPtr,
    _nvs_get_u16: nvs_get_u16 as FnPtr,
    _nvs_open: nvs_open as FnPtr,
    _nvs_close: nvs_close as FnPtr,
    _nvs_commit: nvs_commit as FnPtr,
    _nvs_set_blob: nvs_set_blob as FnPtr,
    _nvs_get_blob: nvs_get_blob as FnPtr,
    _nvs_erase_key: nvs_erase_key as FnPtr,
    _get_random: get_random as FnPtr,
    _get_time: get_time as FnPtr,
    _random: rand32 as FnPtr,
    _slowclk_cal_get: slowclk_cal_get as FnPtr,
    _log_write: log_write as FnPtr,
    _log_writev: log_writev as FnPtr,
    _log_timestamp: log_timestamp as FnPtr,
    _malloc_internal: super::dma::_malloc_internal as FnPtr,
    _realloc_internal: super::dma::_realloc_internal as FnPtr,
    _calloc_internal: super::dma::_calloc_internal as FnPtr,
    _zalloc_internal: super::dma::_zalloc_internal as FnPtr,
    _wifi_malloc: super::dma::_wifi_malloc as FnPtr,
    _wifi_realloc: super::dma::_wifi_realloc as FnPtr,
    _wifi_calloc: super::dma::_wifi_calloc as FnPtr,
    _wifi_zalloc: super::dma::_wifi_zalloc as FnPtr,
    _wifi_create_queue: wifi_create_queue as FnPtr,
    _wifi_delete_queue: wifi_delete_queue as FnPtr,
    _coex_init: coex_init as FnPtr,
    _coex_deinit: coex_deinit as FnPtr,
    _coex_enable: coex_enable as FnPtr,
    _coex_disable: coex_disable as FnPtr,
    _coex_status_get: coex_status_get as FnPtr,
    _coex_condition_set: coex_condition_set as FnPtr,
    _coex_wifi_request: coex_request as FnPtr,
    _coex_wifi_release: coex_release as FnPtr,
    _coex_wifi_channel_set: coex_wifi_channel_set as FnPtr,
    _coex_event_duration_get: coex_event_duration_get as FnPtr,
    _coex_pti_get: coex_pti_get as FnPtr,
    _coex_schm_status_bit_clear: coex_status_bit_clear as FnPtr,
    _coex_schm_status_bit_set: coex_status_bit_set as FnPtr,
    _coex_schm_interval_set: coex_interval_set as FnPtr,
    _coex_schm_interval_get: coex_interval_get as FnPtr,
    _coex_schm_curr_period_get: coex_curr_period_get as FnPtr,
    _coex_schm_curr_phase_get: coex_curr_phase_get as FnPtr,
    _coex_schm_process_restart: coex_process_restart as FnPtr,
    _coex_schm_register_cb: coex_register_cb as FnPtr,
    _coex_register_start_cb: coex_register_start as FnPtr,
    _regdma_link_set_write_wait_content: regdma_link_set_write_wait_content as FnPtr,
    _sleep_retention_find_link_by_id: sleep_retention_find_link_by_id as FnPtr,
    _coex_schm_flexible_period_set: coex_flexible_period_set as FnPtr,
    _coex_schm_flexible_period_get: coex_flexible_period_get as FnPtr,
    _coex_schm_get_phase_by_idx: coex_get_phase_by_idx as FnPtr,
    _coex_configure_preemption_end_cb: coex_configure_preemption_end as FnPtr,
    _wifi_disable_ac_ax: wifi_disable_ac_ax as FnPtr,
    _wifi_bb_sleep_retention_attach: retention_attach as FnPtr,
    _wifi_bb_sleep_retention_detach: retention_detach as FnPtr,
    _wifi_mac_sleep_retention_attach: retention_attach as FnPtr,
    _wifi_mac_sleep_retention_detach: retention_detach as FnPtr,
    _magic: WIFI_OS_ADAPTER_MAGIC,
};

// Public helpers for the runtime support module.
pub fn now_ms_pub() -> u64 { now_ms() }
pub fn wait_ms_pub(ms: u32) { wait_ms(ms) }
pub fn log_write_pub(level: u32, tag: *const u8, format: *const u8) { unsafe { log_write(level, tag, format) } }
pub fn log_writev_pub(level: u32, tag: *const u8, format: *const u8, args: *mut c_void) {
    unsafe { log_writev(level, tag, format, args) }
}
pub fn get_time_pub(t: *mut c_void) -> i32 { unsafe { get_time(t as *mut TimeVal) } }
pub fn mutex_new_pub() -> *mut c_void { unsafe { mutex_new() } }
pub fn mutex_lock_pub(p: *mut c_void) -> i32 { unsafe { mutex_lock(p) } }
pub fn mutex_unlock_pub(p: *mut c_void) -> i32 { unsafe { mutex_unlock(p) } }
pub fn set_isr_pub(irq: i32, f: FnPtr, arg: *mut c_void) { unsafe { set_isr(irq, f, arg) } }
pub fn ints_on_pub(mask: u32) { unsafe { ints_on(mask) } }
pub fn ints_off_pub(mask: u32) { unsafe { ints_off(mask) } }
pub fn interrupt_disable_pub() -> u32 { unsafe { wifi_int_disable(core::ptr::null_mut()) } }
pub fn interrupt_restore_pub(value: u32) { unsafe { wifi_int_restore(core::ptr::null_mut(), value) } }
pub fn mmio_read(addr: usize) -> u32 { unsafe { core::ptr::read_volatile(addr as *const u32) } }
pub fn mmio_write(addr: usize, value: u32) { unsafe { core::ptr::write_volatile(addr as *mut u32, value) } }

// --------------------------------------------------------------------------
// IDF-free hardware helpers used by the vendor WiFi and supplicant archives.

const MODEM_LPCON_WIFI_LP_CLK_CONF: usize = 0x2010_f00c;
const MODEM_LPCON_32K_CLK_CONF: usize = 0x2010_f014;
const HP_SYS_CLKRST_MODEM_CONF: usize = 0x2058_71e0;
const EFUSE_MAC_HIGH: usize = 0x2071_5054;
const EFUSE_MAC_LOW: usize = 0x2071_5050;
static MODEM_REFS: [AtomicUsize; 32] = [const { AtomicUsize::new(0) }; 32];
static SLOWCLK_CAL: AtomicU32 = AtomicU32::new(0);
static PHY_MODEM_FLAGS: AtomicU32 = AtomicU32::new(0);
static PHY_ANT_NEEDS_UPDATE: AtomicUsize = AtomicUsize::new(0);

unsafe fn clock_rmw(register: *mut u32, mask: u32, enable: bool) {
    if enable {
        rmw(register, mask, 0);
    } else {
        rmw(register, 0, mask);
    }
}

unsafe fn modem_device_configure(device: usize, enable: bool) {
    if device != 4 {
        let previous = if enable {
            MODEM_REFS[device].fetch_add(1, Ordering::AcqRel)
        } else {
            assert!(MODEM_REFS[device].load(Ordering::Acquire) != 0);
            MODEM_REFS[device].fetch_sub(1, Ordering::AcqRel)
        };
        if (enable && previous != 0) || (!enable && previous != 1) {
            return;
        }
    }

    let clk_conf1 = modem().add(CLK_CONF1 / 4);
    let lpcon_clk_conf = MODEM_LPCON_CLK_CONF as *mut u32;
    match device {
        0 => clock_rmw(clk_conf1, (1 << 15) | (1 << 13), enable), // common FE: APB + 80 MHz
        1 => clock_rmw(clk_conf1, (1 << 14) | (1 << 21) | (1 << 19) | (1 << 20), enable), // private FE
        2 => {
            // SOC_PLL_SOURCE_CG: vendor requires this exact enable/disable sequence.
            if enable {
                mmio_write(HP_SYS_CLKRST_MODEM_CONF, 0x15);
                mmio_write(HP_SYS_CLKRST_MODEM_CONF, 0x1d);
            } else {
                mmio_write(HP_SYS_CLKRST_MODEM_CONF, 0x2d);
                mmio_write(HP_SYS_CLKRST_MODEM_CONF, 0x25);
            }
        }
        3 => clock_rmw(lpcon_clk_conf, 1 << 1, enable), // COEXIST
        4 => clock_rmw(lpcon_clk_conf, 1 << 2, enable), // I2C_MASTER
        5 => clock_rmw(clk_conf1, 1 << 10, enable),     // WIFI_APB
        6 => clock_rmw(clk_conf1, 1 << 2, enable),      // WIFI_BB_44M
        7 => clock_rmw(clk_conf1, 1 << 9, enable),      // WIFI_MAC
        8 => {
            if enable {
                let reset = modem().add(MODEM_RST_CONF / 4);
                rmw(reset, 1 << 8, 0);
                rmw(reset, 0, 1 << 8);
            }
            clock_rmw(clk_conf1, 0x17b, enable);         // WIFI_BB clock group
        }
        9 => clock_rmw(clk_conf1, 1 << 7, enable),      // WIFI_BB_80X1
        13 => clock_rmw(clk_conf1, (1 << 16) | (1 << 28), enable), // BT_APB + MODEM_SEC_APB
        14 => clock_rmw(clk_conf1, 1 << 17, enable),    // BT/I154 common baseband
        _ => panic!("unsupported modem clock device {}", device),
    }
}

unsafe fn modem_module_configure(module: u32, enable: bool) {
    let dependencies = match module {
        5 => (1 << 7) | (1 << 5) | (1 << 8) | (1 << 6) | (1 << 3) | (1 << 9) | (1 << 2),
        9 => (1 << 0) | (1 << 1) | (1 << 2) | (1 << 9) | (1 << 4),
        13 => (1 << 2) | (1 << 5) | (1 << 6) | (1 << 8) | (1 << 9) | (1 << 13) | (1 << 14),
        _ => panic!("unsupported modem module {}", module),
    };
    for device in 0..32 {
        if dependencies & (1 << device) != 0 {
            modem_device_configure(device, enable);
        }
    }
}

#[no_mangle]
pub extern "C" fn modem_clock_module_enable(module: u32) {
    unsafe {
        // IDF modem_clock_module_icg_map_init_all(): enable each clock domain
        // in HP_ACTIVE and HP_MODEM before configuring its devices.
        rmw(modem().add(MODEM_SYSCON_POWER_ST / 4), 0x6464_6400, 0);
        rmw((MODEM_LPCON_POWER_ST) as *mut u32, 0x6666_0000, 0);
        modem_module_configure(module, true);
    }
}

#[no_mangle]
pub extern "C" fn modem_clock_module_disable(module: u32) {
    unsafe { modem_module_configure(module, false) }
}

#[no_mangle]
pub extern "C" fn modem_clock_module_mac_reset(module: u32) {
    assert!(module == 5);
    unsafe {
        let reset = modem().add(MODEM_RST_CONF / 4);
        rmw(reset, 1 << 9, 0);
        rmw(reset, 0, 1 << 9);
    }
}

#[no_mangle]
pub extern "C" fn modem_clock_select_lp_clock_source(module: u32, source: u32, divider: u32) {
    assert!(module == 5 && source < 6);
    unsafe {
        let config = MODEM_LPCON_WIFI_LP_CLK_CONF as *mut u32;
        rmw(config, 0, 0x0f); // deselect slow/fast/main/32k sources
        let source_bit = match source {
            0 => 1 << 0, // RC_SLOW
            1 => 1 << 1, // RC_FAST
            2 => 1 << 2, // MAIN_XTAL
            3 | 4 | 5 => 1 << 3, // RC32K/XTAL32K/EXT32K use the 32k mux
            _ => unreachable!(),
        };
        rmw(config, source_bit | (divider << 4), 0xfff0);
        if source >= 3 {
            let code = match source { 3 => 1, 4 => 0, 5 => 2, _ => unreachable!() };
            mmio_write(MODEM_LPCON_32K_CLK_CONF, code);
        }
        rmw(MODEM_LPCON_CLK_CONF as *mut u32, 1 << 0, 0); // WIFIPWR clock
    }
}

#[no_mangle]
pub extern "C" fn esp_clk_slowclk_cal_set(value: u32) {
    SLOWCLK_CAL.store(value, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn esp_clk_slowclk_cal_get() -> u32 {
    SLOWCLK_CAL.load(Ordering::Acquire)
}

#[no_mangle]
pub extern "C" fn esp_phy_common_clock_enable() {
    modem_clock_module_enable(9); // PERIPH_PHY_MODULE
}

#[no_mangle]
pub extern "C" fn phy_module_enable() {
    modem_clock_module_enable(13); // PERIPH_PHY_CALIBRATION_MODULE
}

#[no_mangle]
pub extern "C" fn phy_module_disable() {
    modem_clock_module_disable(13);
}

#[no_mangle]
pub extern "C" fn phy_set_modem_flag(modem: u32) {
    PHY_MODEM_FLAGS.fetch_or(modem, Ordering::AcqRel);
}

#[no_mangle]
pub extern "C" fn phy_ant_need_update() -> bool {
    PHY_ANT_NEEDS_UPDATE.load(Ordering::Acquire) != 0
}

#[no_mangle]
pub extern "C" fn phy_ant_clr_update_flag() {
    PHY_ANT_NEEDS_UPDATE.store(0, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn phy_ant_update() {
    // IDF's default S31 antenna config is all zero: ANT0, no automatic RX.
    unsafe extern "C" {
        fn phy_ant_dft_cfg(default_ant: u32);
        fn phy_ant_wifitx_cfg(tx_ant0: u32);
        fn phy_ant_wifirx_cfg(rx_auto: u32, rx_ant0: u32, rx_ant1: u32);
    }
    unsafe {
        phy_ant_dft_cfg(0);
        phy_ant_wifitx_cfg(0);
        phy_ant_wifirx_cfg(0, 0, 0);
    }
}

#[no_mangle]
pub extern "C" fn esp_phy_load_cal_and_init_impl() {
    static mut CALIBRATION: [u8; 1904] = [0; 1904];
    unsafe extern "C" {
        fn phy_init_param_set(combo: u32);
        fn register_chipv7_phy_impl(init: *const c_void, cal: *mut c_void, mode: u32) -> i32;
    }
    unsafe {
        let init = super::support::esp_phy_get_init_data();
        assert!(!init.is_null());
        super::support::esp_phy_load_cal_data_from_nvs(CALIBRATION.as_mut_ptr() as *mut c_void);
        phy_init_param_set(1); // S31 is a combo WiFi/BT PHY module
        let rc = register_chipv7_phy_impl(init, CALIBRATION.as_mut_ptr() as *mut c_void, 0);
        assert!(rc == 0, "PHY registration/calibration failed {}", rc);
    }
}

#[no_mangle]
pub extern "C" fn esp_phy_update_country_info(_country: *const u8) -> i32 {
    // This build has one default PHY init-data object, so there is no alternate
    // country-specific object to select.
    0
}

#[no_mangle]
pub extern "C" fn esp_phy_disable(modem: u32) {
    unsafe extern "C" {
        fn phy_close_rf();
        fn phy_xpd_tsens();
        fn phy_wait_freq_hw_hop_done();
    }
    unsafe {
        phy_close_rf();
        phy_xpd_tsens();
        phy_wait_freq_hw_hop_done();
    }
    PHY_MODEM_FLAGS.fetch_and(!modem, Ordering::AcqRel);
    modem_clock_module_disable(9);
}

#[no_mangle]
pub extern "C" fn esp_read_mac(mac: *mut u8, mac_type: u32) -> i32 {
    if mac.is_null() || mac_type > 1 {
        return -1;
    }
    unsafe {
        // SYS1's low half is emitted most-significant byte first, followed by
        // SYS0 most-significant byte first. This yields the factory STA MAC.
        let high = core::ptr::read_volatile(EFUSE_MAC_HIGH as *const u32);
        let low = core::ptr::read_volatile(EFUSE_MAC_LOW as *const u32);
        mac.add(0).write_volatile((high >> 8) as u8);
        mac.add(1).write_volatile(high as u8);
        mac.add(2).write_volatile((low >> 24) as u8);
        mac.add(3).write_volatile((low >> 16) as u8);
        mac.add(4).write_volatile((low >> 8) as u8);
        mac.add(5).write_volatile(low as u8);
        if mac_type == 1 {
            // Default S31 policy: SoftAP uses a locally administered MAC derived
            // from the station MAC rather than a second universal address.
            *mac |= 0x02;
            if *mac & 0x02 == 0 {
                *mac ^= 0x04;
            }
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn esp_event_post(base: *const u8, id: i32, data: *mut c_void, size: usize, wait: u32) -> i32 {
    unsafe { event_post(base, id, data, size, wait) }
}

#[no_mangle]
pub extern "C" fn esp_fill_random(buffer: *mut u8, length: usize) {
    unsafe {
        for i in 0..length {
            *buffer.add(i) = rand32() as u8;
        }
    }
}

#[no_mangle]
pub extern "C" fn vTaskDelay(ticks: u32) {
    wait_ms(ticks.saturating_mul(10)); // reference FreeRTOS tick is 100 Hz
}

#[no_mangle]
pub extern "C" fn esp_wifi_connect() -> i32 {
    unsafe extern "C" { fn esp_wifi_connect_internal() -> i32; }
    unsafe { esp_wifi_connect_internal() }
}

#[no_mangle]
pub extern "C" fn esp_wifi_disconnect() -> i32 {
    unsafe extern "C" { fn esp_wifi_disconnect_internal() -> i32; }
    unsafe { esp_wifi_disconnect_internal() }
}

#[no_mangle]
pub static WIFI_EVENT: [u8; 11] = *b"WIFI_EVENT\0";

#[no_mangle]
pub extern "C" fn rtc_clk_xtal_freq_get() -> u32 {
    40 // S31 reference board uses a 40 MHz main XTAL
}

