use alloc::vec::Vec;
use aes::Aes256;
use cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use rand_core::{CryptoRng, RngCore};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    ClientToServer,
    ServerToClient,
}

impl Direction {
    fn x(self) -> usize {
        match self {
            Self::ClientToServer => 0,
            Self::ServerToClient => 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IgeKeyIv {
    pub key: [u8; 32],
    pub iv: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    InvalidBlockLength,
    InvalidAuthKeyLength,
    InvalidMessageKey,
}

pub fn aes_ige_encrypt(key: &[u8; 32], iv: &[u8; 32], data: &mut [u8]) -> Result<(), CryptoError> {
    if data.len() & 15 != 0 {
        return Err(CryptoError::InvalidBlockLength);
    }
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut previous_plain = [0u8; 16];
    let mut previous_cipher = [0u8; 16];
    previous_cipher.copy_from_slice(&iv[..16]);
    previous_plain.copy_from_slice(&iv[16..]);
    for chunk in data.chunks_exact_mut(16) {
        let original = <[u8; 16]>::try_from(&*chunk).unwrap();
        let mut block = [0u8; 16];
        for index in 0..16 {
            block[index] = original[index] ^ previous_cipher[index];
        }
        cipher.encrypt_block(GenericArray::from_mut_slice(&mut block));
        for index in 0..16 {
            chunk[index] = block[index] ^ previous_plain[index];
        }
        previous_plain = original;
        previous_cipher.copy_from_slice(chunk);
    }
    Ok(())
}

pub fn aes_ige_decrypt(key: &[u8; 32], iv: &[u8; 32], data: &mut [u8]) -> Result<(), CryptoError> {
    if data.len() & 15 != 0 {
        return Err(CryptoError::InvalidBlockLength);
    }
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut previous_plain = [0u8; 16];
    let mut previous_cipher = [0u8; 16];
    previous_cipher.copy_from_slice(&iv[..16]);
    previous_plain.copy_from_slice(&iv[16..]);
    for chunk in data.chunks_exact_mut(16) {
        let original = <[u8; 16]>::try_from(&*chunk).unwrap();
        let mut block = [0u8; 16];
        for index in 0..16 {
            block[index] = original[index] ^ previous_plain[index];
        }
        cipher.decrypt_block(GenericArray::from_mut_slice(&mut block));
        for index in 0..16 {
            chunk[index] = block[index] ^ previous_cipher[index];
        }
        previous_plain.copy_from_slice(chunk);
        previous_cipher = original;
    }
    Ok(())
}

pub fn message_key_v2(auth_key: &[u8], padded_plaintext: &[u8], direction: Direction) -> Result<[u8; 16], CryptoError> {
    let x = direction.x();
    if auth_key.len() < 88 + x + 32 || padded_plaintext.len() & 15 != 0 {
        return Err(if padded_plaintext.len() & 15 != 0 {
            CryptoError::InvalidBlockLength
        } else {
            CryptoError::InvalidAuthKeyLength
        });
    }
    let mut hash = Sha256::new();
    hash.update(&auth_key[88 + x..120 + x]);
    hash.update(padded_plaintext);
    let digest = hash.finalize();
    Ok(digest[8..24].try_into().unwrap())
}

pub fn derive_key_iv_v2(auth_key: &[u8], message_key: &[u8; 16], direction: Direction) -> Result<IgeKeyIv, CryptoError> {
    let x = direction.x();
    if auth_key.len() < 88 + x {
        return Err(CryptoError::InvalidAuthKeyLength);
    }
    let mut hash_a = Sha256::new();
    hash_a.update(message_key);
    hash_a.update(&auth_key[x..x + 36]);
    let a = hash_a.finalize();

    let mut hash_b = Sha256::new();
    hash_b.update(&auth_key[40 + x..76 + x]);
    hash_b.update(message_key);
    let b = hash_b.finalize();

    let mut result = IgeKeyIv { key: [0; 32], iv: [0; 32] };
    result.key[..8].copy_from_slice(&a[..8]);
    result.key[8..24].copy_from_slice(&b[8..24]);
    result.key[24..].copy_from_slice(&a[24..]);
    result.iv[..8].copy_from_slice(&b[..8]);
    result.iv[8..24].copy_from_slice(&a[8..24]);
    result.iv[24..].copy_from_slice(&b[24..]);
    Ok(result)
}

pub fn encrypt_v2(auth_key: &[u8], padded_plaintext: &[u8], direction: Direction) -> Result<([u8; 16], Vec<u8>), CryptoError> {
    let message_key = message_key_v2(auth_key, padded_plaintext, direction)?;
    let key_iv = derive_key_iv_v2(auth_key, &message_key, direction)?;
    let mut ciphertext = padded_plaintext.to_vec();
    aes_ige_encrypt(&key_iv.key, &key_iv.iv, &mut ciphertext)?;
    Ok((message_key, ciphertext))
}

pub fn decrypt_v2(
    auth_key: &[u8],
    message_key: &[u8; 16],
    ciphertext: &[u8],
    direction: Direction,
) -> Result<Vec<u8>, CryptoError> {
    let key_iv = derive_key_iv_v2(auth_key, message_key, direction)?;
    let mut plaintext = ciphertext.to_vec();
    aes_ige_decrypt(&key_iv.key, &key_iv.iv, &mut plaintext)?;
    let expected = message_key_v2(auth_key, &plaintext, direction)?;
    if expected.ct_eq(message_key).unwrap_u8() != 1 {
        return Err(CryptoError::InvalidMessageKey);
    }
    Ok(plaintext)
}

/// Add the MTProto 2.0 randomized 12..1024 bytes of block-aligning padding.
pub fn pad_plaintext<R: RngCore + CryptoRng>(plaintext: &[u8], rng: &mut R) -> Vec<u8> {
    let base = 12 + ((16 - ((plaintext.len() + 12) & 15)) & 15);
    let extra_blocks = if base < 1024 { rng.next_u32() as usize % (((1024 - base) / 16) + 1) } else { 0 };
    let padding = base + extra_blocks * 16;
    let mut output = Vec::with_capacity(plaintext.len() + padding);
    output.extend_from_slice(plaintext);
    output.resize(plaintext.len() + padding, 0);
    rng.fill_bytes(&mut output[plaintext.len()..]);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    struct TestRng(u32);
    impl RngCore for TestRng {
        fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0
        }
        fn next_u64(&mut self) -> u64 { (self.next_u32() as u64) << 32 | self.next_u32() as u64 }
        fn fill_bytes(&mut self, dest: &mut [u8]) {
            for chunk in dest.chunks_mut(4) {
                let bytes = self.next_u32().to_le_bytes();
                chunk.copy_from_slice(&bytes[..chunk.len()]);
            }
        }
        fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
            self.fill_bytes(dest);
            Ok(())
        }
    }
    impl CryptoRng for TestRng {}

    #[test]
    fn aes256_ige_known_answer() {
        // Independently generated with gotd/ige (AES-256), not this implementation.
        let key: [u8; 32] = core::array::from_fn(|index| index as u8);
        let iv: [u8; 32] = core::array::from_fn(|index| (index + 32) as u8);
        let plaintext: [u8; 32] = core::array::from_fn(|index| index as u8);
        let expected = hex::decode("42e66e1a756cccf5b27acc47523ad074ee39bf54e3db37bbdf415df6b400fca9").unwrap();
        let mut encrypted = plaintext;
        aes_ige_encrypt(&key, &iv, &mut encrypted).unwrap();
        assert_eq!(&encrypted, expected.as_slice());
        aes_ige_decrypt(&key, &iv, &mut encrypted).unwrap();
        assert_eq!(encrypted, plaintext);
    }

    #[test]
    fn v2_derivation_matches_gotd_vectors() {
        let auth_key: [u8; 256] = core::array::from_fn(|index| index as u8);
        let plaintext = vec![0x5a; 48];
        let vectors = [
            (
                Direction::ClientToServer,
                "6c0e53e25db22a46bb7fb08aec0a9dd9",
                "fba8fc5428b364d8287d662e3543f3ebafbfe61a2e44e2ea42caacf4afc75e5f",
                "0b31c5a910e2eb8c36b64da09a43cd30f73978404be5ccf7215d6d535282d3d6",
            ),
            (
                Direction::ServerToClient,
                "761dd52657b4878b72f22a8c0b91fbb6",
                "3bc6ad4bede631a3667a9d30d3e830f4064fc4c6b5d99661ea3a27ed91ee0211",
                "f1e745c0b8b0b4209d8db4ef483fb23f67cd0173ed696c93e9bd302fd41a221d",
            ),
        ];
        for (direction, expected_msg, expected_key, expected_iv) in vectors {
            let message_key = message_key_v2(&auth_key, &plaintext, direction).unwrap();
            let key_iv = derive_key_iv_v2(&auth_key, &message_key, direction).unwrap();
            assert_eq!(message_key.as_slice(), hex::decode(expected_msg).unwrap());
            assert_eq!(key_iv.key.as_slice(), hex::decode(expected_key).unwrap());
            assert_eq!(key_iv.iv.as_slice(), hex::decode(expected_iv).unwrap());
        }
    }

    #[test]
    fn v2_round_trip_both_directions_and_tamper_rejection() {
        let auth_key: [u8; 256] = core::array::from_fn(|index| index as u8);
        let plaintext = vec![0x5a; 48];
        for direction in [Direction::ClientToServer, Direction::ServerToClient] {
            let (message_key, ciphertext) = encrypt_v2(&auth_key, &plaintext, direction).unwrap();
            assert_ne!(ciphertext, plaintext);
            let decrypted = decrypt_v2(&auth_key, &message_key, &ciphertext, direction).unwrap();
            assert_eq!(decrypted, plaintext);
            let mut damaged = ciphertext;
            damaged[3] ^= 1;
            assert_eq!(decrypt_v2(&auth_key, &message_key, &damaged, direction), Err(CryptoError::InvalidMessageKey));
        }
    }

    #[test]
    fn padding_is_random_bounded_and_aligned() {
        let mut rng = TestRng(1);
        for length in 0..64 {
            let input = vec![0x11; length];
            let padded = pad_plaintext(&input, &mut rng);
            assert_eq!(padded.len() & 15, 0);
            let padding = padded.len() - length;
            assert!((12..=1024).contains(&padding));
            assert_eq!(&padded[..length], &input);
        }
    }

    #[test]
    fn bad_lengths_are_rejected() {
        let mut data = [0u8; 17];
        assert_eq!(aes_ige_encrypt(&[0; 32], &[0; 32], &mut data), Err(CryptoError::InvalidBlockLength));
        assert_eq!(message_key_v2(&[0; 32], &[0; 16], Direction::ClientToServer), Err(CryptoError::InvalidAuthKeyLength));
        assert_eq!(derive_key_iv_v2(&[0; 32], &[0; 16], Direction::ClientToServer), Err(CryptoError::InvalidAuthKeyLength));
    }
}
