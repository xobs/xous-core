use alloc::{vec, vec::Vec};
use num_bigint::BigUint;
use num_traits::One;
use rand_core::{CryptoRng, RngCore};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::crypto::{aes_ige_decrypt, aes_ige_encrypt, CryptoError, IgeKeyIv};
use crate::dh::{DhError, DhGroup};
use crate::pq::{decompose_pq, PqError};
use crate::rsa::{RsaError, RsaPublicKey};
use crate::tl::{TlError, TlReader, TlWriter};

const REQ_PQ_MULTI: u32 = 0xbe7e_8ef1;
const RES_PQ: u32 = 0x0516_2463;
const PQ_INNER_DATA: u32 = 0x83c9_5aec;
const REQ_DH_PARAMS: u32 = 0xd712_e4be;
const SERVER_DH_PARAMS_OK: u32 = 0xd0e8_075c;
const SERVER_DH_PARAMS_FAIL: u32 = 0x79cb_045d;
const SERVER_DH_INNER_DATA: u32 = 0xb589_0dba;
const CLIENT_DH_INNER_DATA: u32 = 0x6643_b654;
const SET_CLIENT_DH_PARAMS: u32 = 0xf504_5f1f;
const DH_GEN_OK: u32 = 0x3bcb_f734;
const DH_GEN_RETRY: u32 = 0x46dc_1fb9;
const DH_GEN_FAIL: u32 = 0xa69d_ae02;
const TELEGRAM_DH_PRIME: &str = "C71CAEB9C6B1C9048E6C522F70F13F73980D40238E3E21C14934D037563D930F48198A0AA7C14058229493D22530F4DBFA336F6E0AC925139543AED44CCE7C3720FD51F69458705AC68CD4FE6B6B13ABDC9746512969328454F18FAF8C595F642477FE96BB2A941D5BCD1D4AC8CC49880708FA9B378E3C4F3A9060BEE67CF9A4A4A695811051907E162753B56B0F6B410DBA74D8A84B2A14B3144E0EF1284754FD17ED950D5965B4B9DD46582DB1178D169C6BC465B0D6FF9CA3928FEF5B9AE4E418FC15E83EBEA0F87FA9FF5EED70050DED2849F47BF959D956850CE929851F0D8115F635B105EE2E4E15D04B2454BF6F4FADF034B10403119CD8E3B92FCC5B";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationKey {
    pub key: [u8; 256],
    pub id: [u8; 8],
    pub aux_hash: [u8; 8],
    pub server_salt: i64,
    pub server_time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeStep {
    Send(Vec<u8>),
    Complete(AuthorizationKey),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    Tl(TlError),
    Crypto(CryptoError),
    Rsa(RsaError),
    Dh(DhError),
    Pq(PqError),
    UnexpectedMessage,
    NonceMismatch,
    InvalidHash,
    InvalidPq,
    NoMatchingKey,
    InvalidRsaModulus,
    InvalidRsaData,
    RsaPadFailed,
    InvalidDhParameters,
    ServerRejected,
    DhRetry,
    DhFailed,
    Finished,
}

impl From<TlError> for AuthError { fn from(value: TlError) -> Self { Self::Tl(value) } }
impl From<CryptoError> for AuthError { fn from(value: CryptoError) -> Self { Self::Crypto(value) } }
impl From<RsaError> for AuthError { fn from(value: RsaError) -> Self { Self::Rsa(value) } }
impl From<DhError> for AuthError { fn from(value: DhError) -> Self { Self::Dh(value) } }
impl From<PqError> for AuthError { fn from(value: PqError) -> Self { Self::Pq(value) } }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase { ResPq, ServerDh, DhGen, Complete }

struct PendingServerDh {
    new_nonce: [u8; 32],
}

struct PendingDhGen {
    expected_hash: [u8; 16],
    key: AuthorizationKey,
}

pub struct AuthorizationHandshake {
    phase: Phase,
    nonce: [u8; 16],
    server_nonce: [u8; 16],
    pending: Option<PendingServerDh>,
    completion: Option<PendingDhGen>,
}

impl AuthorizationHandshake {
    pub fn start<R: RngCore + CryptoRng>(rng: &mut R) -> (Self, Vec<u8>) {
        let mut nonce = [0u8; 16];
        rng.fill_bytes(&mut nonce);
        Self::start_with_nonce(nonce)
    }

    pub fn start_with_nonce(nonce: [u8; 16]) -> (Self, Vec<u8>) {
        let mut writer = TlWriter::new();
        writer.write_constructor(REQ_PQ_MULTI);
        writer.write_int128(&nonce);
        (
            Self { phase: Phase::ResPq, nonce, server_nonce: [0; 16], pending: None, completion: None },
            writer.into_inner(),
        )
    }

    pub fn step<R: RngCore + CryptoRng>(
        &mut self,
        response: &[u8],
        rsa_keys: &[RsaPublicKey],
        rng: &mut R,
    ) -> Result<HandshakeStep, AuthError> {
        match self.phase {
            Phase::ResPq => self.handle_res_pq(response, rsa_keys, rng),
            Phase::ServerDh => self.handle_server_dh(response, rng),
            Phase::DhGen => self.handle_dh_gen(response),
            Phase::Complete => Err(AuthError::Finished),
        }
    }

    fn handle_res_pq<R: RngCore + CryptoRng>(
        &mut self,
        response: &[u8],
        rsa_keys: &[RsaPublicKey],
        rng: &mut R,
    ) -> Result<HandshakeStep, AuthError> {
        let mut reader = TlReader::new(response);
        reader.expect_constructor(RES_PQ)?;
        if reader.read_int128()? != self.nonce {
            return Err(AuthError::NonceMismatch);
        }
        self.server_nonce = reader.read_int128()?;
        let pq_bytes = reader.read_bytes()?;
        if pq_bytes.is_empty() || pq_bytes.len() > 8 || pq_bytes[0] & 0x80 != 0 {
            return Err(AuthError::InvalidPq);
        }
        let pq = pq_bytes.iter().fold(0u64, |value, byte| (value << 8) | *byte as u64);
        let fingerprint_count = reader.read_vector_header(64)?;
        let mut fingerprints = Vec::with_capacity(fingerprint_count);
        for _ in 0..fingerprint_count {
            fingerprints.push(reader.read_i64()? as u64);
        }
        reader.finish()?;

        let (p, q) = decompose_pq(pq, rng)?;
        let p = minimal_big_endian(p);
        let q = minimal_big_endian(q);
        let selected = rsa_keys
            .iter()
            .find(|key| fingerprints.contains(&key.fingerprint()))
            .ok_or(AuthError::NoMatchingKey)?;
        if selected.modulus_len() != 256 {
            return Err(AuthError::InvalidRsaModulus);
        }

        let mut new_nonce = [0u8; 32];
        rng.fill_bytes(&mut new_nonce);
        let mut inner = TlWriter::new();
        inner.write_constructor(PQ_INNER_DATA);
        inner.write_bytes(pq_bytes)?;
        inner.write_bytes(&p)?;
        inner.write_bytes(&q)?;
        inner.write_int128(&self.nonce);
        inner.write_int128(&self.server_nonce);
        inner.write_int256(&new_nonce);
        let encrypted_data = rsa_pad(inner.as_slice(), selected, rng)?;

        let mut request = TlWriter::new();
        request.write_constructor(REQ_DH_PARAMS);
        request.write_int128(&self.nonce);
        request.write_int128(&self.server_nonce);
        request.write_bytes(&p)?;
        request.write_bytes(&q)?;
        request.write_i64(selected.fingerprint() as i64);
        request.write_bytes(&encrypted_data)?;
        self.pending = Some(PendingServerDh { new_nonce });
        self.phase = Phase::ServerDh;
        Ok(HandshakeStep::Send(request.into_inner()))
    }

    fn handle_server_dh<R: RngCore + CryptoRng>(&mut self, response: &[u8], rng: &mut R) -> Result<HandshakeStep, AuthError> {
        let pending = self.pending.as_ref().ok_or(AuthError::UnexpectedMessage)?;
        let mut reader = TlReader::new(response);
        match reader.read_constructor()? {
            SERVER_DH_PARAMS_FAIL => return Err(AuthError::ServerRejected),
            SERVER_DH_PARAMS_OK => {}
            _ => return Err(AuthError::UnexpectedMessage),
        }
        check_nonces(&mut reader, &self.nonce, &self.server_nonce)?;
        let encrypted_answer = reader.read_bytes()?;
        reader.finish()?;
        let key_iv = temp_exchange_key_iv(&pending.new_nonce, &self.server_nonce);
        let answer = decrypt_exchange_answer(encrypted_answer, &key_iv)?;

        let mut inner = TlReader::new(&answer);
        inner.expect_constructor(SERVER_DH_INNER_DATA)?;
        check_nonces(&mut inner, &self.nonce, &self.server_nonce)?;
        let generator = inner.read_i32()?;
        if generator < 0 {
            return Err(AuthError::InvalidDhParameters);
        }
        let dh_prime = inner.read_bytes()?;
        let g_a = inner.read_bytes()?;
        let server_time = inner.read_i32()? as i64;
        inner.finish()?;

        let group = DhGroup::new(dh_prime, generator as u32)?;
        let valid_group = if is_known_telegram_prime(dh_prime) {
            group.modulus_len() == 256 && group.validate_generator()
        } else {
            group.validate_telegram(rng, 32)
        };
        if !valid_group {
            return Err(AuthError::InvalidDhParameters);
        }
        let private = DhGroup::generate_private(rng);
        let g_b = group.public_value(&private)?;
        let prime = BigUint::from_bytes_be(dh_prime);
        let g_a_big = BigUint::from_bytes_be(g_a);
        let g_b_big = BigUint::from_bytes_be(&g_b);
        let safety_min = BigUint::one() << 1984usize;
        let safety_max = &prime - &safety_min;
        if g_a_big <= safety_min || g_a_big >= safety_max || g_b_big <= safety_min || g_b_big >= safety_max {
            return Err(AuthError::InvalidDhParameters);
        }
        let auth_key = group.shared_secret(g_a, &private)?;
        if auth_key.len() != 256 {
            return Err(AuthError::InvalidDhParameters);
        }

        let mut client_inner = TlWriter::new();
        client_inner.write_constructor(CLIENT_DH_INNER_DATA);
        client_inner.write_int128(&self.nonce);
        client_inner.write_int128(&self.server_nonce);
        client_inner.write_i64(0);
        client_inner.write_bytes(&g_b)?;
        let encrypted_data = encrypt_exchange_answer(client_inner.as_slice(), &key_iv, rng)?;
        let mut request = TlWriter::new();
        request.write_constructor(SET_CLIENT_DH_PARAMS);
        request.write_int128(&self.nonce);
        request.write_int128(&self.server_nonce);
        request.write_bytes(&encrypted_data)?;

        let key = authorization_key(
            auth_key,
            pending.new_nonce,
            self.server_nonce,
            server_time,
        );
        let expected_hash = nonce_hash1(&pending.new_nonce, &key.aux_hash);
        self.completion = Some(PendingDhGen { expected_hash, key });
        self.pending = None;
        self.phase = Phase::DhGen;
        Ok(HandshakeStep::Send(request.into_inner()))
    }

    fn handle_dh_gen(&mut self, response: &[u8]) -> Result<HandshakeStep, AuthError> {
        let completion = self.completion.as_ref().ok_or(AuthError::UnexpectedMessage)?;
        let mut reader = TlReader::new(response);
        let constructor = reader.read_constructor()?;
        check_nonces(&mut reader, &self.nonce, &self.server_nonce)?;
        let received_hash = reader.read_int128()?;
        reader.finish()?;
        match constructor {
            DH_GEN_OK => {
                if received_hash.ct_eq(&completion.expected_hash).unwrap_u8() != 1 {
                    return Err(AuthError::InvalidHash);
                }
                let key = completion.key.clone();
                self.completion = None;
                self.phase = Phase::Complete;
                Ok(HandshakeStep::Complete(key))
            }
            DH_GEN_RETRY => Err(AuthError::DhRetry),
            DH_GEN_FAIL => Err(AuthError::DhFailed),
            _ => Err(AuthError::UnexpectedMessage),
        }
    }
}

fn check_nonces(reader: &mut TlReader<'_>, nonce: &[u8; 16], server_nonce: &[u8; 16]) -> Result<(), AuthError> {
    if &reader.read_int128()? != nonce || &reader.read_int128()? != server_nonce {
        Err(AuthError::NonceMismatch)
    } else {
        Ok(())
    }
}

fn is_known_telegram_prime(prime: &[u8]) -> bool {
    if prime.len() != 256 {
        return false;
    }
    let nibble = |byte: u8| -> u8 {
        match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => 0xff,
        }
    };
    TELEGRAM_DH_PRIME.as_bytes().chunks_exact(2).enumerate().all(|(index, pair)| {
        prime[index] == (nibble(pair[0]) << 4) | nibble(pair[1])
    })
}

fn minimal_big_endian(value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|byte| *byte != 0).unwrap_or(7);
    bytes[first..].to_vec()
}

fn authorization_key(key: Vec<u8>, new_nonce: [u8; 32], server_nonce: [u8; 16], server_time: i64) -> AuthorizationKey {
    let digest = Sha1::digest(&key);
    let mut auth_key = [0u8; 256];
    auth_key.copy_from_slice(&key);
    let mut aux_hash = [0u8; 8];
    let mut id = [0u8; 8];
    aux_hash.copy_from_slice(&digest[..8]);
    id.copy_from_slice(&digest[12..20]);
    AuthorizationKey {
        key: auth_key,
        id,
        aux_hash,
        server_salt: server_salt(&new_nonce, &server_nonce),
        server_time,
    }
}

pub fn server_salt(new_nonce: &[u8; 32], server_nonce: &[u8; 16]) -> i64 {
    let mut salt = [0u8; 8];
    for index in 0..8 {
        salt[index] = new_nonce[index] ^ server_nonce[index];
    }
    i64::from_le_bytes(salt)
}

pub fn nonce_hash1(new_nonce: &[u8; 32], aux_hash: &[u8; 8]) -> [u8; 16] {
    let mut hash = Sha1::new();
    hash.update(new_nonce);
    hash.update([1]);
    hash.update(aux_hash);
    hash.finalize()[4..20].try_into().unwrap()
}

pub fn temp_exchange_key_iv(new_nonce: &[u8; 32], server_nonce: &[u8; 16]) -> IgeKeyIv {
    let hash_1 = Sha1::digest([new_nonce.as_slice(), server_nonce.as_slice()].concat());
    let hash_2 = Sha1::digest([server_nonce.as_slice(), new_nonce.as_slice()].concat());
    let hash_3 = Sha1::digest([new_nonce.as_slice(), new_nonce.as_slice()].concat());
    let mut result = IgeKeyIv { key: [0; 32], iv: [0; 32] };
    result.key[..20].copy_from_slice(&hash_1);
    result.key[20..].copy_from_slice(&hash_2[..12]);
    result.iv[..8].copy_from_slice(&hash_2[12..20]);
    result.iv[8..28].copy_from_slice(&hash_3);
    result.iv[28..].copy_from_slice(&new_nonce[..4]);
    result
}

fn data_with_hash<R: RngCore>(data: &[u8], rng: &mut R) -> Vec<u8> {
    let length = (20 + data.len() + 15) & !15;
    let mut output = Vec::with_capacity(length);
    output.extend_from_slice(&Sha1::digest(data));
    output.extend_from_slice(data);
    output.resize(length, 0);
    rng.fill_bytes(&mut output[20 + data.len()..]);
    output
}

fn recover_data_with_hash(decrypted: &[u8]) -> Result<Vec<u8>, AuthError> {
    for padding in 0..16 {
        if decrypted.len() < 20 + padding {
            continue;
        }
        let end = decrypted.len() - padding;
        let data = &decrypted[20..end];
        let digest = Sha1::digest(data);
        if digest.as_slice().ct_eq(&decrypted[..20]).unwrap_u8() == 1 {
            return Ok(data.to_vec());
        }
    }
    Err(AuthError::InvalidHash)
}

fn encrypt_exchange_answer<R: RngCore>(answer: &[u8], key_iv: &IgeKeyIv, rng: &mut R) -> Result<Vec<u8>, AuthError> {
    let mut encrypted = data_with_hash(answer, rng);
    aes_ige_encrypt(&key_iv.key, &key_iv.iv, &mut encrypted)?;
    Ok(encrypted)
}

fn decrypt_exchange_answer(encrypted: &[u8], key_iv: &IgeKeyIv) -> Result<Vec<u8>, AuthError> {
    if encrypted.len() & 15 != 0 || encrypted.len() < 32 {
        return Err(AuthError::InvalidHash);
    }
    let mut decrypted = encrypted.to_vec();
    aes_ige_decrypt(&key_iv.key, &key_iv.iv, &mut decrypted)?;
    recover_data_with_hash(&decrypted)
}

fn rsa_pad<R: RngCore + CryptoRng>(data: &[u8], key: &RsaPublicKey, rng: &mut R) -> Result<Vec<u8>, AuthError> {
    if data.len() > 144 {
        return Err(AuthError::InvalidRsaData);
    }
    if key.modulus_len() != 256 {
        return Err(AuthError::InvalidRsaModulus);
    }
    let mut data_with_padding = vec![0u8; 192];
    data_with_padding[..data.len()].copy_from_slice(data);
    rng.fill_bytes(&mut data_with_padding[data.len()..]);
    let mut reversed = data_with_padding.clone();
    reversed.reverse();
    let modulus = BigUint::from_bytes_be(&key.modulus_bytes());

    for _ in 0..128 {
        let mut temp_key = [0u8; 32];
        rng.fill_bytes(&mut temp_key);
        let mut hash = Sha256::new();
        hash.update(temp_key);
        hash.update(&data_with_padding);
        let mut data_with_hash = Vec::with_capacity(224);
        data_with_hash.extend_from_slice(&reversed);
        data_with_hash.extend_from_slice(&hash.finalize());
        aes_ige_encrypt(&temp_key, &[0; 32], &mut data_with_hash)?;

        let encrypted_hash = Sha256::digest(&data_with_hash);
        let mut key_aes_encrypted = [0u8; 256];
        for index in 0..32 {
            key_aes_encrypted[index] = temp_key[index] ^ encrypted_hash[index];
        }
        key_aes_encrypted[32..].copy_from_slice(&data_with_hash);
        if BigUint::from_bytes_be(&key_aes_encrypted) >= modulus {
            continue;
        }
        return Ok(key.apply(&key_aes_encrypted)?);
    }
    Err(AuthError::RsaPadFailed)
}

#[cfg(test)]
mod tests;
