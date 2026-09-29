use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use com::api::{ComIntSources, Opcode, SsidRecord, SsidReturn, WlanStatus, WlanStatusIpc, NET_MTU, SERVER_NAME_COM};
use com_rs::{ConnectResult, DhcpState, LinkState};
use num_traits::{FromPrimitive, ToPrimitive};
use xous::{Message, CID, SID};
use xous_ipc::Buffer;

use super::backend::{self, WifiEvent};
use super::os;

struct ShimState {
    ip: com::Ipv4Conf,
    link: LinkState,
    ssid: String,
    password: String,
    scan: SsidReturn,
    pending: VecDeque<(ComIntSources, usize)>,
    mask: u16,
    rx_frames: VecDeque<Vec<u8>>,
    learned_senders: Vec<([u8; 4], [u8; 6])>,
    debug: com::api::WlanDebug,
}

struct Shared {
    state: Mutex<ShimState>,
    llio: CID,
}

static SHARED: Mutex<Option<Arc<Shared>>> = Mutex::new(None);
static NET_CONN: AtomicU32 = AtomicU32::new(0);

pub fn set_net_connection(cid: CID) {
    NET_CONN.store(cid, Ordering::Release);
}
static mut DEFAULT_RETRIES: u32 = 0;

impl ShimState {
    fn new() -> Self {
        Self {
            ip: com::Ipv4Conf::default(),
            link: if option_env!("XOUS_WIFI_SSID").is_some() { LinkState::Connecting } else { LinkState::Disconnected },
            ssid: option_env!("XOUS_WIFI_SSID").unwrap_or("").to_owned(),
            password: option_env!("XOUS_WIFI_PASSWORD").unwrap_or("").to_owned(),
            scan: SsidReturn::default(),
            pending: VecDeque::new(),
            mask: 0,
            rx_frames: VecDeque::new(),
            learned_senders: Vec::new(),
            debug: com::api::WlanDebug::default(),
        }
    }
}

fn notify(shared: &Shared) {
    let should_notify = {
        let state = shared.state.lock().unwrap();
        state.pending.iter().any(|(source, _)| state.mask & u16::from(*source) != 0)
    };
    if should_notify {
        xous::try_send_message(
            shared.llio,
            Message::new_scalar(llio::Opcode::EventComHappened.to_usize().unwrap(), 0, 0, 0, 0),
        )
        .ok();
    }
}

fn raise(shared: &Shared, source: ComIntSources, arg: usize) {
    if source == ComIntSources::WlanRxReady {
        let cid = NET_CONN.load(Ordering::Acquire);
        if cid != 0 {
            xous::try_send_message(
                cid,
                Message::new_scalar(crate::Opcode::NetPump.to_usize().unwrap(), 0, 0, 0, 0),
            ).ok();
        }
    }
    {
        let mut state = shared.state.lock().unwrap();
        if source == ComIntSources::WlanRxReady
            && state.pending.iter().any(|(pending, _)| *pending == ComIntSources::WlanRxReady)
        {
            return;
        }
        state.pending.push_back((source, arg));
    }
    notify(shared);
}

fn join(shared: &Shared) {
    let (ssid, password) = {
        let state = shared.state.lock().unwrap();
        (state.ssid.clone(), state.password.clone())
    };
    shared.state.lock().unwrap().link = LinkState::Connecting;
    log::info!("esp-wifi: join requested for '{}'", ssid);
    if let Err(e) = backend::join(&ssid, &password) {
        log::error!("esp-wifi: join failed {}", e);
        shared.state.lock().unwrap().link = LinkState::Disconnected;
        raise(shared, ComIntSources::Connect, ConnectResult::Error as usize);
    }
}

fn drain_rx_frames(shared: &Shared) {
    for _ in 0..16 {
        let Some(frame) = backend::rx() else { break };
        if frame.len() <= NET_MTU {
            let mut state = shared.state.lock().unwrap();
            // smoltcp learns Ethernet neighbors from ARP, not IPv4. Seed the
            // sender before its first data frame so the first Echo is not
            // dropped while an on-air ARP exchange is still in progress.
            if frame.len() >= 34 && frame[12..14] == [0x08, 0x00]
                && state.ip.addr != [0; 4] && frame[30..34] == state.ip.addr
            {
                let sender_mac = [frame[6], frame[7], frame[8], frame[9], frame[10], frame[11]];
                let sender_ip = [frame[26], frame[27], frame[28], frame[29]];
                let usable = sender_mac[0] & 1 == 0 && sender_mac != [0; 6]
                    && sender_ip[0] != 0 && sender_ip[0] < 224 && sender_ip[0] != 127;
                let known = state.learned_senders.contains(&(sender_ip, sender_mac));
                if usable && !known && state.learned_senders.len() < 8 {
                    state.learned_senders.push((sender_ip, sender_mac));
                    let mut arp = vec![0u8; 42];
                    arp[..6].copy_from_slice(&state.ip.mac);
                    arp[6..12].copy_from_slice(&sender_mac);
                    arp[12..14].copy_from_slice(&[0x08, 0x06]);
                    arp[14..22].copy_from_slice(&[0, 1, 0x08, 0x00, 6, 4, 0, 2]);
                    arp[22..28].copy_from_slice(&sender_mac);
                    arp[28..32].copy_from_slice(&sender_ip);
                    arp[32..38].copy_from_slice(&state.ip.mac);
                    arp[38..42].copy_from_slice(&state.ip.addr);
                    state.rx_frames.push_back(arp);
                }
            }
            state.rx_frames.push_back(frame);
        } else {
            shared.state.lock().unwrap().debug.drops += 1;
            log::warn!("esp-wifi: dropping oversized RX frame {}", frame.len());
        }
    }
}

pub fn drain_rx() {
    let shared = SHARED.lock().unwrap().clone();
    if let Some(shared) = shared {
        drain_rx_frames(&shared);
    }
}

fn process_backend(shared: &Shared) {
    os::runtime_poll();
    drain_rx_frames(shared);
    let rx_len = shared.state.lock().unwrap().rx_frames.front().map(|frame| frame.len());
    if let Some(len) = rx_len {
        raise(shared, ComIntSources::WlanRxReady, len);
    }

    while let Some(event) = backend::next_event() {
        match event {
            WifiEvent::StaStarted => {}
            WifiEvent::Connected => {
                {
                    let mut state = shared.state.lock().unwrap();
                    state.link = LinkState::Connected;
                    state.ip.dhcp = DhcpState::Selecting;
                }
                raise(shared, ComIntSources::Connect, ConnectResult::Success as usize);
            }
            WifiEvent::Disconnected { reason } => {
                {
                    let mut state = shared.state.lock().unwrap();
                    state.link = LinkState::Disconnected;
                    state.ip.dhcp = DhcpState::Halted;
                    state.ip.addr = [0; 4];
                    state.ip.gtwy = [0; 4];
                    state.ip.mask = [0; 4];
                    state.learned_senders.clear();
                }
                raise(shared, ComIntSources::Disconnect, reason as usize);
                if option_env!("XOUS_WIFI_SSID").is_some() {
                    let retry = unsafe {
                        if DEFAULT_RETRIES < 30 {
                            DEFAULT_RETRIES += 1;
                            true
                        } else {
                            false
                        }
                    };
                    if retry {
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        shared.state.lock().unwrap().link = LinkState::Connecting;
                        log::info!("esp-wifi: retrying the saved association");
                        if let Err(e) = backend::connect() {
                            log::warn!("esp-wifi: reconnect failed {}", e);
                        }
                    }
                }
            }
            WifiEvent::ScanDone { status, count } => {
                let records = if status == 0 { backend::scan_results() } else { Ok(Vec::new()) };
                match records {
                    Ok(records) => {
                        let mut scan = SsidReturn::default();
                        for (slot, ap) in scan.list.iter_mut().zip(records.iter().take(8)) {
                            let len = ap.ssid.iter().position(|c| *c == 0).unwrap_or(ap.ssid.len());
                            slot.name = String::from_utf8_lossy(&ap.ssid[..len]).into_owned();
                            slot.rssi = ap.rssi.saturating_neg() as u8;
                            log::info!("esp-wifi: AP '{}' ch={} rssi={} auth={}", slot.name, ap.primary, ap.rssi, ap.authmode);
                        }
                        shared.state.lock().unwrap().scan = scan;
                        log::info!("esp-wifi: scan published {} of {} APs", records.len().min(8), count);
                    }
                    Err(e) => log::error!("esp-wifi: could not fetch scan results {}", e),
                }
                raise(shared, ComIntSources::WlanSsidScanUpdate, 0);
                raise(shared, ComIntSources::WlanSsidScanFinished, 0);
                let should_join = option_env!("XOUS_WIFI_SSID").is_some() && {
                    let link = shared.state.lock().unwrap().link;
                    link != LinkState::Connected && link != LinkState::ResetHold
                };
                if should_join {
                    join(shared);
                }
            }
        }
    }
}

fn status(state: &ShimState) -> WlanStatus {
    let ssid = if state.link == LinkState::Connected && !state.ssid.is_empty() {
        let rssi = backend::rssi().map(|value| value.saturating_neg().clamp(0, 255) as u8).unwrap_or(0);
        Some(SsidRecord { name: state.ssid.clone(), rssi })
    } else {
        None
    };
    WlanStatus { ssid, link_state: state.link, ipv4: state.ip }
}

fn handle_message(shared: &Shared, msg: &mut xous::MessageEnvelope) {
    match FromPrimitive::from_usize(msg.body.id()) {
        Some(Opcode::EcSwTag) => xous::msg_blocking_scalar_unpack!(msg, _, _, _, _, {
            xous::return_scalar(msg.sender, 0x00_09_06_00).ok();
        }),
        Some(Opcode::ScanOn) => {
            match backend::start_scan() {
                Ok(()) => {}
                Err(e) => log::error!("esp-wifi: async scan failed {}", e),
            }
        }
        Some(Opcode::ScanOff) => {}
        Some(Opcode::SsidFetchAsStringV2) => {
            let mut buffer = unsafe { Buffer::from_memory_message_mut(msg.body.memory_message_mut().unwrap()) };
            let scan = shared.state.lock().unwrap().scan.clone();
            buffer.replace(scan).expect("couldn't return scan results");
        }
        Some(Opcode::WlanSetSSID) => {
            let buffer = unsafe { Buffer::from_memory_message(msg.body.memory_message().unwrap()) };
            let ssid = buffer.to_original::<String, _>().unwrap();
            shared.state.lock().unwrap().ssid = ssid;
        }
        Some(Opcode::WlanSetPass) => {
            let buffer = unsafe { Buffer::from_memory_message(msg.body.memory_message().unwrap()) };
            let password = buffer.to_original::<String, _>().unwrap();
            shared.state.lock().unwrap().password = password;
        }
        Some(Opcode::WlanJoin) => {
            join(shared);
        }
        Some(Opcode::WlanLeave) => {
            if let Err(e) = backend::leave() {
                log::error!("esp-wifi: leave failed {}", e);
            }
            let mut state = shared.state.lock().unwrap();
            state.link = LinkState::Disconnected;
            state.ip.dhcp = DhcpState::Halted;
        }
        Some(Opcode::WlanOn) => xous::msg_blocking_scalar_unpack!(msg, _, _, _, _, {
            let was_off = shared.state.lock().unwrap().link == LinkState::ResetHold;
            let rc = if was_off { backend::start() } else { Ok(()) };
            if let Err(e) = rc {
                log::error!("esp-wifi: radio start failed {}", e);
            }
            shared.state.lock().unwrap().link = LinkState::Disconnected;
            xous::return_scalar(msg.sender, if rc.is_ok() { 0 } else { 1 }).ok();
        }),
        Some(Opcode::WlanOff) => {
            if let Err(e) = backend::stop() {
                log::error!("esp-wifi: radio stop failed {}", e);
            }
            let mut state = shared.state.lock().unwrap();
            state.link = LinkState::ResetHold;
            state.ip.dhcp = DhcpState::Halted;
        }
        Some(Opcode::WlanStatus) => {
            let mut buffer = unsafe { Buffer::from_memory_message_mut(msg.body.memory_message_mut().unwrap()) };
            let ipc = {
                let state = shared.state.lock().unwrap();
                WlanStatusIpc::from_status(&status(&state))
            };
            buffer.replace(ipc).expect("couldn't return WLAN status");
        }
        Some(Opcode::WlanGetConfig) => {
            let mut buffer = unsafe { Buffer::from_memory_message_mut(msg.body.memory_message_mut().unwrap()) };
            let config = shared.state.lock().unwrap().ip.encode_u16();
            buffer.replace(config).expect("couldn't return IPv4 config");
        }
        Some(Opcode::WlanFetchPacket) => {
            let mut buffer = unsafe { Buffer::from_memory_message_mut(msg.body.memory_message_mut().unwrap()) };
            let mut output = buffer.to_original::<[u8; NET_MTU], _>().unwrap();
            let requested = u16::from_be_bytes([output[0], output[1]]) as usize;
            let frame = shared.state.lock().unwrap().rx_frames.pop_front();
            if let Some(frame) = frame {
                let count = requested.min(frame.len()).min(NET_MTU);
                output[..count].copy_from_slice(&frame[..count]);
            } else {
                output.fill(0);
            }
            buffer.replace(output).expect("couldn't return RX packet");
            if shared.state.lock().unwrap().rx_frames.front().is_some() {
                let len = shared.state.lock().unwrap().rx_frames.front().unwrap().len();
                raise(shared, ComIntSources::WlanRxReady, len);
            }
        }
        Some(Opcode::WlanSendPacket) => {
            let buffer = unsafe { Buffer::from_memory_message(msg.body.memory_message().unwrap()) };
            let packet = buffer.to_original::<[u8; NET_MTU + 2], _>().unwrap();
            let len = u16::from_be_bytes([packet[0], packet[1]]) as usize;
            if len <= NET_MTU {
                if let Err(e) = backend::tx(&packet[2..2 + len]) {
                    shared.state.lock().unwrap().debug.tx_errs += 1;
                    log::error!("esp-wifi: TX failed {}", e);
                    raise(shared, ComIntSources::WlanTxErr, e as usize);
                }
            }
        }
        Some(Opcode::WlanRssi) => xous::msg_blocking_scalar_unpack!(msg, _, _, _, _, {
            let raw = match backend::rssi() {
                Ok(value) => (110 + value).clamp(0, 255) as usize,
                Err(_) => 0x100,
            };
            xous::return_scalar(msg.sender, raw).ok();
        }),
        Some(Opcode::WlanDebug) => {
            let mut buffer = unsafe { Buffer::from_memory_message_mut(msg.body.memory_message_mut().unwrap()) };
            let debug = shared.state.lock().unwrap().debug;
            buffer.replace(debug).expect("couldn't return WLAN debug counters");
        }
        Some(Opcode::WlanSyncState) => xous::msg_blocking_scalar_unpack!(msg, _, _, _, _, {
            let state = shared.state.lock().unwrap();
            xous::return_scalar2(msg.sender, state.link as usize, state.ip.dhcp as usize).ok();
        }),
        Some(Opcode::Wf200Reset) => xous::msg_blocking_scalar_unpack!(msg, _, _, _, _, {
            let started = std::time::Instant::now();
            let result = backend::stop().and_then(|_| backend::start());
            if let Err(e) = result {
                log::error!("esp-wifi: radio reset failed {}", e);
            }
            xous::return_scalar(msg.sender, started.elapsed().as_millis() as usize).ok();
        }),
        Some(Opcode::IntSetMask) => xous::msg_blocking_scalar_unpack!(msg, mask, _, _, _, {
            shared.state.lock().unwrap().mask = mask as u16;
            xous::return_scalar(msg.sender, 1).ok();
            notify(shared);
        }),
        Some(Opcode::IntGetMask) => xous::msg_blocking_scalar_unpack!(msg, _, _, _, _, {
            let mask = shared.state.lock().unwrap().mask;
            xous::return_scalar(msg.sender, mask as usize).ok();
        }),
        Some(Opcode::IntAck) => xous::msg_blocking_scalar_unpack!(msg, _, _, _, _, {
            xous::return_scalar(msg.sender, 1).ok();
        }),
        Some(Opcode::IntFetchVector) => xous::msg_blocking_scalar_unpack!(msg, _, _, _, _, {
            let next = {
                let mut state = shared.state.lock().unwrap();
                let index = state.pending.iter().position(|(source, _)| state.mask & u16::from(*source) != 0);
                index.map(|index| state.pending.remove(index).unwrap())
            };
            if let Some((source, arg)) = next {
                xous::return_scalar2(msg.sender, u16::from(source) as usize, arg).ok();
            } else {
                xous::return_scalar2(msg.sender, 0, 0).ok();
            }
        }),
        _ => log::warn!("esp-wifi: unsupported COM opcode {}", msg.body.id()),
    }
}

fn run(sid: SID, shared: Arc<Shared>) {
    if let Err(e) = backend::init() {
        log::error!("esp-wifi: initialization returned {}", e);
        return;
    }
    match backend::mac_address() {
        Ok(mac) => {
            log::info!("esp-wifi: station MAC {:02x?}", mac);
            shared.state.lock().unwrap().ip.mac = mac;
        }
        Err(e) => log::error!("esp-wifi: could not read station MAC {}", e),
    }
    if option_env!("XOUS_WIFI_SSID").is_some() {
        join(&shared);
    } else if let Err(e) = backend::start_scan() {
        log::error!("esp-wifi: initial async scan failed {}", e);
    }
    loop {
        process_backend(&shared);
        match xous::try_receive_message(sid) {
            Ok(Some(mut msg)) => handle_message(&shared, &mut msg),
            _ => std::thread::yield_now(),
        }
    }
}

pub fn start() {
    let xns = xous_names::XousNames::new().unwrap();
    let sid = xns.register_name(SERVER_NAME_COM, None).expect("couldn't register S31 COM shim");
    let llio = xns.request_connection_blocking(llio::api::SERVER_NAME_LLIO).expect("couldn't connect to LLIO");
    let shared = Arc::new(Shared { state: Mutex::new(ShimState::new()), llio });
    *SHARED.lock().unwrap() = Some(shared.clone());
    std::thread::spawn(move || run(sid, shared));
}

pub fn pending_rx_len() -> Option<u16> {
    SHARED.lock().unwrap().as_ref().and_then(|shared| {
        shared.state.lock().unwrap().rx_frames.front().map(|frame| frame.len() as u16)
    })
}

pub fn fetch_rx() -> Option<Vec<u8>> {
    SHARED.lock().unwrap().as_ref().and_then(|shared| shared.state.lock().unwrap().rx_frames.pop_front())
}

pub fn link_state() -> LinkState {
    SHARED.lock().unwrap().as_ref().map(|shared| shared.state.lock().unwrap().link).unwrap_or(LinkState::Disconnected)
}

pub fn report_ipv4(config: com::Ipv4Conf) {
    unsafe { DEFAULT_RETRIES = 0 };
    backend::station_ip_ready();
    let shared = SHARED.lock().unwrap().clone();
    if let Some(shared) = shared {
        {
            let mut state = shared.state.lock().unwrap();
            if state.ip.addr != config.addr || state.ip.mac != config.mac {
                state.learned_senders.clear();
            }
            state.ip = config;
            state.link = LinkState::Connected;
        }
        raise(&shared, ComIntSources::WlanIpConfigUpdate, 0);
    }
}
