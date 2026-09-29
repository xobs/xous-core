// Rust runtime support for the prebuilt S31 vendor WiFi/PHY archives.
#![allow(unsafe_op_in_unsafe_fn)]

use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::Mutex;

use super::{dma, os};

unsafe fn rom0(addr: usize) {
    let f: unsafe extern "C" fn() = core::mem::transmute(addr);
    f()
}
unsafe fn rom1(addr: usize, a0: usize) -> usize {
    let f: unsafe extern "C" fn(usize) -> usize = core::mem::transmute(addr);
    f(a0)
}
unsafe fn rom3(addr: usize, a0: usize, a1: usize, a2: usize) -> usize {
    let f: unsafe extern "C" fn(usize, usize, usize) -> usize = core::mem::transmute(addr);
    f(a0, a1, a2)
}
unsafe fn rom5(addr: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let f: unsafe extern "C" fn(usize, usize, usize, usize, usize) -> usize = core::mem::transmute(addr);
    f(a0, a1, a2, a3, a4)
}

// ---- heap_caps -------------------------------------------------------------

#[no_mangle]
pub extern "C" fn heap_caps_malloc(size: usize) -> *mut c_void { dma::malloc(size) }
#[no_mangle]
pub extern "C" fn heap_caps_malloc_prefer(size: usize, _prefer: i32) -> *mut c_void { dma::malloc(size) }
#[no_mangle]
pub extern "C" fn heap_caps_calloc(n: usize, size: usize) -> *mut c_void { dma::calloc(n, size) }
#[no_mangle]
pub extern "C" fn heap_caps_realloc(p: *mut c_void, size: usize) -> *mut c_void { dma::realloc(p, size) }
#[no_mangle]
pub extern "C" fn heap_caps_free(p: *mut c_void) { dma::free(p) }
#[no_mangle]
pub extern "C" fn heap_caps_get_free_size() -> u32 { dma::_get_free_heap_size() }

// ---- logging ---------------------------------------------------------------

#[no_mangle]
#[allow(non_upper_case_globals)]
pub static mut esp_log_default_level: u32 = 0;
#[no_mangle]
pub extern "C" fn esp_log_timestamp() -> u32 { os::now_ms_pub() as u32 }
#[no_mangle]
pub extern "C" fn esp_log_writev(level: u32, tag: *const u8, fmt: *const u8, args: *mut c_void) {
    os::log_writev_pub(level, tag, fmt, args);
}
#[no_mangle]
pub extern "C" fn puts(s: *const u8) -> i32 {
    if !s.is_null() {
        let text = unsafe { core::ffi::CStr::from_ptr(s) }.to_str().unwrap_or("<invalid>");
        log::info!("{}", text);
    }
    0
}

// ---- timing ----------------------------------------------------------------

#[no_mangle]
pub extern "C" fn ets_delay_us(us: u32) {
    if us == 0 {
        xous::yield_slice();
    } else {
        // The SYSTIMER latch can stop acknowledging during baseband setup.
        // Measured on the 320 MHz S31: 13 iterations/µs is approximately
        // correct (100 iterations/µs took 7.6× too long).
        for _ in 0..us.saturating_mul(13) {
            unsafe { core::arch::asm!("nop") };
        }
    }
}

#[no_mangle]
pub extern "C" fn esp_rom_delay_us(us: u32) { ets_delay_us(us) }

#[no_mangle]
pub extern "C" fn esp_rom_crc32_le(crc: u32, data: *const u8, len: u32) -> u32 {
    let f: unsafe extern "C" fn(u32, *const u8, u32) -> u32 = unsafe { core::mem::transmute(0x2f80_0784usize) };
    unsafe { f(crc, data, len) }
}

#[no_mangle]
pub extern "C" fn gettimeofday(t: *mut c_void, _tz: *mut c_void) -> i32 { os::get_time_pub(t) }

#[no_mangle]
pub extern "C" fn sleep(seconds: u32) -> u32 {
    os::wait_ms_pub(seconds.saturating_mul(1000));
    0
}

#[no_mangle]
pub extern "C" fn usleep(us: u32) -> i32 {
    os::wait_ms_pub((us + 999) / 1000);
    0
}

#[no_mangle]
pub extern "C" fn systimer_hal_get_counter_value() -> u64 {
    os::now_ms_pub().saturating_mul(16_000)
}

// ---- interrupt routing -----------------------------------------------------

#[no_mangle]
pub extern "C" fn intr_handler_set(irq: i32, f: FnPtrShim, arg: *mut c_void) -> i32 {
    let hardware_irq = if irq == 1 { 17 } else { irq };
    os::set_isr_pub(hardware_irq, f, arg);
    0
}
pub type FnPtrShim = *const c_void;

#[no_mangle]
pub extern "C" fn esprv_int_enable(mask: i32) { os::ints_on_pub(mask as u32) }
#[no_mangle]
pub extern "C" fn esprv_int_disable(mask: i32) { os::ints_off_pub(mask as u32) }
#[no_mangle]
pub extern "C" fn esp_intr_enable_source(irq: i32) { os::ints_on_pub(1 << irq) }
#[no_mangle]
pub extern "C" fn esp_intr_disable_source(irq: i32) { os::ints_off_pub(1 << irq) }
#[no_mangle]
pub extern "C" fn esprv_intc_int_enable(mask: i32) {
    let mask = if mask == 2 { 1 << 17 } else { mask as u32 };
    log::info!("esp-wifi: CLIC enable mask {:08x}", mask);
    os::ints_on_pub(mask);
}
#[no_mangle]
pub extern "C" fn esprv_intc_int_disable(mask: i32) {
    let mask = if mask == 2 { 1 << 17 } else { mask as u32 };
    os::ints_off_pub(mask);
}
#[no_mangle]
pub extern "C" fn esp_rom_route_intr_matrix(cpu: i32, source: u32, num: u32, _prio: i32) {
    os::route_intr(cpu, source, num);
}
#[no_mangle]
pub extern "C" fn intr_matrix_set(cpu: i32, source: u32, num: u32) {
    os::route_intr(cpu, source, num);
}

#[no_mangle]
pub extern "C" fn xPortSetInterruptMaskFromISR() -> u32 { os::interrupt_disable_pub() }
#[no_mangle]
pub extern "C" fn vPortClearInterruptMaskFromISR(value: u32) { os::interrupt_restore_pub(value) }
#[no_mangle]
pub extern "C" fn vPortYield() { xous::yield_slice() }

// ---- locks -----------------------------------------------------------------

static mut LOCK: *mut c_void = core::ptr::null_mut();
fn global_lock() -> *mut c_void {
    unsafe {
        if LOCK.is_null() {
            LOCK = os::mutex_new_pub();
        }
        LOCK
    }
}

#[no_mangle]
pub extern "C" fn _lock_acquire() { os::mutex_lock_pub(global_lock()); }
#[no_mangle]
pub extern "C" fn _lock_release() { os::mutex_unlock_pub(global_lock()); }
#[no_mangle]
pub extern "C" fn _lock_acquire_recursive() { os::mutex_lock_pub(global_lock()); }
#[no_mangle]
pub extern "C" fn _lock_release_recursive() { os::mutex_unlock_pub(global_lock()); }

// ---- pthreads / thread locals ----------------------------------------------

static NEXT_KEY: Mutex<usize> = Mutex::new(1);
static TLS: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

#[no_mangle]
pub extern "C" fn pthread_key_create() -> i32 {
    let mut k = NEXT_KEY.lock().unwrap();
    let key = *k;
    *k += 1;
    key as i32
}
#[no_mangle]
pub extern "C" fn pthread_setspecific(key: i32, value: *mut c_void) -> i32 {
    TLS.lock().unwrap().get_or_insert_with(HashMap::new).insert(key as usize, value as usize);
    0
}
#[no_mangle]
pub extern "C" fn pthread_getspecific(key: i32) -> *mut c_void {
    TLS.lock().unwrap().as_ref().and_then(|m| m.get(&(key as usize)).copied()).unwrap_or(0) as *mut c_void
}

// ---- analog I2C (used by PHY) ----------------------------------------------

const I2C_ANA_MST: usize = 0x2010_f800;
const ANA_CONF1: usize = 0x1c;
const ANA_CONF2: usize = 0x20;

fn i2c_mask(block: u8) -> u16 {
    match block {
        0x67 => 1 << 0,
        0x6b => 1 << 1,
        0x63 => 1 << 2,
        0x62 => 1 << 3,
        0x6a => 1 << 4,
        0x66 => 1 << 5,
        0x61 => 1 << 6,
        0x10 => 1 << 7,
        0x11 => 1 << 8,
        0x69 => 1 << 9,
        0x0c => 1 << 10,
        0x0a => 1 << 11,
        0x0b => 1 << 12,
        0x6d => 1 << 13,
        _ => 0,
    }
}

fn i2c_sel(block: u8) -> u8 {
    let mask = i2c_mask(block) as u32;
    let selected = os::mmio_read(I2C_ANA_MST + ANA_CONF2) & (mask << 4) != 0;
    os::mmio_write(I2C_ANA_MST + ANA_CONF1, !(mask << 2));
    if selected { 0 } else { 1 }
}

fn i2c_wait_idle(block: u8, reg: u8, sel: u8, ctrl: usize) {
    let mut guard = 0u32;
    while os::mmio_read(ctrl) & (1 << 25) != 0 {
        guard += 1;
        if guard == 1_000_000 {
            log::info!("esp-wifi: i2c busy {:02x}:{:02x} sel={} ctrl={:08x}",
                block, reg, sel, os::mmio_read(ctrl));
            guard = 0;
        }
    }
}

#[no_mangle]
pub extern "C" fn _regi2c_impl_write(block: u8, _host: u8, reg: u8, data: u8) {
    static CALLS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    if CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed) < 200 {
        log::info!("esp-wifi: i2c write {:02x}:{:02x}={:02x}", block, reg, data);
    }
    let sel = i2c_sel(block);
    let ctrl = I2C_ANA_MST + sel as usize * 4;
    i2c_wait_idle(block, reg, sel, ctrl);
    let value = (block as u32) | ((reg as u32) << 8) | (1 << 24) | ((data as u32) << 16);
    os::mmio_write(ctrl, value);
    i2c_wait_idle(block, reg, sel, ctrl);
}

#[no_mangle]
pub extern "C" fn _regi2c_impl_read(block: u8, _host: u8, reg: u8) -> u8 {
    static CALLS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    if CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed) < 200 {
        log::info!("esp-wifi: i2c read {:02x}:{:02x}", block, reg);
    }
    let sel = i2c_sel(block);
    let ctrl = I2C_ANA_MST + sel as usize * 4;
    i2c_wait_idle(block, reg, sel, ctrl);
    os::mmio_write(ctrl, (block as u32) | ((reg as u32) << 8));
    i2c_wait_idle(block, reg, sel, ctrl);
    ((os::mmio_read(ctrl) >> 16) & 0xff) as u8
}

#[no_mangle]
pub extern "C" fn _regi2c_impl_write_mask(block: u8, _host: u8, reg: u8, msb: u8, lsb: u8, data: u8) {
    let old = _regi2c_impl_read(block, _host, reg) as u32;
    let keep = (!(0xffff_ffffu32 << lsb)) | (0xffff_ffffu32 << (msb + 1));
    let field_mask = !(0xffff_ffffu32 << (msb - lsb + 1));
    let value = (old & keep) | (((data as u32) & field_mask) << lsb);
    _regi2c_impl_write(block, _host, reg, value as u8);
}

#[no_mangle]
pub extern "C" fn _regi2c_impl_read_mask(block: u8, host: u8, reg: u8, msb: u8, lsb: u8) -> u8 {
    let v = _regi2c_impl_read(block, host, reg) as u32;
    let field_mask = !(0xffff_ffffu32 << (msb - lsb + 1));
    ((v >> lsb) & field_mask) as u8
}

#[no_mangle]
pub extern "C" fn phy_module_has_clock_bits(bits: u32) -> bool {
    let value = os::mmio_read(0x2010_9c14);
    log::info!("esp-wifi: PHY clock check {:08x} required {:08x}", value, bits);
    value & bits == bits
}

#[no_mangle]
pub extern "C" fn esp_phy_enable(modem: u32) {
    unsafe extern "C" {
        fn esp_phy_load_cal_and_init_impl();
        fn esp_phy_common_clock_enable();
        fn phy_module_enable();
        fn phy_track_pll_init();
        fn phy_param_track_tot(wifi: u32, bt: u32);
        fn phy_set_modem_flag(modem: u32);
        fn phy_module_disable();
        fn phy_ant_need_update() -> bool;
        fn phy_ant_update();
        fn phy_ant_clr_update_flag();
    }
    let token = os::interrupt_disable_pub();
    log::info!("esp-wifi: PHY sequence begin");
    unsafe { esp_phy_common_clock_enable() };
    log::info!("esp-wifi: PHY common done");
    unsafe { phy_module_enable() };
    log::info!("esp-wifi: PHY module done");
    assert!(phy_module_has_clock_bits(0x0038_e5ff));
    log::info!("esp-wifi: PHY clocks verified");
    unsafe { esp_phy_load_cal_and_init_impl() };
    log::info!("esp-wifi: PHY calibration done");
    if unsafe { phy_ant_need_update() } {
        unsafe {
            phy_ant_update();
            phy_ant_clr_update_flag();
        }
    }
    unsafe { phy_module_disable() };
    log::info!("esp-wifi: PHY module disabled");
    unsafe { phy_set_modem_flag(modem) };
    log::info!("esp-wifi: PHY modem flag set");
    unsafe { phy_param_track_tot(1, 0) };
    log::info!("esp-wifi: PHY PLL tracked");
    os::interrupt_restore_pub(token);
    log::info!("esp-wifi: PHY sequence end");
}

unsafe fn program_reference_rfpll_sdm() {
    const RFPLL: [u8; 16] = [0x68, 0x16, 0xff, 0x61, 0xa8, 0x16, 0x3f, 0x07, 0x00, 0xf0, 0xa0, 0x44, 0x02, 0x0a, 0x13, 0x73];
    const SDM: [u8; 16] = [0x5b, 0xab, 0x00, 0x30, 0x66, 0x66, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    for (block, values) in [(0x62u8, RFPLL), (0x63u8, SDM)] {
        for (reg, value) in values.into_iter().enumerate() {
            _regi2c_impl_write(block, 0, reg as u8, *value);
        }
    }
}

unsafe fn phy_rf_init_traced() {
    unsafe extern "C" {
        fn phy_bias_reg_set(value: u32);
        fn phy_pbus_clear_reg();
        fn phy_i2c_clk_sel(value: u32);
        fn phy_i2c_bbpll_set(value: u32);
        fn phy_adc_rate_set(value: u32);
        fn phy_i2cmst_reg_init();
        fn phy_pwdet_reg_init();
        fn phy_fe_reg_init();
        fn phy_tsens_read_init(init: u32, value: u32);
        fn phy_tx_pwctrl_bg_init();
        fn phy_i2c_rc_cal_set(a: u32, b: u32, c: u32);
        fn phy_rc_cal_init();
        fn phy_filter_dcap_set();
        fn phy_i2c_readReg(a: u32, b: u32, c: u32) -> u32;
        fn phy_i2c_init1();
        fn phy_i2c_master_cmd_mem_init();
        fn phy_i2c_readReg_Mask(a: u32, b: u32, c: u32, d: u32, e: u32) -> u32;
        fn phy_i2c_sar2_init_code(value: u32);
        fn phy_xtal_duty_cal_init(value: u32);
        fn phy_fe_reg_update();
        fn phy_set_chan_freq_hw_init(a0: u32, a1: u32);
    }
    log::info!("esp-wifi: RF stage 1");
    phy_open_fe_bb_clk();
    log::info!("esp-wifi: RF stage 2");
    phy_bbpll_cal(1);
    log::info!("esp-wifi: RF stage 3");
    phy_bias_reg_set(1);
    log::info!("esp-wifi: RF stage 4");
    phy_open_i2c_xpd_new(1);
    ets_delay_us(10);
    log::info!("esp-wifi: RF stage 5");
    phy_pbus_clear_reg();
    log::info!("esp-wifi: RF stage 6");
    phy_i2c_clk_sel(8);
    log::info!("esp-wifi: RF stage 7");
    log::info!("esp-wifi: RF stage 8");
    phy_adc_rate_set(1);
    log::info!("esp-wifi: RF stage 9");
    phy_i2cmst_reg_init();
    log::info!("esp-wifi: RF stage 10");
    phy_pwdet_reg_init();
    log::info!("esp-wifi: RF stage 11");
    phy_fe_reg_init();
    log::info!("esp-wifi: RF stage 12");
    phy_tsens_read_init(1, 0);
    log::info!("esp-wifi: RF stage 13");
    phy_tx_pwctrl_bg_init();
    log::info!("esp-wifi: RF stage 14");
    phy_i2c_rc_cal_set(3, 1, 9);
    log::info!("esp-wifi: RF stage 15");
    program_reference_rfpll_sdm();
    phy_rc_cal_init();
    log::info!("esp-wifi: RF stage 16");
    phy_filter_dcap_set();
    log::info!("esp-wifi: RF stage 17");
    let _ = phy_i2c_readReg(0x62, 1, 0xf);
    log::info!("esp-wifi: RF stage 18");
    phy_i2c_init1();
    log::info!("esp-wifi: RF stage 19");
    phy_rfpll_chgp_cal();
    log::info!("esp-wifi: RF stage 20");
    phy_i2c_master_cmd_mem_init();
    log::info!("esp-wifi: RF stage 21");
    if phy_i2c_readReg_Mask(0x69, 0, 4, 3, 0) == 0 {
        phy_i2c_sar2_init_code(0x578);
    }
    log::info!("esp-wifi: RF stage 22");
    phy_xtal_duty_cal_init(0);
    log::info!("esp-wifi: RF stage 23");
    phy_fe_reg_update();
    log::info!("esp-wifi: RF stage 24");
    program_reference_rfpll_sdm();
    phy_set_chan_freq_hw_init(2, 4);
    log::info!("esp-wifi: RF init complete");
}

#[no_mangle]
pub extern "C" fn phy_open_i2c_xpd_new(value: u32) {
    unsafe extern "C" { fn phy_open_i2c_xpd_new_impl(value: u32); }
    log::info!("esp-wifi: open_i2c begin");
    unsafe { phy_open_i2c_xpd_new_impl(value) };
    log::info!("esp-wifi: open_i2c end");
}
#[no_mangle]
pub extern "C" fn phy_fe_reg_update() {
    unsafe extern "C" { fn phy_fe_reg_update_impl(); }
    log::info!("esp-wifi: fe_update begin");
    unsafe { phy_fe_reg_update_impl() };
    log::info!("esp-wifi: fe_update end");
}
#[no_mangle]
pub unsafe extern "C" fn phy_set_chan_freq_hw_init(a: u32, b: u32) {
    unsafe extern "C" { fn phy_set_chan_freq_hw_init_impl(a: u32, b: u32); }
    phy_set_chan_freq_hw_init_impl(a, b);
}
#[no_mangle]
pub extern "C" fn phy_i2c_init1() {
    unsafe extern "C" { fn phy_i2c_init1_impl(); }
    log::info!("esp-wifi: i2c_init1 begin");
    unsafe { phy_i2c_init1_impl() };
    log::info!("esp-wifi: i2c_init1 end");
}
#[no_mangle]
pub extern "C" fn hal_mac_deinit() {
    unsafe extern "C" { fn hal_mac_deinit_impl(); }
    unsafe { hal_mac_deinit_impl() };
}
#[no_mangle]
pub unsafe extern "C" fn hal_disable_mac() {
    unsafe extern "C" { fn hal_disable_mac_impl(); }
    log::info!("esp-wifi: hal_disable_mac");
    hal_disable_mac_impl();
}
#[no_mangle]
pub unsafe extern "C" fn hal_enable_mac(mask: u32) {
    unsafe extern "C" { fn hal_enable_mac_impl(mask: u32); }
    log::info!("esp-wifi: hal_enable_mac {:08x}", mask);
    hal_enable_mac_impl(mask);
}
#[no_mangle]
pub unsafe extern "C" fn __wrap_hal_he_set_mac_delay() {
    log::info!("hal stage he_mac_delay random enter");
    let random = super::os::rand32() % 11;
    log::info!("hal stage he_mac_delay random={} ", random);
    let delay = 0x2010_4c58 as *mut u32;
    let delay2 = 0x2010_4c54 as *mut u32;
    core::ptr::write_volatile(delay, (core::ptr::read_volatile(delay) & 0xffe0_03ff) | 0x000e_e400);
    core::ptr::write_volatile(delay, (core::ptr::read_volatile(delay) & !0x3ff) | (random + 245));
    core::ptr::write_volatile(delay, (core::ptr::read_volatile(delay) & 0x801f_ffff) | 0x0bc0_0000);
    core::ptr::write_volatile(delay2, (core::ptr::read_volatile(delay2) & 0x801f_ffff) | ((random + 250) << 21));
    core::ptr::write_volatile(delay2, (core::ptr::read_volatile(delay2) & 0xffe0_03ff) | 0x0009_d800);
    log::info!("hal stage he_mac_delay exit");
}
#[no_mangle]
pub unsafe extern "C" fn __wrap_hal_he_set_ack_rate(low_rate: u32) {
    unsafe extern "C" { fn __real_hal_he_set_ack_rate(low_rate: u32); }
    log::info!("hal stage he_ack_rate enter");
    __real_hal_he_set_ack_rate(low_rate);
    log::info!("hal stage he_ack_rate exit");
}
#[no_mangle]
pub unsafe extern "C" fn __wrap_hal_he_set_bbrxhung_time(low_rate: u32) {
    unsafe extern "C" { fn __real_hal_he_set_bbrxhung_time(low_rate: u32); }
    log::info!("hal stage he_bbrxhung enter");
    __real_hal_he_set_bbrxhung_time(low_rate);
    log::info!("hal stage he_bbrxhung exit");
}
fn hal_init_traced() {
    unsafe extern "C" {
        fn mac_txrx_init();
        fn hal_mac_rx_set_policy(queue: u32, a: u32, b: u32, c: u32);
        fn mac_rxbuf_init();
        fn hal_he_init();
        fn mac_last_rxbuf_init();
        fn hal_mac_rate_autoack_init();
        fn hal_mac_disable_low_rate();
        fn hal_crypto_init();
        fn hal_attenna_init();
        fn hal_mac_set_rxbuf_reload_use_hw_beacon_enable();
        fn esp_clk_slowclk_cal_get() -> u32;
        fn hal_timer_update_by_rtc(interface: u32, value: u32);
        fn hal_coex_pti_init();
        fn hal_coex_enable_default_pti(enable: u32);
        fn coex_pti_get(event: u32, pti: *mut u8) -> i32;
        fn hal_set_rx_active_pti(active: u32);
        fn hal_set_rx_ack_pti(active: u32);
        fn hal_set_wifi_default_pti(active: u32);
        fn hal_set_ofdma_sequence_pti();
    }
    unsafe {
        mmio_m(0x2010_4de0, true, mmio_m(0x2010_4de0, false, 0) | 2);
        mmio_m(0x2010_4c40, true, 0);
        mmio_m(0x2010_4c4c, true, 0xffff_ffff);
        mac_txrx_init();
        log::info!("hal stage mac_txrx_init");
        for queue in 0..4u32 {
            let addr = 0x2010_40d8 + queue as usize * 4;
            mmio_m(addr, true, mmio_m(addr, false, 0) | 640);
            mmio_m(addr, true, mmio_m(addr, false, 0) & !1024);
            mmio_m(addr, true, mmio_m(addr, false, 0) | 5);
            mmio_m(addr, true, mmio_m(addr, false, 0) & 0xffff_dfbf);
            hal_mac_rx_set_policy(queue, 0, 0, 0);
        }
        log::info!("hal stage rx policy");
        mac_rxbuf_init();
        cache_writeback(super::dma::static_base(), 4096);
        cache_writeback(super::dma::arena_base(), super::dma::arena_size());
        log::info!("hal stage mac_rxbuf_init");
        hal_he_init();
        log::info!("hal stage hal_he_init");
        mac_last_rxbuf_init();
        log::info!("hal stage mac_last_rxbuf_init");
        hal_mac_rate_autoack_init();
        log::info!("hal stage rate autoack");
        hal_mac_disable_low_rate();
        log::info!("hal stage disable low rate");
        hal_crypto_init();
        log::info!("hal stage crypto");
        hal_attenna_init();
        log::info!("hal stage antenna");
        log::info!("hal stage antenna delay");
        mmio_m(0x2010_4c8c, true, mmio_m(0x2010_4c8c, false, 0) | 0x0100_0000);
        let cfg = 0x2010_4098;
        mmio_m(cfg, true, (mmio_m(cfg, false, 0) & !0xff) | 1);
        mmio_m(cfg, true, (mmio_m(cfg, false, 0) & 0xffff_00ff) | 0x100);
        log::info!("hal stage rxbuf cfg");
        hal_mac_set_rxbuf_reload_use_hw_beacon_enable();
        log::info!("hal stage rxbuf reload");
        hal_timer_update_by_rtc(1, esp_clk_slowclk_cal_get() >> 7);
        log::info!("hal stage timer rtc");
        hal_coex_pti_init();
        hal_coex_enable_default_pti(1);
        log::info!("hal stage coex defaults");
        let mut rx_ack = 0u8;
        coex_pti_get(3, &mut rx_ack);
        let mut wifi_default = 1u8;
        coex_pti_get(15, &mut wifi_default);
        hal_set_rx_active_pti(0);
        hal_set_rx_ack_pti(rx_ack as u32);
        hal_set_wifi_default_pti(wifi_default as u32);
        hal_set_ofdma_sequence_pti();
        log::info!("hal stage PTI complete");
    }
}

#[no_mangle]
pub extern "C" fn ic_set_interrupt_handler() {
    unsafe extern "C" { fn hal_init(); }
    unsafe {
        mmio_m(0x2010_4de0, true, 3);
        hal_init();
    }
    log::info!("esp-wifi: ic_set_interrupt_handler end");
}
#[no_mangle]
pub unsafe extern "C" fn hal_init_bf() {
    fn rmw(addr: usize, set: u32, clear: u32) {
        let p = addr as *mut u32;
        unsafe { core::ptr::write_volatile(p, (core::ptr::read_volatile(p) & !clear) | set) };
    }
    rmw(0x2010_4c78, 0, 0x0020_0000);
    rmw(0x2010_4c78, 0, 0x0080_0000);
    rmw(0x2010_4c78, 0x0080_0000, 0);
    rmw(0x2010_4c78, 0x0000_7100, 0x0000_ff00);
    rmw(0x2010_4c78, 0x0000_0020, 0x0000_00ff);
    rmw(0x2010_4c78, 0x0050_0000, 0x0007_ffff);
    rmw(0x2010_4c78, 0x0000_2000, 0);
    rmw(0x2010_4480, 0x8000_0000, 0);
    rmw(0x2010_447c, 0x0080_1000, 0x00ff_f000);
    rmw(0x2010_4de0, 0x6900_0000, 0x000f_ffff);
    rmw(0x2010_409c, 0x0000_0008, 0x0000_0004);
    unsafe extern "C" { fn hal_he_set_bf_report_rate(a: u32, b: u32, c: u32, d: u32); }
    hal_he_set_bf_report_rate(1, 16, 0, 0);
}

#[no_mangle]
pub unsafe extern "C" fn sha1_prf(key: *const u8, key_len: usize, label: *const u8, data: *const u8, data_len: usize, out: *mut u8, out_len: usize) -> i32 {
    if (key.is_null() && key_len != 0) || label.is_null() || (data.is_null() && data_len != 0) || (out.is_null() && out_len != 0) {
        return -1;
    }
    let key = if key_len == 0 { &[][..] } else { core::slice::from_raw_parts(key, key_len) };
    let label = core::ffi::CStr::from_ptr(label).to_bytes_with_nul();
    let data = if data_len == 0 { &[][..] } else { core::slice::from_raw_parts(data, data_len) };
    for block in 0..out_len.saturating_add(19) / 20 {
        let counter = block as u8;
        let mut hmac = super::sha1::HmacSha1::new(key);
        hmac.update(label);
        hmac.update(data);
        hmac.update(&[counter]);
        let digest = hmac.finalize();
        let offset = block * 20;
        let count = (out_len - offset).min(20);
        core::ptr::copy_nonoverlapping(digest.as_ptr(), out.add(offset), count);
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn pbkdf2_sha1(passphrase: *const u8, ssid: *const u8, ssid_len: usize, iterations: u32, out: *mut u8, out_len: usize) -> i32 {
    if passphrase.is_null() || (ssid.is_null() && ssid_len != 0) || (out.is_null() && out_len != 0) || iterations == 0 {
        return -1;
    }
    let password = core::ffi::CStr::from_ptr(passphrase).to_bytes();
    let ssid = if ssid_len == 0 { &[][..] } else { core::slice::from_raw_parts(ssid, ssid_len) };
    for block in 1..=(out_len.saturating_add(19) / 20) {
        let counter = (block as u32).to_be_bytes();
        let mut hmac = super::sha1::HmacSha1::new(password);
        hmac.update(ssid);
        hmac.update(&counter);
        let mut u = hmac.finalize();
        let mut accumulated = u;
        for _ in 1..iterations {
            let mut hmac = super::sha1::HmacSha1::new(password);
            hmac.update(&u);
            u = hmac.finalize();
            for (acc, next) in accumulated.iter_mut().zip(u.iter()) {
                *acc ^= next;
            }
        }
        let offset = (block - 1) * 20;
        let count = (out_len - offset).min(20);
        core::ptr::copy_nonoverlapping(accumulated.as_ptr(), out.add(offset), count);
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn chm_init(nvs: *mut c_void) {
    unsafe extern "C" { fn chm_init_impl(nvs: *mut c_void); }
    log::info!("esp-wifi: chm_init begin");
    chm_init_impl(nvs);
    log::info!("esp-wifi: chm_init end");
}
#[no_mangle]
pub unsafe extern "C" fn chm_init_late() {
    let context = core::ptr::read_volatile(0x2f07_ff88 as *const *mut u8);
    assert!(!context.is_null(), "missing channel-manager context");
    unsafe extern "C" { fn chm_end_op_timeout_process(arg: *mut c_void); }
    os::timer_setfn_pub(context.add(0x24) as *mut c_void, chm_end_op_timeout_process as usize, core::ptr::null_mut());
    os::timer_setfn_pub(context.add(0x38) as *mut c_void, chm_end_op_timeout_process as usize, core::ptr::null_mut());
}
#[no_mangle]
pub unsafe extern "C" fn pm_on_data_tx(queue: u32, flag: u32) -> i32 {
    unsafe extern "C" { fn pm_on_data_tx_impl(queue: u32, flag: u32) -> i32; }
    pm_on_data_tx_impl(queue, flag)
}

#[no_mangle]
pub unsafe extern "C" fn pm_disconnected_start() {
    unsafe extern "C" { fn pm_disconnected_start_impl(); }
    pm_disconnected_start_impl();
}

#[no_mangle]
pub unsafe extern "C" fn wifi_rf_phy_enable() {
    unsafe extern "C" { fn wifi_rf_phy_enable_impl(); }
    scan_trace(*b"WR0\n");
    wifi_rf_phy_enable_impl();
    scan_trace(*b"WR1\n");
}
#[no_mangle]
pub unsafe extern "C" fn wDev_ProcessFiq() {
    unsafe extern "C" { fn wDev_ProcessFiq_impl(); }
    wDev_ProcessFiq_impl();
}
#[no_mangle]
pub unsafe extern "C" fn chm_get_current_band() -> u32 {
    unsafe extern "C" { fn chm_get_current_band_impl() -> u32; }
    let rc = chm_get_current_band_impl();
    rc
}
#[inline(always)]
pub(crate) fn scan_trace_pub(tag: [u8; 4]) { scan_trace(tag) }

#[inline(always)]
fn scan_trace(_tag: [u8; 4]) {
    // Bring-up instrumentation retired; keep call sites compile-time empty.
}

#[no_mangle]
pub unsafe extern "C" fn ieee80211_getmgtframe(a: usize, b: usize, c: usize) -> *mut c_void {
    unsafe extern "C" { fn ieee80211_getmgtframe_impl(a: usize, b: usize, c: usize) -> *mut c_void; }
    scan_trace(*b"GM0\n");
    let rc = ieee80211_getmgtframe_impl(a, b, c);
    scan_trace(*b"GM1\n");
    rc
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_send_setup(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize) {
    unsafe extern "C" { fn ieee80211_send_setup_impl(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize); }
    scan_trace(*b"SU0\n");
    ieee80211_send_setup_impl(a, b, c, d, e, f);
    scan_trace(*b"SU1\n");
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_set_tx_desc(a: usize, b: usize, c: usize, d: usize, e: usize) {
    unsafe extern "C" { fn ieee80211_set_tx_desc_impl(a: usize, b: usize, c: usize, d: usize, e: usize); }
    scan_trace(*b"SD0\n");
    ieee80211_set_tx_desc_impl(a, b, c, d, e);
    scan_trace(*b"SD1\n");
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_set_tx_pti(a: usize, b: usize) {
    unsafe extern "C" { fn ieee80211_set_tx_pti_impl(a: usize, b: usize); }
    scan_trace(*b"PT0\n");
    ieee80211_set_tx_pti_impl(a, b);
    scan_trace(*b"PT1\n");
}
unsafe fn cache_sync(op: u32, phys: usize, len: usize) {
    const BASE: usize = 0x2c00_0000;
    const LINE: usize = 64;
    let base = BASE as *mut u32;
    let write = |offset: usize, value: u32| {
        core::ptr::write_volatile(base.add(offset / 4), value);
    };
    let read = |offset: usize| core::ptr::read_volatile(base.add(offset / 4));
    write(0xa0, 0x1f);
    let start = phys & !(LINE - 1);
    let end = (phys + len + LINE - 1) & !(LINE - 1);
    write(0xa4, start as u32);
    write(0xa8, (end - start) as u32);
    write(0x9c, op);
    let mut guard = 0u32;
    while read(0x9c) & (1 << 4) == 0 {
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
}

pub unsafe fn cache_writeback(phys: usize, len: usize) {
    cache_sync(1 << 3, phys, len);
}

#[no_mangle]
pub unsafe extern "C" fn ic_tx_pkt(a: usize) -> i32 {
    unsafe extern "C" { fn ic_tx_pkt_impl(a: usize) -> i32; }
    scan_trace(*b"XP0\n");
    let rc = ic_tx_pkt_impl(a);
    scan_trace(*b"XP1\n");
    rc
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_send_probereq(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize, g: usize, h: usize) -> i32 {
    unsafe extern "C" { fn ieee80211_send_probereq_impl(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize, g: usize, h: usize) -> i32; }
    scan_trace(*b"PR0\n");
    let rc = ieee80211_send_probereq_impl(a, b, c, d, e, f, g, h);
    scan_trace(*b"PR1\n");
    rc
}
#[no_mangle]
pub unsafe extern "C" fn scan_send_probe() {
    unsafe extern "C" { fn scan_send_probe_impl(); }
    scan_trace(*b"SP0\n");
    scan_send_probe_impl();
    scan_trace(*b"SP1\n");
}
#[no_mangle]
pub unsafe extern "C" fn scan_op_start(a: *mut c_void, b: *mut c_void) {
    unsafe extern "C" { fn scan_op_start_impl(a: *mut c_void, b: *mut c_void); }
    scan_trace(*b"SA0\n");
    scan_op_start_impl(a, b);
    mmio_m(0x2010_4c44, true, 0x0400_041f);
    mmio_m(0x2010_4cac, true, mmio_m(0x2010_4cac, false, 0) & !0x1000);
    cache_writeback(super::dma::static_base(), 4096);
    cache_writeback(super::dma::arena_base(), super::dma::arena_size());
    scan_trace(*b"SA1\n");
}
#[no_mangle]
pub unsafe extern "C" fn scan_op_end(a: *mut c_void, b: *mut c_void) {
    unsafe extern "C" { fn scan_op_end_impl(a: *mut c_void, b: *mut c_void); }
    scan_trace(*b"SE0\n");
    scan_op_end_impl(a, b);
    scan_trace(*b"SE1\n");
}
#[no_mangle]
pub unsafe extern "C" fn scan_inter_channel_timeout_process(arg: *mut c_void) {
    unsafe extern "C" { fn scan_inter_channel_timeout_process_impl(arg: *mut c_void); }
    scan_inter_channel_timeout_process_impl(arg);
}
#[no_mangle]
pub unsafe extern "C" fn pm_is_open() -> u32 {
    unsafe extern "C" { fn pm_is_open_impl() -> u32; }
    scan_trace(*b"PI0\n");
    let rc = pm_is_open_impl();
    scan_trace(*b"PI1\n");
    rc
}
#[no_mangle]
pub unsafe extern "C" fn pm_on_coex_schm_status_config(value: u32) {
    unsafe extern "C" { fn pm_on_coex_schm_status_config_impl(value: u32); }
    pm_on_coex_schm_status_config_impl(value);
}
#[no_mangle]
pub unsafe extern "C" fn pm_on_coex_schm_process_restart() {
    unsafe extern "C" { fn pm_on_coex_schm_process_restart_impl(); }
    pm_on_coex_schm_process_restart_impl();
}
#[no_mangle]
pub unsafe extern "C" fn pm_offchan_is_waiting() -> u32 {
    unsafe extern "C" { fn pm_offchan_is_waiting_impl() -> u32; }
    pm_offchan_is_waiting_impl()
}
#[no_mangle]
pub unsafe extern "C" fn pm_offchan_execute_ready_cb(value: u32) {
    unsafe extern "C" { fn pm_offchan_execute_ready_cb_impl(value: u32); }
    pm_offchan_execute_ready_cb_impl(value);
}
#[no_mangle]
pub unsafe extern "C" fn pm_offchan_ready_or_defer(a: u32, b: u32) -> u32 {
    unsafe extern "C" { fn pm_offchan_ready_or_defer_impl(a: u32, b: u32) -> u32; }
    let rc = pm_offchan_ready_or_defer_impl(a, b);
    rc
}
#[no_mangle]
pub unsafe extern "C" fn pm_wake_up() {
    unsafe extern "C" { fn pm_wake_up_impl(); }
    scan_trace(*b"WU0\n");
    pm_wake_up_impl();
    os::mmio_read(0x2010_0890);
    scan_trace(*b"WU1\n");
}
#[no_mangle]
pub unsafe extern "C" fn ic_mac_deinit() {
    unsafe extern "C" { fn ic_mac_deinit_impl(); }
    scan_trace(*b"MD0\n");
    ic_mac_deinit_impl();
    scan_trace(*b"MD1\n");
}
static mut PHY_I2C_IRQ_STATES: [u32; 8] = [0; 8];
static mut PHY_I2C_IRQ_DEPTH: usize = 0;

#[no_mangle]
pub extern "C" fn phy_i2c_enter_critical() {
    let state = os::interrupt_disable_pub();
    unsafe {
        assert!(PHY_I2C_IRQ_DEPTH < PHY_I2C_IRQ_STATES.len(), "PHY I2C critical-section overflow");
        PHY_I2C_IRQ_STATES[PHY_I2C_IRQ_DEPTH] = state;
        PHY_I2C_IRQ_DEPTH += 1;
    }
}
#[no_mangle]
pub extern "C" fn phy_i2c_exit_critical() {
    unsafe {
        assert!(PHY_I2C_IRQ_DEPTH != 0, "unbalanced PHY I2C critical section");
        PHY_I2C_IRQ_DEPTH -= 1;
        os::interrupt_restore_pub(PHY_I2C_IRQ_STATES[PHY_I2C_IRQ_DEPTH]);
    }
}
pub unsafe fn mmio_m(address: usize, write: bool, value: u32) -> u32 {
    let result: usize;
    core::arch::asm!(
        "ebreak",
        inout("a0") address => result,
        in("a1") write as usize,
        in("a2") value as usize,
        in("a7") 0x0c0d_e004usize,
    );
    result as u32
}

pub unsafe fn bb_enable_access() -> u32 {
    let reset = mmio_m(0x2010_9c10, false, 0);
    mmio_m(0x2010_9c10, true, reset & !0x100);
    let force = mmio_m(0x2010_9c08, false, 0);
    mmio_m(0x2010_9c08, true, force | 0x1f);
    let cfg = mmio_m(0x2010_9c18, false, 0);
    mmio_m(0x2010_9c18, true, cfg | 2);
    force
}

#[no_mangle]
pub unsafe extern "C" fn phy_set_chan_freq_sw_start(a: u32, b: u32, c: u32) {
    rom3(0x2f80_1660, a as usize, b as usize, c as usize);
    mmio_m(0x2010_4cac, true, mmio_m(0x2010_4cac, false, 0) & !0x1000);
}
#[no_mangle]
pub unsafe extern "C" fn phy_set_chan_reg(channel: u32) {
    rom1(0x2f801228, channel as usize);
}
pub unsafe extern "C" fn phy_track_callback() {
    let old = mmio_m(0x2010_702c, false, 0);
    mmio_m(0x2010_702c, true, (old & 0xffff_ff00) | 0xeb);
    let old = mmio_m(0x2010_70a0, false, 0);
    mmio_m(0x2010_70a0, true, (old & 0x00ff_ffff) | 0xeb00_0000);
}

pub unsafe fn init_phy_funs() {
    unsafe extern "C" { static mut g_phyFuns: *mut u32; }
    let table = core::ptr::read_volatile(0x2f07_fc3c as *const u32) as *mut u32;
    if !table.is_null() {
        core::ptr::write_volatile(&raw mut g_phyFuns, table);
    }
    log::info!("esp-wifi: PHY functions {:08x}", table as usize);
}

#[no_mangle]
pub unsafe extern "C" fn phy_chan14_mic_cfg_new(value: u32) {
    unsafe extern "C" { fn phy_chan14_mic_cfg_new_impl(value: u32); }
    scan_trace(*b"MC0\n");
    phy_chan14_mic_cfg_new_impl(value);
    scan_trace(*b"MC1\n");
}
#[no_mangle]
pub unsafe extern "C" fn phy_11p_set(a: u32, b: u32) {
    unsafe extern "C" { fn phy_11p_set_impl(a: u32, b: u32); }
    scan_trace(*b"P10\n");
    phy_11p_set_impl(a, b);
    scan_trace(*b"P11\n");
}
#[no_mangle]
pub unsafe extern "C" fn phy_wifi_set_tx_gain_new(channel: u32, mode: u32) {
    unsafe extern "C" { fn phy_wifi_set_tx_gain_new_impl(channel: u32, mode: u32); }
    scan_trace(*b"TG0\n");
    phy_wifi_set_tx_gain_new_impl(channel, mode);
    scan_trace(*b"TG1\n");
}
#[no_mangle]
pub unsafe extern "C" fn phy_bb_cbw_chan_cfg(bw: u32) {
    rom1(0x2f801460, bw as usize);
}
#[no_mangle]
pub unsafe extern "C" fn phy_bbpll_cal(start: u32) {
    scan_trace(*b"BB0\n");
    rom1(0x2f801420, start as usize);
    scan_trace(*b"BB1\n");
}
#[no_mangle]
pub unsafe extern "C" fn phy_tsens_temp_read() -> u32 {
    let read: unsafe extern "C" fn() -> u32 = unsafe { core::mem::transmute(0x2f80_1504usize) };
    unsafe { read() }
}
#[no_mangle]
pub extern "C" fn phy_mhz2ieee(mhz: u32) -> u32 {
    if (2412..=2484).contains(&mhz) { (mhz - 2407) / 5 } else { 0 }
}
#[no_mangle]
pub extern "C" fn phy_chan_to_freq(channel_or_mhz: u32) -> u32 {
    if (1..=14).contains(&channel_or_mhz) { 2407 + channel_or_mhz * 5 } else { channel_or_mhz }
}
#[no_mangle]
pub unsafe extern "C" fn phy_force_txrx_off_new(value: u32) {
    unsafe extern "C" { fn phy_force_txrx_off_new_impl(value: u32); }
    phy_force_txrx_off_new_impl(value);
}
#[no_mangle]
pub unsafe extern "C" fn phy_set_channel_rfpll_freq_new(a: u32, b: u32, c: u32) {
    unsafe extern "C" { fn phy_set_channel_rfpll_freq_new_impl(a: u32, b: u32, c: u32); }
    scan_trace(*b"RF0\n");
    phy_set_channel_rfpll_freq_new_impl(a, b, c);
    scan_trace(*b"RF1\n");
}
#[no_mangle]
pub unsafe extern "C" fn phy_chip_set_chan_misc_new(channel: u32) {
    unsafe extern "C" { fn phy_chip_set_chan_misc_new_impl(channel: u32); }
    phy_chip_set_chan_misc_new_impl(channel);
}
#[no_mangle]
pub unsafe extern "C" fn phy_set_chanfreq(channel: u32, arg: u32) -> i32 {
    unsafe extern "C" { fn phy_set_chanfreq_impl(channel: u32, arg: u32) -> i32; }
    phy_set_chanfreq_impl(channel, arg)
}
#[no_mangle]
pub unsafe extern "C" fn phy_chip_set_chan(channel: u32, arg: u32) {
    unsafe extern "C" { fn phy_chip_set_chan_impl(channel: u32, arg: u32); }
    phy_chip_set_chan_impl(channel, arg);
}
#[no_mangle]
pub unsafe extern "C" fn phy_change_channel(a: u32, b: u32, c: u32, d: u32) -> i32 {
    unsafe extern "C" { fn phy_change_channel_impl(a: u32, b: u32, c: u32, d: u32) -> i32; }
    phy_change_channel_impl(a, b, c, d)
}
#[no_mangle]
pub unsafe extern "C" fn hal_mac_set_csi_cbw(a: u32) {
    unsafe extern "C" { fn hal_mac_set_csi_cbw_impl(a: u32); }
    scan_trace(*b"CB0\n");
    hal_mac_set_csi_cbw_impl(a);
    scan_trace(*b"CB1\n");
}
#[no_mangle]
pub unsafe extern "C" fn ic_set_current_channel(channel: *mut c_void) {
    unsafe extern "C" { fn ic_set_current_channel_impl(channel: *mut c_void); }
    scan_trace(*b"IC0\n");
    ic_set_current_channel_impl(channel);
    os::mmio_read(0x2010_0890);
    scan_trace(*b"IC1\n");
}
#[no_mangle]
pub unsafe extern "C" fn ic_mac_init() {
    unsafe extern "C" { fn ic_mac_init_impl(); }
    scan_trace(*b"MI0\n");
    ic_mac_init_impl();
    cache_writeback(super::dma::static_base(), 4096);
    cache_writeback(super::dma::arena_base(), super::dma::arena_size());
    scan_trace(*b"MI1\n");
}
#[no_mangle]
pub unsafe extern "C" fn pm_wake_done() {
    unsafe extern "C" { fn pm_wake_done_impl(); }
    scan_trace(*b"WD0\n");
    pm_wake_done_impl();
    scan_trace(*b"WD1\n");
}
#[no_mangle]
pub unsafe extern "C" fn chm_mhz2num(mhz: u32, band: u32) -> u32 {
    unsafe extern "C" { fn chm_mhz2num_impl(mhz: u32, band: u32) -> u32; }
    let rc = chm_mhz2num_impl(mhz, band);
    log::info!("esp-wifi: chm mhz {} band {} -> {}", mhz, band, rc);
    rc
}
#[no_mangle]
pub unsafe extern "C" fn chm_get_chan_info(channel: u8) -> *mut c_void {
    unsafe extern "C" { fn chm_get_chan_info_impl(channel: u8) -> *mut c_void; }
    let info = chm_get_chan_info_impl(channel);
    info
}
#[no_mangle]
pub unsafe extern "C" fn chm_return_home_channel() {
    unsafe extern "C" { fn chm_return_home_channel_impl(); }
    chm_return_home_channel_impl();
}
#[no_mangle]
pub unsafe extern "C" fn chm_release_lock() {
    unsafe extern "C" { fn chm_release_lock_impl(); }
    chm_release_lock_impl();
}
#[no_mangle]
pub unsafe extern "C" fn chm_set_home_channel(channel: *mut c_void) {
    unsafe extern "C" { fn chm_set_home_channel_impl(channel: *mut c_void); }
    log::info!("esp-wifi: chm set home enter");
    chm_set_home_channel_impl(channel);
    log::info!("esp-wifi: chm set home exit");
}
#[no_mangle]
pub unsafe extern "C" fn chm_start_op(channel: *mut c_void, a: usize, b: usize, start: usize, end: usize, arg: usize) -> i32 {
    unsafe extern "C" {
        fn chm_start_op_impl(channel: *mut c_void, a: usize, b: usize, start: usize, end: usize, arg: usize) -> i32;
        fn scan_op_start_impl(a: *mut c_void, b: *mut c_void);
        fn scan_op_end_impl(a: *mut c_void, b: *mut c_void);
    }
    scan_trace(*b"OP0\n");
    let start = if start == scan_op_start_impl as usize { scan_op_start as usize } else { start };
    let end = if end == scan_op_end_impl as usize { scan_op_end as usize } else { end };
    let rc = chm_start_op_impl(channel, a, b, start, end, arg);
    scan_trace(*b"OP1\n");
    rc
}
#[no_mangle]
pub unsafe extern "C" fn chm_set_current_channel(channel: *mut c_void) {
    unsafe extern "C" { fn chm_set_current_channel_impl(channel: *mut c_void); }
    scan_trace(*b"SC0\n");
    chm_set_current_channel_impl(channel);
    scan_trace(*b"SC1\n");
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_setup_ratetable(a: *mut c_void, b: u32, c: u32) -> i32 {
    unsafe extern "C" { fn ieee80211_setup_ratetable_impl(a: *mut c_void, b: u32, c: u32) -> i32; }
    log::info!("esp-wifi: sta rate table enter {}/{}", b, c);
    let rc = ieee80211_setup_ratetable_impl(a, b, c);
    log::info!("esp-wifi: sta rate table exit {}", rc);
    rc
}
#[no_mangle]
pub unsafe extern "C" fn ic_trc_update_ifx_phy_mode(a: u32, b: u32) {
    unsafe extern "C" { fn ic_trc_update_ifx_phy_mode_impl(a: u32, b: u32); }
    log::info!("esp-wifi: sta trc mode enter");
    ic_trc_update_ifx_phy_mode_impl(a, b);
    log::info!("esp-wifi: sta trc mode exit");
}
#[no_mangle]
pub unsafe extern "C" fn wDev_enable_low_rate() {
    unsafe extern "C" { fn wDev_enable_low_rate_impl(); }
    log::info!("esp-wifi: sta low rate enable enter");
    wDev_enable_low_rate_impl();
    log::info!("esp-wifi: sta low rate enable exit");
}
#[no_mangle]
pub unsafe extern "C" fn wDev_disable_low_rate() {
    unsafe extern "C" { fn wDev_disable_low_rate_impl(); }
    log::info!("esp-wifi: sta low rate disable enter");
    wDev_disable_low_rate_impl();
    log::info!("esp-wifi: sta low rate disable exit");
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_phy_init(a: *mut c_void, b: u32, c: u32) {
    unsafe extern "C" { fn ieee80211_phy_init_impl(a: *mut c_void, b: u32, c: u32); }
    log::info!("esp-wifi: sta phy init enter");
    ieee80211_phy_init_impl(a, b, c);
    log::info!("esp-wifi: sta phy init exit");
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_ht_attach(a: *mut c_void) {
    unsafe extern "C" { fn ieee80211_ht_attach_impl(a: *mut c_void); }
    log::info!("esp-wifi: sta ht attach enter");
    ieee80211_ht_attach_impl(a);
    log::info!("esp-wifi: sta ht attach exit");
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_he_attach(a: *mut c_void) {
    unsafe extern "C" { fn ieee80211_he_attach_impl(a: *mut c_void); }
    log::info!("esp-wifi: sta he attach enter");
    ieee80211_he_attach_impl(a);
    log::info!("esp-wifi: sta he attach exit");
}
#[no_mangle]
pub unsafe extern "C" fn ic_register_rx_cb(a: *mut c_void, b: *mut c_void) {
    unsafe extern "C" { fn ic_register_rx_cb_impl(a: *mut c_void, b: *mut c_void); }
    log::info!("esp-wifi: sta rx cb enter");
    ic_register_rx_cb_impl(a, b);
    log::info!("esp-wifi: sta rx cb exit");
}
#[no_mangle]
pub unsafe extern "C" fn ic_register_michael_mic_failure_cb(a: *mut c_void) {
    unsafe extern "C" { fn ic_register_michael_mic_failure_cb_impl(a: *mut c_void); }
    log::info!("esp-wifi: sta mic cb enter");
    ic_register_michael_mic_failure_cb_impl(a);
    log::info!("esp-wifi: sta mic cb exit");
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_setup_pmf() {
    unsafe extern "C" { fn ieee80211_setup_pmf_impl(); }
    log::info!("esp-wifi: sta pmf enter");
    ieee80211_setup_pmf_impl();
    log::info!("esp-wifi: sta pmf exit");
}
#[no_mangle]
pub unsafe extern "C" fn ic_set_interface(a: u32, b: *mut c_void) -> i32 {
    unsafe extern "C" { fn ic_set_interface_impl(a: u32, b: *mut c_void) -> i32; }
    log::info!("esp-wifi: sta set interface enter");
    let rc = ic_set_interface_impl(a, b);
    log::info!("esp-wifi: sta set interface exit {}", rc);
    rc
}
#[no_mangle]
pub unsafe extern "C" fn ppProcessTxQ(queue: usize) -> i32 {
    unsafe extern "C" { fn ppProcessTxQ_impl(queue: usize) -> i32; }
    let rc = ppProcessTxQ_impl(queue);
    // lmacTxFrame finalizes hardware-facing descriptors after ic_tx_pkt returns.
    cache_writeback(super::dma::static_base(), 4096);
    cache_writeback(super::dma::arena_base(), super::dma::arena_size());
    rc
}

#[no_mangle]
pub unsafe extern "C" fn pp_post(kind: u32, event: *mut c_void) -> i32 {
    unsafe extern "C" { fn pp_post_impl(kind: u32, event: *mut c_void) -> i32; }
    pp_post_impl(kind, event)
}
#[no_mangle]
pub unsafe extern "C" fn scan_set_scan_id(id: u8) {
    unsafe extern "C" { fn scan_set_scan_id_impl(id: u8); }
    log::info!("esp-wifi: scan set id enter {}", id);
    scan_set_scan_id_impl(id);
    log::info!("esp-wifi: scan set id exit");
}
#[no_mangle]
pub unsafe extern "C" fn ieee80211_ioctl(event: *mut c_void) -> i32 {
    unsafe extern "C" { fn ieee80211_ioctl_impl(event: *mut c_void) -> i32; }
    let kind = if event.is_null() { 0xff } else { core::ptr::read_volatile(event as *const u8) };
    log::info!("esp-wifi: ioctl enter {}", kind);
    let rc = ieee80211_ioctl_impl(event);
    log::info!("esp-wifi: ioctl exit {} rc={}", kind, rc);
    rc
}
static mut WIFI_NVS_DEFAULT: [u8; 0x400] = [0; 0x400];

#[no_mangle]
pub extern "C" fn wifi_nvs_get() -> *mut c_void {
    // WiFi NVS is disabled; provide neutral zeroed storage rather than a
    // synthetic SSID/password and radio configuration.
    unsafe { WIFI_NVS_DEFAULT.as_mut_ptr() as *mut c_void }
}



#[no_mangle]
pub extern "C" fn phy_open_fe_bb_clk() {
    unsafe {
        mmio_m(0x2010_0400, true, 0x1e7);
        scan_trace(*b"O00\n");
        let old = mmio_m(0x2010_0800, false, 0);
        mmio_m(0x2010_0800, true, old | 3);
        scan_trace(*b"O10\n");
        let force = bb_enable_access();
        mmio_m(0x2010_7c80, true, 0xffff_ffff);
        mmio_m(0x2010_9c08, true, force);
        scan_trace(*b"O20\n");
    }
}

#[no_mangle]
pub extern "C" fn phy_rfpll_chgp_cal() { unsafe { rom0(0x2f801640) }; }

#[no_mangle]
pub extern "C" fn phy_i2c_master_cmd_mem_init() {
    unsafe extern "C" { fn phy_i2c_master_cmd_mem_init_impl(); }
    log::info!("esp-wifi: i2c_master begin clk={:08x}", os::mmio_read(0x2010_f018));
    unsafe { phy_i2c_master_cmd_mem_init_impl() };
    log::info!("esp-wifi: i2c_master end");
}
#[no_mangle]
pub extern "C" fn phy_rfcal_data_check_new(a0: u32, a1: *mut c_void, a2: *const c_void, a3: u32) -> i32 {
    unsafe extern "C" { fn phy_rfcal_data_check_new_impl(a0: u32, a1: *mut c_void, a2: *const c_void, a3: u32) -> i32; }
    log::info!("esp-wifi: cal_data_check begin");
    let rc = unsafe { phy_rfcal_data_check_new_impl(a0, a1, a2, a3) };
    log::info!("esp-wifi: cal_data_check end {}", rc);
    rc
}
#[no_mangle]
pub extern "C" fn phy_rf_cal_data_backup_new(a0: *mut c_void) {
    unsafe extern "C" { fn phy_rf_cal_data_backup_new_impl(a0: *mut c_void); }
    log::info!("esp-wifi: cal_backup begin");
    unsafe { phy_rf_cal_data_backup_new_impl(a0) };
    log::info!("esp-wifi: cal_backup end");
}
#[no_mangle]
pub extern "C" fn phy_rf_cal_data_recovery_new(a0: *mut c_void) {
    unsafe extern "C" { fn phy_rf_cal_data_recovery_new_impl(a0: *mut c_void); }
    log::info!("esp-wifi: cal_recovery begin");
    unsafe { phy_rf_cal_data_recovery_new_impl(a0) };
    log::info!("esp-wifi: cal_recovery end");
}

#[no_mangle]
pub extern "C" fn phy_rf_init_impl() {
    log::info!("esp-wifi: rf_init begin");
    unsafe { phy_rf_init_traced() };
    log::info!("esp-wifi: rf_init end");
}

#[no_mangle]
pub extern "C" fn phy_bb_init() {
    unsafe extern "C" { fn phy_bb_init_impl(); }
    log::info!("esp-wifi: bb_init begin");
    unsafe { phy_bb_init_impl() };
    log::info!("esp-wifi: bb_init end");
}

#[no_mangle]
pub extern "C" fn phy_get_xtal_freq() -> u32 {
    unsafe extern "C" { fn phy_get_xtal_freq_impl() -> u32; }
    log::info!("esp-wifi: xtal_freq begin");
    let rc = unsafe { phy_get_xtal_freq_impl() };
    log::info!("esp-wifi: xtal_freq end {}", rc);
    rc
}
#[no_mangle]
pub extern "C" fn phy_xtal_duty_cal_init(value: u32) {
    unsafe extern "C" { fn phy_xtal_duty_cal_init_impl(value: u32); }
    log::info!("esp-wifi: xtal_duty begin");
    unsafe { phy_xtal_duty_cal_init_impl(value) };
    log::info!("esp-wifi: xtal_duty end");
}
#[no_mangle]
pub extern "C" fn phy_get_temp_init() -> u32 {
    unsafe extern "C" { fn phy_get_temp_init_impl() -> u32; }
    log::info!("esp-wifi: temp_init begin");
    let rc = unsafe { phy_get_temp_init_impl() };
    log::info!("esp-wifi: temp_init end {}", rc);
    rc
}
#[no_mangle]
pub extern "C" fn phy_get_rf_cal_version() -> u32 {
    unsafe extern "C" { fn phy_get_rf_cal_version_impl() -> u32; }
    log::info!("esp-wifi: cal_version begin");
    let rc = unsafe { phy_get_rf_cal_version_impl() };
    log::info!("esp-wifi: cal_version end {}", rc);
    rc
}

#[no_mangle]
pub extern "C" fn esp_phy_get_init_data() -> *const c_void {
    unsafe extern "C" { static xous_phy_init_data: u8; }
    unsafe { &xous_phy_init_data as *const u8 as *const c_void }
}

#[no_mangle]
pub extern "C" fn esp_phy_load_cal_data_from_nvs(arg: *mut c_void) -> i32 {
    if arg.is_null() {
        return -1;
    }
    super::calibration::write_calibration(arg as *mut u8);
    0
}

#[no_mangle]
pub extern "C" fn esp_phy_load_cal_and_init() {
    unsafe extern "C" { fn esp_phy_load_cal_and_init_impl(); }
    log::info!("esp-wifi: PHY load/init begin");
    unsafe { esp_phy_load_cal_and_init_impl() };
    log::info!("esp-wifi: PHY load/init end");
}

#[no_mangle]
pub static mut RTC_WDT: u32 = 0x2080_1000;

// ---- misc ------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn efuse_hal_blk_version() -> u32 { 1 }

#[no_mangle]
pub extern "C" fn pvt_auto_dbias_enable(_enable: bool) {}

#[no_mangle]
pub extern "C" fn rom_gpio_get_input_level(_gpio: u32) -> u32 { 0 }

#[no_mangle]
pub extern "C" fn phy_tsens_read_init(_enable: u32, _value: u32) {}

#[no_mangle]
pub extern "C" fn misc_nvs_init() -> i32 {
    unsafe extern "C" { static mut g_misc_nvs: *mut c_void; }
    unsafe { g_misc_nvs = wifi_nvs_get(); }
    0
}
#[no_mangle]
pub extern "C" fn misc_nvs_deinit() -> i32 {
    unsafe extern "C" { static mut g_misc_nvs: *mut c_void; }
    unsafe { g_misc_nvs = core::ptr::null_mut(); }
    0
}
#[no_mangle]
pub static mut mesh_sta_auth_expire_time: u32 = 0;
#[no_mangle]
pub static mut g_log_level: u32 = 1;
#[no_mangle]
pub static mut g_espnow_user_oui: [u8; 6] = [0; 6];

#[no_mangle]
pub static mut _thread_local_data_start: u8 = 0;
#[no_mangle]
pub static mut _thread_local_data_end: u8 = 0;
#[no_mangle]
pub static mut _thread_local_bss_start: u8 = 0;
#[no_mangle]
pub static mut _thread_local_bss_end: u8 = 0;
#[no_mangle]
pub static mut _esp_err_msg_tbl_start: u8 = 0;
#[no_mangle]
pub static mut _esp_err_msg_tbl_end: u8 = 0;

#[no_mangle]
pub extern "C" fn xous_radio_log(text: *const u8) {
    if !text.is_null() {
        let text = unsafe { core::ffi::CStr::from_ptr(text) }.to_str().unwrap_or("<invalid>");
        log::info!("radio: {}", text);
    }
}

#[no_mangle]
pub extern "C" fn putchar(c: u8) -> u8 {
    log::info!("{}", c as char);
    c
}

// The ROM coexist/PP data symbols are bound in rom_required.S.
