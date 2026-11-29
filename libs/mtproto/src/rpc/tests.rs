use super::*;
use crate::auth::AuthorizationKey;
use crate::tl::TlWriter;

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

fn session() -> EncryptedSession {
    EncryptedSession::new(
        &AuthorizationKey {
            key: core::array::from_fn(|index| index as u8),
            id: [0x55; 8],
            aux_hash: [0; 8],
            server_salt: 1,
            server_time: 100,
        },
        0x1234,
    )
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut output = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    output.extend_from_slice(&miniz_oxide::deflate::compress_to_vec(data, 6));
    output.extend_from_slice(&crc32(data).to_le_bytes());
    output.extend_from_slice(&(data.len() as u32).to_le_bytes());
    output
}

fn rpc_result(request_id: i64, result: &[u8]) -> Vec<u8> {
    let mut writer = TlWriter::new();
    writer.write_constructor(RPC_RESULT);
    writer.write_i64(request_id);
    writer.write_raw(result);
    writer.into_inner()
}

#[test]
fn phone_migration_requires_a_303_redirect() {
    assert_eq!(RpcResult::Error { code: 303, message: "PHONE_MIGRATE_5".into() }.phone_migration(), Some(5));
    assert_eq!(RpcResult::Error { code: 400, message: "PHONE_MIGRATE_5".into() }.phone_migration(), None);
    assert_eq!(RpcResult::Error { code: 303, message: "USER_MIGRATE_5".into() }.phone_migration(), None);
    assert_eq!(RpcResult::Body(vec![]).phone_migration(), None);
}

#[test]
fn bounded_gzip_and_corruption() {
    let data = vec![0x5a; 4096];
    let packed = gzip(&data);
    assert_eq!(decode_gzip(&packed, 4096).unwrap(), data);
    assert_eq!(decode_gzip(&packed, 32), Err(RpcError::GzipTooLarge));
    let mut corrupt = packed;
    let last = corrupt.len() - 5;
    corrupt[last] ^= 1;
    assert_eq!(decode_gzip(&corrupt, 4096), Err(RpcError::InvalidGzip));
}

#[test]
fn correlation_ack_and_final_response() {
    let mut session = session();
    let mut client = RpcClient::default();
    let mut rng = TestRng(7);
    let request = client.send(&mut session, &[1, 2, 3, 4], 100_000, &mut rng).unwrap();
    assert_eq!(client.pending_count(), 1);

    let ack = session::messages_ack(&[request.message_id]).unwrap();
    let events = client.receive(&mut session, &ack).unwrap();
    assert_eq!(events, vec![RpcEvent::Ack(vec![request.message_id])]);
    assert!(client.contains(request.message_id));
    assert!(client.is_acknowledged(request.message_id));

    let response = rpc_result(request.message_id, &[4, 0, 0, 0]);
    let events = client.receive(&mut session, &response).unwrap();
    assert_eq!(events, vec![RpcEvent::Response {
        request_message_id: request.message_id,
        result: RpcResult::Body(vec![4, 0, 0, 0]),
    }]);
    assert_eq!(client.pending_count(), 0);
}

#[test]
fn gzip_rpc_error_and_bad_salt() {
    let mut session = session();
    let mut client = RpcClient::default();
    let mut rng = TestRng(1);
    let request = client.send(&mut session, &[1, 2, 3, 4], 100_000, &mut rng).unwrap();
    let mut error = TlWriter::new();
    error.write_constructor(RPC_ERROR);
    error.write_i32(400);
    error.write_string("BAD_REQUEST").unwrap();
    let mut packed = TlWriter::new();
    packed.write_constructor(GZIP_PACKED);
    packed.write_bytes(&gzip(error.as_slice())).unwrap();
    let events = client.receive(&mut session, &rpc_result(request.message_id, packed.as_slice())).unwrap();
    assert_eq!(events, vec![RpcEvent::Response {
        request_message_id: request.message_id,
        result: RpcResult::Error { code: 400, message: "BAD_REQUEST".into() },
    }]);

    let mut bad = TlWriter::new();
    bad.write_constructor(BAD_SERVER_SALT);
    bad.write_i64(request.message_id);
    bad.write_i32(1);
    bad.write_i32(48);
    bad.write_i64(0x777);
    let events = client.receive(&mut session, bad.as_slice()).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(session.server_salt(), 0x777);
}

#[test]
fn retry_reuses_body_with_new_ids_and_attempt_limit() {
    let mut session = session();
    let mut client = RpcClient::new(2);
    let mut rng = TestRng(3);
    let body = [1, 2, 3, 4];
    let first = client.send(&mut session, &body, 100_000, &mut rng).unwrap();
    assert_eq!(client.retransmit(first.message_id).unwrap().packet, first.packet);
    let second = client.retry(first.message_id, &mut session, 100_001, &mut rng).unwrap();
    assert_ne!(first.message_id, second.message_id);
    assert!(!client.contains(first.message_id));
    assert!(client.contains(second.message_id));
    assert_eq!(client.retry(second.message_id, &mut session, 100_002, &mut rng), Err(RpcError::RetryLimit));
}

#[test]
fn container_dispatch_preserves_correlation() {
    let mut session = session();
    let mut client = RpcClient::default();
    let mut rng = TestRng(8);
    let request = client.send(&mut session, &[1, 2, 3, 4], 100_000, &mut rng).unwrap();
    let response = rpc_result(request.message_id, &[4, 0, 0, 0]);
    let mut container = TlWriter::new();
    container.write_constructor(session::MSG_CONTAINER);
    container.write_i32(1);
    container.write_i64((100i64 << 32) + 1);
    container.write_i32(1);
    container.write_i32(response.len() as i32);
    container.write_raw(&response);
    let events = client.receive(&mut session, container.as_slice()).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(client.pending_count(), 0);
}
