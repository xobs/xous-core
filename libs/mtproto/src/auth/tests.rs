use super::*;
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

const RSA_N: &str = "e52af6b0e9328b919a4a2eac435df56a1d6a18f7080486394b3de3e88bc7ae99232061ceee716a8bf4848ae749ae7f515bbda1845caa160388187f9d5dc8436d578138aac9b267e7d91bf0920fbcfbba3745f092132612ee58eb07037ea76e5cac806bbe9e859d2fbd08340846ce0c3e687934eb6467bb6e9dd6ede3aa056ad04d4d818de5b4da570629647f3dfe6fa7fa1ca24a3d95e9182266c7ecea02e044b233ab61ee4b9ef4f72ba054edf0032f08bfafa1c5f810bfb0e5c44caf61cd7f58094c3e51fbe854260d3c4bf75bee849557a7e673975d72ecba5cdf10d31d816d2fdbc2c4b925e2beee0fd4e4c9ec5b8eeff8763a11e9ae89e4fce59524a37d";
const RSA_D: &str = "55923ae6695559df470d0f2b7cc63f66ddcfe9bd886d640f4dc4b0eefb0ed767d0417db42ebe03ea79a5ea561de1be21cb8f5e19d61e1eb537e2e9f801764f932b1b11e55806399d4da90ca605a16c1fa7170313107a6594417895385d5938b0fb2ac2d0bd51a81594d0d4d908535528128bbbd26fbdfa337e55aca397af8927c4a6acbf4287ca6a08e1040863e186fdb6f589fb21706a37fc3b2459225d9a2cd9528e44779e434ac6cdf5375a5668f4b043f22ae18accb8f4ef7f58db0bc1ac834f36e1f3318f527e66ae615912174be70e252f3aebda55df3f7538a9bf8bc7116fbff55ebb814dec372d88aa1114e03202459cb881ffbfc47ab1f021aacd83";
const DH_PRIME: &str = "C71CAEB9C6B1C9048E6C522F70F13F73980D40238E3E21C14934D037563D930F48198A0AA7C14058229493D22530F4DBFA336F6E0AC925139543AED44CCE7C3720FD51F69458705AC68CD4FE6B6B13ABDC9746512969328454F18FAF8C595F642477FE96BB2A941D5BCD1D4AC8CC49880708FA9B378E3C4F3A9060BEE67CF9A4A4A695811051907E162753B56B0F6B410DBA74D8A84B2A14B3144E0EF1284754FD17ED950D5965B4B9DD46582DB1178D169C6BC465B0D6FF9CA3928FEF5B9AE4E418FC15E83EBEA0F87FA9FF5EED70050DED2849F47BF959D956850CE929851F0D8115F635B105EE2E4E15D04B2454BF6F4FADF034B10403119CD8E3B92FCC5B";

fn padded_256(value: BigUint) -> [u8; 256] {
    let bytes = value.to_bytes_be();
    let mut output = [0u8; 256];
    output[256 - bytes.len()..].copy_from_slice(&bytes);
    output
}

fn server_rsa_unpad(ciphertext: &[u8]) -> Vec<u8> {
    let n = BigUint::from_bytes_be(&hex::decode(RSA_N).unwrap());
    let d = BigUint::from_bytes_be(&hex::decode(RSA_D).unwrap());
    let decoded = BigUint::from_bytes_be(ciphertext).modpow(&d, &n);
    let decoded = padded_256(decoded);
    let encrypted_hash = Sha256::digest(&decoded[32..]);
    let mut temp_key = [0u8; 32];
    for index in 0..32 {
        temp_key[index] = decoded[index] ^ encrypted_hash[index];
    }
    let mut data_with_hash = decoded[32..].to_vec();
    aes_ige_decrypt(&temp_key, &[0; 32], &mut data_with_hash).unwrap();
    let mut data_with_padding = data_with_hash[..192].to_vec();
    data_with_padding.reverse();
    let mut hash = Sha256::new();
    hash.update(temp_key);
    hash.update(&data_with_padding);
    assert_eq!(hash.finalize().as_slice(), &data_with_hash[192..]);
    data_with_padding
}

fn dh_gen_response(nonce: &[u8; 16], server_nonce: &[u8; 16], constructor: u32, hash: [u8; 16]) -> Vec<u8> {
    let mut writer = TlWriter::new();
    writer.write_constructor(constructor);
    writer.write_int128(nonce);
    writer.write_int128(server_nonce);
    writer.write_int128(&hash);
    writer.into_inner()
}

#[test]
fn telegram_sample_temporary_keys() {
    let new_nonce: [u8; 32] = hex::decode("311C85DB234AA2640AFC4A76A735CF5B1F0FD68BD17FA181E1229AD867CC024D").unwrap().try_into().unwrap();
    let server_nonce: [u8; 16] = hex::decode("A5CF4D33F4A11EA877BA4AA573907330").unwrap().try_into().unwrap();
    let key_iv = temp_exchange_key_iv(&new_nonce, &server_nonce);
    assert_eq!(key_iv.key.as_slice(), hex::decode("F011280887C7BB01DF0FC4E17830E0B91FBB8BE4B2267CB985AE25F33B527253").unwrap());
    assert_eq!(key_iv.iv.as_slice(), hex::decode("3212D579EE35452ED23E0D0C92841AA7D31B2E9BDEF2151E80D15860311C85DB").unwrap());
}

#[test]
fn res_pq_nonce_mismatch_is_rejected() {
    let nonce = [0x11; 16];
    let (mut handshake, _) = AuthorizationHandshake::start_with_nonce(nonce);
    let mut response = TlWriter::new();
    response.write_constructor(RES_PQ);
    response.write_int128(&[0x12; 16]);
    response.write_int128(&[0x22; 16]);
    response.write_bytes(&[0x0c, 0xa1]).unwrap();
    response.write_vector_header(0).unwrap();
    let mut rng = TestRng(1);
    assert_eq!(handshake.step(response.as_slice(), &[], &mut rng), Err(AuthError::NonceMismatch));
}

#[test]
fn complete_scripted_authorization_key_exchange() {
    let nonce = [0x11; 16];
    let server_nonce = [0x22; 16];
    let public_key = RsaPublicKey::new(&hex::decode(RSA_N).unwrap(), 65537).unwrap();
    let mut client_rng = TestRng(7);
    let (mut handshake, req_pq) = AuthorizationHandshake::start_with_nonce(nonce);
    let mut reader = TlReader::new(&req_pq);
    reader.expect_constructor(REQ_PQ_MULTI).unwrap();
    assert_eq!(reader.read_int128().unwrap(), nonce);
    reader.finish().unwrap();

    let mut res_pq = TlWriter::new();
    res_pq.write_constructor(RES_PQ);
    res_pq.write_int128(&nonce);
    res_pq.write_int128(&server_nonce);
    res_pq.write_bytes(&[0x0c, 0xa1]).unwrap(); // 3233 = 53 * 61
    res_pq.write_vector_header(1).unwrap();
    res_pq.write_i64(public_key.fingerprint() as i64);
    let request = match handshake.step(res_pq.as_slice(), &[public_key.clone()], &mut client_rng).unwrap() {
        HandshakeStep::Send(request) => request,
        _ => panic!("unexpected completion"),
    };

    let mut request_reader = TlReader::new(&request);
    request_reader.expect_constructor(REQ_DH_PARAMS).unwrap();
    check_nonces(&mut request_reader, &nonce, &server_nonce).unwrap();
    assert_eq!(request_reader.read_bytes().unwrap(), &[53]);
    assert_eq!(request_reader.read_bytes().unwrap(), &[61]);
    assert_eq!(request_reader.read_i64().unwrap() as u64, public_key.fingerprint());
    let encrypted_data = request_reader.read_bytes().unwrap();
    request_reader.finish().unwrap();
    let decrypted = server_rsa_unpad(encrypted_data);
    let mut inner = TlReader::new(&decrypted);
    inner.expect_constructor(PQ_INNER_DATA).unwrap();
    assert_eq!(inner.read_bytes().unwrap(), &[0x0c, 0xa1]);
    assert_eq!(inner.read_bytes().unwrap(), &[53]);
    assert_eq!(inner.read_bytes().unwrap(), &[61]);
    check_nonces(&mut inner, &nonce, &server_nonce).unwrap();
    let new_nonce = inner.read_int256().unwrap();

    let prime_bytes = hex::decode(DH_PRIME).unwrap();
    let prime = BigUint::from_bytes_be(&prime_bytes);
    let server_private = BigUint::from_bytes_be(&[0x44; 32]);
    let g_a = BigUint::from(3u8).modpow(&server_private, &prime).to_bytes_be();
    let key_iv = temp_exchange_key_iv(&new_nonce, &server_nonce);
    let mut server_inner = TlWriter::new();
    server_inner.write_constructor(SERVER_DH_INNER_DATA);
    server_inner.write_int128(&nonce);
    server_inner.write_int128(&server_nonce);
    server_inner.write_i32(3);
    server_inner.write_bytes(&prime_bytes).unwrap();
    server_inner.write_bytes(&g_a).unwrap();
    server_inner.write_i32(1_700_000_000);
    let encrypted_answer = encrypt_exchange_answer(server_inner.as_slice(), &key_iv, &mut client_rng).unwrap();
    let mut server_response = TlWriter::new();
    server_response.write_constructor(SERVER_DH_PARAMS_OK);
    server_response.write_int128(&nonce);
    server_response.write_int128(&server_nonce);
    server_response.write_bytes(&encrypted_answer).unwrap();
    let request = match handshake.step(server_response.as_slice(), &[], &mut client_rng).unwrap() {
        HandshakeStep::Send(request) => request,
        _ => panic!("unexpected completion"),
    };

    let mut set_reader = TlReader::new(&request);
    set_reader.expect_constructor(SET_CLIENT_DH_PARAMS).unwrap();
    check_nonces(&mut set_reader, &nonce, &server_nonce).unwrap();
    let encrypted_client = set_reader.read_bytes().unwrap();
    set_reader.finish().unwrap();
    let client_answer = decrypt_exchange_answer(encrypted_client, &key_iv).unwrap();
    let mut client_inner = TlReader::new(&client_answer);
    client_inner.expect_constructor(CLIENT_DH_INNER_DATA).unwrap();
    check_nonces(&mut client_inner, &nonce, &server_nonce).unwrap();
    assert_eq!(client_inner.read_i64().unwrap(), 0);
    let g_b = client_inner.read_bytes().unwrap();
    client_inner.finish().unwrap();
    let server_auth_key = padded_256(BigUint::from_bytes_be(g_b).modpow(&server_private, &prime));
    let aux_hash: [u8; 8] = Sha1::digest(server_auth_key)[..8].try_into().unwrap();
    let nonce_hash = nonce_hash1(&new_nonce, &aux_hash);

    assert_eq!(
        handshake.step(&dh_gen_response(&nonce, &server_nonce, DH_GEN_RETRY, [0; 16]), &[], &mut client_rng),
        Err(AuthError::DhRetry)
    );
    assert_eq!(
        handshake.step(&dh_gen_response(&nonce, &server_nonce, DH_GEN_FAIL, [0; 16]), &[], &mut client_rng),
        Err(AuthError::DhFailed)
    );
    assert_eq!(
        handshake.step(&dh_gen_response(&nonce, &server_nonce, DH_GEN_OK, [0; 16]), &[], &mut client_rng),
        Err(AuthError::InvalidHash)
    );
    let result = handshake
        .step(&dh_gen_response(&nonce, &server_nonce, DH_GEN_OK, nonce_hash), &[], &mut client_rng)
        .unwrap();
    let completed = match result {
        HandshakeStep::Complete(key) => key,
        _ => panic!("unexpected request"),
    };
    assert_eq!(completed.key, server_auth_key);
    assert_eq!(completed.aux_hash, aux_hash);
    assert_eq!(completed.id, Sha1::digest(server_auth_key)[12..20]);
    assert_eq!(completed.server_salt, server_salt(&new_nonce, &server_nonce));
    assert_eq!(completed.server_time, 1_700_000_000);
    assert_eq!(handshake.step(&[], &[], &mut client_rng), Err(AuthError::Finished));
}
