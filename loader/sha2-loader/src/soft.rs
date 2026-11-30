//! Software SHA-512 for targets without the Betrusted hardware SHA engine.
//!
//! This implementation is used on the ESP32-S31, which has no `sha512`
//! peripheral in the Xous hardware model. It follows FIPS 180-4 and is a
//! straightforward, portable Rust implementation; it exists so that the
//! loader's ed25519 image-signature code can run unmodified.
//!
//! Tested against the FIPS 180-4 example vectors (see the `tests` module).

#![forbid(unsafe_code)]

use core::convert::TryInto;

use digest::consts::{U64, U128};
use digest::{BlockInput, FixedOutputDirty, Reset, Update};

const BLOCK_LEN: usize = 128;
const STATE_WORDS: usize = 8;

/// Round constants: first 64 bits of the fractional parts of the cube roots
/// of the first 80 primes (FIPS 180-4, Section 4.2.3).
const K: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

/// Initial hash value: first 64 bits of the fractional parts of the square
/// roots of the first 8 primes (FIPS 180-4, Section 5.3.5).
const H0: [u64; STATE_WORDS] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

#[inline(always)]
fn ch(x: u64, y: u64, z: u64) -> u64 { (x & y) ^ (!x & z) }

#[inline(always)]
fn maj(x: u64, y: u64, z: u64) -> u64 { (x & y) ^ (x & z) ^ (y & z) }

#[inline(always)]
fn big_sigma0(x: u64) -> u64 { x.rotate_right(28) ^ x.rotate_right(34) ^ x.rotate_right(39) }

#[inline(always)]
fn big_sigma1(x: u64) -> u64 { x.rotate_right(14) ^ x.rotate_right(18) ^ x.rotate_right(41) }

#[inline(always)]
fn small_sigma0(x: u64) -> u64 { x.rotate_right(1) ^ x.rotate_right(8) ^ (x >> 7) }

#[inline(always)]
fn small_sigma1(x: u64) -> u64 { x.rotate_right(19) ^ x.rotate_right(61) ^ (x >> 6) }

fn compress(h: &mut [u64; STATE_WORDS], block: &[u8]) {
    debug_assert_eq!(block.len(), BLOCK_LEN);
    let mut w = [0u64; 80];
    for (i, chunk) in block.chunks_exact(8).enumerate() {
        w[i] = u64::from_be_bytes(chunk.try_into().unwrap());
    }
    for i in 16..80 {
        w[i] = small_sigma1(w[i - 2]).wrapping_add(w[i - 7]).wrapping_add(small_sigma0(w[i - 15])).wrapping_add(w[i - 16]);
    }

    let mut a = h[0];
    let mut b = h[1];
    let mut c = h[2];
    let mut d = h[3];
    let mut e = h[4];
    let mut f = h[5];
    let mut g = h[6];
    let mut hh = h[7];

    for i in 0..80 {
        let t1 = hh.wrapping_add(big_sigma1(e)).wrapping_add(ch(e, f, g)).wrapping_add(K[i]).wrapping_add(w[i]);
        let t2 = big_sigma0(a).wrapping_add(maj(a, b, c));
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }

    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    h[2] = h[2].wrapping_add(c);
    h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e);
    h[5] = h[5].wrapping_add(f);
    h[6] = h[6].wrapping_add(g);
    h[7] = h[7].wrapping_add(hh);
}

/// The SHA-512 hash algorithm, software implementation.
#[derive(Clone)]
pub struct Sha512 {
    h: [u64; STATE_WORDS],
    buf: [u8; BLOCK_LEN],
    buf_len: usize,
    total_len: u64, // total message length in bytes; u64 matches SHA-512's 128-bit length field headroom for our use
}

impl Sha512 {
    pub fn new() -> Self { Self::default() }
}

impl Default for Sha512 {
    fn default() -> Self {
        Sha512 { h: H0, buf: [0u8; BLOCK_LEN], buf_len: 0, total_len: 0 }
    }
}

impl Reset for Sha512 {
    fn reset(&mut self) { *self = Self::default(); }
}

impl BlockInput for Sha512 {
    type BlockSize = U128;
}

impl Update for Sha512 {
    fn update(&mut self, input: impl AsRef<[u8]>) {
        let mut input = input.as_ref();
        self.total_len = self.total_len.wrapping_add(input.len() as u64);

        // fill any partial block first
        if self.buf_len > 0 {
            let take = core::cmp::min(BLOCK_LEN - self.buf_len, input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == BLOCK_LEN {
                let block = self.buf;
                compress(&mut self.h, &block);
                self.buf_len = 0;
            }
        }

        if !input.is_empty() {
            let mut chunks = input.chunks_exact(BLOCK_LEN);
            for block in &mut chunks {
                compress(&mut self.h, block);
            }
            let rem = chunks.remainder();
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }
}

impl FixedOutputDirty for Sha512 {
    type OutputSize = U64;

    fn finalize_into_dirty(&mut self, out: &mut digest::Output<Self>) {
        let bit_len = (self.total_len as u128).wrapping_mul(8);

        // append the 0x80 byte, then zeros, then the 128-bit big-endian length,
        // such that the total is a multiple of the block size
        self.update(&[0x80]);
        while self.buf_len != BLOCK_LEN - 16 {
            self.update(&[0u8]);
        }
        self.update(&bit_len.to_be_bytes()); // full 128-bit big-endian bit length
        debug_assert_eq!(self.buf_len, 0);

        for (chunk, word) in out.chunks_exact_mut(8).zip(self.h.iter()) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            s.push_str(&format!("{:02x}", b));
        }
        s
    }

    fn sha512_hex(data: &[u8]) -> String {
        let mut h = Sha512::new();
        digest::Update::update(&mut h, data);
        let out = digest::Digest::finalize(h);
        hex(out.as_slice())
    }

    #[test]
    fn fips180_empty() {
        assert_eq!(
            sha512_hex(b""),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
    }

    #[test]
    fn fips180_abc() {
        assert_eq!(
            sha512_hex(b"abc"),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    #[test]
    fn fips180_448_bits() {
        // "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        assert_eq!(
            sha512_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "204a8fc6dda82f0a0ced7beb8e08a41657c16ef468b228a8279be331a703c33596fd15c13b1b07f9aa1d3bea57789ca031ad85c7a71dd70354ec631238ca3445"
        );
    }

    #[test]
    fn fips180_a_million() {
        let mut h = Sha512::new();
        let block = [b'a'; 1000];
        for _ in 0..1000 {
            digest::Update::update(&mut h, &block);
        }
        let out = digest::Digest::finalize(h);
        assert_eq!(
            hex(out.as_slice()),
            "e718483d0ce769644e2e42c7bc15b4638e1f98b13b2044285632a803afa973ebde0ff244877ea60a4cb0432ce577c31beb009c5c2c49aa2e4eadb217ad8cc09b"
        );
    }

    #[test]
    fn split_updates_match_one_shot() {
        let data = b"The quick brown fox jumps over the lazy dog";
        let mut h = Sha512::new();
        for chunk in data.chunks(7) {
            digest::Update::update(&mut h, chunk);
        }
        let out = digest::Digest::finalize(h);
        assert_eq!(
            hex(out.as_slice()),
            "07e547d9586f6a73f73fbac0435ed76951218fb7d0c8d788a309d785436bbb642e93a252a954f23912547d1e8a3b5ed6e1bfd7097821233fa0538f3db854fee6"
        );
    }
}
