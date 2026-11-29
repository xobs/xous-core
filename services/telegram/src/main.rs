use std::collections::BTreeMap;
use std::io;
use std::net::TcpStream;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use mtproto::account;
use mtproto::api::{decode_config, help_get_config, wrap_init_connection, ApiCredentials, ClientInfo};
use mtproto::auth::AuthorizationKey;
use mtproto::connection::Connection;
use mtproto::rpc::{RpcEvent, RpcResult};
use mtproto::telegram::{production_keys, PRODUCTION_DCS};
use rand_core::{CryptoRng, RngCore};
use telegram::{RpcRequest, TelegramError, MAX_RPC_SIZE};
use telegram_kv::{KvClient, KvError};
use xous_ipc::Buffer;

const MIN_VALID_TIME_MS: i64 = 1_735_689_600_000; // 2025-01-01 UTC
const ACCOUNT_STATE_NAME: &str = "account.state";

struct XousRng(trng::Trng);
impl RngCore for XousRng {
    fn next_u32(&mut self) -> u32 { self.0.get_u32().expect("TRNG failure") }
    fn next_u64(&mut self) -> u64 { self.0.get_u64().expect("TRNG failure") }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        for chunk in dest.chunks_mut(4) {
            let bytes = self.next_u32().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}
impl CryptoRng for XousRng {}

struct PendingCall {
    request: RpcRequest,
    msg: xous::MessageEnvelope,
}

impl PendingCall {
    fn complete(mut self, result: Result<Vec<u8>, TelegramError>) {
        match result {
            Ok(body) if body.len() <= MAX_RPC_SIZE => {
                self.request.response[..body.len()].copy_from_slice(&body);
                self.request.response_len = body.len() as u32;
                self.request.result = Some(TelegramError::NoError);
            }
            Ok(_) => self.request.result = Some(TelegramError::ResponseTooLarge),
            Err(error) => self.request.result = Some(error),
        }
        let mut buffer = unsafe { Buffer::from_memory_message_mut(self.msg.body.memory_message_mut().unwrap()) };
        buffer.replace(self.request).ok();
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

fn encode_key(key: &AuthorizationKey) -> Vec<u8> {
    let mut value = Vec::with_capacity(288);
    value.extend_from_slice(&key.key);
    value.extend_from_slice(&key.id);
    value.extend_from_slice(&key.aux_hash);
    value.extend_from_slice(&key.server_salt.to_le_bytes());
    value.extend_from_slice(&key.server_time.to_le_bytes());
    value
}

fn decode_key(value: &[u8]) -> Option<AuthorizationKey> {
    if value.len() != 288 {
        return None;
    }
    Some(AuthorizationKey {
        key: value[..256].try_into().ok()?,
        id: value[256..264].try_into().ok()?,
        aux_hash: value[264..272].try_into().ok()?,
        server_salt: i64::from_le_bytes(value[272..280].try_into().ok()?),
        server_time: i64::from_le_bytes(value[280..288].try_into().ok()?),
    })
}

fn auth_key_name(dc: u8) -> String { format!("dc{dc}.auth_key") }

fn save_key(kv: &KvClient, dc: u8, key: &AuthorizationKey) {
    if let Err(error) = kv.set(&auth_key_name(dc), &encode_key(key)) {
        log::error!("telegram: DC{} auth-key persistence failed: {:?}", dc, error);
    }
}

fn load_key(kv: &KvClient, dc: u8) -> Option<AuthorizationKey> {
    match kv.get(&auth_key_name(dc)) {
        Ok(value) => decode_key(&value),
        Err(KvError::NotFound) => None,
        Err(error) => {
            log::error!("telegram: DC{} KV read failed: {:?}", dc, error);
            None
        }
    }
}

fn establish(
    kv: &KvClient,
    rng: &mut XousRng,
    saved: &mut Option<AuthorizationKey>,
    dc: u8,
) -> io::Result<(Connection<TcpStream>, AuthorizationKey)> {
    let timeout = Duration::from_secs(15);
    let seed = PRODUCTION_DCS.iter().copied().find(|seed| seed.id == dc)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid Telegram DC"))?;
    if let Some(key) = saved.as_mut() {
        log::info!("telegram: reconnecting to DC{} with saved auth key", dc);
        let connection = Connection::reconnect(seed, key, timeout, rng)?;
        return Ok((connection, key.clone()));
    }
    log::info!("telegram: starting DC{} authorization-key exchange", dc);
    let (connection, key) = Connection::connect(
        seed,
        &production_keys(),
        timeout,
        now_ms(),
        rng,
    )?;
    save_key(kv, dc, &key);
    *saved = Some(key.clone());
    Ok((connection, key))
}

#[derive(Default)]
struct AccountState {
    phone: String,
    phone_code_hash: String,
    authorized: bool,
    peers: Vec<account::DialogEntry>,
    selected: Option<usize>,
}

fn save_account_state(kv: &KvClient, dc: u8, state: &AccountState) {
    let mut value = Vec::with_capacity(2 + state.phone.len());
    value.push(dc);
    value.push(state.authorized as u8);
    value.extend_from_slice(state.phone.as_bytes());
    if let Err(error) = kv.set(ACCOUNT_STATE_NAME, &value) {
        log::error!("telegram: account-state persistence failed: {:?}", error);
    }
}

fn load_account_state(kv: &KvClient) -> (u8, AccountState) {
    let mut dc = 2;
    let mut state = AccountState::default();
    match kv.get(ACCOUNT_STATE_NAME) {
        Ok(value) if value.len() >= 2 && PRODUCTION_DCS.iter().any(|seed| seed.id == value[0]) => {
            dc = value[0];
            state.authorized = value[1] == 1;
            state.phone = String::from_utf8_lossy(&value[2..]).into_owned();
        }
        Ok(_) => log::warn!("telegram: ignoring malformed account state"),
        Err(KvError::NotFound) => {}
        Err(error) => log::error!("telegram: account-state read failed: {:?}", error),
    }
    (dc, state)
}

fn call_internal(
    connection: &mut Connection<TcpStream>,
    rng: &mut XousRng,
    body: &[u8],
) -> Result<RpcResult, TelegramError> {
    let request_id = connection.invoke(body, now_ms(), rng).map_err(|_| TelegramError::Network)?;
    let deadline = now_ms() + 20_000;
    loop {
        match connection.poll(now_ms(), rng) {
            Ok(Some((_, events))) => {
                for event in events {
                    if let RpcEvent::Response { request_message_id, result } = event {
                        if request_message_id == request_id {
                            return Ok(result);
                        }
                    }
                }
            }
            Ok(None) => return Err(TelegramError::Network),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock || error.kind() == io::ErrorKind::TimedOut => {
                if now_ms() > deadline {
                    return Err(TelegramError::Network);
                }
            }
            Err(_) => return Err(TelegramError::Network),
        }
    }
}

fn rpc_text(result: RpcResult) -> Result<Vec<u8>, TelegramError> {
    match result {
        RpcResult::Body(body) => Ok(body),
        RpcResult::Error { code, message } => Ok(format!("RPC {}: {}", code, message).into_bytes()),
    }
}

fn migrate_dc(
    kv: &KvClient,
    rng: &mut XousRng,
    saved: &mut Option<AuthorizationKey>,
    active_key: &mut AuthorizationKey,
    current_dc: &mut u8,
    connection: &mut Connection<TcpStream>,
    dc: u8,
) -> Result<(), TelegramError> {
    active_key.server_salt = connection.session().server_salt();
    save_key(kv, *current_dc, active_key);
    let mut target_saved = load_key(kv, dc);
    let (migrated, key) = establish(kv, rng, &mut target_saved, dc).map_err(|error| {
        log::warn!("telegram: DC{} migration failed: {:?}", dc, error);
        TelegramError::Network
    })?;
    migrated.set_timeout(Duration::from_millis(300)).ok();
    *connection = migrated;
    *active_key = key.clone();
    *saved = Some(key);
    *current_dc = dc;
    log::info!("telegram: migrated to DC{}", dc);
    Ok(())
}

fn handle_ui(
    opcode: usize,
    input: &str,
    credentials: Option<&ApiCredentials>,
    account_state: &mut AccountState,
    kv: &KvClient,
    saved: &mut Option<AuthorizationKey>,
    active_key: &mut AuthorizationKey,
    current_dc: &mut u8,
    connection: &mut Connection<TcpStream>,
    rng: &mut XousRng,
) -> Result<Vec<u8>, TelegramError> {
    match opcode {
        1 => {
            let Some(credentials) = credentials else { return Ok(b"API credentials required".to_vec()); };
            let phone = account::normalize_phone(input).map_err(|_| TelegramError::InvalidRequest)?;
            let body = account::send_code(credentials, &phone).map_err(|_| TelegramError::InvalidRequest)?;
            let body = wrap_init_connection(credentials, &ClientInfo::default(), &body)
                .map_err(|_| TelegramError::InvalidRequest)?;
            let mut result = call_internal(connection, rng, &body)?;
            if let Some(dc) = result.phone_migration() {
                migrate_dc(kv, rng, saved, active_key, current_dc, connection, dc)?;
                result = call_internal(connection, rng, &body)?;
            }
            match result {
                RpcResult::Body(body) => {
                    account_state.phone_code_hash = account::sent_code_hash(&body).map_err(|_| TelegramError::InvalidRequest)?;
                    account_state.phone = phone;
                    account_state.authorized = false;
                    save_account_state(kv, *current_dc, account_state);
                    Ok(b"CODE_SENT".to_vec())
                }
                error => rpc_text(error),
            }
        }
        2 => {
            if account_state.phone_code_hash.is_empty() {
                return Ok(b"NO_CODE_REQUEST".to_vec());
            }
            let body = account::sign_in(&account_state.phone, &account_state.phone_code_hash, input).map_err(|_| TelegramError::InvalidRequest)?;
            match call_internal(connection, rng, &body)? {
                RpcResult::Body(body) if account::is_authorization(&body) => {
                    account_state.authorized = true;
                    save_account_state(kv, *current_dc, account_state);
                    Ok(b"AUTHORIZED".to_vec())
                }
                RpcResult::Error { code, message } if message == "SESSION_PASSWORD_NEEDED" => Ok(format!("NEED_PASSWORD ({code})").into_bytes()),
                other => rpc_text(other),
            }
        }
        3 => {
            let password = input.as_bytes().to_vec();
            let body = account::get_password();
            let parameters = match call_internal(connection, rng, &body)? {
                RpcResult::Body(body) => account::password_parameters(&body).map_err(|_| TelegramError::InvalidRequest)?,
                RpcResult::Error { code, message } => return Ok(format!("RPC {code}: {message}").into_bytes()),
            };
            let Some(parameters) = parameters else { return Ok(b"NO_PASSWORD_REQUIRED".to_vec()); };
            let mut random = [0u8; 256];
            rng.fill_bytes(&mut random);
            let answer = account::password_proof(&password, &parameters, &random).map_err(|_| TelegramError::InvalidRequest)?;
            let body = account::check_password(&parameters, &answer).map_err(|_| TelegramError::InvalidRequest)?;
            match call_internal(connection, rng, &body)? {
                RpcResult::Body(body) if account::is_authorization(&body) => {
                    account_state.authorized = true;
                    save_account_state(kv, *current_dc, account_state);
                    Ok(b"AUTHORIZED".to_vec())
                }
                other => rpc_text(other),
            }
        }
        4 => {
            let Some(credentials) = credentials else { return Ok(b"API credentials required".to_vec()); };
            let body = account::import_bot(credentials, input).map_err(|_| TelegramError::InvalidRequest)?;
            let body = wrap_init_connection(credentials, &ClientInfo::default(), &body)
                .map_err(|_| TelegramError::InvalidRequest)?;
            match call_internal(connection, rng, &body)? {
                RpcResult::Body(body) if account::is_authorization(&body) => {
                    account_state.authorized = true;
                    save_account_state(kv, *current_dc, account_state);
                    Ok(b"AUTHORIZED".to_vec())
                }
                other => rpc_text(other),
            }
        }
        5 => {
            if !account_state.authorized { return Ok(b"NOT_AUTHORIZED".to_vec()); }
            let body = match account_state.selected.and_then(|index| account_state.peers.get(index)) {
                Some(peer) => account::peer_history(peer, 10).map_err(|_| TelegramError::InvalidRequest)?,
                None => account::saved_messages_history(10).map_err(|_| TelegramError::InvalidRequest)?,
            };
            match call_internal(connection, rng, &body)? {
                RpcResult::Body(body) => account::format_history_limited(&body, MAX_RPC_SIZE).map(|text| text.into_bytes()).map_err(|_| TelegramError::InvalidRequest),
                other => rpc_text(other),
            }
        }
        6 => {
            if !account_state.authorized { return Ok(b"NOT_AUTHORIZED".to_vec()); }
            let body = match account_state.selected.and_then(|index| account_state.peers.get(index)) {
                Some(peer) => account::send_peer_message(peer, input, rng.next_u64() as i64).map_err(|_| TelegramError::InvalidRequest)?,
                None => account::send_saved_message(input, rng.next_u64() as i64).map_err(|_| TelegramError::InvalidRequest)?,
            };
            match call_internal(connection, rng, &body)? {
                RpcResult::Body(_) => Ok(b"MESSAGE_SENT".to_vec()),
                other => rpc_text(other),
            }
        }
        7 => Ok(format!(
            "authorized={} phone={} selected={}",
            account_state.authorized,
            account_state.phone,
            account_state.selected.and_then(|index| account_state.peers.get(index)).map(|peer| peer.name.as_str()).unwrap_or("Saved Messages"),
        ).into_bytes()),
        8 => {
            if !account_state.authorized { return Ok(b"NOT_AUTHORIZED".to_vec()); }
            let body = account::get_dialogs(20).map_err(|_| TelegramError::InvalidRequest)?;
            match call_internal(connection, rng, &body)? {
                RpcResult::Body(body) => match account::parse_dialogs(&body) {
                    Ok(peers) => {
                        account_state.peers = peers;
                        account_state.selected = None;
                        Ok(format_peers(&account_state.peers).into_bytes())
                    }
                    Err(error) => Ok(format!("dialogs decode failed: {:?}", error).into_bytes()),
                },
                other => rpc_text(other),
            }
        }
        9 => {
            if !account_state.authorized { return Ok(b"NOT_AUTHORIZED".to_vec()); }
            let body = account::get_contacts(0);
            match call_internal(connection, rng, &body)? {
                RpcResult::Body(body) => match account::parse_contacts(&body) {
                    Ok(contacts) => {
                        if !contacts.is_empty() {
                            account_state.peers = contacts;
                            account_state.selected = None;
                        }
                        Ok(format_peers(&account_state.peers).into_bytes())
                    }
                    Err(error) => Ok(format!("contacts decode failed: {:?}", error).into_bytes()),
                },
                other => rpc_text(other),
            }
        }
        10 => {
            let Some(index) = input.parse::<usize>().ok().and_then(|value| value.checked_sub(1)) else {
                return Ok(b"usage: tg open <chat-number>".to_vec());
            };
            if index >= account_state.peers.len() {
                return Ok(b"INVALID_SELECTION".to_vec());
            }
            account_state.selected = Some(index);
            Ok(format!("OPEN {} {}", index + 1, account_state.peers[index].name).into_bytes())
        }
        _ => Err(TelegramError::InvalidRequest),
    }
}

fn format_peers(peers: &[account::DialogEntry]) -> String {
    const TRUNCATED: &str = "... more peers truncated ...\n";
    let mut output = String::new();
    for (index, peer) in peers.iter().enumerate() {
        let name: String = peer.name.chars().take(48).collect();
        let preview: String = peer.preview.chars().take(48).collect();
        let line = format!("{}. {} ({}) unread={} {}\n", index + 1, name, peer.kind, peer.unread_count, preview);
        if output.len() + line.len() + TRUNCATED.len() > MAX_RPC_SIZE {
            output.push_str(TRUNCATED);
            break;
        }
        output.push_str(&line);
    }
    if output.is_empty() {
        output.push_str("No dialogs or contacts\n");
    }
    output
}

fn main() -> ! {
    log_server::init_wait().unwrap();
    log::set_max_level(log::LevelFilter::Info);
    log::info!("telegram: S31 client service starting");
    let xns = xous_names::XousNames::new().unwrap();
    let kv = KvClient::new(&xns).expect("telegram KV unavailable");
    let trng = trng::Trng::new(&xns).expect("TRNG unavailable");
    let mut rng = XousRng(trng);
    let tt = ticktimer_server::Ticktimer::new().unwrap();
    let sid = xns.register_name(telegram::SERVER_NAME, None).expect("telegram name registration failed");
    let credentials = ApiCredentials::from_build_env();
    log::info!("telegram: initConnection credentials present={}", credentials.is_some());

    log::info!("telegram: waiting for DHCP-backed SNTP time");
    while now_ms() < MIN_VALID_TIME_MS {
        tt.sleep_ms(5000).ok();
    }

    let (mut current_dc, mut account_state) = load_account_state(&kv);
    let mut saved = load_key(&kv, current_dc);
    if saved.is_none() {
        account_state.authorized = false;
    }
    log::info!(
        "telegram: saved DC{} auth key present={}, authorized={}",
        current_dc,
        saved.is_some(),
        account_state.authorized
    );
    let get_config = match credentials.as_ref() {
        Some(_) => help_get_config(credentials.as_ref(), &ClientInfo::default()),
        None => mtproto::api::HELP_GET_CONFIG.to_le_bytes().to_vec(),
    };

    loop {
        let (mut connection, mut active_key) = match establish(&kv, &mut rng, &mut saved, current_dc) {
            Ok(result) => result,
            Err(error) => {
                log::warn!("telegram: connection failed: {:?}; retrying", error);
                tt.sleep_ms(3000).ok();
                continue;
            }
        };
        connection.set_timeout(Duration::from_millis(300)).ok();
        log::info!("telegram: connection ready, key_id={:016x}", hex_id(&active_key.id));
        let mut internal_request = match connection.invoke(&get_config, now_ms(), &mut rng) {
            Ok(id) => Some(id),
            Err(error) => {
                log::warn!("telegram: initial getConfig failed: {:?}", error);
                None
            }
        };
        let mut pending = BTreeMap::<i64, PendingCall>::new();

        loop {
            while let Ok(Some(mut msg)) = xous::try_receive_message(sid) {
                if msg.body.id() != 0 {
                    let request = {
                        let buffer = unsafe { Buffer::from_memory_message_mut(msg.body.memory_message_mut().unwrap()) };
                        buffer.to_original::<RpcRequest, _>().unwrap()
                    };
                    let length = request.body_len as usize;
                    if length > MAX_RPC_SIZE {
                        PendingCall { request, msg }.complete(Err(TelegramError::InvalidRequest));
                        continue;
                    }
                    let input = String::from_utf8_lossy(&request.body[..length]).to_string();
                    let result = handle_ui(
                        msg.body.id(),
                        &input,
                        credentials.as_ref(),
                        &mut account_state,
                        &kv,
                        &mut saved,
                        &mut active_key,
                        &mut current_dc,
                        &mut connection,
                        &mut rng,
                    );
                    PendingCall { request, msg }.complete(result);
                    continue;
                }
                let request = {
                    let buffer = unsafe { Buffer::from_memory_message_mut(msg.body.memory_message_mut().unwrap()) };
                    buffer.to_original::<RpcRequest, _>().unwrap()
                };
                let length = request.body_len as usize;
                if length == 0 || length > MAX_RPC_SIZE {
                    let pending = PendingCall { request, msg };
                    pending.complete(Err(TelegramError::InvalidRequest));
                    continue;
                }
                match connection.invoke(&request.body[..length], now_ms(), &mut rng) {
                    Ok(message_id) => {
                        pending.insert(message_id, PendingCall { request, msg });
                    }
                    Err(_) => {
                        let pending = PendingCall { request, msg };
                        pending.complete(Err(TelegramError::Network));
                    }
                }
            }

            match connection.poll(now_ms(), &mut rng) {
                Ok(Some((_incoming, events))) => {
                    for event in events {
                        match event {
                            RpcEvent::Response { request_message_id, result } => {
                                if internal_request == Some(request_message_id) {
                                    match &result {
                                        RpcResult::Body(body) => {
                                            match decode_config(body) {
                                                Ok(config) => {
                                                    let options = config.field("dc_options").and_then(|value| value.as_vector()).map_or(0, |value| value.len());
                                                    let this_dc = config.field("this_dc").and_then(|value| value.as_i32());
                                                    log::info!("telegram: config decoded, this_dc={:?} dc_options={}", this_dc, options);
                                                }
                                                Err(error) => log::warn!("telegram: config decode failed: {:?}", error),
                                            }
                                            if body.len() <= telegram_kv::MAX_VALUE_LEN {
                                                if let Err(error) = kv.set("dc2.config", body) {
                                                    log::warn!("telegram: config cache failed: {:?}", error);
                                                }
                                            }
                                        }
                                        RpcResult::Error { code, message } => {
                                            log::info!("telegram: RPC response {}: {}", code, message);
                                            if *code == 400 && message == "CONNECTION_NOT_INITTED" {
                                                log::info!("telegram: encrypted on-device RPC verified");
                                            }
                                        }
                                    }
                                    internal_request = None;
                                }
                                if let Some(call) = pending.remove(&request_message_id) {
                                    match result {
                                        RpcResult::Body(body) => call.complete(Ok(body)),
                                        RpcResult::Error { code, .. } => call.complete(Err(TelegramError::Rpc(code))),
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(None) => {
                    for (_, call) in std::mem::take(&mut pending) {
                        call.complete(Err(TelegramError::Network));
                    }
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock || error.kind() == io::ErrorKind::TimedOut => {}
                Err(error) => {
                    log::warn!("telegram: session dropped: {:?}", error);
                    active_key.server_salt = connection.session().server_salt();
                    save_key(&kv, current_dc, &active_key);
                    saved = Some(active_key.clone());
                    for (_, call) in std::mem::take(&mut pending) {
                        call.complete(Err(TelegramError::Network));
                    }
                    break;
                }
            }
        }
        tt.sleep_ms(1000).ok();
    }
}

fn hex_id(id: &[u8; 8]) -> u64 { u64::from_le_bytes(*id) }
