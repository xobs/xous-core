use alloc::collections::VecDeque;
use alloc::vec::Vec;
use rand_core::{CryptoRng, RngCore};
use subtle::ConstantTimeEq;

use crate::auth::AuthorizationKey;
use crate::crypto::{self, CryptoError, Direction};
use crate::tl::{TlError, TlReader, TlWriter};

pub const MSG_CONTAINER: u32 = 0x73f1_f8dc;
pub const MSGS_ACK: u32 = 0x62d6_b459;
pub const PING: u32 = 0x7abe_77ec;
pub const PONG: u32 = 0x3477_73c5;
pub const BAD_MSG_NOTIFICATION: u32 = 0xa7ef_f811;
pub const BAD_SERVER_SALT: u32 = 0xedab_447b;
pub const NEW_SESSION_CREATED: u32 = 0x9ec2_0908;
const MAX_BODY_SIZE: usize = 16 * 1024 * 1024;
const REPLAY_WINDOW: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    Crypto(CryptoError),
    Tl(TlError),
    InvalidPacket,
    WrongAuthKey,
    WrongSession,
    InvalidPadding,
    DuplicateMessage,
    StaleMessage,
    SequenceOverflow,
    MessageTooLarge,
    UnexpectedConstructor,
}

impl From<CryptoError> for SessionError { fn from(value: CryptoError) -> Self { Self::Crypto(value) } }
impl From<TlError> for SessionError { fn from(value: TlError) -> Self { Self::Tl(value) } }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingPacket {
    pub packet: Vec<u8>,
    pub message_id: i64,
    pub sequence_number: i32,
    pub content_related: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingMessage {
    pub salt: i64,
    pub session_id: i64,
    pub message_id: i64,
    pub sequence_number: i32,
    pub content_related: bool,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadMessage {
    Notification { message_id: i64, sequence_number: i32, error_code: i32 },
    ServerSalt { message_id: i64, sequence_number: i32, error_code: i32, new_salt: i64 },
}

#[derive(Debug, Clone)]
pub struct EncryptedSession {
    auth_key: [u8; 256],
    auth_key_id: [u8; 8],
    session_id: i64,
    server_salt: i64,
    last_message_id: i64,
    content_messages: i32,
    received_ids: VecDeque<i64>,
}

impl EncryptedSession {
    pub fn new(authorization: &AuthorizationKey, session_id: i64) -> Self {
        Self {
            auth_key: authorization.key,
            auth_key_id: authorization.id,
            session_id,
            server_salt: authorization.server_salt,
            last_message_id: 0,
            content_messages: 0,
            received_ids: VecDeque::new(),
        }
    }

    pub fn with_rng<R: RngCore + CryptoRng>(authorization: &AuthorizationKey, rng: &mut R) -> Self {
        Self::new(authorization, rng.next_u64() as i64)
    }

    pub fn session_id(&self) -> i64 { self.session_id }
    pub fn server_salt(&self) -> i64 { self.server_salt }
    pub fn set_server_salt(&mut self, salt: i64) { self.server_salt = salt; }

    pub fn next_message_id(&mut self, unix_time_ms: i64) -> i64 {
        let millis = unix_time_ms.max(0) as u64;
        let seconds = millis / 1000;
        let fraction = (((millis % 1000) << 32) / 1000) & !3;
        let mut next = (seconds.checked_shl(32).unwrap_or(u64::MAX) & 0xffff_ffff_0000_0000) | fraction;
        if next as u32 == 0 {
            next = next.saturating_add(4);
        }
        if self.last_message_id > 0 && next <= self.last_message_id as u64 {
            next = (self.last_message_id as u64).saturating_add(4);
        }
        if next as u32 == 0 {
            next = next.saturating_add(4);
        }
        self.last_message_id = next as i64;
        self.last_message_id
    }

    fn next_sequence(&mut self, content_related: bool) -> Result<i32, SessionError> {
        let base = self.content_messages.checked_mul(2).ok_or(SessionError::SequenceOverflow)?;
        if content_related {
            self.content_messages = self.content_messages.checked_add(1).ok_or(SessionError::SequenceOverflow)?;
            base.checked_add(1).ok_or(SessionError::SequenceOverflow)
        } else {
            Ok(base)
        }
    }

    pub fn encrypt_rpc<R: RngCore + CryptoRng>(&mut self, body: &[u8], unix_time_ms: i64, rng: &mut R) -> Result<OutgoingPacket, SessionError> {
        self.encrypt(body, unix_time_ms, true, rng)
    }

    pub fn encrypt_control<R: RngCore + CryptoRng>(&mut self, body: &[u8], unix_time_ms: i64, rng: &mut R) -> Result<OutgoingPacket, SessionError> {
        self.encrypt(body, unix_time_ms, false, rng)
    }

    pub fn encrypt<R: RngCore + CryptoRng>(
        &mut self,
        body: &[u8],
        unix_time_ms: i64,
        content_related: bool,
        rng: &mut R,
    ) -> Result<OutgoingPacket, SessionError> {
        if body.len() > MAX_BODY_SIZE {
            return Err(SessionError::MessageTooLarge);
        }
        let message_id = self.next_message_id(unix_time_ms);
        let sequence_number = self.next_sequence(content_related)?;
        let plaintext = encode_plaintext(self.server_salt, self.session_id, message_id, sequence_number, body, rng)?;
        let packet = encrypt_plaintext(&self.auth_key, &self.auth_key_id, &plaintext, Direction::ClientToServer)?;
        Ok(OutgoingPacket { packet, message_id, sequence_number, content_related })
    }

    pub fn decrypt(&mut self, packet: &[u8], unix_time_ms: i64) -> Result<IncomingMessage, SessionError> {
        if packet.len() < 24 || (packet.len() - 24) & 15 != 0 {
            return Err(SessionError::InvalidPacket);
        }
        if packet[..8].ct_eq(&self.auth_key_id).unwrap_u8() != 1 {
            return Err(SessionError::WrongAuthKey);
        }
        let message_key: [u8; 16] = packet[8..24].try_into().unwrap();
        let plaintext = crypto::decrypt_v2(
            &self.auth_key,
            &message_key,
            &packet[24..],
            Direction::ServerToClient,
        )?;
        let (salt, session_id, message_id, sequence_number, body) = decode_plaintext(&plaintext)?;
        if session_id != self.session_id {
            return Err(SessionError::WrongSession);
        }
        if message_id <= 0 || message_id as u32 == 0 || message_id & 3 == 0 {
            return Err(SessionError::InvalidPacket);
        }
        let message_seconds = ((message_id as u64) >> 32) as i64;
        let now_seconds = unix_time_ms.max(0) / 1000;
        if message_seconds < now_seconds - 300 || message_seconds > now_seconds + 30 {
            return Err(SessionError::StaleMessage);
        }
        if self.received_ids.contains(&message_id) {
            return Err(SessionError::DuplicateMessage);
        }
        self.received_ids.push_back(message_id);
        if self.received_ids.len() > REPLAY_WINDOW {
            self.received_ids.pop_front();
        }
        self.server_salt = salt;
        Ok(IncomingMessage {
            salt,
            session_id,
            message_id,
            sequence_number,
            content_related: sequence_number & 1 == 1,
            body,
        })
    }

    pub fn apply_bad_message(&mut self, bad: BadMessage) {
        if let BadMessage::ServerSalt { new_salt, .. } = bad {
            self.server_salt = new_salt;
        }
    }
}

pub fn encode_plaintext<R: RngCore>(
    salt: i64,
    session_id: i64,
    message_id: i64,
    sequence_number: i32,
    body: &[u8],
    rng: &mut R,
) -> Result<Vec<u8>, SessionError> {
    if body.len() > MAX_BODY_SIZE {
        return Err(SessionError::MessageTooLarge);
    }
    let mut plaintext = Vec::with_capacity(32 + body.len() + 27);
    plaintext.extend_from_slice(&salt.to_le_bytes());
    plaintext.extend_from_slice(&session_id.to_le_bytes());
    plaintext.extend_from_slice(&message_id.to_le_bytes());
    plaintext.extend_from_slice(&sequence_number.to_le_bytes());
    plaintext.extend_from_slice(&(body.len() as u32).to_le_bytes());
    plaintext.extend_from_slice(body);
    let mut padding = [0u8; 27];
    let padding_len = 12 + ((16 - ((plaintext.len() + 12) & 15)) & 15);
    rng.fill_bytes(&mut padding[..padding_len]);
    plaintext.extend_from_slice(&padding[..padding_len]);
    Ok(plaintext)
}

fn decode_plaintext(plaintext: &[u8]) -> Result<(i64, i64, i64, i32, Vec<u8>), SessionError> {
    if plaintext.len() < 32 + 12 {
        return Err(SessionError::InvalidPacket);
    }
    let salt = i64::from_le_bytes(plaintext[..8].try_into().unwrap());
    let session_id = i64::from_le_bytes(plaintext[8..16].try_into().unwrap());
    let message_id = i64::from_le_bytes(plaintext[16..24].try_into().unwrap());
    let sequence_number = i32::from_le_bytes(plaintext[24..28].try_into().unwrap());
    let length = u32::from_le_bytes(plaintext[28..32].try_into().unwrap()) as usize;
    let end = 32usize.checked_add(length).ok_or(SessionError::InvalidPacket)?;
    if end > plaintext.len() {
        return Err(SessionError::InvalidPacket);
    }
    let padding = plaintext.len() - end;
    if !(12..=1024).contains(&padding) {
        return Err(SessionError::InvalidPadding);
    }
    Ok((salt, session_id, message_id, sequence_number, plaintext[32..end].to_vec()))
}

fn encrypt_plaintext(auth_key: &[u8; 256], auth_key_id: &[u8; 8], plaintext: &[u8], direction: Direction) -> Result<Vec<u8>, SessionError> {
    let (message_key, ciphertext) = crypto::encrypt_v2(auth_key, plaintext, direction)?;
    let mut packet = Vec::with_capacity(24 + ciphertext.len());
    packet.extend_from_slice(auth_key_id);
    packet.extend_from_slice(&message_key);
    packet.extend_from_slice(&ciphertext);
    Ok(packet)
}

pub fn messages_ack(message_ids: &[i64]) -> Result<Vec<u8>, SessionError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(MSGS_ACK);
    writer.write_vector_header(message_ids.len())?;
    for message_id in message_ids {
        writer.write_i64(*message_id);
    }
    Ok(writer.into_inner())
}

pub fn ping(ping_id: i64) -> Vec<u8> {
    let mut writer = TlWriter::new();
    writer.write_constructor(PING);
    writer.write_i64(ping_id);
    writer.into_inner()
}

pub fn parse_pong(body: &[u8]) -> Result<(i64, i64), SessionError> {
    let mut reader = TlReader::new(body);
    reader.expect_constructor(PONG)?;
    let message_id = reader.read_i64()?;
    let ping_id = reader.read_i64()?;
    reader.finish()?;
    Ok((message_id, ping_id))
}

pub fn parse_bad_message(body: &[u8]) -> Result<BadMessage, SessionError> {
    let mut reader = TlReader::new(body);
    let constructor = reader.read_constructor()?;
    let message_id = reader.read_i64()?;
    let sequence_number = reader.read_i32()?;
    let error_code = reader.read_i32()?;
    let result = match constructor {
        BAD_MSG_NOTIFICATION => BadMessage::Notification { message_id, sequence_number, error_code },
        BAD_SERVER_SALT => BadMessage::ServerSalt {
            message_id,
            sequence_number,
            error_code,
            new_salt: reader.read_i64()?,
        },
        _ => return Err(SessionError::UnexpectedConstructor),
    };
    reader.finish()?;
    Ok(result)
}

pub fn parse_new_session_created(body: &[u8]) -> Result<(i64, i64, i64), SessionError> {
    let mut reader = TlReader::new(body);
    reader.expect_constructor(NEW_SESSION_CREATED)?;
    let first_message_id = reader.read_i64()?;
    let unique_id = reader.read_i64()?;
    let server_salt = reader.read_i64()?;
    reader.finish()?;
    Ok((first_message_id, unique_id, server_salt))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerMessage<'a> {
    pub message_id: i64,
    pub sequence_number: i32,
    pub body: &'a [u8],
}

pub fn decode_container(body: &[u8], maximum_messages: usize) -> Result<Vec<ContainerMessage<'_>>, SessionError> {
    let mut reader = TlReader::new(body);
    reader.expect_constructor(MSG_CONTAINER)?;
    let count = reader.read_i32()?;
    if count < 0 || count as usize > maximum_messages.min(1024) {
        return Err(SessionError::Tl(TlError::VectorTooLong));
    }
    let count = count as usize;
    let mut messages = Vec::with_capacity(count);
    for _ in 0..count {
        let message_id = reader.read_i64()?;
        let sequence_number = reader.read_i32()?;
        let length = reader.read_i32()?;
        if length < 0 {
            return Err(SessionError::InvalidPacket);
        }
        let body = reader.read_raw(length as usize)?;
        if body.len() >= 4 && u32::from_le_bytes(body[..4].try_into().unwrap()) == MSG_CONTAINER {
            return Err(SessionError::InvalidPacket);
        }
        messages.push(ContainerMessage { message_id, sequence_number, body });
    }
    reader.finish()?;
    Ok(messages)
}

#[cfg(test)]
mod tests;
