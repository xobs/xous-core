// Rust-only C ABI for the prebuilt ESP32-S31 wireless libraries.
#![allow(non_camel_case_types, non_snake_case)]

use core::ffi::c_void;

pub type FnPtr = *const c_void;
pub const ESP_OK: i32 = 0;
pub const WIFI_IF_STA: i32 = 0;
pub const WIFI_MODE_STA: i32 = 1;
pub const WIFI_EVENT: i32 = 1;
pub const WIFI_EVENT_SCAN_DONE: i32 = 1;
pub const WIFI_EVENT_STA_START: i32 = 2;
pub const WIFI_EVENT_STA_STOP: i32 = 3;
pub const WIFI_EVENT_STA_CONNECTED: i32 = 4;
pub const WIFI_EVENT_STA_DISCONNECTED: i32 = 5;
pub const WIFI_INIT_CONFIG_MAGIC: i32 = 0x1F2F3F4F;
pub const WIFI_OS_ADAPTER_VERSION: i32 = 9;
pub const WIFI_OS_ADAPTER_MAGIC: i32 = 0xDEADBEAFu32 as i32;
pub const OSI_FUNCS_TIME_BLOCKING: u32 = 0xffff_ffff;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WpaCryptoFuncs {
    pub size: u32,
    pub version: u32,
    pub hmac_sha256_vector: FnPtr,
    pub pbkdf2_sha1: FnPtr,
    pub aes_128_encrypt: FnPtr,
    pub aes_128_decrypt: FnPtr,
    pub omac1_aes_128: FnPtr,
    pub ccmp_decrypt: FnPtr,
    pub ccmp_encrypt: FnPtr,
    pub aes_gmac: FnPtr,
    pub sha256_vector: FnPtr,
    pub aes_wrap: FnPtr,
    pub aes_unwrap: FnPtr,
}

#[repr(C)]
pub struct WifiOsiFuncs {
    pub _version: i32,
    pub _env_is_chip: FnPtr,
    pub _set_intr: FnPtr,
    pub _clear_intr: FnPtr,
    pub _set_isr: FnPtr,
    pub _ints_on: FnPtr,
    pub _ints_off: FnPtr,
    pub _is_from_isr: FnPtr,
    pub _spin_lock_create: FnPtr,
    pub _spin_lock_delete: FnPtr,
    pub _wifi_int_disable: FnPtr,
    pub _wifi_int_restore: FnPtr,
    pub _task_yield_from_isr: FnPtr,
    pub _semphr_create: FnPtr,
    pub _semphr_delete: FnPtr,
    pub _semphr_take: FnPtr,
    pub _semphr_give: FnPtr,
    pub _wifi_thread_semphr_get: FnPtr,
    pub _mutex_create: FnPtr,
    pub _recursive_mutex_create: FnPtr,
    pub _mutex_delete: FnPtr,
    pub _mutex_lock: FnPtr,
    pub _mutex_unlock: FnPtr,
    pub _queue_create: FnPtr,
    pub _queue_delete: FnPtr,
    pub _queue_send: FnPtr,
    pub _queue_send_from_isr: FnPtr,
    pub _queue_send_to_back: FnPtr,
    pub _queue_send_to_front: FnPtr,
    pub _queue_recv: FnPtr,
    pub _queue_msg_waiting: FnPtr,
    pub _event_group_create: FnPtr,
    pub _event_group_delete: FnPtr,
    pub _event_group_set_bits: FnPtr,
    pub _event_group_clear_bits: FnPtr,
    pub _event_group_wait_bits: FnPtr,
    pub _task_create_pinned_to_core: FnPtr,
    pub _task_create: FnPtr,
    pub _task_delete: FnPtr,
    pub _task_delay: FnPtr,
    pub _task_ms_to_tick: FnPtr,
    pub _task_get_current_task: FnPtr,
    pub _task_get_max_priority: FnPtr,
    pub _malloc: FnPtr,
    pub _free: FnPtr,
    pub _event_post: FnPtr,
    pub _get_free_heap_size: FnPtr,
    pub _rand: FnPtr,
    pub _dport_access_stall_other_cpu_start_wrap: FnPtr,
    pub _dport_access_stall_other_cpu_end_wrap: FnPtr,
    pub _wifi_pm_sleep_lock_acquire: FnPtr,
    pub _wifi_pm_sleep_lock_release: FnPtr,
    pub _phy_disable: FnPtr,
    pub _phy_enable: FnPtr,
    pub _phy_update_country_info: FnPtr,
    pub _read_mac: FnPtr,
    pub _timer_arm: FnPtr,
    pub _timer_disarm: FnPtr,
    pub _timer_done: FnPtr,
    pub _timer_setfn: FnPtr,
    pub _timer_arm_us: FnPtr,
    pub _wifi_reset_mac: FnPtr,
    pub _wifi_clock_enable: FnPtr,
    pub _wifi_clock_disable: FnPtr,
    pub _wifi_rtc_enable_iso: FnPtr,
    pub _wifi_rtc_disable_iso: FnPtr,
    pub _esp_timer_get_time: FnPtr,
    pub _nvs_set_i8: FnPtr,
    pub _nvs_get_i8: FnPtr,
    pub _nvs_set_u8: FnPtr,
    pub _nvs_get_u8: FnPtr,
    pub _nvs_set_u16: FnPtr,
    pub _nvs_get_u16: FnPtr,
    pub _nvs_open: FnPtr,
    pub _nvs_close: FnPtr,
    pub _nvs_commit: FnPtr,
    pub _nvs_set_blob: FnPtr,
    pub _nvs_get_blob: FnPtr,
    pub _nvs_erase_key: FnPtr,
    pub _get_random: FnPtr,
    pub _get_time: FnPtr,
    pub _random: FnPtr,
    pub _slowclk_cal_get: FnPtr,
    pub _log_write: FnPtr,
    pub _log_writev: FnPtr,
    pub _log_timestamp: FnPtr,
    pub _malloc_internal: FnPtr,
    pub _realloc_internal: FnPtr,
    pub _calloc_internal: FnPtr,
    pub _zalloc_internal: FnPtr,
    pub _wifi_malloc: FnPtr,
    pub _wifi_realloc: FnPtr,
    pub _wifi_calloc: FnPtr,
    pub _wifi_zalloc: FnPtr,
    pub _wifi_create_queue: FnPtr,
    pub _wifi_delete_queue: FnPtr,
    pub _coex_init: FnPtr,
    pub _coex_deinit: FnPtr,
    pub _coex_enable: FnPtr,
    pub _coex_disable: FnPtr,
    pub _coex_status_get: FnPtr,
    pub _coex_condition_set: FnPtr,
    pub _coex_wifi_request: FnPtr,
    pub _coex_wifi_release: FnPtr,
    pub _coex_wifi_channel_set: FnPtr,
    pub _coex_event_duration_get: FnPtr,
    pub _coex_pti_get: FnPtr,
    pub _coex_schm_status_bit_clear: FnPtr,
    pub _coex_schm_status_bit_set: FnPtr,
    pub _coex_schm_interval_set: FnPtr,
    pub _coex_schm_interval_get: FnPtr,
    pub _coex_schm_curr_period_get: FnPtr,
    pub _coex_schm_curr_phase_get: FnPtr,
    pub _coex_schm_process_restart: FnPtr,
    pub _coex_schm_register_cb: FnPtr,
    pub _coex_register_start_cb: FnPtr,
    pub _regdma_link_set_write_wait_content: FnPtr,
    pub _sleep_retention_find_link_by_id: FnPtr,
    pub _coex_schm_flexible_period_set: FnPtr,
    pub _coex_schm_flexible_period_get: FnPtr,
    pub _coex_schm_get_phase_by_idx: FnPtr,
    pub _coex_configure_preemption_end_cb: FnPtr,
    pub _wifi_disable_ac_ax: FnPtr,
    pub _wifi_bb_sleep_retention_attach: FnPtr,
    pub _wifi_bb_sleep_retention_detach: FnPtr,
    pub _wifi_mac_sleep_retention_attach: FnPtr,
    pub _wifi_mac_sleep_retention_detach: FnPtr,
    pub _magic: i32,
}

#[repr(C)]
pub struct WifiInitConfig {
    pub osi_funcs: *mut WifiOsiFuncs,
    pub wpa_crypto_funcs: WpaCryptoFuncs,
    pub static_rx_buf_num: i32,
    pub dynamic_rx_buf_num: i32,
    pub tx_buf_type: i32,
    pub static_tx_buf_num: i32,
    pub dynamic_tx_buf_num: i32,
    pub rx_mgmt_buf_type: i32,
    pub rx_mgmt_buf_num: i32,
    pub cache_tx_buf_num: i32,
    pub csi_enable: i32,
    pub ampdu_rx_enable: i32,
    pub ampdu_tx_enable: i32,
    pub amsdu_tx_enable: i32,
    pub nvs_enable: i32,
    pub nano_enable: i32,
    pub rx_ba_win: i32,
    pub wifi_task_core_id: i32,
    pub beacon_max_len: i32,
    pub mgmt_sbuf_num: i32,
    pub feature_caps: u64,
    pub sta_disconnected_pm: bool,
    pub espnow_max_encrypt_num: i32,
    pub tx_hetb_queue_num: i32,
    pub dump_hesigb_enable: bool,
    pub privacy_enhancements: bool,
    pub rmac_auto_reset_int: u8,
    pub magic: i32,
}

const _: [(); 512] = [(); core::mem::size_of::<WifiOsiFuncs>()];
const _: [(); 160] = [(); core::mem::size_of::<WifiInitConfig>()];

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiCountry {
    pub cc: [u8; 3],
    pub schan: u8,
    pub nchan: u8,
    pub max_tx_power: i8,
    pub policy: i32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiHeApInfo {
    pub flags: u8,
    pub bssid_index: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiApRecord {
    pub bssid: [u8; 6],
    pub ssid: [u8; 33],
    pub primary: u8,
    pub second: i32,
    pub rssi: i8,
    pub authmode: i32,
    pub pairwise_cipher: i32,
    pub group_cipher: i32,
    pub ant: i32,
    pub phy_flags: u32,
    pub country: WifiCountry,
    pub he_ap: WifiHeApInfo,
    pub bandwidth: i32,
    pub vht_ch_freq1: u8,
    pub vht_ch_freq2: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiScanThreshold {
    pub rssi: i8,
    pub _pad0: [u8; 3],
    pub authmode: i32,
    pub rssi_5g_adjustment: u8,
    pub _pad1: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiPmfConfig {
    pub capable: u8,
    pub required: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiStaConfig {
    pub ssid: [u8; 32],
    pub password: [u8; 64],
    pub scan_method: i32,
    pub bssid_set: u8,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub listen_interval: u16,
    pub _pad0: [u8; 2],
    pub sort_method: i32,
    pub threshold: WifiScanThreshold,
    pub pmf_cfg: WifiPmfConfig,
    pub flags1: [u8; 5],
    pub _pad1: [u8; 1],
    pub sae_pwe_h2e: i32,
    pub sae_pk_mode: i32,
    pub failure_retry_cnt: u8,
    pub he_flags_and_reserved: [u8; 6],
    pub sae_h2e_identifier: [u8; 32],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union WifiConfig {
    pub sta: WifiStaConfig,
    pub _pad: [u8; 184],
}

const _: [(); 12] = [(); core::mem::size_of::<WifiScanThreshold>()];
const _: [(); 184] = [(); core::mem::size_of::<WifiStaConfig>()];
const _: [(); 184] = [(); core::mem::size_of::<WifiConfig>()];

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiActiveScanTime {
    pub min: u32,
    pub max: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiScanTime {
    pub active: WifiActiveScanTime,
    pub passive: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiScanChannelBitmap {
    pub ghz_2_channels: u16,
    pub _pad0: [u8; 2],
    pub ghz_5_channels: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiScanConfig {
    pub ssid: *mut u8,
    pub bssid: *mut u8,
    pub channel: u8,
    pub show_hidden: u8,
    pub _pad0: [u8; 2],
    pub scan_type: i32,
    pub scan_time: WifiScanTime,
    pub home_chan_dwell_time: u8,
    pub _pad1: [u8; 3],
    pub channel_bitmap: WifiScanChannelBitmap,
    pub coex_background_scan: u8,
    pub max_scan_ap_num: u8,
    pub _pad2: [u8; 2],
}

const _: [(); 44] = [(); core::mem::size_of::<WifiScanConfig>()];

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiEventStaConnected {
    pub ssid: [u8; 32],
    pub ssid_len: u8,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub authmode: i32,
    pub aid: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiEventStaDisconnected {
    pub ssid: [u8; 32],
    pub ssid_len: u8,
    pub bssid: [u8; 6],
    pub reason: u8,
    pub rssi: i8,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WifiEventStaScanDone {
    pub status: u32,
    pub number: u8,
    pub scan_id: u8,
}

pub type WifiRxCb = unsafe extern "C" fn(*mut c_void, u16, *mut c_void) -> i32;

#[repr(C)]
pub struct RtcCpuFreqConfig {
    pub source: u32,
    pub source_freq_mhz: u32,
    pub div: u32,
    pub freq_mhz: u32,
}

extern "C" {
    pub static g_wifi_default_wpa_crypto_funcs: WpaCryptoFuncs;

    pub fn esp_wifi_init(config: *const WifiInitConfig) -> i32;
    pub fn esp_read_mac(mac: *mut u8, mac_type: u32) -> i32;
    pub fn esp_wifi_init_internal(config: *const WifiInitConfig) -> i32;
    pub fn esp_supplicant_init() -> i32;
    pub fn esp_wifi_start() -> i32;
    pub fn esp_wifi_stop() -> i32;
    pub fn esp_wifi_deinit() -> i32;
    pub fn esp_wifi_set_mode(mode: i32) -> i32;
    pub fn esp_wifi_set_country(country: *const WifiCountry) -> i32;
    pub fn esp_wifi_get_mac(ifx: i32, mac: *mut u8) -> i32;
    pub fn esp_wifi_sta_get_rssi(rssi: *mut i32) -> i32;
    pub fn esp_wifi_set_config(ifx: i32, conf: *mut c_void) -> i32;
    pub fn esp_wifi_connect() -> i32;
    pub fn esp_wifi_sta_get_ap_info(ap: *mut WifiApRecord) -> i32;
    pub fn ic_set_bssid(ifx: i32, bssid: *const u8);
    pub fn esp_wifi_disconnect() -> i32;
    pub fn esp_wifi_scan_start(config: *const c_void, block: bool) -> i32;
    pub fn esp_wifi_scan_get_ap_num(number: *mut u16) -> i32;
    pub fn esp_wifi_scan_get_ap_records(number: *mut u16, records: *mut WifiApRecord) -> i32;
    pub fn esp_wifi_internal_tx(ifx: i32, buffer: *const u8, len: u16) -> i32;
    pub fn esp_wifi_internal_reg_rxcb(ifx: i32, cb: WifiRxCb) -> i32;
    pub fn esp_wifi_set_promiscuous(enable: bool) -> i32;
    pub fn esp_wifi_set_promiscuous_rx_cb(cb: WifiRxCb);
    pub fn esp_wifi_internal_free_rx_buffer(buffer: *mut c_void);
    pub fn esp_wifi_internal_set_sta_ip() -> i32;
    pub fn esp_phy_enable(modem: u32);
    pub fn esp_clk_tree_initialize();
    pub fn esp_clk_init();
    pub fn rtc_clk_cpu_freq_get_config(config: *mut RtcCpuFreqConfig);
    pub fn rtc_clk_cpu_freq_mhz_to_config(freq_mhz: u32, config: *mut RtcCpuFreqConfig) -> bool;
    pub fn rtc_clk_cpu_freq_set_config(config: *const RtcCpuFreqConfig);
    pub fn esp_phy_disable(modem: u32);
    pub fn phy_wifi_enable_set(enable: u8);
    pub fn set_bb_wdg(busy: bool, search: bool, max_busy: u16, max_search: u16, reset: bool, interrupt: bool, clear: bool);
}
