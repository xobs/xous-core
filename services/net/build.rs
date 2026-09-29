use std::{fs, path::{Path, PathBuf}};

const LIBS: &[&str] = &["net80211", "pp", "phy", "wpa_supplicant", "regulatory", "printf", "coexist"];

fn elf_u16(bytes: &[u8], off: usize) -> usize {
    u16::from_le_bytes([bytes[off], bytes[off + 1]]) as usize
}
fn elf_u32(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn normalize_file(path: &PathBuf) {
    let mut bytes = fs::read(path).unwrap_or_else(|e| panic!("couldn't read {}: {}", path.display(), e));
    assert_eq!(&bytes[..8], b"!<arch>\n");
    let mut off = 8usize;
    while off + 60 <= bytes.len() {
        let size_str = std::str::from_utf8(&bytes[off + 48..off + 58]).unwrap().trim();
        let size: usize = size_str.parse().unwrap();
        let data = off + 60;
        if &bytes[data..data + 4] == b"\x7fELF" {
            bytes[data + 36] = 1;
            bytes[data + 37] = 0;
            bytes[data + 38] = 0;
            bytes[data + 39] = 0;

            // ESP-IDF assumes M-mode. Xous services run in U-mode on a single
            // core, so mhartid reads are constant zero and mstatus brackets
            // must not execute. Rust critical-section/IRQ shims provide the
            // corresponding synchronization. Patch only executable sections.
            let shoff = data + elf_u32(&bytes, data + 32) as usize;
            let shentsize = elf_u16(&bytes, data + 46);
            let shnum = elf_u16(&bytes, data + 48);
            for section in 0..shnum {
                let sh = shoff + section * shentsize;
                if elf_u32(&bytes, sh + 8) & 0x4 == 0 {
                    continue;
                }
                let start = data + elf_u32(&bytes, sh + 16) as usize;
                let size = elf_u32(&bytes, sh + 20) as usize;
                for off in (start..start + size).step_by(2) {
                    let instruction = elf_u32(&bytes, off);
                    if instruction & 0x7f != 0x73 {
                        continue;
                    }
                    match instruction >> 20 {
                        0xf14 => {
                            // csrr* rd,mhartid -> addi rd,zero,0
                            let replacement = instruction & (0x1f << 7) | 0x13;
                            bytes[off..off + 4].copy_from_slice(&replacement.to_le_bytes());
                        }
                        0x300 => {
                            // Any mstatus access -> nop
                            bytes[off..off + 4].copy_from_slice(&0x13u32.to_le_bytes());
                        }
                        _ => {}
                    }
                }
            }
        }
        off = data + size + (size & 1);
    }
    fs::write(path, bytes).unwrap();
}

fn rename_members(out: &PathBuf, archive: &PathBuf, member: &str, symbols: &[&str]) {
    let work = out.join(format!("{}_members", archive.file_stem().unwrap().to_string_lossy()));
    fs::create_dir_all(&work).unwrap();
    let status = std::process::Command::new("ar")
        .args(["x", archive.to_str().unwrap(), member])
        .current_dir(&work)
        .status()
        .expect("couldn't run ar");
    assert!(status.success(), "couldn't extract {}", member);
    let mut cmd = std::process::Command::new("llvm-objcopy");
    for symbol in symbols {
        cmd.arg("--redefine-sym").arg(format!("{}={}_impl", symbol, symbol));
    }
    let status = cmd.arg(work.join(member)).status().expect("couldn't run llvm-objcopy");
    assert!(status.success(), "couldn't rename symbols in {}", member);
    let status = std::process::Command::new("ar")
        .args(["r", archive.to_str().unwrap(), work.join(member).to_str().unwrap()])
        .status()
        .expect("couldn't run ar");
    assert!(status.success(), "couldn't replace {}", member);
}

fn absolutize_symbols(out: &PathBuf, archive: &PathBuf, member: &str, symbols: &[(&str, u32)]) {
    let work = out.join("work");
    fs::create_dir_all(&work).unwrap();
    let status = std::process::Command::new("ar")
        .args(["x", archive.to_str().unwrap(), member])
        .current_dir(&work)
        .status()
        .expect("couldn't run ar");
    assert!(status.success(), "couldn't extract {}", member);
    let path = work.join(member);
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"\x7fELF");
    let shoff = elf_u32(&bytes, 32) as usize;
    let shentsize = elf_u16(&bytes, 46) as usize;
    let shnum = elf_u16(&bytes, 48) as usize;
    for section in 0..shnum {
        let sh = shoff + section * shentsize;
        if elf_u32(&bytes, sh + 4) != 2 { // SHT_SYMTAB
            continue;
        }
        let symtab = elf_u32(&bytes, sh + 16) as usize;
        let symcount = elf_u32(&bytes, sh + 20) as usize / 16;
        let strsh = shoff + elf_u32(&bytes, sh + 24) as usize * shentsize;
        let strtab = elf_u32(&bytes, strsh + 16) as usize;
        let strsize = elf_u32(&bytes, strsh + 20) as usize;
        let name_of = |index: usize| -> &str {
            let start = strtab + elf_u32(&bytes, symtab + index * 16) as usize;
            let end = start + bytes[start..strtab + strsize].iter().position(|b| *b == 0).unwrap();
            std::str::from_utf8(&bytes[start..end]).unwrap()
        };
        let mut anchors = Vec::new();
        for &(name, address) in symbols {
            let index = (0..symcount).find(|i| name_of(*i) == name).unwrap();
            anchors.push((index, address));
        }
        drop(name_of);
        for (index, address) in anchors {
            let sym = symtab + index * 16;
            bytes[sym + 4..sym + 8].copy_from_slice(&address.to_le_bytes());
            bytes[sym + 14..sym + 16].copy_from_slice(&0xfff1u16.to_le_bytes()); // SHN_ABS
        }
    }
    fs::write(&path, bytes).unwrap();
    let status = std::process::Command::new("ar")
        .args(["r", archive.to_str().unwrap(), work.join(member).to_str().unwrap()])
        .status()
        .expect("couldn't run ar");
    assert!(status.success(), "couldn't replace {}", member);
    let status = std::process::Command::new("ranlib")
        .arg(archive)
        .status()
        .expect("couldn't run ranlib");
    assert!(status.success(), "couldn't reindex {}", archive.display());
}

fn patch_member_at(out: &PathBuf, archive: &PathBuf, member: &str, offset: usize, value: u32) {
    let work = out.join("work");
    fs::create_dir_all(&work).unwrap();
    let status = std::process::Command::new("ar")
        .args(["x", archive.to_str().unwrap(), member])
        .current_dir(&work)
        .status()
        .expect("couldn't run ar");
    assert!(status.success(), "couldn't extract {}", member);
    let path = work.join(member);
    let mut bytes = fs::read(&path).unwrap();
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    fs::write(&path, bytes).unwrap();
    let status = std::process::Command::new("ar")
        .args(["r", archive.to_str().unwrap(), work.join(member).to_str().unwrap()])
        .status()
        .expect("couldn't run ar");
    assert!(status.success(), "couldn't replace {}", member);
}

fn normalize_archives(root: &PathBuf, out: &PathBuf) {
    // The Espressif objects use the hardware single-float ABI; Xous uses the
    // soft-float ABI. The linker rejects the mixed flags even though this API
    // passes no floating-point values. Normalize only the ELF e_flags field to
    // soft-float; no instructions or data are changed.
    fs::create_dir_all(out).unwrap();
    for lib in LIBS {
        let src = root.join("libs/esp32s31").join(format!("lib{}.a", lib));
        let dst = out.join(format!("lib{}.a", lib));
        fs::copy(&src, &dst).unwrap_or_else(|e| panic!("couldn't copy {}: {}", src.display(), e));
        normalize_file(&dst);
        if *lib == "pp" {
            rename_members(out, &dst, "hal_mac.o", &["hal_mac_deinit", "hal_disable_mac", "hal_enable_mac"]);
            rename_members(out, &dst, "if_hwctrl.o", &["ic_set_interrupt_handler", "ic_register_rx_cb", "ic_register_michael_mic_failure_cb", "ic_set_interface", "ic_trc_update_ifx_phy_mode", "ic_mac_deinit", "ic_mac_init", "ic_set_current_channel"]);
            rename_members(out, &dst, "hal_mac_ctl.o", &["hal_mac_set_csi_cbw", "hal_init_bf"]);
            rename_members(out, &dst, "wdev.o", &["wDev_enable_low_rate", "wDev_disable_low_rate", "wDev_ProcessFiq"]);
            rename_members(out, &dst, "pp.o", &["pp_post", "ppProcessTxQ"]);
            rename_members(out, &dst, "pm.o", &["pm_disconnected_start", "pm_wake_up", "pm_wake_done", "pm_offchan_ready_or_defer", "pm_is_open", "pm_on_coex_schm_status_config", "pm_on_coex_schm_process_restart", "pm_offchan_is_waiting", "pm_offchan_execute_ready_cb", "pm_on_data_tx"]);
            rename_members(out, &dst, "if_hwctrl.o", &["ic_tx_pkt"]);
            patch_member_at(out, &dst, "hal_mac_ctl.o", 0xcc, 0x0000_0793);
            absolutize_symbols(out, &dst, "esf_buf.o", &[
                (".LANCHOR6", 0x2f007000),
                (".LANCHOR5", 0x2f007200),
                (".LANCHOR2", 0x2f007300),
                ("g_eb_list_desc", 0x2f007300),
            ]);
            absolutize_symbols(out, &dst, "pp.o", &[
                (".LANCHOR26", 0x2f007400),
                ("TxRxCxt", 0x2f007400),
            ]);
            let status = std::process::Command::new("llvm-objcopy")
                .arg("--strip-debug")
                .arg(&dst)
                .status()
                .expect("couldn't strip libpp debug info");
            assert!(status.success(), "couldn't strip libpp debug info");
        }
        if *lib == "coexist" {
            rename_members(out, &dst, "coexist_api.o", &["coex_init", "coex_pti_get"]);
        }
        if *lib == "net80211" {
            rename_members(out, &dst, "ieee80211_ioctl.o", &["wifi_rf_phy_enable"]);
            rename_members(out, &dst, "ieee80211_scan.o", &["scan_set_scan_id", "scan_inter_channel_timeout_process", "scan_op_end", "scan_op_start", "scan_send_probe"]);
            rename_members(out, &dst, "ieee80211_output.o", &["ieee80211_send_probereq", "ieee80211_send_setup", "ieee80211_set_tx_desc", "ieee80211_set_tx_pti"]);
            rename_members(out, &dst, "ieee80211_ets.o", &["ieee80211_getmgtframe"]);
            let status = std::process::Command::new("llvm-objcopy")
                .args(["--weaken-symbol=wifi_nvs_cfg_item_init", "--globalize-symbol=scan_op_end_impl", "--globalize-symbol=scan_op_start_impl", "--globalize-symbol=scan_send_probe_impl"])
                .arg(&dst)
                .status()
                .expect("couldn't weaken startup routines");
            assert!(status.success(), "couldn't weaken startup routines");
            rename_members(out, &dst, "wl_chm.o", &["chm_init", "chm_get_current_band", "chm_set_home_channel", "chm_set_current_channel", "chm_mhz2num", "chm_return_home_channel", "chm_release_lock", "chm_get_chan_info", "chm_start_op"]);
            rename_members(out, &dst, "ieee80211.o", &["ieee80211_setup_pmf"]);
            rename_members(out, &dst, "ieee80211_phy.o", &["ieee80211_phy_init", "ieee80211_setup_ratetable"]);
            rename_members(out, &dst, "ieee80211_ht.o", &["ieee80211_ht_attach"]);
            rename_members(out, &dst, "ieee80211_he.o", &["ieee80211_he_attach"]);
            rename_members(out, &dst, "ieee80211_nvs.o", &["wifi_nvs_get", "wifi_nvs_cfg_item_init"]);
            rename_members(out, &dst, "ieee80211_ioctl.o", &["ieee80211_ioctl"]);
        }
        if *lib == "wpa_supplicant" {
            rename_members(out, &dst, "sha1-pbkdf2.c.obj", &["pbkdf2_sha1"]);
            rename_members(out, &dst, "sha1-prf.c.obj", &["sha1_prf"]);
        }
        if *lib == "phy" {
            let status = std::process::Command::new("llvm-objcopy")
                .args(["--redefine-sym", "register_chipv7_phy=register_chipv7_phy_impl", "--redefine-sym", "phy_rf_init=phy_rf_init_real", "--weaken-symbol=phy_rf_init", "--weaken-symbol=phy_tsens_read_init"])
                .arg(&dst)
                .status()
                .expect("couldn't run llvm-objcopy");
            assert!(status.success(), "couldn't adapt PHY routines");
            rename_members(out, &dst, "phy_reg.o", &["phy_open_i2c_xpd_new", "phy_fe_reg_update", "phy_force_txrx_off_new"]);
            rename_members(out, &dst, "phy_hw_freq.o", &["phy_set_chan_freq_hw_init"]);
            rename_members(out, &dst, "phy_i2c.o", &["phy_i2c_init1", "phy_i2c_master_cmd_mem_init"]);
            rename_members(out, &dst, "phy_init.o", &["phy_bb_init", "phy_get_xtal_freq", "phy_rfcal_data_check_new", "phy_rf_cal_data_backup_new", "phy_rf_cal_data_recovery_new"]);
            rename_members(out, &dst, "phy_rx_cal.o", &["phy_xtal_duty_cal_init"]);
            rename_members(out, &dst, "phy_tsens.o", &["phy_get_temp_init"]);
            rename_members(out, &dst, "phy_api.o", &["phy_get_rf_cal_version", "phy_change_channel"]);
            rename_members(out, &dst, "phy_rfpll.o", &["phy_set_channel_rfpll_freq_new", "phy_chip_set_chan_misc_new", "phy_chip_set_chan", "phy_set_chanfreq"]);
            rename_members(out, &dst, "phy_basic.o", &["phy_chan14_mic_cfg_new"]);
            rename_members(out, &dst, "phy_feature.o", &["phy_11p_set"]);
            rename_members(out, &dst, "phy_tx_gain.o", &["phy_wifi_set_tx_gain_new"]);
        }
    }
}

fn find_riscv_gcc() -> PathBuf {
    const GCC: &str = "riscv32-esp-elf-gcc";
    if let Some(path) = std::env::var_os("ESP32S31_GCC") {
        let path = PathBuf::from(path);
        assert!(path.is_file(), "ESP32S31_GCC does not name an executable: {}", path.display());
        return path;
    }
    if std::process::Command::new(GCC).arg("--version").output().is_ok() {
        return PathBuf::from(GCC);
    }

    // A clean shell does not inherit ESP-IDF's export.sh. Fall back to the
    // standard Espressif tool installation without hardcoding a version.
    let mut candidates = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let tools = PathBuf::from(home).join(".espressif/tools/riscv32-esp-elf");
        if let Ok(entries) = fs::read_dir(tools) {
            for entry in entries.flatten() {
                let version = entry.path();
                for root in [version.clone(), version.join("riscv32-esp-elf")] {
                    let candidate = root.join("bin").join(GCC);
                    if candidate.is_file() {
                        candidates.push(candidate);
                    }
                }
            }
        }
    }
    candidates.sort();
    candidates.pop().unwrap_or_else(|| {
        panic!("couldn't find {}; set ESP32S31_GCC, add it to PATH, or install the ESP-IDF RISC-V tools", GCC)
    })
}

fn compile_pmu(work: &Path, out: &Path) {
    let gcc = find_riscv_gcc();
    let idf = work.join("esp-idf");
    let mut includes = vec![work.join("wifi-scan-ref/build/config")];
    for relative in [
        "components/esp_common/include",
        "components/esp_hal_gpio/include",
        "components/esp_hal_gpio/esp32s31/include",
        "components/esp_hal_pmu/include",
        "components/esp_hal_pmu/esp32s31/include",
        "components/esp_hal_regi2c/include",
        "components/esp_hal_regi2c/esp32s31/include",
        "components/esp_hw_support/include",
        "components/esp_hw_support/include/soc",
        "components/esp_hw_support/port/include",
        "components/esp_hw_support/port/esp32s31/include",
        "components/esp_hw_support/port/esp32s31/private_include",
        "components/esp_libc/platform_include",
        "components/esp_rom/include",
        "components/esp_rom/esp32s31/include",
        "components/esp_rom/esp32s31/include/esp32s31",
        "components/hal/include",
        "components/hal/esp32s31/include",
        "components/hal/platform_port/include",
        "components/log/include",
        "components/soc/include",
        "components/soc/esp32s31/include",
        "components/soc/esp32s31/register",
    ] {
        includes.push(idf.join(relative));
    }
    for name in ["pmu_init", "pmu_param"] {
        let source = idf.join(format!("components/esp_hw_support/port/esp32s31/{}.c", name));
        let object = out.join(format!("{}.o", name));
        let mut command = std::process::Command::new(&gcc);
        command.args([
            "-march=rv32imacf_zicsr", "-mabi=ilp32f", "-O2", "-ffreestanding",
            "-fno-builtin", "-specs=picolibc.specs", "-D__PICOLIBC_ERRNO_FUNCTION=__errno",
            "-D__STDC_WANT_LIB_EXT1__=0", "-fstrict-volatile-bitfields",
        ]);
        for include in &includes {
            command.arg(format!("-I{}", include.display()));
        }
        if name == "pmu_init" {
            command.args(["-include", "src/esp32s31/pmu_xous.h"]);
        }
        let status = command.arg("-c").arg(&source).arg("-o").arg(&object)
            .status().expect("couldn't run the compiler for PMU initialization");
        assert!(status.success(), "couldn't compile {}", source.display());
        // Xous uses soft-float; these objects contain no FP operations. Match
        // the existing archive normalization by clearing the ELF FP ABI bits.
        let mut bytes = fs::read(&object).unwrap();
        bytes[36..40].fill(0);
        fs::write(&object, bytes).unwrap();
        println!("cargo:rustc-link-arg={}", object.display());
        println!("cargo:rerun-if-changed={}", source.display());
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=XOUS_WIFI_SSID");
    println!("cargo:rerun-if-env-changed=XOUS_WIFI_PASSWORD");
    if let Ok(ssid) = std::env::var("XOUS_WIFI_SSID") {
        println!("cargo:rustc-env=XOUS_WIFI_SSID={}", ssid);
    }
    if let Ok(password) = std::env::var("XOUS_WIFI_PASSWORD") {
        println!("cargo:rustc-env=XOUS_WIFI_PASSWORD={}", password);
    }
    if std::env::var_os("CARGO_FEATURE_ESP32S31").is_none() {
        return;
    }
    // Weak absolute ROM aliases coexist with strong archive definitions.
    // Relaxing CALL relocations across those duplicate symbols has produced
    // jumps into unrelated functions; keep the linker from rewriting them.
    println!("cargo:rustc-link-arg=--no-relax");
    println!("cargo:rustc-link-arg=--wrap=hal_he_set_mac_delay");
    println!("cargo:rustc-link-arg=--wrap=hal_he_set_ack_rate");
    println!("cargo:rustc-link-arg=--wrap=hal_he_set_bbrxhung_time");
    let root = PathBuf::from("../..")
        .join("..")
        .join("esp-wireless-drivers-3rdparty")
        .canonicalize()
        .expect("esp-wireless-drivers-3rdparty not found");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("normalized");
    normalize_archives(&root, &out);
    compile_pmu(root.parent().unwrap(), &out);
    let radio_printf = out.join("radio_printf.o");
    let status = std::process::Command::new("clang")
        .args(["--target=riscv32-unknown-elf", "-march=rv32imac", "-mabi=ilp32", "-ffreestanding", "-fno-builtin", "-O2", "-c"])
        .arg("src/esp32s31/radio_printf.c")
        .arg("-o")
        .arg(&radio_printf)
        .status()
        .expect("couldn't run clang for the radio printf shim");
    assert!(status.success(), "couldn't compile the radio printf shim");
    println!("cargo:rustc-link-arg={}", radio_printf.display());
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-arg=--start-group");
    println!("cargo:rustc-link-arg=--error-limit=0");
    for lib in LIBS {
        println!("cargo:rustc-link-lib=static={}", lib);
    }
    println!("cargo:rustc-link-arg=--end-group");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/esp32s31/radio_printf.c");
    println!("cargo:rerun-if-changed=src/esp32s31/pmu_xous.h");
}
