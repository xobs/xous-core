use super::*;
use crate::crypto;

struct TestRng(u64);
impl RngCore for TestRng {
    fn next_u32(&mut self) -> u32 { self.next_u64() as u32 }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        self.0
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        for chunk in dest.chunks_mut(8) {
            let bytes = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}
impl CryptoRng for TestRng {}

fn authorization() -> AuthorizationKey {
    AuthorizationKey {
        key: core::array::from_fn(|index| index as u8),
        id: [0x55; 8],
        aux_hash: [0; 8],
        server_salt: 0x1122_3344_5566_7788,
        server_time: 100,
    }
}

fn server_packet(
    session: &EncryptedSession,
    salt: i64,
    message_id: i64,
    sequence_number: i32,
    body: &[u8],
    rng: &mut TestRng,
) -> Vec<u8> {
    let plaintext = encode_plaintext(salt, session.session_id, message_id, sequence_number, body, rng).unwrap();
    encrypt_plaintext(&session.auth_key, &session.auth_key_id, &plaintext, Direction::ServerToClient).unwrap()
}

#[test]
fn gotd_encrypted_packet_vector() {
    let mut authorization = authorization();
    authorization.id = [0x32, 0xd1, 0x58, 0x6e, 0xa4, 0x57, 0xdf, 0xc8];
    let mut session = EncryptedSession::new(&authorization, 0x1234);
    let packet = hex::decode("32d1586ea457dfc841a8c6949d2fbc08ef906a924a3ab52ac822aacf3dddeaf30d411e077cc2bd635bf9a9f3c19d71dafe7cd853fb9addcd17da808fb28d997c59c85f167bfb4c10").unwrap();
    let message = session.decrypt(&packet, 100_000).unwrap();
    assert_eq!(message.message_id, (100i64 << 32) + 1);
    assert_eq!(message.sequence_number, 1);
    assert_eq!(message.body, b"body");
}

#[test]
fn outgoing_ids_sequences_and_header() {
    let authorization = authorization();
    let mut session = EncryptedSession::new(&authorization, 0x1234);
    let mut rng = TestRng(7);
    let first = session.encrypt_rpc(&[1, 2, 3, 4], 100_000, &mut rng).unwrap();
    assert_eq!(first.message_id, (100i64 << 32) + 4);
    assert_ne!(first.message_id as u32, 0);
    assert_eq!(first.message_id & 3, 0);
    assert_eq!(first.sequence_number, 1);
    let plaintext = crypto::decrypt_v2(
        &session.auth_key,
        &first.packet[8..24].try_into().unwrap(),
        &first.packet[24..],
        Direction::ClientToServer,
    )
    .unwrap();
    let (salt, session_id, message_id, sequence, body) = decode_plaintext(&plaintext).unwrap();
    assert_eq!(salt, authorization.server_salt);
    assert_eq!(session_id, 0x1234);
    assert_eq!(message_id, first.message_id);
    assert_eq!(sequence, 1);
    assert_eq!(body, [1, 2, 3, 4]);

    let control = session.encrypt_control(&messages_ack(&[first.message_id]).unwrap(), 100_000, &mut rng).unwrap();
    assert_eq!(control.sequence_number, 2);
    assert_eq!(control.message_id, first.message_id + 4);
    let second = session.encrypt_rpc(&[5, 6, 7, 8], 100_000, &mut rng).unwrap();
    assert_eq!(second.sequence_number, 3);
}

#[test]
fn incoming_round_trip_replay_and_validation() {
    let authorization = authorization();
    let mut session = EncryptedSession::new(&authorization, 0x1234);
    let mut rng = TestRng(9);
    let message_id = (100i64 << 32) + 1;
    let packet = server_packet(&session, 0x777, message_id, 1, b"rpc body", &mut rng);
    let message = session.decrypt(&packet, 100_000).unwrap();
    assert_eq!(message.message_id, message_id);
    assert_eq!(message.body, b"rpc body");
    assert!(message.content_related);
    assert_eq!(session.server_salt(), 0x777);
    assert_eq!(session.decrypt(&packet, 100_000), Err(SessionError::DuplicateMessage));

    let wrong_session = server_packet(
        &EncryptedSession::new(&authorization, 0x9999),
        0x777,
        message_id + 4,
        0,
        b"bad",
        &mut rng,
    );
    // Construct a packet with another session id while retaining valid crypto.
    assert_eq!(session.decrypt(&wrong_session, 100_000), Err(SessionError::WrongSession));
    let mut wrong_key = packet.clone();
    wrong_key[0] ^= 1;
    assert_eq!(session.decrypt(&wrong_key, 100_000), Err(SessionError::WrongAuthKey));
    let mut damaged = server_packet(&session, 0x777, message_id + 8, 0, b"body", &mut rng);
    damaged[30] ^= 1;
    assert!(session.decrypt(&damaged, 100_000).is_err());
    let stale = server_packet(&session, 0x777, message_id + 12, 1, b"old", &mut rng);
    assert_eq!(session.decrypt(&stale, 500_000), Err(SessionError::StaleMessage));
    let even = server_packet(&session, 0x777, (message_id + 1) & !3, 1, b"bad", &mut rng);
    assert_eq!(session.decrypt(&even, 100_000), Err(SessionError::InvalidPacket));
}

#[test]
fn acknowledgements_and_control_messages() {
    let ack = messages_ack(&[1, 2]).unwrap();
    let mut reader = TlReader::new(&ack);
    reader.expect_constructor(MSGS_ACK).unwrap();
    assert_eq!(reader.read_vector_header(2).unwrap(), 2);
    assert_eq!(reader.read_i64().unwrap(), 1);
    assert_eq!(reader.read_i64().unwrap(), 2);
    reader.finish().unwrap();

    let ping_body = ping(0x55);
    let mut pong = TlWriter::new();
    pong.write_constructor(PONG);
    pong.write_i64(0x100);
    pong.write_i64(0x55);
    assert_eq!(parse_pong(pong.as_slice()).unwrap(), (0x100, 0x55));
    let mut reader = TlReader::new(&ping_body);
    reader.expect_constructor(PING).unwrap();
    assert_eq!(reader.read_i64().unwrap(), 0x55);

    let mut bad = TlWriter::new();
    bad.write_constructor(BAD_SERVER_SALT);
    bad.write_i64(0x100);
    bad.write_i32(2);
    bad.write_i32(48);
    bad.write_i64(0x999);
    let parsed = parse_bad_message(bad.as_slice()).unwrap();
    let mut session = EncryptedSession::new(&authorization(), 1);
    session.apply_bad_message(parsed);
    assert_eq!(session.server_salt(), 0x999);

    let mut created = TlWriter::new();
    created.write_constructor(NEW_SESSION_CREATED);
    created.write_i64(1);
    created.write_i64(2);
    created.write_i64(3);
    assert_eq!(parse_new_session_created(created.as_slice()).unwrap(), (1, 2, 3));
}

#[test]
fn container_decoding_and_bounds() {
    let mut writer = TlWriter::new();
    writer.write_constructor(MSG_CONTAINER);
    writer.write_i32(2);
    writer.write_i64(10);
    writer.write_i32(0);
    writer.write_i32(4);
    writer.write_raw(&[1, 2, 3, 4]);
    writer.write_i64(20);
    writer.write_i32(1);
    writer.write_i32(0);
    let messages = decode_container(writer.as_slice(), 2).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].message_id, 10);
    assert_eq!(messages[0].body, &[1, 2, 3, 4]);
    assert_eq!(messages[1].sequence_number, 1);
    assert_eq!(messages[1].body, &[]);
    assert_eq!(decode_container(writer.as_slice(), 1), Err(SessionError::Tl(TlError::VectorTooLong)));
}
