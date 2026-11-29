use alloc::{vec, vec::Vec};
use num_bigint::BigUint;
use rand_core::{CryptoRng, RngCore};
use sha1::{Digest, Sha1};

use crate::tl::TlWriter;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RsaError {
    InvalidKey,
    MessageTooLong,
    InvalidInput,
}

#[derive(Debug, Clone)]
pub struct RsaPublicKey {
    modulus: BigUint,
    modulus_len: usize,
    exponent: u32,
}

impl RsaPublicKey {
    pub fn new(modulus: &[u8], exponent: u32) -> Result<Self, RsaError> {
        let modulus = BigUint::from_bytes_be(modulus);
        if modulus <= BigUint::from(1u8) || &modulus % 2u8 == BigUint::from(0u8) || exponent < 3 || exponent & 1 == 0 {
            return Err(RsaError::InvalidKey);
        }
        let modulus_len = modulus.to_bytes_be().len();
        Ok(Self { modulus, modulus_len, exponent })
    }

    pub fn modulus_len(&self) -> usize { self.modulus_len }
    pub fn modulus_bytes(&self) -> Vec<u8> { self.modulus.to_bytes_be() }
    pub fn exponent(&self) -> u32 { self.exponent }

    pub fn apply(&self, input: &[u8]) -> Result<Vec<u8>, RsaError> {
        if input.len() > self.modulus_len {
            return Err(RsaError::InvalidInput);
        }
        let value = BigUint::from_bytes_be(input);
        if value >= self.modulus {
            return Err(RsaError::InvalidInput);
        }
        let transformed = value.modpow(&BigUint::from(self.exponent), &self.modulus).to_bytes_be();
        let mut output = vec![0u8; self.modulus_len];
        let offset = self.modulus_len - transformed.len();
        output[offset..].copy_from_slice(&transformed);
        Ok(output)
    }

    /// RSAES-PKCS1-v1_5 public-key encryption for legacy protocol users.
    /// MTProto authorization uses the separate RSA_PAD construction in `auth`.
    pub fn encrypt_pkcs1_v1_5<R: RngCore + CryptoRng>(&self, plaintext: &[u8], rng: &mut R) -> Result<Vec<u8>, RsaError> {
        if self.modulus_len < 11 || plaintext.len() > self.modulus_len - 11 {
            return Err(RsaError::MessageTooLong);
        }
        let padding_len = self.modulus_len - plaintext.len() - 3;
        let mut encoded = vec![0u8; self.modulus_len];
        encoded[1] = 2;
        let mut index = 2;
        while index < 2 + padding_len {
            let byte = rng.next_u32() as u8;
            if byte != 0 {
                encoded[index] = byte;
                index += 1;
            }
        }
        encoded[2 + padding_len] = 0;
        encoded[3 + padding_len..].copy_from_slice(plaintext);
        self.apply(&encoded)
    }

    /// Lower 64 bits of SHA-1 over the TL byte-string serialization of n and e.
    pub fn fingerprint(&self) -> u64 {
        let mut writer = TlWriter::new();
        writer.write_bytes(&self.modulus.to_bytes_be()).unwrap();
        let exponent_bytes = self.exponent.to_be_bytes();
        let first = exponent_bytes.iter().position(|byte| *byte != 0).unwrap_or(3);
        writer.write_bytes(&exponent_bytes[first..]).unwrap();
        let digest = Sha1::digest(writer.as_slice());
        u64::from_le_bytes(digest[12..20].try_into().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NonzeroTestRng(u32);
    impl RngCore for NonzeroTestRng {
        fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_add(1);
            // Exercise zero rejection without ever terminating the padding loop.
            if self.0 % 4 == 0 { 0 } else { self.0 | 0x100 }
        }
        fn next_u64(&mut self) -> u64 { self.next_u32() as u64 }
        fn fill_bytes(&mut self, dest: &mut [u8]) { dest.fill(self.next_u32() as u8); }
        fn try_fill_bytes(&mut self, _dest: &mut [u8]) -> Result<(), rand_core::Error> { Ok(()) }
    }
    impl CryptoRng for NonzeroTestRng {}

    #[test]
    fn raw_public_operation_matches_small_rsa_example() {
        let key = RsaPublicKey::new(&3233u16.to_be_bytes(), 17).unwrap();
        assert_eq!(key.apply(&[65]).unwrap(), vec![0x0a, 0xe6]); // 2790
        assert_eq!(key.apply(&[0xff, 0xff]), Err(RsaError::InvalidInput));
    }

    #[test]
    fn fingerprint_is_sha1_of_tl_key_components() {
        let key = RsaPublicKey::new(&3233u16.to_be_bytes(), 17).unwrap();
        // Independent Python hashlib calculation for n=0ca1, e=11.
        assert_eq!(key.fingerprint(), 0x7d4d_7087_5ee1_8913);
    }

    #[test]
    fn padding_rejects_zeroes_and_oversized_messages() {
        let modulus = [0xffu8; 64];
        let key = RsaPublicKey::new(&modulus, 65537).unwrap();
        let mut rng = NonzeroTestRng(0);
        let ciphertext = key.encrypt_pkcs1_v1_5(&[1, 2, 3], &mut rng).unwrap();
        assert_eq!(ciphertext.len(), 64);
        assert_eq!(key.encrypt_pkcs1_v1_5(&[0; 54], &mut rng), Err(RsaError::MessageTooLong));
    }
}
