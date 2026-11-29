use rand_core::{CryptoRng, RngCore};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqError {
    NotComposite,
    FactorizationFailed,
}

pub fn decompose_pq<R: RngCore + CryptoRng>(pq: u64, rng: &mut R) -> Result<(u64, u64), PqError> {
    if pq < 4 || is_prime_u64(pq) {
        return Err(PqError::NotComposite);
    }
    if pq & 1 == 0 {
        let q = pq / 2;
        if is_prime_u64(q) {
            return Ok((2, q));
        }
    }
    for _ in 0..128 {
        let mut x = random_below(pq - 2, rng) + 2;
        let mut y = x;
        let c = random_below(pq - 1, rng) + 1;
        let mut factor = 1;
        for _ in 0..100_000 {
            x = step(x, c, pq);
            y = step(step(y, c, pq), c, pq);
            factor = gcd(x.abs_diff(y), pq);
            if factor != 1 {
                break;
            }
        }
        if factor == 1 || factor == pq {
            continue;
        }
        let other = pq / factor;
        if factor.checked_mul(other) != Some(pq) || !is_prime_u64(factor) || !is_prime_u64(other) {
            continue;
        }
        return Ok(if factor < other { (factor, other) } else { (other, factor) });
    }
    Err(PqError::FactorizationFailed)
}

fn random_below<R: RngCore>(limit: u64, rng: &mut R) -> u64 {
    // Rejection sampling avoids modulo bias for the proof-of-work polynomials.
    let zone = u64::MAX - (u64::MAX % limit);
    loop {
        let value = rng.next_u64();
        if value < zone {
            return value % limit;
        }
    }
}

fn step(x: u64, c: u64, modulus: u64) -> u64 {
    ((x as u128 * x as u128 + c as u128) % modulus as u128) as u64
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let remainder = a % b;
        a = b;
        b = remainder;
    }
    a
}

pub fn is_prime_u64(candidate: u64) -> bool {
    if candidate < 2 {
        return false;
    }
    for prime in [2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        if candidate == prime {
            return true;
        }
        if candidate % prime == 0 {
            return false;
        }
    }
    let mut d = candidate - 1;
    let mut s = 0;
    while d & 1 == 0 {
        d >>= 1;
        s += 1;
    }
    // Deterministic for every unsigned 64-bit integer.
    for base in [2u64, 325, 9_375, 28_178, 450_775, 9_780_504, 1_795_265_022] {
        let a = base % candidate;
        if a == 0 {
            continue;
        }
        let mut x = modpow_u64(a, d, candidate);
        if x == 1 || x == candidate - 1 {
            continue;
        }
        let mut witnessed_composite = true;
        for _ in 1..s {
            x = ((x as u128 * x as u128) % candidate as u128) as u64;
            if x == candidate - 1 {
                witnessed_composite = false;
                break;
            }
        }
        if witnessed_composite {
            return false;
        }
    }
    true
}

fn modpow_u64(mut base: u64, mut exponent: u64, modulus: u64) -> u64 {
    let mut result = 1u64;
    while exponent != 0 {
        if exponent & 1 != 0 {
            result = ((result as u128 * base as u128) % modulus as u128) as u64;
        }
        base = ((base as u128 * base as u128) % modulus as u128) as u64;
        exponent >>= 1;
    }
    result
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
    fn factors_ordered_primes() {
        let mut rng = TestRng(7);
        assert_eq!(decompose_pq(53 * 61, &mut rng), Ok((53, 61)));
        assert_eq!(decompose_pq(1_000_003 * 1_000_033, &mut rng), Ok((1_000_003, 1_000_033)));
    }

    #[test]
    fn rejects_primes_and_carmichael_composites() {
        let mut rng = TestRng(1);
        assert_eq!(decompose_pq(1_000_003, &mut rng), Err(PqError::NotComposite));
        assert!(!is_prime_u64(561));
        assert!(is_prime_u64(1_000_003));
        assert!(!is_prime_u64(0));
    }
}
