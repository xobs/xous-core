//! MTProto finite-field Diffie-Hellman arithmetic.
//!
//! `num-bigint` secret exponentiation is variable-time. The arithmetic and
//! validation are host-testable, but a production deployment on a hostile
//! shared system must replace this backend with constant-time exponentiation.

use alloc::{vec, vec::Vec};
use num_bigint::BigUint;
use num_traits::{One, ToPrimitive, Zero};
use rand_core::{CryptoRng, RngCore};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DhError {
    InvalidGroup,
    InvalidPrivateKey,
    InvalidPublicValue,
}

#[derive(Debug, Clone)]
pub struct DhGroup {
    prime: BigUint,
    generator: u32,
}

impl DhGroup {
    pub fn new(prime: &[u8], generator: u32) -> Result<Self, DhError> {
        let prime = BigUint::from_bytes_be(prime);
        if prime <= BigUint::from(3u8)
            || &prime % 2u8 == BigUint::zero()
            || !(2..=7).contains(&generator)
            || BigUint::from(generator) >= prime
        {
            return Err(DhError::InvalidGroup);
        }
        Ok(Self { prime, generator })
    }

    pub fn modulus_len(&self) -> usize { self.prime.to_bytes_be().len() }
    pub fn prime_bytes(&self) -> Vec<u8> { self.prime.to_bytes_be() }
    pub fn generator(&self) -> u32 { self.generator }

    /// Check that g generates the prime-order quadratic-residue subgroup.
    pub fn validate_generator(&self) -> bool {
        let residue = |modulus: u32| -> u32 {
            (&self.prime % BigUint::from(modulus)).to_u32().unwrap()
        };
        match self.generator {
            2 => residue(8) == 7,
            3 => residue(3) == 2,
            4 => true,
            5 => matches!(residue(5), 1 | 4),
            6 => matches!(residue(24), 19 | 23),
            7 => matches!(residue(7), 3 | 5 | 6),
            _ => false,
        }
    }

    /// Full MTProto authorization-key group validation: 2048-bit safe prime,
    /// correct generator subgroup, and caller-selected Miller-Rabin rounds.
    pub fn validate_telegram<R: RngCore + CryptoRng>(&self, rng: &mut R, rounds: usize) -> bool {
        self.prime.bits() == 2048 && self.validate_generator() && self.validate_safe_prime(rng, rounds)
    }

    pub fn validate_safe_prime<R: RngCore + CryptoRng>(&self, rng: &mut R, rounds: usize) -> bool {
        if rounds == 0 || !is_probable_prime(&self.prime, rng, rounds) {
            return false;
        }
        let subgroup = (&self.prime - BigUint::one()) >> 1usize;
        is_probable_prime(&subgroup, rng, rounds)
    }

    pub fn generate_private<R: RngCore + CryptoRng>(rng: &mut R) -> [u8; 256] {
        let mut private = [0u8; 256];
        rng.fill_bytes(&mut private);
        // Avoid the degenerate all-zero exponent while retaining every other
        // possible 2048-bit exponent, including values with a zero high byte.
        if private.iter().all(|byte| *byte == 0) {
            private[255] = 1;
        }
        private
    }

    pub fn public_value(&self, private: &[u8]) -> Result<Vec<u8>, DhError> {
        let private = checked_private_owned(private)?;
        self.validate_public_value(&BigUint::from(self.generator))?;
        Ok(padded(self.generator_biguint().modpow(&private, &self.prime).to_bytes_be(), self.modulus_len()))
    }

    pub fn shared_secret(&self, peer_public: &[u8], private: &[u8]) -> Result<Vec<u8>, DhError> {
        let private = checked_private_owned(private)?;
        let peer_public = BigUint::from_bytes_be(peer_public);
        self.validate_public_value(&peer_public)?;
        let secret = peer_public.modpow(&private, &self.prime);
        Ok(padded(secret.to_bytes_be(), self.modulus_len()))
    }

    fn validate_public_value(&self, value: &BigUint) -> Result<(), DhError> {
        if value <= &BigUint::one() || value >= &(&self.prime - BigUint::one()) {
            Err(DhError::InvalidPublicValue)
        } else {
            Ok(())
        }
    }

    fn generator_biguint(&self) -> BigUint { BigUint::from(self.generator) }
}

fn checked_private_owned(private: &[u8]) -> Result<BigUint, DhError> {
    if private.is_empty() || private.iter().all(|byte| *byte == 0) {
        return Err(DhError::InvalidPrivateKey);
    }
    Ok(BigUint::from_bytes_be(private))
}

fn padded(value: Vec<u8>, length: usize) -> Vec<u8> {
    let mut output = vec![0u8; length];
    let offset = length - value.len();
    output[offset..].copy_from_slice(&value);
    output
}

pub fn is_probable_prime<R: RngCore + CryptoRng>(candidate: &BigUint, rng: &mut R, rounds: usize) -> bool {
    if candidate < &BigUint::from(2u8) {
        return false;
    }
    for prime in [2u32, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        let p = BigUint::from(prime);
        if candidate == &p {
            return true;
        }
        if candidate % &p == BigUint::zero() {
            return false;
        }
    }
    if rounds == 0 {
        return false;
    }

    let one = BigUint::one();
    let two = BigUint::from(2u8);
    let minus_one = candidate - &one;
    let mut d = minus_one.clone();
    let mut s = 0usize;
    while &d % &two == BigUint::zero() {
        d >>= 1usize;
        s += 1;
    }
    let range = candidate - BigUint::from(3u8);
    let mut random = vec![0u8; candidate.to_bytes_be().len() + 16];
    'witness: for _ in 0..rounds {
        rng.fill_bytes(&mut random);
        let base = (BigUint::from_bytes_be(&random) % &range) + &two;
        let mut x = base.modpow(&d, candidate);
        if x == one || x == minus_one {
            continue;
        }
        for _ in 1..s {
            x = x.modpow(&two, candidate);
            if x == minus_one {
                continue 'witness;
            }
        }
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn small_dh_exchange_matches_independent_vector() {
        let group = DhGroup::new(&[23], 5).unwrap();
        assert_eq!(group.public_value(&[6]).unwrap(), vec![8]);
        assert_eq!(group.public_value(&[15]).unwrap(), vec![19]);
        assert_eq!(group.shared_secret(&[19], &[6]).unwrap(), vec![2]);
        assert_eq!(group.shared_secret(&[8], &[15]).unwrap(), vec![2]);
        assert_eq!(group.shared_secret(&[1], &[6]), Err(DhError::InvalidPublicValue));
        assert_eq!(group.public_value(&[]), Err(DhError::InvalidPrivateKey));
    }

    #[test]
    fn safe_prime_validation_and_composites() {
        let mut rng = TestRng(7);
        let safe = DhGroup::new(&[23], 5).unwrap();
        assert!(safe.validate_safe_prime(&mut rng, 16));
        assert!(DhGroup::new(&[23], 2).unwrap().validate_generator());
        assert!(!safe.validate_generator()); // 23 mod 5 is not 1 or 4.
        assert!(!safe.validate_telegram(&mut rng, 16)); // Not 2048 bits.
        assert!(!is_probable_prime(&BigUint::from(561u32), &mut rng, 16)); // Carmichael number
        assert!(!is_probable_prime(&BigUint::from(1u8), &mut rng, 16));
    }

    #[test]
    fn generated_private_key_is_256_bytes() {
        let mut rng = TestRng(1);
        let private = DhGroup::generate_private(&mut rng);
        assert_eq!(private.len(), 256);
        assert!(private.iter().any(|byte| *byte != 0));
    }
}
