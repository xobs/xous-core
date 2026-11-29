use super::*;
use std::io::Cursor;
use crate::crypto::{self, Direction};
use crate::rpc::{RPC_RESULT, RpcResult};
use crate::session::encode_plaintext;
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

struct ScriptedStream {
    read: Cursor<Vec<u8>>,
    written: Vec<u8>,
}
impl Read for ScriptedStream {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> { self.read.read(output) }
}
impl Write for ScriptedStream {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        self.written.extend_from_slice(input);
        Ok(input.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

fn authorization() -> AuthorizationKey {
    AuthorizationKey {
        key: core::array::from_fn(|index| index as u8),
        id: [0x55; 8],
        aux_hash: [0; 8],
        server_salt: 1,
        server_time: 100,
    }
}

#[test]
fn invoke_poll_response_and_content_ack() {
    let authorization = authorization();
    let stream = ScriptedStream { read: Cursor::new(Vec::new()), written: Vec::new() };
    let mut connection = Connection::from_stream(stream, &authorization, 0x1234);
    let mut rng = TestRng(7);
    let request_id = connection.invoke(&[1, 2, 3, 4], 100_000, &mut rng).unwrap();
    assert_eq!(connection.rpc().pending_count(), 1);
    assert_eq!(&connection.stream.written[..4], &[0xee; 4]);

    let mut result = TlWriter::new();
    result.write_constructor(RPC_RESULT);
    result.write_i64(request_id);
    result.write_raw(&[4, 0, 0, 0]);
    let plaintext = encode_plaintext(
        1,
        0x1234,
        (100i64 << 32) + 1,
        1,
        result.as_slice(),
        &mut rng,
    )
    .unwrap();
    let (message_key, ciphertext) = crypto::encrypt_v2(&authorization.key, &plaintext, Direction::ServerToClient).unwrap();
    let mut packet = Vec::new();
    packet.extend_from_slice(&authorization.id);
    packet.extend_from_slice(&message_key);
    packet.extend_from_slice(&ciphertext);
    let mut wire = Vec::new();
    wire.extend_from_slice(&(packet.len() as u32).to_le_bytes());
    wire.extend_from_slice(&packet);
    connection.stream.read = Cursor::new(wire);
    let written_before_poll = connection.stream.written.len();
    let (_, events) = connection.poll(100_000, &mut rng).unwrap().unwrap();
    assert_eq!(events, vec![RpcEvent::Response {
        request_message_id: request_id,
        result: RpcResult::Body(vec![4, 0, 0, 0]),
    }]);
    assert_eq!(connection.rpc().pending_count(), 0);
    assert!(connection.stream.written.len() > written_before_poll); // content ACK
}
