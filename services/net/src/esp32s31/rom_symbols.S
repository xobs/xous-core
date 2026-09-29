// Consolidated strong ROM, peripheral, and data bindings for the Xous Wi-Fi port.
// Keep these strong: vendor archives may also define some of these symbols.

.global roundup2
.equ roundup2, 0x2f80008c
.global intr_handler_set
.equ intr_handler_set, 0x2f800764
.global net80211_funcs
.equ net80211_funcs, 0x2f07ff90
.global g_scan
.equ g_scan, 0x2f07ff8c
.global g_chm
.equ g_chm, 0x2f07ff88
.global g_ic_ptr
.equ g_ic_ptr, 0x2f07ff84
.global g_hmac_cnt_ptr
.equ g_hmac_cnt_ptr, 0x2f07ff80
.global g_tx_cacheq_ptr
.equ g_tx_cacheq_ptr, 0x2f07ff7c
.global s_netstack_free
.equ s_netstack_free, 0x2f07ff78
.global s_encap_amsdu_func
.equ s_encap_amsdu_func, 0x2f07ff74
.global sta_rxcb
.equ sta_rxcb, 0x2f07ff6c
.global s_netstack_ref
.equ s_netstack_ref, 0x2f07ff68
.global g_sta_connected_flag
.equ g_sta_connected_flag, 0x2f07ff65
.global g_itwt_fid
.equ g_itwt_fid, 0x2f07ff64
.global g_misc_nvs
.equ g_misc_nvs, 0x2f07ff60
.global pTxRx
.equ pTxRx, 0x2f07ff58
.global g_osi_funcs_p
.equ g_osi_funcs_p, 0x2f07ff44
.global g_wdev_last_desc_reset_ptr
.equ g_wdev_last_desc_reset_ptr, 0x2f84ffdc
.global g_wifi_global_lock
.equ g_wifi_global_lock, 0x2f07ff20
.global g_esp_mesh_quick_funcs_ptr
.equ g_esp_mesh_quick_funcs_ptr, 0x2f07fedc
.global g_mac_sleep_en_ptr
.equ g_mac_sleep_en_ptr, 0x2f07fed4
.global g_config_func
.equ g_config_func, 0x2f07fec0
.global g_timer_func
.equ g_timer_func, 0x2f07feb8
.global phy_write_gain_mem
.equ phy_write_gain_mem, 0x2f8013b8
.global phy_wifi_enable_set
.equ phy_wifi_enable_set, 0x2f80145c
.global phy_txbbgain_to_index
.equ phy_txbbgain_to_index, 0x2f801540

.global PAU
.equ PAU, 0x20341000
.global TIMERG0
.equ TIMERG0, 0x20580000
.global HP_SYS_CLKRST
.equ HP_SYS_CLKRST, 0x20587000
.global HP_ALIVE_SYS
.equ HP_ALIVE_SYS, 0x20589000
.global LP_CLKRST
.equ LP_CLKRST, 0x20701000
.global PMU
.equ PMU, 0x20704000
.global EFUSE
.equ EFUSE, 0x20715000
.global RTC_TIMER
.equ RTC_TIMER, 0x20800000
.global MODEM_SYSCON
.equ MODEM_SYSCON, 0x20109C00
.global MODEM_LPCON
.equ MODEM_LPCON, 0x2010F000

.section .text
.global esp_rom_printf
esp_rom_printf:
    lui t0, 0x2f800
    addi t0, t0, 0x24
    jr t0

.global s_pp_task_create_sem
.equ s_pp_task_create_sem, 0x2f07ff14
.global s_pp_task_del_sem
.equ s_pp_task_del_sem, 0x2f07ff10
.global pm_mac_modem_tsf_tbtt_auto_period_enable_update
.equ pm_mac_modem_tsf_tbtt_auto_period_enable_update, 0x2f8011ec
.global g_coa_funcs_p
.equ g_coa_funcs_p, 0x2f07ff98
.global pp_wdev_funcs
.equ pp_wdev_funcs, 0x2f07ff48
.global phy_write_rfpll_sdm
.equ phy_write_rfpll_sdm, 0x2f8016b4
.global phy_restart_cal
.equ phy_restart_cal, 0x2f801630
.global phy_wait_rfpll_cal_end
.equ phy_wait_rfpll_cal_end, 0x2f8016a4
.global phy_freq_set_reg
.equ phy_freq_set_reg, 0x2f8015b4
.global phy_set_chan_freq_sw_start
.equ phy_set_chan_freq_sw_start, 0x2f801660
.global __ffssi2
.equ __ffssi2, 0x2f800944

// The vendor supplicant uses the same Xous OSI table as esp_wifi.
.global g_wifi_osi_funcs
.set g_wifi_osi_funcs, OSI_FUNCS

.global crc32_le
.equ crc32_le, 0x2f800784

// Additional ROM bindings.
.global ets_delay_us
.equ ets_delay_us, 0x2f80003c
.global esp_net80211_rom_version_get
.equ esp_net80211_rom_version_get, 0x2f800c40
.global g_intr_lock_mux
.equ g_intr_lock_mux, 0x2f07ff24
.global g_mesh_is_root_ptr
.equ g_mesh_is_root_ptr, 0x2f07fed0
.global g_mesh_topology_ptr
.equ g_mesh_topology_ptr, 0x2f07fecc
.global g_mesh_init_ps_type_ptr
.equ g_mesh_init_ps_type_ptr, 0x2f07fec8
.global g_mesh_is_started_ptr
.equ g_mesh_is_started_ptr, 0x2f07fec4
.global esp_test_rx_statistics
.equ esp_test_rx_statistics, 0x2f07fd14
.global esp_test_tx_statistics_aci_bitmap
.equ esp_test_tx_statistics_aci_bitmap, 0x2f07fd0c
.global esp_test_tx_statistics
.equ esp_test_tx_statistics, 0x2f07fcfc
.global esp_test_tx_tb_statistics
.equ esp_test_tx_tb_statistics, 0x2f07fcec
.global phy_get_max_pwr
.equ phy_get_max_pwr, 0x2f801208
.global phy_abs_temp
.equ phy_abs_temp, 0x2f801218
.global phy_get_data_sat
.equ phy_get_data_sat, 0x2f80121c
.global phy_i2c_readReg
.equ phy_i2c_readReg, 0x2f8012ec
.global phy_i2c_writeReg
.equ phy_i2c_writeReg, 0x2f8012f4
.global phy_set_txcap_reg
.equ phy_set_txcap_reg, 0x2f8012fc
.global phy_pbus_force_test
.equ phy_pbus_force_test, 0x2f80133c
.global phy_pbus_rd
.equ phy_pbus_rd, 0x2f801340
.global phy_pbus_debugmode
.equ phy_pbus_debugmode, 0x2f801344
.global phy_pbus_workmode
.equ phy_pbus_workmode, 0x2f801348
.global phy_set_txclk_en
.equ phy_set_txclk_en, 0x2f8013fc
.global phy_set_rxclk_en
.equ phy_set_rxclk_en, 0x2f801400
.global phy_bbpll_cal
.equ phy_bbpll_cal, 0x2f801420
.global phy_rxdc_est_min
.equ phy_rxdc_est_min, 0x2f8014c0
.global phy_tsens_dac_cal
.equ phy_tsens_dac_cal, 0x2f8014fc
.global phy_tsens_temp_read
.equ phy_tsens_temp_read, 0x2f801504
.global phy_tsens_temp_read_local
.equ phy_tsens_temp_read_local, 0x2f801508
.global phy_txdc_cal
.equ phy_txdc_cal, 0x2f801514
.global phy_bt_get_tx_gain
.equ phy_bt_get_tx_gain, 0x2f801548
.global phy_wifi_get_tx_gain
.equ phy_wifi_get_tx_gain, 0x2f801550
.global phy_bt_index_to_bb
.equ phy_bt_index_to_bb, 0x2f80158c
.global phy_i2c_writeReg_Mask
.equ phy_i2c_writeReg_Mask, 0x2f8015f0
.global phy_pbus_xpd_rx_on
.equ phy_pbus_xpd_rx_on, 0x2f801614
.global phy_pbus_xpd_tx_on
.equ phy_pbus_xpd_tx_on, 0x2f80161c
.global phy_read_pll_cap
.equ phy_read_pll_cap, 0x2f801624
.global phy_set_channel_rfpll_freq
.equ phy_set_channel_rfpll_freq, 0x2f801668
.global phy_temp_to_power
.equ phy_temp_to_power, 0x2f801688
.global phy_wait_i2c_sdm_stable
.equ phy_wait_i2c_sdm_stable, 0x2f8016a0
.global phy_write_pll_cap
.equ phy_write_pll_cap, 0x2f8016b0

.global mesh_rxcb
.equ mesh_rxcb, 0x2f07ff70
.global esp_test_dump_htc
.equ esp_test_dump_htc, 0x2f07ff5c
.global g_per_conn_trc
.equ g_per_conn_trc, 0x2f07fe40
.global s_ht_ampdu_density_us
.equ s_ht_ampdu_density_us, 0x2f07fc5a
.global s_ht_ampdu_density
.equ s_ht_ampdu_density, 0x2f07fc59
.global s_running_phy_type
.equ s_running_phy_type, 0x2f07fc58
.global s_he_min_len_bytes
.equ s_he_min_len_bytes, 0x2f07fdc8
.global s_he_dcm_min_len_bytes
.equ s_he_dcm_min_len_bytes, 0x2f07fda8
.global esp_test_tx_fail_statistics
.equ esp_test_tx_fail_statistics, 0x2f07fc8c
.global he_max_apep_length
.equ he_max_apep_length, 0x2f84fd40
.global phy_set_chan_reg
.equ phy_set_chan_reg, 0x2f801228
.global phy_ant_wifitx_cfg
.equ phy_ant_wifitx_cfg, 0x2f801248
.global phy_ant_bttx_cfg
.equ phy_ant_bttx_cfg, 0x2f801250
.global phy_freq_i2c_write_set
.equ phy_freq_i2c_write_set, 0x2f8012a0
.global phy_pll_cap_mem_update
.equ phy_pll_cap_mem_update, 0x2f8012a4
.global phy_dis_hw_set_freq
.equ phy_dis_hw_set_freq, 0x2f8012ac
.global phy_i2c_readReg_Mask
.equ phy_i2c_readReg_Mask, 0x2f8012f8
.global phy_pbus_clear_reg
.equ phy_pbus_clear_reg, 0x2f80134c
.global phy_pbus_set_dco
.equ phy_pbus_set_dco, 0x2f801354
.global phy_txcal_work_mode
.equ phy_txcal_work_mode, 0x2f801360
.global phy_en_pwdet
.equ phy_en_pwdet, 0x2f801374
.global phy_mac_enable_bb
.equ phy_mac_enable_bb, 0x2f8013d0
.global phy_force_txrx_off
.equ phy_force_txrx_off, 0x2f8013ec
.global phy_wifi_agc_sat_gain
.equ phy_wifi_agc_sat_gain, 0x2f80141c
.global phy_bb_cbw_chan_cfg
.equ phy_bb_cbw_chan_cfg, 0x2f801460
.global phy_rfcal_txiq
.equ phy_rfcal_txiq, 0x2f801524
.global phy_get_power_atten
.equ phy_get_power_atten, 0x2f801528
.global phy_pwdet_ref_code
.equ phy_pwdet_ref_code, 0x2f80152c
.global phy_rfcal_txcap
.equ phy_rfcal_txcap, 0x2f801534
.global phy_rfcal_pwrctrl
.equ phy_rfcal_pwrctrl, 0x2f801538
.global phy_index_to_txbbgain
.equ phy_index_to_txbbgain, 0x2f801544
.global phy_bt_bb_to_index
.equ phy_bt_bb_to_index, 0x2f801588
.global phy_dcode_cal_init
.equ phy_dcode_cal_init, 0x2f8015a4
.global phy_get_iq_value
.equ phy_get_iq_value, 0x2f8015c4
.global phy_loopback_mode_en
.equ phy_loopback_mode_en, 0x2f8015f8
.global phy_pbus_xpd_rx_off
.equ phy_pbus_xpd_rx_off, 0x2f801610
.global phy_pbus_xpd_tx_off
.equ phy_pbus_xpd_tx_off, 0x2f801618
.global phy_set_channel_dcode
.equ phy_set_channel_dcode, 0x2f801664

.global sigb_ru_allocation_user_num
.equ sigb_ru_allocation_user_num, 0x2f84ffc8
.global sigb_common_ru_allocation
.equ sigb_common_ru_allocation, 0x2f84ff38
.global phy_i2c_master_reset
.equ phy_i2c_master_reset, 0x2f80122c
.global phy_ant_dft_cfg
.equ phy_ant_dft_cfg, 0x2f801244
.global phy_ant_wifirx_cfg
.equ phy_ant_wifirx_cfg, 0x2f80124c
.global phy_ant_btrx_cfg
.equ phy_ant_btrx_cfg, 0x2f801254
.global phy_set_rx_sense
.equ phy_set_rx_sense, 0x2f801278
.global phy_write_chan_freq
.equ phy_write_chan_freq, 0x2f801284
.global phy_i2c_clk_sel
.equ phy_i2c_clk_sel, 0x2f8012bc
.global phy_get_i2c_mst0_mask
.equ phy_get_i2c_mst0_mask, 0x2f8012c4
.global phy_i2c_paral_write_num
.equ phy_i2c_paral_write_num, 0x2f8012e4
.global phy_adc_rate_set
.equ phy_adc_rate_set, 0x2f80130c
.global phy_open_fe_bb_clk
.equ phy_open_fe_bb_clk, 0x2f80131c
.global phy_pbus_set_rxgain
.equ phy_pbus_set_rxgain, 0x2f801350
.global phy_set_loopback_gain
.equ phy_set_loopback_gain, 0x2f801358
.global phy_pwdet_reg_init
.equ phy_pwdet_reg_init, 0x2f80136c
.global phy_enable_agc
.equ phy_enable_agc, 0x2f8013ac
.global phy_i2cmst_reg_init
.equ phy_i2cmst_reg_init, 0x2f8013c4
.global phy_fe_reg_init
.equ phy_fe_reg_init, 0x2f8013cc
.global phy_fe_txrx_reset
.equ phy_fe_txrx_reset, 0x2f8013d8
.global phy_txiq_set_reg
.equ phy_txiq_set_reg, 0x2f8013f0
.global phy_iq_corr_enable
.equ phy_iq_corr_enable, 0x2f801418
.global phy_chan_to_freq
.equ phy_chan_to_freq, 0x2f801494
.global phy_iq_est_enable
.equ phy_iq_est_enable, 0x2f801498
.global phy_iq_est_disable
.equ phy_iq_est_disable, 0x2f80149c
.global phy_get_rfcal_rxiq_data
.equ phy_get_rfcal_rxiq_data, 0x2f8014b4
.global phy_pbus_rx_dco_cal
.equ phy_pbus_rx_dco_cal, 0x2f8014bc
.global phy_gen_rx_gain_table
.equ phy_gen_rx_gain_table, 0x2f8014e0
.global phy_bb_agc_reg_update
.equ phy_bb_agc_reg_update, 0x2f80157c
.global phy_freq_reg_init
.equ phy_freq_reg_init, 0x2f8015b0
.global phy_get_rx_sig_pwr
.equ phy_get_rx_sig_pwr, 0x2f8015d8
.global phy_reg_init
.equ phy_reg_init, 0x2f801628
.global phy_rfpll_set_freq
.equ phy_rfpll_set_freq, 0x2f801644
.global phy_set_rf_freq_offset
.equ phy_set_rf_freq_offset, 0x2f801674
.global phy_set_rfpll_freq
.equ phy_set_rfpll_freq, 0x2f801678
.global phy_wr_rf_freq_mem
.equ phy_wr_rf_freq_mem, 0x2f8016ac
.global phy_param_rom
.equ phy_param_rom, 0x2f07fc40

.global complete_ena_tb_seqno
.equ complete_ena_tb_seqno, 0x2f07fe0c
.global complete_ena_tb_final
.equ complete_ena_tb_final, 0x2f07fe08
.global complete_ena_tb_count
.equ complete_ena_tb_count, 0x2f07fe04
.global s_mplen_txq_bitmap
.equ s_mplen_txq_bitmap, 0x2f07fd94
.global s_mplen_be_high_bitmap
.equ s_mplen_be_high_bitmap, 0x2f07fd90
.global s_phy_get_max_pwr
.equ s_phy_get_max_pwr, 0x2f07fd38
.global esp_wifi_cert_tx_bcc
.equ esp_wifi_cert_tx_bcc, 0x2f07fc50
.global esp_test_rx_mu_statistics
.equ esp_test_rx_mu_statistics, 0x2f07fd10
.global esp_test_mu_print_ru_allocation
.equ esp_test_mu_print_ru_allocation, 0x2f07fc88
.global esp_test_rx_error_occurs
.equ esp_test_rx_error_occurs, 0x2f07fc84
.global phy_param_addr
.equ phy_param_addr, 0x2f8011f8
.global phy_get_romfuncs
.equ phy_get_romfuncs, 0x2f8011fc
.global phy_rc_cal
.equ phy_rc_cal, 0x2f801214
.global phy_byte_to_word
.equ phy_byte_to_word, 0x2f801220
.global phy_enable_low_rate
.equ phy_enable_low_rate, 0x2f80125c
.global phy_disable_low_rate
.equ phy_disable_low_rate, 0x2f801260
.global phy_freq_module_resetn
.equ phy_freq_module_resetn, 0x2f80127c
.global phy_en_hw_set_freq
.equ phy_en_hw_set_freq, 0x2f8012a8
.global phy_wait_freq_set_busy
.equ phy_wait_freq_set_busy, 0x2f8012b0
.global phy_i2c_sar2_init_code
.equ phy_i2c_sar2_init_code, 0x2f801300
.global phy_filter_dcap_set
.equ phy_filter_dcap_set, 0x2f801304
.global phy_i2c_rc_cal_set
.equ phy_i2c_rc_cal_set, 0x2f801308
.global phy_set_mac_data
.equ phy_set_mac_data, 0x2f801324
.global phy_set_pbus_mem
.equ phy_set_pbus_mem, 0x2f801368
.global phy_disable_agc
.equ phy_disable_agc, 0x2f8013a8
.global phy_read_hw_noisefloor
.equ phy_read_hw_noisefloor, 0x2f801414
.global phy_freq_correct
.equ phy_freq_correct, 0x2f80143c
.global phy_set_pbus_reg
.equ phy_set_pbus_reg, 0x2f801440
.global phy_pwdet_code_cal
.equ phy_pwdet_code_cal, 0x2f801530
.global phy_i2c_bbpll_set
.equ phy_i2c_bbpll_set, 0x2f8015e4
.global phy_i2c_master_mem_txcap
.equ phy_i2c_master_mem_txcap, 0x2f8015e8
.global phy_i2c_txrate_init
.equ phy_i2c_txrate_init, 0x2f8015ec
.global phy_mhz2ieee
.equ phy_mhz2ieee, 0x2f801600
.global phy_reset_ckgen
.equ phy_reset_ckgen, 0x2f80162c
.global phy_rfpll_chgp_cal
.equ phy_rfpll_chgp_cal, 0x2f801640
.global phy_rfrx_sat_rst
.equ phy_rfrx_sat_rst, 0x2f801648
.global phy_set_txcap_reset
.equ phy_set_txcap_reset, 0x2f801680
.global phy_tx_pwctrl_bg_init
.equ phy_tx_pwctrl_bg_init, 0x2f80168c

// Data bindings.
.global our_instances_ptr
.equ our_instances_ptr, 0x2f84ffe0
.global lmacConfMib_ptr
.equ lmacConfMib_ptr, 0x2f07ff54
.global our_wait_eb
.equ our_wait_eb, 0x2f07ff50
.global our_tx_eb
.equ our_tx_eb, 0x2f07ff4c
.global wDevCtrl_ptr
.equ wDevCtrl_ptr, 0x2f07ff40
.global wDevMacSleep_ptr
.equ wDevMacSleep_ptr, 0x2f07ff3c
.global g_lmac_cnt_ptr
.equ g_lmac_cnt_ptr, 0x2f07ff38
.global our_controls_ptr
.equ our_controls_ptr, 0x2f84ffd8
.global pp_sig_cnt_ptr
.equ pp_sig_cnt_ptr, 0x2f07ff34
.global g_eb_list_desc_ptr
.equ g_eb_list_desc_ptr, 0x2f07ff30
.global s_fragment_ptr
.equ s_fragment_ptr, 0x2f07ff2c
.global s_wifi_queue
.equ s_wifi_queue, 0x2f07ff1c
.global pp_task_hdl
.equ pp_task_hdl, 0x2f07ff18
.global g_wifi_menuconfig_ptr
.equ g_wifi_menuconfig_ptr, 0x2f07fef0
.global g_net80211_tx_func
.equ g_net80211_tx_func, 0x2f07febc
.global g_dbg_interp_tsf
.equ g_dbg_interp_tsf, 0x2f07feb4
.global g_dbg_interp_tsf_end
.equ g_dbg_interp_tsf_end, 0x2f07feb0
.global s_michael_mic_failure_cb
.equ s_michael_mic_failure_cb, 0x2f07fea0
.global wifi_sta_rx_probe_req
.equ wifi_sta_rx_probe_req, 0x2f07fe9c
.global g_tx_done_cb_func
.equ g_tx_done_cb_func, 0x2f07fe98
.global esp_wifi_cert_tx_mcs
.equ esp_wifi_cert_tx_mcs, 0x2f07fc54
.global esp_wifi_cert_tx_ltf
.equ esp_wifi_cert_tx_ltf, 0x2f07fc4c
.global esp_wifi_cert_tx_gi
.equ esp_wifi_cert_tx_gi, 0x2f07fc48
.global esp_wifi_cert_tx_ersu
.equ esp_wifi_cert_tx_ersu, 0x2f07fd34
.global g_mac_deinit_count
.equ g_mac_deinit_count, 0x2f07fd30
.global g_mac_deinit_rxing
.equ g_mac_deinit_rxing, 0x2f07fd2d
.global g_mac_deinit_txing
.equ g_mac_deinit_txing, 0x2f07fd2c
.global s_bars
.equ s_bars, 0x2f07fd1c
.global mu_mimo_special_cfg_user_num_2
.equ mu_mimo_special_cfg_user_num_2, 0x2f84fee8
.global mu_mimo_special_cfg_user_num_3
.equ mu_mimo_special_cfg_user_num_3, 0x2f84fe80
.global mu_mimo_special_cfg_user_num_4
.equ mu_mimo_special_cfg_user_num_4, 0x2f84fe28
.global mu_mimo_special_cfg_user_num_5
.equ mu_mimo_special_cfg_user_num_5, 0x2f84fdf0
.global mu_mimo_special_cfg_user_num_6
.equ mu_mimo_special_cfg_user_num_6, 0x2f84fdd0
.global mu_mimo_special_cfg_user_num_7
.equ mu_mimo_special_cfg_user_num_7, 0x2f84fdc0
.global mu_mimo_special_cfg_user_num_8
.equ mu_mimo_special_cfg_user_num_8, 0x2f84fdb8
.global phy_is_low_rate_enabled
.equ phy_is_low_rate_enabled, 0x2f801264

.global esp_pp_rom_version_get
.equ esp_pp_rom_version_get, 0x2f800d10
.global if_ctrl_ptr
.equ if_ctrl_ptr, 0x2f07ff28
.global xphyQueue
.equ xphyQueue, 0x2f07ff0c
.global ap_no_lr_ptr
.equ ap_no_lr_ptr, 0x2f07ff08
.global rc11BSchedTbl_ptr
.equ rc11BSchedTbl_ptr, 0x2f07ff04
.global rc11NSchedTbl_ptr
.equ rc11NSchedTbl_ptr, 0x2f07ff00
.global rcLoRaSchedTbl_ptr
.equ rcLoRaSchedTbl_ptr, 0x2f07fefc
.global BasicOFDMSched_ptr
.equ BasicOFDMSched_ptr, 0x2f07fef8
.global trc_ctl_ptr
.equ trc_ctl_ptr, 0x2f07fef4
.global g_pm_cnt_ptr
.equ g_pm_cnt_ptr, 0x2f07feec
.global g_pm_ptr
.equ g_pm_ptr, 0x2f07fee8
.global g_pm_cfg_ptr
.equ g_pm_cfg_ptr, 0x2f07fee4
.global g_pm_twt_ptr
.equ g_pm_twt_ptr, 0x2f07fee0
.global g_txop_queue_status_ptr
.equ g_txop_queue_status_ptr, 0x2f07fed8
.global g_wdev_dbg_rx_ptr
.equ g_wdev_dbg_rx_ptr, 0x2f07fda4
.global g_pp_timer_info_ptr
.equ g_pp_timer_info_ptr, 0x2f07fc7c
.global g_rts_threshold_bytes_ptr
.equ g_rts_threshold_bytes_ptr, 0x2f07fc78
.global g_he_max_apep_length_tab_ptr
.equ g_he_max_apep_length_tab_ptr, 0x2f07fc74
.global s_pm_beacon_offset_ptr
.equ s_pm_beacon_offset_ptr, 0x2f07fc70
.global s_pm_beacon_offset_config_ptr
.equ s_pm_beacon_offset_config_ptr, 0x2f07fc6c
.global s_tbttstart_ptr
.equ s_tbttstart_ptr, 0x2f07fc68
.global s_offchan_tx_progress_in_ptr
.equ s_offchan_tx_progress_in_ptr, 0x2f07fc64
.global g_offchan_packet_lifetime_ptr
.equ g_offchan_packet_lifetime_ptr, 0x2f07fc60
.global g_send_wake_null_timer_ptr
.equ g_send_wake_null_timer_ptr, 0x2f07fc5c
.global phy_encode_i2c_master
.equ phy_encode_i2c_master, 0x2f801314
.global phy_i2c_master_fill
.equ phy_i2c_master_fill, 0x2f801318
