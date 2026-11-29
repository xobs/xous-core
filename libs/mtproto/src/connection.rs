use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use rand_core::{CryptoRng, RngCore};

use crate::auth::{AuthorizationHandshake, AuthorizationKey};
use crate::plaintext;
use crate::rpc::{self, RpcClient, RpcEvent};
use crate::rsa::RsaPublicKey;
use crate::session::{EncryptedSession, IncomingMessage, OutgoingPacket};
use crate::telegram::DcSeed;
use crate::transport::{self, IntermediateTransport};

fn invalid_data(error: impl std::fmt::Debug) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("MTProto: {error:?}"))
}

#[derive(Debug, Clone)]
struct PlaintextIds {
    last: i64,
}

impl PlaintextIds {
    fn next(&mut self, unix_time_ms: i64) -> i64 {
        let millis = unix_time_ms.max(0) as u64;
        let seconds = millis / 1000;
        let fraction = (((millis % 1000) << 32) / 1000) & !3;
        let mut next = (seconds << 32) | fraction;
        if next as u32 == 0 {
            next += 4;
        }
        if self.last > 0 && next <= self.last as u64 {
            next = self.last as u64 + 4;
        }
        self.last = next as i64;
        self.last
    }
}

pub fn authorize_stream<S: Read + Write, R: RngCore + CryptoRng>(
    stream: &mut S,
    keys: &[RsaPublicKey],
    unix_time_ms: i64,
    rng: &mut R,
) -> io::Result<AuthorizationKey> {
    let mut transport = IntermediateTransport::default();
    let (mut handshake, mut body) = AuthorizationHandshake::start(rng);
    let mut ids = PlaintextIds { last: 0 };
    for _round in 0..4 {
        #[cfg(feature = "trace")]
        log::info!("mtproto: authorization round {} write", _round);
        let envelope = plaintext::encode(ids.next(unix_time_ms), &body).map_err(invalid_data)?;
        transport::io::write_packet(&mut transport, stream, &envelope)?;
        #[cfg(feature = "trace")]
        log::info!("mtproto: authorization round {} waiting for response", _round);
        let response = transport::io::read_packet(&mut transport, stream)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "Telegram closed authorization"))?;
        let response = plaintext::decode(&response).map_err(invalid_data)?;
        #[cfg(feature = "trace")]
        let started = std::time::Instant::now();
        let step = handshake.step(response.body, keys, rng).map_err(invalid_data)?;
        #[cfg(feature = "trace")]
        log::info!("mtproto: authorization round {} computation {:?}", _round, started.elapsed());
        match step {
            crate::auth::HandshakeStep::Send(next) => body = next,
            crate::auth::HandshakeStep::Complete(key) => return Ok(key),
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "MTProto authorization exceeded response limit"))
}

pub struct Connection<S: Read + Write> {
    stream: S,
    transport: IntermediateTransport,
    session: EncryptedSession,
    rpc: RpcClient,
}

impl<S: Read + Write> Connection<S> {
    pub fn from_stream(stream: S, authorization: &AuthorizationKey, session_id: i64) -> Self {
        Self {
            stream,
            transport: IntermediateTransport::default(),
            session: EncryptedSession::new(authorization, session_id),
            rpc: RpcClient::default(),
        }
    }

    pub fn from_handshaken_stream(stream: S, authorization: &AuthorizationKey, session_id: i64) -> Self {
        let mut connection = Self::from_stream(stream, authorization, session_id);
        connection.transport = IntermediateTransport::resumed(transport::DEFAULT_MAX_PACKET);
        connection
    }

    pub fn session(&self) -> &EncryptedSession { &self.session }
    pub fn session_mut(&mut self) -> &mut EncryptedSession { &mut self.session }
    pub fn rpc(&self) -> &RpcClient { &self.rpc }
    pub fn rpc_mut(&mut self) -> &mut RpcClient { &mut self.rpc }

    pub fn invoke<R: RngCore + CryptoRng>(&mut self, body: &[u8], unix_time_ms: i64, rng: &mut R) -> io::Result<i64> {
        let packet = self.rpc.send(&mut self.session, body, unix_time_ms, rng).map_err(invalid_data)?;
        self.write_packet(&packet)?;
        Ok(packet.message_id)
    }

    pub fn retransmit(&mut self, message_id: i64) -> io::Result<()> {
        let packet = self.rpc.retransmit(message_id).map_err(invalid_data)?;
        self.write_packet(&packet)
    }

    pub fn poll<R: RngCore + CryptoRng>(&mut self, unix_time_ms: i64, rng: &mut R) -> io::Result<Option<(IncomingMessage, Vec<RpcEvent>)>> {
        let Some(packet) = transport::io::read_packet(&mut self.transport, &mut self.stream)? else {
            return Ok(None);
        };
        let incoming = self.session.decrypt(&packet, unix_time_ms).map_err(invalid_data)?;
        let events = self.rpc.receive(&mut self.session, &incoming.body).map_err(invalid_data)?;

        if incoming.content_related {
            let ack = crate::session::messages_ack(&[incoming.message_id]).map_err(invalid_data)?;
            self.send_control(&ack, unix_time_ms, rng)?;
        }
        for event in &events {
            match event {
                RpcEvent::Ping(ping_id) => {
                    let pong = rpc::encode_pong(incoming.message_id, *ping_id);
                    self.send_control(&pong, unix_time_ms, rng)?;
                }
                RpcEvent::NewSession { first_message_id, .. } => {
                    self.rpc.invalidate_before(*first_message_id);
                }
                RpcEvent::BadMessage(bad) => {
                    let (message_id, code) = match bad {
                        crate::session::BadMessage::Notification { message_id, error_code, .. }
                        | crate::session::BadMessage::ServerSalt { message_id, error_code, .. } => (*message_id, *error_code),
                    };
                    if matches!(code, 16 | 17 | 20 | 48) && self.rpc.contains(message_id) {
                        let packet = self.rpc.retry(message_id, &mut self.session, unix_time_ms, rng).map_err(invalid_data)?;
                        self.write_packet(&packet)?;
                    }
                }
                _ => {}
            }
        }
        Ok(Some((incoming, events)))
    }

    fn send_control<R: RngCore + CryptoRng>(&mut self, body: &[u8], unix_time_ms: i64, rng: &mut R) -> io::Result<()> {
        let packet = self.session.encrypt_control(body, unix_time_ms, rng).map_err(invalid_data)?;
        self.write_packet(&packet)
    }

    fn write_packet(&mut self, packet: &OutgoingPacket) -> io::Result<()> {
        transport::io::write_packet(&mut self.transport, &mut self.stream, &packet.packet)
    }
}

impl Connection<TcpStream> {
    pub fn set_timeout(&self, timeout: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(timeout))?;
        self.stream.set_write_timeout(Some(timeout))
    }

    pub fn connect<R: RngCore + CryptoRng>(
        seed: DcSeed,
        keys: &[RsaPublicKey],
        timeout: Duration,
        unix_time_ms: i64,
        rng: &mut R,
    ) -> io::Result<(Self, AuthorizationKey)> {
        let address = SocketAddr::from((seed.ipv4, seed.port));
        #[cfg(not(target_os = "xous"))]
        let mut stream = TcpStream::connect_timeout(&address, timeout)?;
        #[cfg(target_os = "xous")]
        let mut stream = TcpStream::connect(address)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.set_nodelay(true).ok();
        let authorization = authorize_stream(&mut stream, keys, unix_time_ms, rng)?;
        let session_id = rng.next_u64() as i64;
        Ok((Self::from_handshaken_stream(stream, &authorization, session_id), authorization))
    }

    pub fn reconnect<R: RngCore + CryptoRng>(
        seed: DcSeed,
        authorization: &AuthorizationKey,
        timeout: Duration,
        rng: &mut R,
    ) -> io::Result<Self> {
        let address = SocketAddr::from((seed.ipv4, seed.port));
        #[cfg(not(target_os = "xous"))]
        let stream = TcpStream::connect_timeout(&address, timeout)?;
        #[cfg(target_os = "xous")]
        let stream = TcpStream::connect(address)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.set_nodelay(true).ok();
        Ok(Self::from_stream(stream, authorization, rng.next_u64() as i64))
    }
}

#[cfg(test)]
mod tests;
