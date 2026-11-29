use num_traits::ToPrimitive;
use xous_ipc::Buffer;

pub const SERVER_NAME: &str = "_Telegram MTProto client_";
pub const MAX_RPC_SIZE: usize = 4096;

#[derive(Debug, num_derive::FromPrimitive, num_derive::ToPrimitive)]
pub(crate) enum Opcode {
    Invoke = 0,
    SendCode = 1,
    EnterCode = 2,
    EnterPassword = 3,
    BotLogin = 4,
    History = 5,
    SendMessage = 6,
    Status = 7,
    Dialogs = 8,
    Contacts = 9,
    Open = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum TelegramError {
    NoError,
    NotReady,
    Network,
    Rpc(i32),
    ResponseTooLarge,
    InvalidRequest,
    IpcError,
}

#[doc(hidden)]
#[derive(Debug, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct RpcRequest {
    pub body_len: u32,
    pub body: [u8; MAX_RPC_SIZE],
    pub response_len: u32,
    pub response: [u8; MAX_RPC_SIZE],
    pub result: Option<TelegramError>,
}

pub struct TelegramClient {
    conn: xous::CID,
}

impl TelegramClient {
    pub fn new(xns: &xous_names::XousNames) -> Result<Self, xous::Error> {
        Ok(Self { conn: xns.request_connection_blocking(SERVER_NAME)? })
    }

    pub fn invoke(&self, body: &[u8]) -> Result<Vec<u8>, TelegramError> {
        self.exchange(Opcode::Invoke, body, false)
    }

    pub fn send_code(&self, phone: &str) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::SendCode, phone.as_bytes(), false) }
    pub fn enter_code(&self, code: &str) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::EnterCode, code.as_bytes(), false) }
    pub fn enter_password(&self, password: &str) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::EnterPassword, password.as_bytes(), false) }
    pub fn bot_login(&self, token: &str) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::BotLogin, token.as_bytes(), false) }
    pub fn history(&self) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::History, &[], true) }
    pub fn send_message(&self, text: &str) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::SendMessage, text.as_bytes(), false) }
    pub fn status(&self) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::Status, &[], true) }
    pub fn dialogs(&self) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::Dialogs, &[], true) }
    pub fn contacts(&self) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::Contacts, &[], true) }
    pub fn open(&self, selection: &str) -> Result<Vec<u8>, TelegramError> { self.exchange(Opcode::Open, selection.as_bytes(), false) }

    fn exchange(&self, opcode: Opcode, body: &[u8], allow_empty: bool) -> Result<Vec<u8>, TelegramError> {
        if (!allow_empty && body.is_empty()) || body.len() > MAX_RPC_SIZE {
            return Err(TelegramError::InvalidRequest);
        }
        let mut request = RpcRequest {
            body_len: body.len() as u32,
            body: [0; MAX_RPC_SIZE],
            response_len: 0,
            response: [0; MAX_RPC_SIZE],
            result: None,
        };
        request.body[..body.len()].copy_from_slice(body);
        let mut buffer = Buffer::into_buf(request).map_err(|_| TelegramError::IpcError)?;
        buffer.lend_mut(self.conn, opcode.to_u32().unwrap()).map_err(|_| TelegramError::IpcError)?;
        let request = buffer.to_original::<RpcRequest, _>().map_err(|_| TelegramError::IpcError)?;
        match request.result {
            Some(TelegramError::NoError) => {
                let length = request.response_len as usize;
                if length > MAX_RPC_SIZE {
                    Err(TelegramError::IpcError)
                } else {
                    Ok(request.response[..length].to_vec())
                }
            }
            Some(error) => Err(error),
            None => Err(TelegramError::IpcError),
        }
    }
}
