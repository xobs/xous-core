use alloc::{vec, vec::Vec};
use crate::rsa::RsaPublicKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DcSeed {
    pub id: u8,
    pub ipv4: [u8; 4],
    pub port: u16,
}

pub const PRODUCTION_DCS: [DcSeed; 5] = [
    DcSeed { id: 1, ipv4: [149, 154, 175, 53], port: 443 },
    DcSeed { id: 2, ipv4: [149, 154, 167, 41], port: 443 },
    DcSeed { id: 3, ipv4: [149, 154, 175, 100], port: 443 },
    DcSeed { id: 4, ipv4: [149, 154, 167, 91], port: 443 },
    DcSeed { id: 5, ipv4: [91, 108, 56, 130], port: 443 },
];

pub const TEST_DCS: [DcSeed; 3] = [
    DcSeed { id: 1, ipv4: [149, 154, 175, 10], port: 443 },
    DcSeed { id: 2, ipv4: [149, 154, 167, 40], port: 443 },
    DcSeed { id: 3, ipv4: [149, 154, 175, 117], port: 443 },
];

const TEST_MODULUS: &str = "c8c11d635691fac091dd9489aedced2932aa8a0bcefef05fa800892d9b52ed03200865c9e97211cb2ee6c7ae96d3fb0e15aeffd66019b44a08a240cfdd2868a85e1f54d6fa5deaa041f6941ddf302690d61dc476385c2fa655142353cb4e4b59f6e5b6584db76fe8b1370263246c010c93d011014113ebdf987d093f9d37c2be48352d69a1683f8f6e6c2167983c761e3ab169fde5daaa12123fa1beab621e4da5935e9c198f82f35eae583a99386d8110ea6bd1abb0f568759f62694419ea5f69847c43462abef858b4cb5edc84e7b9226cd7bd7e183aa974a712c079dde85b9dc063b8a5c08e8f859c0ee5dcd824c7807f20153361a7f63cfd2a433a1be7f5";
const PRODUCTION_MODULUS: &str = "e8bb3305c0b52c6cf2afdf7637313489e63e05268e5badb601af417786472e5f93b85438968e20e6729a301c0afc121bf7151f834436f7fda680847a66bf64accec78ee21c0b316f0edafe2f41908da7bd1f4a5107638eeb67040ace472a14f90d9f7c2b7def99688ba3073adb5750bb02964902a359fe745d8170e36876d4fd8a5d41b2a76cbff9a13267eb9580b2d06d10357448d20d9da2191cb5d8c93982961cdfdeda629e37f1fb09a0722027696032fe61ed663db7a37f6f263d370f69db53a0dc0a1748bdaaff6209d5645485e6e001d1953255757e4b8e42813347b11da6ab500fd0ace7e6dfa3736199ccaf9397ed0745a427dcfa6cd67bcb1acff3";

pub fn production_keys() -> Vec<RsaPublicKey> { vec![key_from_hex(PRODUCTION_MODULUS)] }
pub fn test_keys() -> Vec<RsaPublicKey> { vec![key_from_hex(TEST_MODULUS)] }

fn key_from_hex(hex: &str) -> RsaPublicKey {
    let bytes = hex.as_bytes();
    let mut modulus = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        modulus.push((nibble(pair[0]) << 4) | nibble(pair[1]));
    }
    RsaPublicKey::new(&modulus, 65537).expect("embedded Telegram RSA key is valid")
}

fn nibble(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => panic!("invalid embedded RSA modulus"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_key_fingerprints_match_reference() {
        assert_eq!(test_keys()[0].fingerprint(), 0xb258_98df_208d_2603);
        assert_eq!(production_keys()[0].fingerprint(), 0xd09d_1d85_de64_fd85);
        assert_eq!(production_keys()[0].modulus_len(), 256);
    }
}
