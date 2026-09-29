#![allow(unsafe_op_in_unsafe_fn)]
// ESP32-S31 wireless backend built directly on the prebuilt C libraries.

use core::ffi::c_void;
use std::collections::VecDeque;
use std::sync::Mutex;

use super::{dma, ffi::*, os};

static RX_QUEUE: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
static RX_BUFFER_POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
static EVENT_QUEUE: Mutex<VecDeque<WifiEvent>> = Mutex::new(VecDeque::new());

pub fn recycle_rx_buffer(mut frame: Vec<u8>) {
    let mut pool = RX_BUFFER_POOL.lock().unwrap();
    if pool.len() < 32 {
        frame.clear();
        pool.push(frame);
    }
}
static mut INITIALIZED: bool = false;
static mut SUPPLICANT_INITIALIZED: bool = false;
static mut ROM_MAPS: Option<Vec<xous::MemoryRange>> = None;

#[derive(Debug, Copy, Clone)]
pub enum WifiEvent {
    StaStarted,
    Connected,
    Disconnected { reason: u8 },
    ScanDone { status: u32, count: u8 },
}

pub fn next_event() -> Option<WifiEvent> {
    EVENT_QUEUE.lock().unwrap().pop_front()
}

fn remap_rom_page(page: usize) -> xous::MemoryRange {
    unsafe {
        let original = core::slice::from_raw_parts(page as *const u32, 1024).to_vec();
        xous::syscall::unmap_memory(xous::MemoryRange::new(page, 4096).unwrap())
            .expect("couldn't unmap ROM page");
        let mut phys = 0x5010_0000usize;
        let patched = loop {
            if let Ok(range) = xous::syscall::map_memory(
                xous::MemoryAddress::new(phys),
                Some(xous::MemoryAddress::new(page).unwrap()),
                4096,
                xous::MemoryFlags::R | xous::MemoryFlags::W | xous::MemoryFlags::X,
            ) {
                break range;
            }
            phys += 4096;
            assert!(phys < 0x5040_0000, "couldn't allocate ROM patch page");
        };
        log::info!("esp-wifi: ROM page {:08x} physical {:08x}", page, phys);
        core::ptr::copy_nonoverlapping(original.as_ptr(), patched.as_mut_ptr() as *mut u32, 1024);
        patched
    }
}

fn sync_rom_page(cache: &xous::MemoryRange, phys: usize) {
    unsafe {
        let regs = cache.as_mut_ptr() as *mut u32;
        regs.add(0xa0 / 4).write_volatile(1 << 4);
        regs.add(0xa4 / 4).write_volatile(phys as u32);
        regs.add(0xa8 / 4).write_volatile(4096);
        for _ in 0..2 {
            regs.add(0x9c / 4).write_volatile(1 << 3);
            let mut guard = 0u32;
            while regs.add(0x9c / 4).read_volatile() & (1 << 4) == 0 {
                guard += 1;
                assert!(guard < 1 << 20, "ROM patch cache sync timed out");
            }
        }
    }
}

fn patch_rom_delay() -> (xous::MemoryRange, xous::MemoryRange) {
    const PAGE: usize = 0x2f80_3000;
    unsafe {
        let patched = remap_rom_page(PAGE);
        let target = super::support::ets_delay_us as usize;
        let high = (target + 0x800) >> 12;
        let low = (target as i32 - ((high as i32) << 12)) as u32;
        let ram = patched.as_mut_ptr() as *mut u32;
        ram.add(0x3c / 4).write_volatile(((high as u32) << 12) | 0x2b7);
        ram.add(0x40 / 4).write_volatile((low << 20) | (5 << 15) | 0x67);
        ram.add(0x6b8 / 4).write_volatile(((high as u32) << 12) | 0x2b7);
        ram.add(0x6bc / 4).write_volatile((low << 20) | (5 << 15) | 0x67);
        let cache = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2c00_0000),
            Some(xous::MemoryAddress::new(0x2c00_0000).unwrap()),
            4096,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map CACHE_L1");
        sync_rom_page(&cache, PAGE);
        log::info!("esp-wifi: ROM delay remapped");
        (patched, cache)
    }
}

fn patch_rom_conversions(cache: &xous::MemoryRange) -> xous::MemoryRange {
    const PAGE: usize = 0x2f80_1000;
    unsafe {
        let patched = remap_rom_page(PAGE);
        let ram = patched.as_mut_ptr() as *mut u32;
        ram.add(0x3a8 / 4).write_volatile(0x0000_8082);
        ram.add(0x5e8 / 4).write_volatile(0x0000_8082);
        ram.add(0x504 / 4).write_volatile(0x0190_0513);
        ram.add(0x504 / 4 + 1).write_volatile(0x0000_8082);
        sync_rom_page(cache, PAGE);
        log::info!("esp-wifi: ROM conversions remapped");
        patched
    }
}

fn map_rom() {
    unsafe {
        if ROM_MAPS.is_some() {
            return;
        }
        let code = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2f80_0000),
            Some(xous::MemoryAddress::new(0x2f80_0000).unwrap()),
            0x8_0000,
            xous::MemoryFlags::R | xous::MemoryFlags::W | xous::MemoryFlags::X,
        )
        .expect("couldn't identity-map ROM code");
        let (patched_delay, cache) = patch_rom_delay();
        log::info!("esp-wifi: ROM conversion readback {:08x}", core::ptr::read_volatile(0x2f80_1600 as *const u32));
        let data = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2f07_f000),
            Some(xous::MemoryAddress::new(0x2f07_f000).unwrap()),
            0x1000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map ROM data page");
        log::info!("esp-wifi: ROM table {:08x} {:08x} {:08x} {:08x}",
            core::ptr::read_volatile(0x2f07fc3c as *const u32),
            core::ptr::read_volatile(0x2f07fc40 as *const u32),
            core::ptr::read_volatile(0x2f07fc44 as *const u32),
            core::ptr::read_volatile(0x2f07fc48 as *const u32));
        super::support::init_phy_funs();
        let modem = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2010_0000),
            Some(xous::MemoryAddress::new(0x2010_0000).unwrap()),
            0x2_0000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map modem registers");
        let efuse = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2071_5000),
            Some(xous::MemoryAddress::new(0x2071_5000).unwrap()),
            0x1000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map eFuse registers");
        let systimer = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2039_9000),
            Some(xous::MemoryAddress::new(0x2039_9000).unwrap()),
            0x1000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map system timer");
        let sysclock = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2058_7000),
            Some(xous::MemoryAddress::new(0x2058_7000).unwrap()),
            0x1000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map system clock registers");
        let rtc = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2070_1000),
            Some(xous::MemoryAddress::new(0x2070_1000).unwrap()),
            0x1000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map RTC/PMU registers");
        let pmu = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2070_0000),
            Some(xous::MemoryAddress::new(0x2070_0000).unwrap()),
            0x5000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map PMU registers");
        let rtc_timer = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2080_0000),
            Some(xous::MemoryAddress::new(0x2080_0000).unwrap()),
            0x2_0000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map RTC timer registers");
        let flash_host = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2050_0000),
            Some(xous::MemoryAddress::new(0x2050_0000).unwrap()),
            0x1000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map flash-host registers");
        let int_matrix = xous::syscall::map_memory(
            xous::MemoryAddress::new(0x2058_5000),
            Some(xous::MemoryAddress::new(0x2058_5000).unwrap()),
            0x1000,
            xous::MemoryFlags::R | xous::MemoryFlags::W,
        )
        .expect("couldn't map interrupt matrix");
        ROM_MAPS = Some(vec![code, data, modem, efuse, systimer, sysclock, rtc, pmu, rtc_timer, flash_host, int_matrix, patched_delay, cache]);
    }
}

fn corrected_wpa_crypto_funcs() -> WpaCryptoFuncs {
    let mut funcs = unsafe { g_wifi_default_wpa_crypto_funcs };
    funcs.pbkdf2_sha1 = super::support::pbkdf2_sha1 as *const c_void;
    funcs
}

fn default_init_config() -> WifiInitConfig {
    WifiInitConfig {
        osi_funcs: &raw mut os::OSI_FUNCS,
        wpa_crypto_funcs: corrected_wpa_crypto_funcs(),
        static_rx_buf_num: 4,
        dynamic_rx_buf_num: 8,
        tx_buf_type: 1,
        static_tx_buf_num: 0,
        dynamic_tx_buf_num: 32,
        rx_mgmt_buf_type: 0,
        rx_mgmt_buf_num: 5,
        cache_tx_buf_num: 0,
        csi_enable: 0,
        ampdu_rx_enable: 1,
        ampdu_tx_enable: 1,
        amsdu_tx_enable: 0,
        nvs_enable: 0,
        nano_enable: 0,
        rx_ba_win: 4,
        wifi_task_core_id: 0,
        beacon_max_len: 752,
        mgmt_sbuf_num: 32,
        feature_caps: 0,
        sta_disconnected_pm: false,
        espnow_max_encrypt_num: 7,
        tx_hetb_queue_num: 3,
        dump_hesigb_enable: false,
        privacy_enhancements: false,
        rmac_auto_reset_int: 0,
        magic: WIFI_INIT_CONFIG_MAGIC,
    }
}

unsafe extern "C" fn rx_callback(buffer: *mut c_void, len: u16, eb: *mut c_void) -> i32 {
    static mut RX_FRAMES: usize = 0;
    if !buffer.is_null() && len != 0 {
        let mut frame = RX_BUFFER_POOL.lock().unwrap().pop()
            .unwrap_or_else(|| Vec::with_capacity(2048));
        frame.clear();
        frame.extend_from_slice(core::slice::from_raw_parts(buffer as *const u8, len as usize));
        RX_QUEUE.lock().unwrap().push_back(frame);
        unsafe {
            RX_FRAMES += 1;
            if RX_FRAMES <= 4 {
                log::info!("esp-wifi: RX frame {} bytes", len);
            }
        }
    }
    if !eb.is_null() {
        esp_wifi_internal_free_rx_buffer(eb);
    }
    0
}

pub(crate) unsafe extern "C" fn event_handler(
    _arg: *mut c_void,
    _base: *const u8,
    id: i32,
    data: *mut c_void,
) {
    match id {
        WIFI_EVENT_STA_START => {
            log::info!("esp-wifi: station started");
            EVENT_QUEUE.lock().unwrap().push_back(WifiEvent::StaStarted);
        }
        WIFI_EVENT_STA_CONNECTED => {
            log::info!("esp-wifi: associated");
            EVENT_QUEUE.lock().unwrap().push_back(WifiEvent::Connected);
        }
        WIFI_EVENT_STA_DISCONNECTED => {
            let reason = if data.is_null() { 0 } else { (*(data as *const WifiEventStaDisconnected)).reason };
            log::warn!("esp-wifi: disconnected reason={}", reason);
            EVENT_QUEUE.lock().unwrap().push_back(WifiEvent::Disconnected { reason });
        }
        WIFI_EVENT_SCAN_DONE => {
            if data.is_null() {
                log::info!("esp-wifi: scan complete without status");
            } else {
                let done = *(data as *const WifiEventStaScanDone);
                log::info!("esp-wifi: scan complete status={} count={} id={}", done.status, done.number, done.scan_id);
                EVENT_QUEUE.lock().unwrap().push_back(WifiEvent::ScanDone { status: done.status, count: done.number });
            }
        }
        _ => {}
    }
}

pub fn init() -> Result<(), i32> {
    unsafe {
        if INITIALIZED {
            return Ok(());
        }
        if dma::init().is_err() {
            return Err(-1);
        }
        log::info!("esp-wifi: DMA ready");
        map_rom();
        log::info!("esp-wifi: ROM mapped");
        // ROM get/set CPU frequency are trivial accessors for this multiplier
        // (ROM page offsets 0x36d4/0x36de). Access the mapped cell directly;
        // executing those accessors through the remapped page intermittently
        // raises a spurious illegal-instruction exception.
        let multiplier = 0x2f07_fa2c as *mut u32;
        let before = unsafe { core::ptr::read_volatile(multiplier) };
        unsafe { core::ptr::write_volatile(multiplier, 320) };
        let after = unsafe { core::ptr::read_volatile(multiplier) };
        log::info!("esp-wifi: CPU frequency {} -> {} MHz", before, after);
        unsafe extern "C" {
            fn esp_clk_slowclk_cal_set(value: u32);
            fn modem_clock_select_lp_clock_source(module: u32, source: u32, divider: u32);
            fn pmu_init();
        }
        pmu_init();
        log::info!("esp-wifi: PMU initialized");
        let slowclk = 0x0034_f5cd;
        esp_clk_slowclk_cal_set(slowclk);
        modem_clock_select_lp_clock_source(5, 0, 0);
        log::info!("esp-wifi: slowclk calibration={:08x}", slowclk);
        super::support::mmio_m(0x2058_7000, true, 1);
        super::support::mmio_m(0x2058_7014, true, 1);
        for (address, value) in [
            (0x2010_001c, 0x5080_060c), (0x2010_0024, 0x1980_0249),
            (0x2010_0028, 0x2582_4f58), (0x2010_002c, 0x07f4_0367),
            (0x2010_0030, 0x0080_a400), (0x2010_0034, 0x0494_1cc1),
            (0x2010_0038, 0x0000_0143), (0x2010_f000, 0x0000_0000),
            (0x2010_f00c, 0x0000_0001), (0x2010_f018, 0x0000_0005),
            (0x2010_f01c, 0x0000_0004), (0x2070_404c, 0x0000_8100),
            (0x2070_4054, 0x4000_0000), (0x2070_4058, 0x3680_0000),
            (0x2070_405c, 0x19f0_0000), (0x2070_4064, 0x0010_0010),
            (0x2070_4070, 0x3800_0000), (0x2070_4074, 0xd004_0000),
            (0x2070_4014, 0x8000_0000), (0x2070_4018, 0x0080_0000),
            (0x2070_401c, 0x19c0_0000), (0x2070_4020, 0x0200_0000),
            (0x2070_4024, 0x0100_00a0), (0x2070_4030, 0x0800_0000),
            (0x2070_4034, 0xd004_2ff0), (0x2070_4120, 0x0000_0000),
            (0x2070_4130, 0x0000_0000),
        ] {
            core::ptr::write_volatile(address as *mut u32, value);
        }
        let i2c_clk = super::support::mmio_m(0x2010_9c04, false, 0);
        super::support::mmio_m(0x2010_9c04, true, i2c_clk | (1 << 12));
        let cfg = default_init_config();
        unsafe extern "C" {
            fn esp_wifi_internal_update_modem_sleep_default_params();
            fn esp_wifi_set_sleep_min_active_time(value: u32);
            fn esp_wifi_set_keep_alive_time(value: u32);
            fn esp_wifi_set_sleep_wait_broadcast_data_time(value: u32);
        }
        unsafe {
            esp_wifi_internal_update_modem_sleep_default_params();
            esp_wifi_set_sleep_min_active_time(50 * 1000);
            esp_wifi_set_keep_alive_time(10 * 1000 * 1000);
            esp_wifi_set_sleep_wait_broadcast_data_time(15 * 1000);
        }
        log::info!("esp-wifi: calling esp_wifi_init");
        let coex_rc = os::coex_init_pub();
        log::info!("esp-wifi: coexistence init rc={}", coex_rc);
        if coex_rc != ESP_OK {
            return Err(coex_rc);
        }
        let rc = esp_wifi_init_internal(&cfg);
        log::info!("esp-wifi: esp_wifi_init rc={}", rc);
        if rc != ESP_OK {
            log::error!("esp-wifi: init failed {}", rc);
            return Err(rc);
        }
        unsafe extern "C" { fn esp_supplicant_init() -> i32; }
        let rc = unsafe { esp_supplicant_init() };
        if rc != ESP_OK {
            log::error!("esp-wifi: supplicant init failed {}", rc);
            return Err(rc);
        }
        SUPPLICANT_INITIALIZED = true;
        log::info!("esp-wifi: setting station mode");
        let rc = esp_wifi_set_mode(WIFI_MODE_STA);
        log::info!("esp-wifi: set_mode rc={}", rc);
        if rc != ESP_OK {
            return Err(rc);
        }
        let country = WifiCountry { cc: *b"01\0", schan: 1, nchan: 11, max_tx_power: 20, policy: 0 };
        let rc = esp_wifi_set_country(&country);
        if rc != ESP_OK {
            log::error!("esp-wifi: set country failed {}", rc);
            return Err(rc);
        }
        if let Some(ssid) = option_env!("XOUS_WIFI_SSID") {
            configure_station(ssid, option_env!("XOUS_WIFI_PASSWORD").unwrap_or(""))?;
        }
        os::init_timers();
        let rx_rc = esp_wifi_internal_reg_rxcb(WIFI_IF_STA, rx_callback);
        if rx_rc != ESP_OK {
            log::error!("esp-wifi: RX callback registration failed {}", rx_rc);
            return Err(rx_rc);
        }
        let rc = esp_wifi_start();
        unsafe extern "C" { fn esp_wifi_set_ps(mode: i32) -> i32; }
        let ps_rc = esp_wifi_set_ps(0);
        log::info!("esp-wifi: set_ps rc={}", ps_rc);
        if rc != ESP_OK {
            log::error!("esp-wifi: start failed {}", rc);
            return Err(rc);
        }
        unsafe extern "C" { fn wDev_ProcessFiq(); }
        os::set_intr_pub(0, 0x7a, 1, 1);
        os::set_intr_pub(0, 0x78, 1, 1);
        os::set_isr_pub(17, wDev_ProcessFiq as *const c_void, core::ptr::null_mut());
        os::ints_on_pub(1 << 17);
        super::support::esprv_intc_int_enable(1 << 17);
        let pending = super::support::mmio_m(0x2010_4c48, false, 0);
        super::support::mmio_m(0x2010_4c4c, true, 0xffff_ffff);
        log::info!("esp-wifi: cleared MAC events {:08x}", pending);
        log::info!("esp-wifi: MAC event mask {:08x}", super::support::mmio_m(0x2010_4c40, false, 0));
        super::support::mmio_m(0x2010_4c44, true, 0x0400_041f);
        unsafe extern "C" { fn wifi_rf_phy_enable(); }
        unsafe { wifi_rf_phy_enable() };
        unsafe extern "C" { fn chm_init_late(); }
        unsafe { chm_init_late() };
        log::info!("esp-wifi: RF enabled");
        log::info!("esp-wifi: start returned");
        INITIALIZED = true;
        Ok(())
    }
}

pub fn station_ip_ready() {
    if option_env!("XOUS_WIFI_CPU_MEASURE").is_some() {
        let start_cycles = os::mcycle();
        let start_ticks = os::monotonic_ticks();
        while os::monotonic_ticks().saturating_sub(start_ticks) < 160_000 {}
        let end_cycles = os::mcycle();
        let elapsed_ticks = os::monotonic_ticks().saturating_sub(start_ticks).max(1);
        let cycles_per_ms = (end_cycles.wrapping_sub(start_cycles) as u64 * 16_000) / elapsed_ticks;
        log::info!("esp-wifi: M-mode measured {} cycles/ms", cycles_per_ms);
    }
    let rc = unsafe { esp_wifi_internal_set_sta_ip() };
    if rc != ESP_OK {
        log::warn!("esp-wifi: station IP notification failed {}", rc);
    }
}

pub fn mac_address() -> Result<[u8; 6], i32> {
    let mut mac = [0u8; 6];
    let rc = unsafe { esp_wifi_get_mac(WIFI_IF_STA, mac.as_mut_ptr()) };
    if rc == ESP_OK { Ok(mac) } else { Err(rc) }
}

pub fn sync_dma() {
    for (address, length) in [
        (super::dma::static_base(), 4096usize),
        (super::dma::arena_base(), super::dma::arena_size()),
    ] {
        unsafe { super::support::cache_writeback(address, length) };
    }
}

pub fn writeback_dma() {
    for (address, length) in [
        (super::dma::static_base(), 4096usize),
        (super::dma::arena_base(), super::dma::arena_size()),
    ] {
        unsafe { super::support::cache_writeback(address, length) };
    }
}

pub fn start_scan() -> Result<(), i32> {
    let rc = unsafe { esp_wifi_scan_start(core::ptr::null(), false) };
    log::info!("esp-wifi: scan start rc={}", rc);
    if rc == ESP_OK {
        // scan_start reconfigures the RX ring; flush after those writes so
        // the MAC sees the new descriptors, not the pre-scan cached contents.
        writeback_dma();
        log::info!("esp-wifi: scan DMA synced");
        Ok(())
    } else {
        Err(rc)
    }
}

pub fn start_scan_channel(channel: u8) -> Result<(), i32> {
    let mut config: WifiScanConfig = unsafe { core::mem::zeroed() };
    config.channel = channel;
    let rc = unsafe { esp_wifi_scan_start(&mut config as *mut WifiScanConfig as *mut c_void, false) };
    if rc == ESP_OK {
        writeback_dma();
        Ok(())
    } else {
        Err(rc)
    }
}

pub fn scan_results() -> Result<Vec<WifiApRecord>, i32> {
    unsafe {
        let mut n = 0u16;
        let rc = esp_wifi_scan_get_ap_num(&mut n);
        if rc != ESP_OK {
            return Err(rc);
        }
        if n == 0 {
            return Ok(Vec::new());
        }
        let mut records: Vec<WifiApRecord> = vec![core::mem::zeroed(); n as usize];
        let rc = esp_wifi_scan_get_ap_records(&mut n, records.as_mut_ptr());
        if rc != ESP_OK {
            return Err(rc);
        }
        records.truncate(n as usize);
        Ok(records)
    }
}

pub fn scan() -> Result<Vec<WifiApRecord>, i32> {
    log::info!("esp-wifi: scan begin");
    let rc = unsafe { esp_wifi_scan_start(core::ptr::null(), true) };
    if rc != ESP_OK {
        log::error!("esp-wifi: scan failed {}", rc);
        return Err(rc);
    }
    scan_results()
}

fn configure_station(ssid: &str, password: &str) -> Result<(), i32> {
    if ssid.len() > 32 || password.len() > 64 {
        return Err(-1);
    }
    unsafe {
        if !SUPPLICANT_INITIALIZED {
            let rc = esp_supplicant_init();
            if rc != ESP_OK {
                log::error!("esp-wifi: supplicant init failed {}", rc);
                return Err(rc);
            }
            SUPPLICANT_INITIALIZED = true;
        }
        let mut config: WifiConfig = core::mem::zeroed();
        config.sta.ssid[..ssid.len()].copy_from_slice(ssid.as_bytes());
        config.sta.password[..password.len()].copy_from_slice(password.as_bytes());
        config.sta.threshold.authmode = if password.is_empty() { 0 } else { 3 }; // WPA2_PSK
        config.sta.sae_pwe_h2e = 2;
        let rc = esp_wifi_set_config(WIFI_IF_STA, &mut config as *mut WifiConfig as *mut c_void);
        log::info!("esp-wifi: station config for '{}' rc={}", ssid, rc);
        if rc != ESP_OK {
            return Err(rc);
        }
        Ok(())
    }
}

pub fn connect() -> Result<(), i32> {
    let rc = unsafe { esp_wifi_connect() };
    log::info!("esp-wifi: connect rc={}", rc);
    if rc == ESP_OK { Ok(()) } else { Err(rc) }
}

pub fn join(ssid: &str, password: &str) -> Result<(), i32> {
    configure_station(ssid, password)?;
    connect()
}

pub fn leave() -> Result<(), i32> {
    let rc = unsafe { esp_wifi_disconnect() };
    if rc == ESP_OK { Ok(()) } else { Err(rc) }
}

pub fn start() -> Result<(), i32> {
    unsafe {
        let rc = esp_wifi_start();
        if rc != ESP_OK {
            return Err(rc);
        }
        let rc = esp_wifi_internal_reg_rxcb(WIFI_IF_STA, rx_callback);
        if rc == ESP_OK { Ok(()) } else { Err(rc) }
    }
}

pub fn stop() -> Result<(), i32> {
    let rc = unsafe { esp_wifi_stop() };
    if rc == ESP_OK { Ok(()) } else { Err(rc) }
}

pub fn rssi() -> Result<i32, i32> {
    let mut value = 0i32;
    let rc = unsafe { esp_wifi_sta_get_rssi(&mut value) };
    if rc == ESP_OK { Ok(value) } else { Err(rc) }
}

pub fn tx(frame: &[u8]) -> Result<(), i32> {
    if let Ok(phys) = xous::syscall::virt_to_phys(frame.as_ptr() as usize) {
        unsafe { super::support::cache_writeback(phys, frame.len()) };
    }
    const ESP_ERR_NO_MEM: i32 = 0x101;
    let mut rc = unsafe { esp_wifi_internal_tx(WIFI_IF_STA, frame.as_ptr(), frame.len() as u16) };
    for _ in 0..50 {
        if rc == ESP_OK {
            return Ok(());
        }
        if rc != ESP_ERR_NO_MEM {
            break;
        }
        // TX completion returns vendor packet buffers to the DMA arena. Pump
        // it here because a burst can otherwise exhaust the arena while the
        // main smoltcp loop is blocked waiting for this frame.
        super::os::runtime_poll();
        std::thread::sleep(std::time::Duration::from_millis(1));
        rc = unsafe { esp_wifi_internal_tx(WIFI_IF_STA, frame.as_ptr(), frame.len() as u16) };
    }
    if rc == ESP_OK { Ok(()) } else { Err(rc) }
}

pub fn rx() -> Option<Vec<u8>> { RX_QUEUE.lock().unwrap().pop_front() }

pub fn probe() {
    std::thread::spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        if let Ok(xous::Result::Scalar5(pc, _, _, _, _)) =
            xous::rsyscall(xous::SysCall::PlatformSpecific(0xC0DE_0002, 17, 3, 0, 0, 0, 0))
        {
            log::info!("esp-wifi: PP pc {:08x} mac={:08x} rst={:08x} clk={:08x}",
                pc, os::mmio_read(0x2010_4cac), os::mmio_read(0x2010_9c10), os::mmio_read(0x2010_9c14));
        }
    });
    log::info!("esp-wifi: init begin");
    match init() {
        Ok(()) => {
            match scan() {
                Ok(records) => {
                    log::info!("esp-wifi: {} access points found", records.len());
                    for ap in records.iter().take(12) {
                        let len = ap.ssid.iter().position(|c| *c == 0).unwrap_or(ap.ssid.len());
                        let ssid = core::str::from_utf8(&ap.ssid[..len]).unwrap_or("<invalid>");
                        log::info!("  '{}' ch={} rssi={} auth={}", ssid, ap.primary, ap.rssi, ap.authmode);
                    }
                }
                Err(e) => log::error!("esp-wifi: scan returned {}", e),
            }
        }
        Err(e) => log::error!("esp-wifi: initialization returned {}", e),
    }
}
