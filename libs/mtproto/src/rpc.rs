use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::{vec, vec::Vec};
use rand_core::{CryptoRng, RngCore};

use crate::session::{
    self, BadMessage, EncryptedSession, OutgoingPacket, SessionError, BAD_MSG_NOTIFICATION,
    BAD_SERVER_SALT, MSGS_ACK, NEW_SESSION_CREATED, PING, PONG,
};
use crate::tl::{TlError, TlReader, TlWriter};

pub const RPC_RESULT: u32 = 0xf35c_6d01;
pub const RPC_ERROR: u32 = 0x2144_ca19;
pub const GZIP_PACKED: u32 = 0x3072_cfa1;
pub const DEFAULT_GZIP_LIMIT: usize = 16 * 1024 * 1024;
const MAX_PENDING: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcError {
    Tl(TlError),
    Session(SessionError),
    InvalidGzip,
    GzipTooLarge,
    UnexpectedConstructor,
    TooManyPending,
    UnknownRequest,
    RetryLimit,
}

impl From<TlError> for RpcError { fn from(value: TlError) -> Self { Self::Tl(value) } }
impl From<SessionError> for RpcError { fn from(value: SessionError) -> Self { Self::Session(value) } }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcResult {
    Body(Vec<u8>),
    Error { code: i32, message: String },
}

impl RpcResult {
    pub fn phone_migration(&self) -> Option<u8> {
        match self {
            Self::Error { code: 303, message } => message.strip_prefix("PHONE_MIGRATE_")?.parse().ok(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcEvent {
    Response { request_message_id: i64, result: RpcResult },
    Ack(Vec<i64>),
    BadMessage(BadMessage),
    Ping(i64),
    Pong { message_id: i64, ping_id: i64 },
    NewSession { first_message_id: i64, unique_id: i64, server_salt: i64 },
    Body(Vec<u8>),
}

#[derive(Debug, Clone)]
struct PendingRequest {
    body: Vec<u8>,
    packet: OutgoingPacket,
    attempts: u32,
    acknowledged: bool,
}

#[derive(Debug, Clone)]
pub struct RpcClient {
    pending: BTreeMap<i64, PendingRequest>,
    maximum_attempts: u32,
}

impl Default for RpcClient {
    fn default() -> Self { Self::new(3) }
}

impl RpcClient {
    pub fn new(maximum_attempts: u32) -> Self {
        Self { pending: BTreeMap::new(), maximum_attempts }
    }

    pub fn pending_count(&self) -> usize { self.pending.len() }
    pub fn invalidate_before(&mut self, first_message_id: i64) {
        self.pending.retain(|message_id, _| *message_id >= first_message_id);
    }
    pub fn contains(&self, message_id: i64) -> bool { self.pending.contains_key(&message_id) }
    pub fn is_acknowledged(&self, message_id: i64) -> bool {
        self.pending.get(&message_id).is_some_and(|pending| pending.acknowledged)
    }

    pub fn send<R: RngCore + CryptoRng>(
        &mut self,
        session: &mut EncryptedSession,
        body: &[u8],
        unix_time_ms: i64,
        rng: &mut R,
    ) -> Result<OutgoingPacket, RpcError> {
        if self.pending.len() >= MAX_PENDING {
            return Err(RpcError::TooManyPending);
        }
        let packet = session.encrypt_rpc(body, unix_time_ms, rng)?;
        self.pending.insert(
            packet.message_id,
            PendingRequest { body: body.to_vec(), packet: packet.clone(), attempts: 1, acknowledged: false },
        );
        Ok(packet)
    }

    /// Re-send the identical packet for a transport timeout before any
    /// protocol error. MTProto requires the original msg_id and seq_no here.
    pub fn retransmit(&self, message_id: i64) -> Result<OutgoingPacket, RpcError> {
        self.pending
            .get(&message_id)
            .map(|pending| pending.packet.clone())
            .ok_or(RpcError::UnknownRequest)
    }

    /// Retry after a protocol error such as bad msg_id or bad salt. This path
    /// deliberately allocates a fresh msg_id and sequence number.
    pub fn retry<R: RngCore + CryptoRng>(
        &mut self,
        message_id: i64,
        session: &mut EncryptedSession,
        unix_time_ms: i64,
        rng: &mut R,
    ) -> Result<OutgoingPacket, RpcError> {
        let pending = self.pending.remove(&message_id).ok_or(RpcError::UnknownRequest)?;
        if pending.attempts >= self.maximum_attempts {
            self.pending.insert(message_id, pending);
            return Err(RpcError::RetryLimit);
        }
        let packet = session.encrypt_rpc(&pending.body, unix_time_ms, rng)?;
        self.pending.insert(
            packet.message_id,
            PendingRequest {
                body: pending.body,
                packet: packet.clone(),
                attempts: pending.attempts + 1,
                acknowledged: pending.acknowledged,
            },
        );
        Ok(packet)
    }

    pub fn receive(&mut self, session: &mut EncryptedSession, body: &[u8]) -> Result<Vec<RpcEvent>, RpcError> {
        let events = dispatch(session, body, DEFAULT_GZIP_LIMIT)?;
        for event in &events {
            match event {
                RpcEvent::Response { request_message_id, .. } => {
                    self.pending.remove(request_message_id);
                }
                RpcEvent::Ack(ids) => {
                    for id in ids {
                        if let Some(pending) = self.pending.get_mut(id) {
                            pending.acknowledged = true;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(events)
    }
}

pub fn dispatch(session: &mut EncryptedSession, body: &[u8], gzip_limit: usize) -> Result<Vec<RpcEvent>, RpcError> {
    dispatch_inner(session, body, gzip_limit, 0)
}

fn dispatch_inner(session: &mut EncryptedSession, body: &[u8], gzip_limit: usize, depth: usize) -> Result<Vec<RpcEvent>, RpcError> {
    if depth > 4 || body.len() < 4 {
        return Err(RpcError::UnexpectedConstructor);
    }
    let constructor = u32::from_le_bytes(body[..4].try_into().unwrap());
    match constructor {
        RPC_RESULT => {
            let mut reader = TlReader::new(body);
            reader.expect_constructor(RPC_RESULT)?;
            let request_message_id = reader.read_i64()?;
            let result_body = reader.read_raw(reader.remaining())?;
            let result = if result_body.len() >= 4
                && u32::from_le_bytes(result_body[..4].try_into().unwrap()) == GZIP_PACKED
            {
                let unpacked = decode_gzip_packed(result_body, gzip_limit)?;
                parse_rpc_result_body(&unpacked)?
            } else {
                parse_rpc_result_body(result_body)?
            };
            Ok(vec![RpcEvent::Response { request_message_id, result }])
        }
        session::MSG_CONTAINER => {
            let messages = session::decode_container(body, 1024)?;
            let mut events = Vec::new();
            for message in messages {
                events.extend(dispatch_inner(session, message.body, gzip_limit, depth + 1)?);
            }
            Ok(events)
        }
        MSGS_ACK => {
            let mut reader = TlReader::new(body);
            reader.expect_constructor(MSGS_ACK)?;
            let count = reader.read_vector_header(4096)?;
            let mut ids = Vec::with_capacity(count);
            for _ in 0..count {
                ids.push(reader.read_i64()?);
            }
            reader.finish()?;
            Ok(vec![RpcEvent::Ack(ids)])
        }
        BAD_MSG_NOTIFICATION | BAD_SERVER_SALT => {
            let bad = session::parse_bad_message(body)?;
            session.apply_bad_message(bad);
            Ok(vec![RpcEvent::BadMessage(bad)])
        }
        NEW_SESSION_CREATED => {
            let (first_message_id, unique_id, server_salt) = session::parse_new_session_created(body)?;
            session.set_server_salt(server_salt);
            Ok(vec![RpcEvent::NewSession { first_message_id, unique_id, server_salt }])
        }
        PING => {
            let mut reader = TlReader::new(body);
            reader.expect_constructor(PING)?;
            let ping_id = reader.read_i64()?;
            reader.finish()?;
            Ok(vec![RpcEvent::Ping(ping_id)])
        }
        PONG => {
            let (message_id, ping_id) = session::parse_pong(body)?;
            Ok(vec![RpcEvent::Pong { message_id, ping_id }])
        }
        GZIP_PACKED => {
            let unpacked = decode_gzip_packed(body, gzip_limit)?;
            dispatch_inner(session, &unpacked, gzip_limit, depth + 1)
        }
        _ => Ok(vec![RpcEvent::Body(body.to_vec())]),
    }
}

fn parse_rpc_result_body(body: &[u8]) -> Result<RpcResult, RpcError> {
    if body.len() >= 4 && u32::from_le_bytes(body[..4].try_into().unwrap()) == RPC_ERROR {
        let mut reader = TlReader::new(body);
        reader.expect_constructor(RPC_ERROR)?;
        let code = reader.read_i32()?;
        let message = reader.read_string()?.into();
        reader.finish()?;
        Ok(RpcResult::Error { code, message })
    } else {
        Ok(RpcResult::Body(body.to_vec()))
    }
}

pub fn encode_pong(message_id: i64, ping_id: i64) -> Vec<u8> {
    let mut writer = TlWriter::new();
    writer.write_constructor(PONG);
    writer.write_i64(message_id);
    writer.write_i64(ping_id);
    writer.into_inner()
}

pub fn decode_gzip_packed(body: &[u8], maximum_output: usize) -> Result<Vec<u8>, RpcError> {
    let mut reader = TlReader::new(body);
    reader.expect_constructor(GZIP_PACKED)?;
    let packed = reader.read_bytes()?;
    reader.finish()?;
    decode_gzip(packed, maximum_output)
}

pub fn decode_gzip(input: &[u8], maximum_output: usize) -> Result<Vec<u8>, RpcError> {
    if input.len() < 18 || input[..3] != [0x1f, 0x8b, 8] {
        return Err(RpcError::InvalidGzip);
    }
    let flags = input[3];
    if flags & 0xe0 != 0 {
        return Err(RpcError::InvalidGzip);
    }
    let mut position = 10usize;
    if flags & 4 != 0 {
        if input.len() < position + 2 {
            return Err(RpcError::InvalidGzip);
        }
        let length = u16::from_le_bytes(input[position..position + 2].try_into().unwrap()) as usize;
        position = position.checked_add(2 + length).ok_or(RpcError::InvalidGzip)?;
    }
    for flag in [8u8, 16u8] {
        if flags & flag != 0 {
            let tail = input.get(position..).ok_or(RpcError::InvalidGzip)?;
            let length = tail.iter().position(|byte| *byte == 0).ok_or(RpcError::InvalidGzip)?;
            position += length + 1;
        }
    }
    if flags & 2 != 0 {
        position += 2;
    }
    if position > input.len() - 8 {
        return Err(RpcError::InvalidGzip);
    }
    let trailer = &input[input.len() - 8..];
    let expected_crc = u32::from_le_bytes(trailer[..4].try_into().unwrap());
    let expected_size = u32::from_le_bytes(trailer[4..].try_into().unwrap());
    let output = miniz_oxide::inflate::decompress_to_vec_with_limit(&input[position..input.len() - 8], maximum_output)
        .map_err(|error| {
            if error.status == miniz_oxide::inflate::TINFLStatus::HasMoreOutput {
                RpcError::GzipTooLarge
            } else {
                RpcError::InvalidGzip
            }
        })?;
    if output.len() as u32 != expected_size || crc32(&output) != expected_crc {
        return Err(RpcError::InvalidGzip);
    }
    Ok(output)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

#[cfg(test)]
mod tests;
