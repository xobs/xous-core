use alloc::vec::Vec;
use core::str;

pub const BOOL_TRUE: u32 = 0x9972_75b5;
pub const BOOL_FALSE: u32 = 0xbc79_9737;
pub const VECTOR: u32 = 0x1cb5_c415;
const MAX_BYTES_LEN: usize = 0x00ff_ffff;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlError {
    UnexpectedEof,
    UnexpectedConstructor { expected: u32, actual: u32 },
    InvalidPadding,
    InvalidUtf8,
    InvalidBool(u32),
    LengthOverflow,
    VectorTooLong,
    TrailingData,
}

#[derive(Debug, Default, Clone)]
pub struct TlWriter {
    bytes: Vec<u8>,
}

impl TlWriter {
    pub fn new() -> Self { Self { bytes: Vec::new() } }
    pub fn with_capacity(capacity: usize) -> Self { Self { bytes: Vec::with_capacity(capacity) } }
    pub fn as_slice(&self) -> &[u8] { &self.bytes }
    pub fn len(&self) -> usize { self.bytes.len() }
    pub fn is_empty(&self) -> bool { self.bytes.is_empty() }
    pub fn into_inner(self) -> Vec<u8> { self.bytes }

    pub fn write_raw(&mut self, bytes: &[u8]) { self.bytes.extend_from_slice(bytes); }
    pub fn write_u8(&mut self, value: u8) { self.bytes.push(value); }
    pub fn write_i32(&mut self, value: i32) { self.write_u32(value as u32); }
    pub fn write_u32(&mut self, value: u32) { self.write_raw(&value.to_le_bytes()); }
    pub fn write_constructor(&mut self, constructor: u32) { self.write_u32(constructor); }
    pub fn write_i64(&mut self, value: i64) { self.write_u64(value as u64); }
    pub fn write_u64(&mut self, value: u64) { self.write_raw(&value.to_le_bytes()); }
    pub fn write_f64(&mut self, value: f64) { self.write_raw(&value.to_bits().to_le_bytes()); }

    /// MTProto int128 and int256 values are fixed-width little-endian words.
    pub fn write_int128(&mut self, value: &[u8; 16]) { self.write_raw(value); }
    pub fn write_int256(&mut self, value: &[u8; 32]) { self.write_raw(value); }

    pub fn write_bool(&mut self, value: bool) {
        self.write_constructor(if value { BOOL_TRUE } else { BOOL_FALSE });
    }

    pub fn write_bytes(&mut self, value: &[u8]) -> Result<(), TlError> {
        if value.len() > MAX_BYTES_LEN {
            return Err(TlError::LengthOverflow);
        }
        if value.len() < 254 {
            self.write_u8(value.len() as u8);
            self.write_raw(value);
            self.pad(1 + value.len());
        } else {
            self.write_u8(254);
            self.write_raw(&(value.len() as u32).to_le_bytes()[..3]);
            self.write_raw(value);
            self.pad(4 + value.len());
        }
        Ok(())
    }

    pub fn write_string(&mut self, value: &str) -> Result<(), TlError> {
        self.write_bytes(value.as_bytes())
    }

    pub fn write_vector_header(&mut self, count: usize) -> Result<(), TlError> {
        let count = u32::try_from(count).map_err(|_| TlError::LengthOverflow)?;
        self.write_constructor(VECTOR);
        self.write_u32(count);
        Ok(())
    }

    fn pad(&mut self, unpadded: usize) {
        let padding = (4 - (unpadded & 3)) & 3;
        self.bytes.resize(self.bytes.len() + padding, 0);
    }
}

#[derive(Debug, Clone)]
pub struct TlReader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> TlReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self { Self { bytes, position: 0 } }
    pub fn position(&self) -> usize { self.position }
    pub fn remaining(&self) -> usize { self.bytes.len() - self.position }
    pub fn is_empty(&self) -> bool { self.remaining() == 0 }

    pub fn finish(self) -> Result<(), TlError> {
        if self.is_empty() { Ok(()) } else { Err(TlError::TrailingData) }
    }

    pub fn read_raw(&mut self, length: usize) -> Result<&'a [u8], TlError> {
        let end = self.position.checked_add(length).ok_or(TlError::UnexpectedEof)?;
        if end > self.bytes.len() {
            return Err(TlError::UnexpectedEof);
        }
        let result = &self.bytes[self.position..end];
        self.position = end;
        Ok(result)
    }

    pub fn read_u8(&mut self) -> Result<u8, TlError> { Ok(self.read_raw(1)?[0]) }
    pub fn read_i32(&mut self) -> Result<i32, TlError> { Ok(self.read_u32()? as i32) }
    pub fn read_u32(&mut self) -> Result<u32, TlError> {
        Ok(u32::from_le_bytes(self.read_raw(4)?.try_into().unwrap()))
    }
    pub fn read_constructor(&mut self) -> Result<u32, TlError> { self.read_u32() }
    pub fn read_i64(&mut self) -> Result<i64, TlError> { Ok(self.read_u64()? as i64) }
    pub fn read_u64(&mut self) -> Result<u64, TlError> {
        Ok(u64::from_le_bytes(self.read_raw(8)?.try_into().unwrap()))
    }
    pub fn read_f64(&mut self) -> Result<f64, TlError> { Ok(f64::from_bits(self.read_u64()?)) }

    pub fn read_int128(&mut self) -> Result<[u8; 16], TlError> {
        Ok(self.read_raw(16)?.try_into().unwrap())
    }
    pub fn read_int256(&mut self) -> Result<[u8; 32], TlError> {
        Ok(self.read_raw(32)?.try_into().unwrap())
    }

    pub fn expect_constructor(&mut self, expected: u32) -> Result<(), TlError> {
        let actual = self.read_constructor()?;
        if actual == expected {
            Ok(())
        } else {
            Err(TlError::UnexpectedConstructor { expected, actual })
        }
    }

    pub fn read_bool(&mut self) -> Result<bool, TlError> {
        match self.read_constructor()? {
            BOOL_TRUE => Ok(true),
            BOOL_FALSE => Ok(false),
            other => Err(TlError::InvalidBool(other)),
        }
    }

    pub fn read_bytes(&mut self) -> Result<&'a [u8], TlError> {
        let first = self.read_u8()?;
        let (length, header) = if first < 254 {
            (first as usize, 1)
        } else if first == 254 {
            let length = self.read_raw(3)?;
            (length[0] as usize | (length[1] as usize) << 8 | (length[2] as usize) << 16, 4)
        } else {
            return Err(TlError::InvalidPadding);
        };
        let value = self.read_raw(length)?;
        let padding = (4 - ((header + length) & 3)) & 3;
        if self.read_raw(padding)?.iter().any(|byte| *byte != 0) {
            return Err(TlError::InvalidPadding);
        }
        Ok(value)
    }

    pub fn read_string(&mut self) -> Result<&'a str, TlError> {
        str::from_utf8(self.read_bytes()?).map_err(|_| TlError::InvalidUtf8)
    }

    pub fn read_vector_header(&mut self, maximum: usize) -> Result<usize, TlError> {
        self.expect_constructor(VECTOR)?;
        let count = self.read_u32()? as usize;
        if count > maximum {
            Err(TlError::VectorTooLong)
        } else {
            Ok(count)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn req_pq_nonce_matches_wire_example() {
        let nonce = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let mut writer = TlWriter::new();
        writer.write_constructor(0xbe7e_8ef1); // req_pq_multi
        writer.write_int128(&nonce);
        let encoded = writer.into_inner();
        assert_eq!(&encoded[..4], &[0xf1, 0x8e, 0x7e, 0xbe]);
        assert_eq!(&encoded[4..], &nonce);

        let mut reader = TlReader::new(&encoded);
        reader.expect_constructor(0xbe7e_8ef1).unwrap();
        assert_eq!(reader.read_int128().unwrap(), nonce);
        reader.finish().unwrap();
    }

    #[test]
    fn bools_match_tl_wire_constructors() {
        let mut writer = TlWriter::new();
        writer.write_bool(true);
        writer.write_bool(false);
        assert_eq!(writer.as_slice(), &[0xb5, 0x75, 0x72, 0x99, 0x37, 0x97, 0x79, 0xbc]);
        let mut reader = TlReader::new(writer.as_slice());
        assert!(reader.read_bool().unwrap());
        assert!(!reader.read_bool().unwrap());
        reader.finish().unwrap();
    }

    #[test]
    fn primitives_round_trip() {
        let int128 = [0x12; 16];
        let int256 = [0x34; 32];
        let mut writer = TlWriter::new();
        writer.write_i32(-12345);
        writer.write_i64(-0x1234_5678_9abc);
        writer.write_f64(13.25);
        writer.write_int128(&int128);
        writer.write_int256(&int256);
        writer.write_bool(true);
        writer.write_bool(false);
        let encoded = writer.into_inner();
        let mut reader = TlReader::new(&encoded);
        assert_eq!(reader.read_i32().unwrap(), -12345);
        assert_eq!(reader.read_i64().unwrap(), -0x1234_5678_9abc);
        assert_eq!(reader.read_f64().unwrap(), 13.25);
        assert_eq!(reader.read_int128().unwrap(), int128);
        assert_eq!(reader.read_int256().unwrap(), int256);
        assert!(reader.read_bool().unwrap());
        assert!(!reader.read_bool().unwrap());
        reader.finish().unwrap();
    }

    #[test]
    fn short_and_long_byte_strings_have_exact_padding() {
        let mut writer = TlWriter::new();
        writer.write_string("hello").unwrap();
        assert_eq!(writer.as_slice(), b"\x05hello\0\0");
        let long = vec![0x5a; 254];
        writer.write_bytes(&long).unwrap();
        let encoded = writer.into_inner();
        let long_start = 8;
        assert_eq!(&encoded[long_start..long_start + 4], &[254, 254, 0, 0]);
        assert_eq!(&encoded[long_start + 4 + 254..], &[0, 0]);

        let mut reader = TlReader::new(&encoded);
        assert_eq!(reader.read_string().unwrap(), "hello");
        assert_eq!(reader.read_bytes().unwrap(), &long);
        reader.finish().unwrap();
    }

    #[test]
    fn vector_header_enforces_constructor_and_limit() {
        let mut writer = TlWriter::new();
        writer.write_vector_header(2).unwrap();
        writer.write_i32(10);
        writer.write_i32(20);
        let encoded = writer.into_inner();
        assert_eq!(&encoded[..4], &[0x15, 0xc4, 0xb5, 0x1c]);
        let mut reader = TlReader::new(&encoded);
        assert_eq!(reader.read_vector_header(2).unwrap(), 2);
        assert_eq!(reader.read_i32().unwrap(), 10);
        assert_eq!(reader.read_i32().unwrap(), 20);
        reader.finish().unwrap();
        let mut reader = TlReader::new(&encoded);
        assert_eq!(reader.read_vector_header(1), Err(TlError::VectorTooLong));
    }

    #[test]
    fn malformed_inputs_are_rejected() {
        let mut reader = TlReader::new(&[3, b'a']);
        assert_eq!(reader.read_bytes(), Err(TlError::UnexpectedEof));
        let mut reader = TlReader::new(&[1, b'a', 1, 0]);
        assert_eq!(reader.read_bytes(), Err(TlError::InvalidPadding));
        let mut reader = TlReader::new(&[1, 0xff, 0, 0]);
        assert_eq!(reader.read_string(), Err(TlError::InvalidUtf8));
        let mut reader = TlReader::new(&[0, 0]);
        assert_eq!(reader.read_u32(), Err(TlError::UnexpectedEof));
        let mut reader = TlReader::new(&[1, 2, 3, 4]);
        assert_eq!(reader.expect_constructor(5), Err(TlError::UnexpectedConstructor { expected: 5, actual: 0x0403_0201 }));
        let reader = TlReader::new(&[0]);
        assert_eq!(reader.finish(), Err(TlError::TrailingData));
    }
}
