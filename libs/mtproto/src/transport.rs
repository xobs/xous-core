use alloc::vec::Vec;
#[cfg(test)]
use alloc::vec;

pub const INTERMEDIATE_MARKER: [u8; 4] = [0xee; 4];
pub const DEFAULT_MAX_PACKET: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    EmptyPacket,
    InvalidAlignment,
    PacketTooLarge,
    DecoderFailed,
    LengthOverflow,
}

#[derive(Debug, Clone)]
pub struct IntermediateTransport {
    started: bool,
    maximum_packet: usize,
    input: Vec<u8>,
    position: usize,
    failed: bool,
}

impl Default for IntermediateTransport {
    fn default() -> Self { Self::new(DEFAULT_MAX_PACKET) }
}

impl IntermediateTransport {
    pub fn new(maximum_packet: usize) -> Self {
        Self { started: false, maximum_packet, input: Vec::new(), position: 0, failed: false }
    }

    pub fn resumed(maximum_packet: usize) -> Self {
        Self { started: true, maximum_packet, input: Vec::new(), position: 0, failed: false }
    }

    pub fn encode_packet(&mut self, payload: &[u8]) -> Result<Vec<u8>, TransportError> {
        validate_packet(payload, self.maximum_packet)?;
        let length = u32::try_from(payload.len()).map_err(|_| TransportError::LengthOverflow)?;
        let marker = if self.started { 0 } else { INTERMEDIATE_MARKER.len() };
        let mut output = Vec::with_capacity(marker + 4 + payload.len());
        if !self.started {
            output.extend_from_slice(&INTERMEDIATE_MARKER);
            self.started = true;
        }
        output.extend_from_slice(&length.to_le_bytes());
        output.extend_from_slice(payload);
        Ok(output)
    }

    pub fn receive(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if self.failed {
            return Err(TransportError::DecoderFailed);
        }
        if self.position == self.input.len() {
            self.input.clear();
            self.position = 0;
        } else if self.position != 0 {
            self.input.drain(..self.position);
            self.position = 0;
        }
        self.input.extend_from_slice(bytes);
        Ok(())
    }

    pub fn next_packet(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        if self.failed {
            return Err(TransportError::DecoderFailed);
        }
        let remaining = &self.input[self.position..];
        if remaining.len() < 4 {
            return Ok(None);
        }
        let length = u32::from_le_bytes(remaining[..4].try_into().unwrap()) as usize;
        if length == 0 || length & 3 != 0 || length > self.maximum_packet {
            self.failed = true;
            self.input.clear();
            self.position = 0;
            return Err(if length > self.maximum_packet {
                TransportError::PacketTooLarge
            } else if length == 0 {
                TransportError::EmptyPacket
            } else {
                TransportError::InvalidAlignment
            });
        }
        if remaining.len() < 4 + length {
            return Ok(None);
        }
        let packet = remaining[4..4 + length].to_vec();
        self.position += 4 + length;
        if self.position == self.input.len() {
            self.input.clear();
            self.position = 0;
        }
        Ok(Some(packet))
    }

    pub fn input_is_empty(&self) -> bool { self.position == self.input.len() }
}

fn validate_packet(payload: &[u8], maximum: usize) -> Result<(), TransportError> {
    if payload.is_empty() {
        Err(TransportError::EmptyPacket)
    } else if payload.len() & 3 != 0 {
        Err(TransportError::InvalidAlignment)
    } else if payload.len() > maximum {
        Err(TransportError::PacketTooLarge)
    } else {
        Ok(())
    }
}

#[cfg(feature = "std")]
pub mod io {
    use super::*;
    use std::io::{self, Read, Write};

    fn invalid_data(error: TransportError) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, format!("MTProto transport: {error:?}"))
    }

    pub fn write_packet<W: Write>(transport: &mut IntermediateTransport, writer: &mut W, payload: &[u8]) -> io::Result<()> {
        let packet = transport.encode_packet(payload).map_err(invalid_data)?;
        writer.write_all(&packet)?;
        writer.flush()
    }

    pub fn read_packet<R: Read>(transport: &mut IntermediateTransport, reader: &mut R) -> io::Result<Option<Vec<u8>>> {
        if let Some(packet) = transport.next_packet().map_err(invalid_data)? {
            return Ok(Some(packet));
        }
        let mut buffer = [0u8; 8192];
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                return if transport.input_is_empty() {
                    Ok(None)
                } else {
                    Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated MTProto intermediate frame"))
                };
            }
            transport.receive(&buffer[..count]).map_err(invalid_data)?;
            if let Some(packet) = transport.next_packet().map_err(invalid_data)? {
                return Ok(Some(packet));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_and_streaming_frames() {
        let mut transport = IntermediateTransport::default();
        let first = transport.encode_packet(&[1, 2, 3, 4]).unwrap();
        assert_eq!(&first[..4], &INTERMEDIATE_MARKER);
        assert_eq!(&first[4..8], &[4, 0, 0, 0]);
        let second = transport.encode_packet(&[5, 6, 7, 8]).unwrap();
        assert_eq!(&second[..4], &[4, 0, 0, 0]);

        let mut wire = first[4..].to_vec();
        wire.extend_from_slice(&second);
        let mut decoder = IntermediateTransport::default();
        for byte in wire {
            decoder.receive(&[byte]).unwrap();
        }
        assert_eq!(decoder.next_packet().unwrap(), Some(vec![1, 2, 3, 4]));
        assert_eq!(decoder.next_packet().unwrap(), Some(vec![5, 6, 7, 8]));
        assert_eq!(decoder.next_packet().unwrap(), None);
    }

    #[test]
    fn invalid_lengths_are_bounded_and_sticky() {
        let mut transport = IntermediateTransport::new(16);
        assert_eq!(transport.encode_packet(&[0; 20]), Err(TransportError::PacketTooLarge));
        transport.receive(&[20, 0, 0, 0]).unwrap();
        assert_eq!(transport.next_packet(), Err(TransportError::PacketTooLarge));
        assert_eq!(transport.next_packet(), Err(TransportError::DecoderFailed));
        assert_eq!(IntermediateTransport::default().encode_packet(&[1, 2]), Err(TransportError::InvalidAlignment));
    }

    #[cfg(feature = "std")]
    #[test]
    fn blocking_io_handles_eof_and_truncation() {
        let mut encoder = IntermediateTransport::default();
        let mut wire = Vec::new();
        io::write_packet(&mut encoder, &mut wire, &[1, 2, 3, 4]).unwrap();
        io::write_packet(&mut encoder, &mut wire, &[5, 6, 7, 8]).unwrap();
        let mut cursor = std::io::Cursor::new(&wire[4..]);
        let mut decoder = IntermediateTransport::default();
        assert_eq!(io::read_packet(&mut decoder, &mut cursor).unwrap(), Some(vec![1, 2, 3, 4]));
        assert_eq!(io::read_packet(&mut decoder, &mut cursor).unwrap(), Some(vec![5, 6, 7, 8]));
        assert_eq!(io::read_packet(&mut decoder, &mut cursor).unwrap(), None);
        let mut truncated = std::io::Cursor::new(vec![4, 0, 0, 0, 1]);
        let mut decoder = IntermediateTransport::default();
        assert_eq!(io::read_packet(&mut decoder, &mut truncated).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    }
}
