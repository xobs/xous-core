pub mod store;

use num_traits::ToPrimitive;
use xous_ipc::Buffer;

pub const SERVER_NAME: &str = "_Telegram MTProto KV store_";
pub const MAX_KEY_LEN: usize = 64;
pub const MAX_VALUE_LEN: usize = 2048;

#[doc(hidden)]
#[derive(Debug, num_derive::FromPrimitive, num_derive::ToPrimitive)]
pub enum Opcode {
    Get = 0,
    Set = 1,
    Delete = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum KvError {
    NoError,
    NotFound,
    InvalidKey,
    ValueTooLong,
    Storage,
    Corrupt,
    Full,
    IpcError,
}

#[doc(hidden)]
#[derive(Debug, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct KvRequest {
    pub key_len: u32,
    pub value_len: u32,
    pub key: [u8; MAX_KEY_LEN],
    pub value: [u8; MAX_VALUE_LEN],
    pub result: Option<KvError>,
}

impl KvRequest {
    fn new(key: &[u8], value: &[u8]) -> Self {
        let mut request = Self {
            key_len: key.len() as u32,
            value_len: value.len() as u32,
            key: [0; MAX_KEY_LEN],
            value: [0; MAX_VALUE_LEN],
            result: None,
        };
        request.key[..key.len()].copy_from_slice(key);
        request.value[..value.len()].copy_from_slice(value);
        request
    }
}

pub struct KvClient {
    conn: xous::CID,
}

impl KvClient {
    pub fn new(xns: &xous_names::XousNames) -> Result<Self, xous::Error> {
        Ok(Self { conn: xns.request_connection_blocking(SERVER_NAME)? })
    }

    fn exchange(&self, opcode: Opcode, request: KvRequest) -> Result<KvRequest, KvError> {
        let mut buf = Buffer::into_buf(request).map_err(|_| KvError::IpcError)?;
        buf.lend_mut(self.conn, opcode.to_u32().unwrap()).map_err(|_| KvError::IpcError)?;
        buf.to_original::<KvRequest, _>().map_err(|_| KvError::IpcError)
    }

    fn result(request: &KvRequest) -> Result<(), KvError> {
        match request.result {
            Some(KvError::NoError) => Ok(()),
            Some(error) => Err(error),
            None => Err(KvError::IpcError),
        }
    }

    pub fn get(&self, key: &str) -> Result<Vec<u8>, KvError> {
        if key.is_empty() || key.len() > MAX_KEY_LEN {
            return Err(KvError::InvalidKey);
        }
        let request = self.exchange(Opcode::Get, KvRequest::new(key.as_bytes(), &[]))?;
        Self::result(&request)?;
        let len = request.value_len as usize;
        if len > MAX_VALUE_LEN {
            return Err(KvError::Corrupt);
        }
        Ok(request.value[..len].to_vec())
    }

    pub fn set(&self, key: &str, value: &[u8]) -> Result<(), KvError> {
        if key.is_empty() || key.len() > MAX_KEY_LEN {
            return Err(KvError::InvalidKey);
        }
        if value.len() > MAX_VALUE_LEN {
            return Err(KvError::ValueTooLong);
        }
        let request = self.exchange(Opcode::Set, KvRequest::new(key.as_bytes(), value))?;
        Self::result(&request)
    }

    pub fn delete(&self, key: &str) -> Result<(), KvError> {
        if key.is_empty() || key.len() > MAX_KEY_LEN {
            return Err(KvError::InvalidKey);
        }
        let request = self.exchange(Opcode::Delete, KvRequest::new(key.as_bytes(), &[]))?;
        Self::result(&request)
    }
}
