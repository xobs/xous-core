#[cfg(test)]
use alloc::vec;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use crate::schema::{self, TlObject};
use crate::tl::{TlError, TlWriter};

pub const INVOKE_WITH_LAYER: u32 = 0xda9b_0d0d;
pub const INIT_CONNECTION: u32 = 0xc1cd_5ea9;
pub const HELP_GET_CONFIG: u32 = 0xc4f9_186b;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiCredentials {
    pub api_id: i32,
    pub api_hash: String,
}

impl ApiCredentials {
    pub fn from_build_env() -> Option<Self> {
        let api_id = option_env!("TELEGRAM_API_ID")?.parse().ok()?;
        let api_hash = option_env!("TELEGRAM_API_HASH")?.to_string();
        if api_id <= 0 || api_hash.is_empty() {
            None
        } else {
            Some(Self { api_id, api_hash })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInfo {
    pub device_model: String,
    pub system_version: String,
    pub app_version: String,
    pub system_lang_code: String,
    pub lang_pack: String,
    pub lang_code: String,
}

impl Default for ClientInfo {
    fn default() -> Self {
        Self {
            device_model: "ESP32-S31".into(),
            system_version: "Xous".into(),
            app_version: "0.1.0".into(),
            system_lang_code: "en".into(),
            lang_pack: "".into(),
            lang_code: "en".into(),
        }
    }
}

pub fn wrap_init_connection(
    credentials: &ApiCredentials,
    info: &ClientInfo,
    query: &[u8],
) -> Result<Vec<u8>, TlError> {
    let mut writer = TlWriter::new();
    writer.write_constructor(INVOKE_WITH_LAYER);
    writer.write_i32(schema::LAYER as i32);
    writer.write_constructor(INIT_CONNECTION);
    writer.write_u32(0); // no proxy or params
    writer.write_i32(credentials.api_id);
    writer.write_string(&info.device_model)?;
    writer.write_string(&info.system_version)?;
    writer.write_string(&info.app_version)?;
    writer.write_string(&info.system_lang_code)?;
    writer.write_string(&info.lang_pack)?;
    writer.write_string(&info.lang_code)?;
    writer.write_raw(query);
    Ok(writer.into_inner())
}

pub fn help_get_config(credentials: Option<&ApiCredentials>, info: &ClientInfo) -> Vec<u8> {
    let query = HELP_GET_CONFIG.to_le_bytes();
    match credentials {
        Some(credentials) => wrap_init_connection(credentials, info, &query).expect("static initConnection metadata fits TL strings"),
        None => query.to_vec(),
    }
}

pub fn decode_config(body: &[u8]) -> Result<TlObject, schema::SchemaError> {
    let object = schema::decode(body)?;
    if object.name == "config" {
        Ok(object)
    } else {
        Err(schema::SchemaError::UnknownConstructor(object.constructor))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::TlValue;

    #[test]
    fn generated_schema_decodes_nested_init_connection() {
        let credentials = ApiCredentials { api_id: 12345, api_hash: "secret".into() };
        let body = help_get_config(Some(&credentials), &ClientInfo::default());
        let object = schema::decode(&body).unwrap();
        assert_eq!(object.name, "invokeWithLayer");
        assert_eq!(object.field("layer").unwrap().as_i32(), Some(233));
        let init = object.field("query").unwrap().as_object().unwrap();
        assert_eq!(init.name, "initConnection");
        assert_eq!(init.field("api_id").unwrap().as_i32(), Some(12345));
        assert_eq!(init.field("device_model").unwrap().as_str(), Some("ESP32-S31"));
        assert_eq!(init.field("proxy"), Some(&TlValue::Null));
        assert_eq!(init.field("params"), Some(&TlValue::Null));
        assert_eq!(init.field("query").unwrap().as_object().unwrap().name, "help.getConfig");
    }

    #[test]
    fn send_code_can_initialize_connection() {
        let credentials = ApiCredentials { api_id: 12345, api_hash: "secret".into() };
        let request = crate::account::send_code(&credentials, "+6591234567").unwrap();
        let body = wrap_init_connection(&credentials, &ClientInfo::default(), &request).unwrap();
        let mut reader = crate::tl::TlReader::new(&body);
        reader.expect_constructor(INVOKE_WITH_LAYER).unwrap();
        assert_eq!(reader.read_i32().unwrap(), schema::LAYER as i32);
        reader.expect_constructor(INIT_CONNECTION).unwrap();
        assert_eq!(reader.read_u32().unwrap(), 0);
        assert_eq!(reader.read_i32().unwrap(), credentials.api_id);
        for _ in 0..6 {
            reader.read_string().unwrap();
        }
        assert_eq!(reader.read_u32().unwrap(), crate::account::AUTH_SEND_CODE);
    }

    #[test]
    fn credential_free_fallback_is_raw_get_config() {
        assert_eq!(help_get_config(None, &ClientInfo::default()), vec![0x6b, 0x18, 0xf9, 0xc4]);
    }
}
