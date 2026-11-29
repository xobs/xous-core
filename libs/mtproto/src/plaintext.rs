use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaintextError {
    TooShort,
    NonZeroAuthKeyId,
    InvalidLength,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaintextMessage<'a> {
    pub message_id: i64,
    pub body: &'a [u8],
}

pub fn encode(message_id: i64, body: &[u8]) -> Result<Vec<u8>, PlaintextError> {
    let length = i32::try_from(body.len()).map_err(|_| PlaintextError::InvalidLength)?;
    let mut output = Vec::with_capacity(20 + body.len());
    output.extend_from_slice(&0i64.to_le_bytes());
    output.extend_from_slice(&message_id.to_le_bytes());
    output.extend_from_slice(&length.to_le_bytes());
    output.extend_from_slice(body);
    Ok(output)
}

pub fn decode(packet: &[u8]) -> Result<PlaintextMessage<'_>, PlaintextError> {
    if packet.len() < 20 {
        return Err(PlaintextError::TooShort);
    }
    if i64::from_le_bytes(packet[..8].try_into().unwrap()) != 0 {
        return Err(PlaintextError::NonZeroAuthKeyId);
    }
    let message_id = i64::from_le_bytes(packet[8..16].try_into().unwrap());
    let length = i32::from_le_bytes(packet[16..20].try_into().unwrap());
    if length < 0 || length as usize != packet.len() - 20 {
        return Err(PlaintextError::InvalidLength);
    }
    Ok(PlaintextMessage { message_id, body: &packet[20..] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_round_trip_and_validation() {
        let packet = encode(0x1234_5678_9abc, &[1, 2, 3, 4]).unwrap();
        assert_eq!(&packet[..8], &[0; 8]);
        assert_eq!(&packet[16..20], &[4, 0, 0, 0]);
        let decoded = decode(&packet).unwrap();
        assert_eq!(decoded.message_id, 0x1234_5678_9abc);
        assert_eq!(decoded.body, &[1, 2, 3, 4]);
        assert_eq!(decode(&packet[..19]), Err(PlaintextError::TooShort));
        let mut bad = packet.clone();
        bad[0] = 1;
        assert_eq!(decode(&bad), Err(PlaintextError::NonZeroAuthKeyId));
        let mut bad = packet;
        bad[16] = 5;
        assert_eq!(decode(&bad), Err(PlaintextError::InvalidLength));
    }
}
