#[cfg(test)]
use alloc::vec;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use num_bigint::BigUint;
use sha2::{Digest, Sha256, Sha512};

use crate::api::ApiCredentials;
use crate::dh::DhGroup;
use crate::schema::{self, SchemaError, TlValue};
use crate::tl::{TlError, TlWriter};

pub const AUTH_SEND_CODE: u32 = 0xa677_244f;
pub const AUTH_SIGN_IN: u32 = 0x8d52_a951;
pub const AUTH_IMPORT_BOT: u32 = 0x67a3_ff2c;
pub const AUTH_CHECK_PASSWORD: u32 = 0xd18b_4d16;
pub const AUTH_AUTHORIZATION: u32 = 0x2ea2_c0d4;
pub const ACCOUNT_GET_PASSWORD: u32 = 0x548a_30f5;
pub const INPUT_CHECK_PASSWORD_SRP: u32 = 0xd27f_f082;
pub const MESSAGES_GET_HISTORY: u32 = 0x4423_e6c5;
pub const MESSAGES_SEND_MESSAGE: u32 = 0xfef4_8f62;
pub const MESSAGES_GET_DIALOGS: u32 = 0xa0f4_cb4f;
pub const CONTACTS_GET_CONTACTS: u32 = 0x5dd6_9e12;
pub const INPUT_PEER_EMPTY: u32 = 0x7f3b_18ea;
pub const INPUT_PEER_USER: u32 = 0xdde8_a54c;
pub const INPUT_PEER_CHAT: u32 = 0x35a9_5cb9;
pub const INPUT_PEER_CHANNEL: u32 = 0x27bc_bbfc;
pub const INPUT_PEER_SELF: u32 = 0x7da0_7ec9;
pub const CODE_SETTINGS: u32 = 0xad25_3d78;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountError {
    Tl(TlError),
    Schema(SchemaError),
    UnexpectedResponse,
    MissingField,
    UnsupportedKdf,
    InvalidSrp,
    InvalidPhone,
}
impl From<TlError> for AccountError { fn from(value: TlError) -> Self { Self::Tl(value) } }
impl From<SchemaError> for AccountError { fn from(value: SchemaError) -> Self { Self::Schema(value) } }

pub fn normalize_phone(phone: &str) -> Result<String, AccountError> {
    let phone = phone.trim();
    if !phone.chars().any(|c| c.is_ascii_digit()) {
        return Err(AccountError::InvalidPhone);
    }
    if phone.starts_with('+') { Ok(phone.into()) } else { Ok(format!("+{phone}")) }
}

pub fn send_code(credentials: &ApiCredentials, phone: &str) -> Result<Vec<u8>, AccountError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(AUTH_SEND_CODE);
    writer.write_string(phone)?;
    writer.write_i32(credentials.api_id);
    writer.write_string(&credentials.api_hash)?;
    writer.write_constructor(CODE_SETTINGS);
    writer.write_u32(0);
    Ok(writer.into_inner())
}

pub fn sign_in(phone: &str, phone_code_hash: &str, code: &str) -> Result<Vec<u8>, AccountError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(AUTH_SIGN_IN);
    writer.write_u32(1); // phone_code present
    writer.write_string(phone)?;
    writer.write_string(phone_code_hash)?;
    writer.write_string(code)?;
    Ok(writer.into_inner())
}

pub fn import_bot(credentials: &ApiCredentials, token: &str) -> Result<Vec<u8>, AccountError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(AUTH_IMPORT_BOT);
    writer.write_i32(0);
    writer.write_i32(credentials.api_id);
    writer.write_string(&credentials.api_hash)?;
    writer.write_string(token)?;
    Ok(writer.into_inner())
}

pub fn get_password() -> Vec<u8> { ACCOUNT_GET_PASSWORD.to_le_bytes().to_vec() }

pub fn sent_code_hash(body: &[u8]) -> Result<String, AccountError> {
    let object = schema::decode(body)?;
    if object.name != "auth.sentCode" {
        return Err(AccountError::UnexpectedResponse);
    }
    object.field("phone_code_hash").and_then(|value| value.as_str()).map(|value| value.into()).ok_or(AccountError::MissingField)
}

pub fn is_authorization(body: &[u8]) -> bool {
    body.len() >= 4 && u32::from_le_bytes(body[..4].try_into().unwrap()) == AUTH_AUTHORIZATION
}

#[derive(Debug, Clone)]
pub struct SrpParameters {
    pub salt1: Vec<u8>,
    pub salt2: Vec<u8>,
    pub generator: i32,
    pub prime: Vec<u8>,
    pub srp_b: Vec<u8>,
    pub srp_id: i64,
}

#[derive(Debug, Clone)]
pub struct SrpAnswer {
    pub a: [u8; 256],
    pub m1: [u8; 32],
}

pub fn password_parameters(body: &[u8]) -> Result<Option<SrpParameters>, AccountError> {
    let object = schema::decode(body)?;
    if object.name != "account.password" {
        return Err(AccountError::UnexpectedResponse);
    }
    let Some(current) = object.field("current_algo") else {
        return Err(AccountError::MissingField);
    };
    if matches!(current, TlValue::Null) {
        return Ok(None);
    }
    let algorithm = current.as_object().ok_or(AccountError::MissingField)?;
    if algorithm.name != "passwordKdfAlgoSHA256SHA256PBKDF2HMACSHA512iter100000SHA256ModPow" {
        return Err(AccountError::UnsupportedKdf);
    }
    let bytes = |object: &schema::TlObject, name: &str| -> Result<Vec<u8>, AccountError> {
        match object.field(name) {
            Some(TlValue::Bytes(value)) => Ok(value.clone()),
            _ => Err(AccountError::MissingField),
        }
    };
    Ok(Some(SrpParameters {
        salt1: bytes(algorithm, "salt1")?,
        salt2: bytes(algorithm, "salt2")?,
        generator: algorithm.field("g").and_then(|value| value.as_i32()).ok_or(AccountError::MissingField)?,
        prime: bytes(algorithm, "p")?,
        srp_b: bytes(&object, "srp_B")?,
        srp_id: object.field("srp_id").and_then(|value| value.as_i64()).ok_or(AccountError::MissingField)?,
    }))
}

pub fn password_proof(password: &[u8], parameters: &SrpParameters, random: &[u8; 256]) -> Result<SrpAnswer, AccountError> {
    if parameters.prime.len() != 256 || parameters.srp_b.len() > 256 || parameters.generator < 0 {
        return Err(AccountError::InvalidSrp);
    }
    let group = DhGroup::new(&parameters.prime, parameters.generator as u32).map_err(|_| AccountError::InvalidSrp)?;
    if !group.validate_generator() {
        return Err(AccountError::InvalidSrp);
    }
    let p = BigUint::from_bytes_be(&parameters.prime);
    let g = BigUint::from(parameters.generator as u32);
    let a = BigUint::from_bytes_be(random);
    let ga_big = g.modpow(&a, &p);
    let a_bytes = padded_256(&ga_big);
    let gb = padded_256_slice(&parameters.srp_b);
    let u = BigUint::from_bytes_be(&sha256_concat(&[a_bytes.as_slice(), gb.as_slice()]));

    let ph1_inner = sha256_concat(&[&parameters.salt1, password, &parameters.salt1]);
    let ph1 = sha256_concat(&[&parameters.salt2, &ph1_inner, &parameters.salt2]);
    let mut pbkdf = [0u8; 64];
    pbkdf2::pbkdf2_hmac::<Sha512>(&ph1, &parameters.salt1, 100_000, &mut pbkdf);
    let ph2 = sha256_concat(&[&parameters.salt2, &pbkdf, &parameters.salt2]);
    let x = BigUint::from_bytes_be(&ph2);
    let v = g.modpow(&x, &p);

    let g_bytes = padded_256(&g);
    let k = BigUint::from_bytes_be(&sha256_concat(&[&parameters.prime, g_bytes.as_slice()]));
    let kv = (k * v) % &p;
    let mut t = BigUint::from_bytes_be(&parameters.srp_b);
    if t < kv {
        t += &p;
    }
    t -= &kv;
    let exponent = a + u * x;
    let sa = padded_256(&t.modpow(&exponent, &p));
    let ka = Sha256::digest(sa);
    let hp = Sha256::digest(&parameters.prime);
    let hg = Sha256::digest(g_bytes);
    let mut xor_hp_hg = [0u8; 32];
    for index in 0..32 {
        xor_hp_hg[index] = hp[index] ^ hg[index];
    }
    let m1 = sha256_concat(&[
        xor_hp_hg.as_slice(),
        Sha256::digest(&parameters.salt1).as_slice(),
        Sha256::digest(&parameters.salt2).as_slice(),
        a_bytes.as_slice(),
        gb.as_slice(),
        ka.as_slice(),
    ]);
    Ok(SrpAnswer { a: a_bytes, m1: m1.try_into().unwrap() })
}

pub fn check_password(parameters: &SrpParameters, answer: &SrpAnswer) -> Result<Vec<u8>, AccountError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(AUTH_CHECK_PASSWORD);
    writer.write_constructor(INPUT_CHECK_PASSWORD_SRP);
    writer.write_i64(parameters.srp_id);
    writer.write_bytes(&answer.a)?;
    writer.write_bytes(&answer.m1)?;
    Ok(writer.into_inner())
}

pub fn saved_messages_history(limit: i32) -> Result<Vec<u8>, AccountError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(MESSAGES_GET_HISTORY);
    writer.write_constructor(INPUT_PEER_SELF);
    writer.write_i32(0);
    writer.write_i32(0);
    writer.write_i32(0);
    writer.write_i32(limit);
    writer.write_i32(0);
    writer.write_i32(0);
    writer.write_i64(0);
    Ok(writer.into_inner())
}

pub fn send_saved_message(message: &str, random_id: i64) -> Result<Vec<u8>, AccountError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(MESSAGES_SEND_MESSAGE);
    writer.write_u32(0);
    writer.write_constructor(INPUT_PEER_SELF);
    writer.write_string(message)?;
    writer.write_i64(random_id);
    Ok(writer.into_inner())
}

pub fn format_history(body: &[u8]) -> Result<String, AccountError> {
    format_history_limited(body, usize::MAX)
}

pub fn format_history_limited(body: &[u8], maximum_bytes: usize) -> Result<String, AccountError> {
    const TRUNCATED: &str = "... output truncated ...\n";
    let object = schema::decode(body)?;
    let messages = object.field("messages").and_then(|value| value.as_vector()).ok_or(AccountError::MissingField)?;
    let mut output = format!("{} messages\n", messages.len());
    for message in messages.iter().filter_map(|value| value.as_object()) {
        let id = message.field("id").and_then(|value| value.as_i32()).unwrap_or(0);
        let text = message.field("message").and_then(|value| value.as_str()).unwrap_or("<non-text>");
        let outgoing = message.field("out").is_some_and(|value| value.as_bool().unwrap_or(false));
        let line = format!("#{} {} {}\n", id, if outgoing { "me:" } else { "them:" }, text);
        if output.len() + line.len() + TRUNCATED.len() > maximum_bytes {
            output.push_str(TRUNCATED);
            break;
        }
        output.push_str(&line);
    }
    Ok(output)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PeerKind { User, Chat, Channel }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogEntry {
    pub kind: PeerKind,
    pub id: i64,
    pub access_hash: i64,
    pub name: String,
    pub username: String,
    pub unread_count: i32,
    pub preview: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct PeerKey {
    kind: PeerKind,
    id: i64,
}

pub fn get_dialogs(limit: i32) -> Result<Vec<u8>, AccountError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(MESSAGES_GET_DIALOGS);
    writer.write_u32(0);
    writer.write_i32(0);
    writer.write_i32(0);
    writer.write_constructor(INPUT_PEER_EMPTY);
    writer.write_i32(limit);
    writer.write_i64(0);
    Ok(writer.into_inner())
}

pub fn get_contacts(hash: i64) -> Vec<u8> {
    let mut writer = TlWriter::new();
    writer.write_constructor(CONTACTS_GET_CONTACTS);
    writer.write_i64(hash);
    writer.into_inner()
}

pub fn parse_dialogs(body: &[u8]) -> Result<Vec<DialogEntry>, AccountError> {
    let root = schema::decode(body)?;
    let mut entries = BTreeMap::<PeerKey, DialogEntry>::new();
    for user in objects_field(&root, "users")? {
        let id = field_i64(user, "id")?;
        let key = PeerKey { kind: PeerKind::User, id };
        let entry = entries.entry(key).or_insert_with(|| empty_entry(key));
        entry.access_hash = field_i64(user, "access_hash").unwrap_or(0);
        entry.username = field_string(user, "username");
        let first = field_string(user, "first_name");
        let last = field_string(user, "last_name");
        entry.name = join_name(&first, &last);
        if entry.name.is_empty() {
            entry.name = entry.username.clone();
        }
    }
    for chat in objects_field(&root, "chats")? {
        let id = field_i64(chat, "id")?;
        let kind = if chat.name == "channel" { PeerKind::Channel } else { PeerKind::Chat };
        let key = PeerKey { kind, id };
        let entry = entries.entry(key).or_insert_with(|| empty_entry(key));
        entry.access_hash = field_i64(chat, "access_hash").unwrap_or(0);
        entry.name = field_string(chat, "title");
    }
    let mut previews = BTreeMap::<(PeerKey, i32), String>::new();
    for message in objects_field(&root, "messages")? {
        let id = field_i64(message, "id")?;
        let text = field_string(message, "message");
        if let Some(peer) = message.field("peer_id").and_then(|value| value.as_object()) {
            if let Some(key) = peer_key(peer)? {
                previews.insert((key, id as i32), text);
            }
        }
    }
    let mut ordered = Vec::new();
    for dialog in objects_field(&root, "dialogs")? {
        let peer = dialog.field("peer").and_then(|value| value.as_object()).ok_or(AccountError::MissingField)?;
        let Some(key) = peer_key(peer)? else { continue; };
        let mut entry = entries.remove(&key).unwrap_or_else(|| empty_entry(key));
        entry.unread_count = field_i64(dialog, "unread_count").unwrap_or(0) as i32;
        let top = field_i64(dialog, "top_message").unwrap_or(0) as i32;
        entry.preview = previews.remove(&(key, top)).unwrap_or_default();
        if entry.name.is_empty() {
            entry.name = format!("{}:{}", key.kind, key.id);
        }
        ordered.push(entry);
    }
    Ok(ordered)
}

pub fn parse_contacts(body: &[u8]) -> Result<Vec<DialogEntry>, AccountError> {
    let root = schema::decode(body)?;
    if root.name == "contacts.contactsNotModified" {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for user in objects_field(&root, "users")? {
        let id = field_i64(user, "id")?;
        let mut entry = empty_entry(PeerKey { kind: PeerKind::User, id });
        entry.access_hash = field_i64(user, "access_hash").unwrap_or(0);
        entry.username = field_string(user, "username");
        entry.name = join_name(&field_string(user, "first_name"), &field_string(user, "last_name"));
        if entry.name.is_empty() {
            entry.name = entry.username.clone();
        }
        result.push(entry);
    }
    Ok(result)
}

pub fn peer_history(peer: &DialogEntry, limit: i32) -> Result<Vec<u8>, AccountError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(MESSAGES_GET_HISTORY);
    write_input_peer(&mut writer, peer)?;
    writer.write_i32(0);
    writer.write_i32(0);
    writer.write_i32(0);
    writer.write_i32(limit);
    writer.write_i32(0);
    writer.write_i32(0);
    writer.write_i64(0);
    Ok(writer.into_inner())
}

pub fn send_peer_message(peer: &DialogEntry, message: &str, random_id: i64) -> Result<Vec<u8>, AccountError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(MESSAGES_SEND_MESSAGE);
    writer.write_u32(0);
    write_input_peer(&mut writer, peer)?;
    writer.write_string(message)?;
    writer.write_i64(random_id);
    Ok(writer.into_inner())
}

fn write_input_peer(writer: &mut TlWriter, peer: &DialogEntry) -> Result<(), AccountError> {
    writer.write_constructor(match peer.kind {
        PeerKind::User => INPUT_PEER_USER,
        PeerKind::Chat => INPUT_PEER_CHAT,
        PeerKind::Channel => INPUT_PEER_CHANNEL,
    });
    match peer.kind {
        PeerKind::User | PeerKind::Channel => {
            writer.write_i64(peer.id);
            writer.write_i64(peer.access_hash);
        }
        PeerKind::Chat => writer.write_i64(peer.id),
    }
    Ok(())
}

fn objects_field<'a>(object: &'a schema::TlObject, name: &str) -> Result<Vec<&'a schema::TlObject>, AccountError> {
    object
        .field(name)
        .and_then(|value| value.as_vector())
        .map(|values| values.iter().filter_map(|value| value.as_object()).collect())
        .ok_or(AccountError::MissingField)
}

fn field_i64(object: &schema::TlObject, name: &str) -> Result<i64, AccountError> {
    match object.field(name) {
        Some(TlValue::Long(value)) => Ok(*value),
        Some(TlValue::Int(value)) => Ok(*value as i64),
        Some(TlValue::Null) => Ok(0),
        _ => Err(AccountError::MissingField),
    }
}

fn field_string(object: &schema::TlObject, name: &str) -> String {
    match object.field(name) {
        Some(TlValue::String(value)) => value.clone(),
        _ => String::new(),
    }
}

fn peer_key(peer: &schema::TlObject) -> Result<Option<PeerKey>, AccountError> {
    let (kind, field) = match peer.name {
        "peerUser" => (PeerKind::User, "user_id"),
        "peerChat" => (PeerKind::Chat, "chat_id"),
        "peerChannel" => (PeerKind::Channel, "channel_id"),
        _ => return Ok(None),
    };
    Ok(Some(PeerKey { kind, id: field_i64(peer, field)? }))
}

fn empty_entry(key: PeerKey) -> DialogEntry {
    DialogEntry {
        kind: key.kind,
        id: key.id,
        access_hash: 0,
        name: String::new(),
        username: String::new(),
        unread_count: 0,
        preview: String::new(),
    }
}

fn join_name(first: &str, last: &str) -> String {
    match (first.is_empty(), last.is_empty()) {
        (true, true) => String::new(),
        (false, true) => first.into(),
        (true, false) => last.into(),
        (false, false) => format!("{} {}", first, last),
    }
}

impl core::fmt::Display for PeerKind {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self { PeerKind::User => "user", PeerKind::Chat => "chat", PeerKind::Channel => "channel" })
    }
}

fn padded_256(value: &BigUint) -> [u8; 256] {
    padded_256_slice(&value.to_bytes_be())
}

fn padded_256_slice(value: &[u8]) -> [u8; 256] {
    let mut output = [0u8; 256];
    output[256 - value.len()..].copy_from_slice(value);
    output
}

fn sha256_concat(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_numbers_use_international_form() {
        assert_eq!(normalize_phone("6591234567").unwrap(), "+6591234567");
        assert_eq!(normalize_phone(" +6591234567 ").unwrap(), "+6591234567");
        assert_eq!(normalize_phone("+"), Err(AccountError::InvalidPhone));
    }

    #[test]
    fn phone_bot_history_and_send_wire_constructors() {
        let credentials = ApiCredentials { api_id: 12345, api_hash: "hash".into() };
        assert_eq!(&send_code(&credentials, "+10000000000").unwrap()[..4], &AUTH_SEND_CODE.to_le_bytes());
        assert_eq!(&sign_in("+1", "hash", "12345").unwrap()[..4], &AUTH_SIGN_IN.to_le_bytes());
        assert_eq!(&import_bot(&credentials, "token").unwrap()[..4], &AUTH_IMPORT_BOT.to_le_bytes());
        assert_eq!(&check_password(
            &SrpParameters { salt1: vec![], salt2: vec![], generator: 3, prime: vec![], srp_b: vec![], srp_id: 1 },
            &SrpAnswer { a: [0; 256], m1: [0; 32] },
        ).unwrap()[..4], &AUTH_CHECK_PASSWORD.to_le_bytes());
        let history = saved_messages_history(5).unwrap();
        assert_eq!(&history[..4], &MESSAGES_GET_HISTORY.to_le_bytes());
        assert_eq!(&history[4..8], &INPUT_PEER_SELF.to_le_bytes());
        assert_eq!(&send_saved_message("hello", 7).unwrap()[..4], &MESSAGES_SEND_MESSAGE.to_le_bytes());
    }

    #[test]
    fn srp_proof_matches_gotd() {
        let prime = hex::decode("C71CAEB9C6B1C9048E6C522F70F13F73980D40238E3E21C14934D037563D930F48198A0AA7C14058229493D22530F4DBFA336F6E0AC925139543AED44CCE7C3720FD51F69458705AC68CD4FE6B6B13ABDC9746512969328454F18FAF8C595F642477FE96BB2A941D5BCD1D4AC8CC49880708FA9B378E3C4F3A9060BEE67CF9A4A4A695811051907E162753B56B0F6B410DBA74D8A84B2A14B3144E0EF1284754FD17ED950D5965B4B9DD46582DB1178D169C6BC465B0D6FF9CA3928FEF5B9AE4E418FC15E83EBEA0F87FA9FF5EED70050DED2849F47BF959D956850CE929851F0D8115F635B105EE2E4E15D04B2454BF6F4FADF034B10403119CD8E3B92FCC5B").unwrap();
        let parameters = SrpParameters {
            salt1: vec![1; 32], salt2: vec![2; 32], generator: 3, prime,
            srp_b: vec![0x44; 256], srp_id: 1,
        };
        let answer = password_proof(b"password", &parameters, &[0x33; 256]).unwrap();
        assert_eq!(answer.a.as_slice(), hex::decode("324d5770abfa2540f7d48b5decaf2af6494976c1c0c1a07fc50d4a6c73ef75a13fe00697f7b54f581c33bd60a1213f6e0e7b1ec325464dc3aa107768006d8b324777ba8227af3474a73ad8d9241d5c1bbdfd3f9ab0e33d5ee1bd21a0174093cc0fc51956723a82ceba0970a28212afcaf6b511d6f2e6378b083e038545f362aa252dca8f6dbdc161fce5557ef4bb21c01e71f72683137d15d05eb6087af520fee64d72a7614c63448ac14b8cc63dd969dd2e4ac66ab2d6c2eeaeb1ad185ab1604c1c45a61e99144ee4eff0744ae011d047bb8912baf3960d7bb1165f2dfbfa06c97683acb8d55c3b9dddaa4c121bda51973d11337d77d49cb5e70151b1577e84").unwrap());
        assert_eq!(answer.m1.as_slice(), hex::decode("0bb5d4dde983af3787cb8d6d6a6ae73fb8162ad3a5a30a316eac67f29bbae3e5").unwrap());
    }

    #[test]
    fn history_output_respects_ipc_limit() {
        let mut writer = TlWriter::new();
        writer.write_constructor(0x5f20_6716); // messages.messagesSlice
        writer.write_u32(0);
        writer.write_i32(100);
        writer.write_vector_header(100).unwrap();
        for id in 1..=100 {
            writer.write_constructor(0x90a6_ca84); // messageEmpty
            writer.write_u32(0);
            writer.write_i32(id);
        }
        for _ in 0..3 {
            writer.write_vector_header(0).unwrap(); // topics, chats, users
        }
        let output = format_history_limited(writer.as_slice(), 512).unwrap();
        assert!(output.len() <= 512);
        assert!(output.contains("output truncated"));
    }

    #[test]
    fn dialog_request_builders_encode_peers() {
        let dialogs = get_dialogs(20).unwrap();
        assert_eq!(&dialogs[..4], &MESSAGES_GET_DIALOGS.to_le_bytes());
        assert_eq!(&dialogs[16..20], &INPUT_PEER_EMPTY.to_le_bytes());
        assert_eq!(get_contacts(9), [CONTACTS_GET_CONTACTS.to_le_bytes().as_slice(), 9i64.to_le_bytes().as_slice()].concat());
        for (kind, expected) in [(PeerKind::User, INPUT_PEER_USER), (PeerKind::Chat, INPUT_PEER_CHAT), (PeerKind::Channel, INPUT_PEER_CHANNEL)] {
            let peer = DialogEntry { kind, id: 42, access_hash: 55, name: "test".into(), username: String::new(), unread_count: 0, preview: String::new() };
            let history = peer_history(&peer, 5).unwrap();
            assert_eq!(&history[4..8], &expected.to_le_bytes());
            if kind == PeerKind::Chat {
                assert_eq!(&history[8..16], &42i64.to_le_bytes());
            } else {
                assert_eq!(&history[8..16], &42i64.to_le_bytes());
                assert_eq!(&history[16..24], &55i64.to_le_bytes());
            }
        }
    }

    #[test]
    fn sent_code_decodes_with_generated_schema() {
        let mut writer = TlWriter::new();
        writer.write_constructor(0x5e00_2502); // auth.sentCode
        writer.write_u32(0);
        writer.write_constructor(0x3dbb_5986); // auth.sentCodeTypeApp
        writer.write_i32(5);
        writer.write_string("test-hash").unwrap();
        assert_eq!(sent_code_hash(writer.as_slice()).unwrap(), "test-hash");
    }
}
