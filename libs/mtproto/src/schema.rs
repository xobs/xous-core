use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use crate::tl::{TlError, TlReader};

#[derive(Debug, Clone, Copy)]
pub struct FieldDef {
    pub name: &'static str,
    pub ty: &'static TypeExpr,
    pub flag: Option<(&'static str, u8)>,
}

#[derive(Debug, Clone, Copy)]
pub struct ConstructorDef {
    pub id: u32,
    pub name: &'static str,
    pub fields: &'static [FieldDef],
}

#[derive(Debug, Clone, Copy)]
pub enum TypeExpr {
    Flags,
    Int,
    Long,
    Double,
    Int128,
    Int256,
    Bytes,
    String,
    Bool,
    True,
    Object(&'static str),
    Vector(&'static TypeExpr),
    Generic,
}

include!(concat!(env!("OUT_DIR"), "/telegram_schema.rs"));

#[derive(Debug, Clone, PartialEq)]
pub enum TlValue {
    Null,
    Flags(u32),
    Int(i32),
    Long(i64),
    Double(f64),
    Int128([u8; 16]),
    Int256([u8; 32]),
    Bytes(Vec<u8>),
    String(String),
    Bool(bool),
    Object(TlObject),
    Vector(Vec<TlValue>),
}

impl TlValue {
    pub fn as_i32(&self) -> Option<i32> { if let Self::Int(value) = self { Some(*value) } else { None } }
    pub fn as_i64(&self) -> Option<i64> { if let Self::Long(value) = self { Some(*value) } else { None } }
    pub fn as_str(&self) -> Option<&str> { if let Self::String(value) = self { Some(value) } else { None } }
    pub fn as_bool(&self) -> Option<bool> { if let Self::Bool(value) = self { Some(*value) } else { None } }
    pub fn as_object(&self) -> Option<&TlObject> { if let Self::Object(value) = self { Some(value) } else { None } }
    pub fn as_vector(&self) -> Option<&[TlValue]> { if let Self::Vector(value) = self { Some(value) } else { None } }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TlObject {
    pub name: &'static str,
    pub constructor: u32,
    pub fields: Vec<(&'static str, TlValue)>,
}

impl TlObject {
    pub fn field(&self, name: &str) -> Option<&TlValue> {
        self.fields.iter().find(|(field_name, _)| *field_name == name).map(|(_, value)| value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaError {
    Tl(TlError),
    UnknownConstructor(u32),
}
impl From<TlError> for SchemaError { fn from(value: TlError) -> Self { Self::Tl(value) } }

pub fn find_constructor(id: u32) -> Option<&'static ConstructorDef> {
    SCHEMA.binary_search_by_key(&id, |definition| definition.id).ok().map(|index| &SCHEMA[index])
}

pub fn decode(bytes: &[u8]) -> Result<TlObject, SchemaError> {
    let mut reader = TlReader::new(bytes);
    let object = decode_object(&mut reader)?;
    reader.finish()?;
    Ok(object)
}

pub fn decode_object(reader: &mut TlReader<'_>) -> Result<TlObject, SchemaError> {
    let constructor = reader.read_constructor()?;
    let definition = find_constructor(constructor).ok_or(SchemaError::UnknownConstructor(constructor))?;
    let mut flags = BTreeMap::new();
    let mut fields = Vec::with_capacity(definition.fields.len());
    for field in definition.fields {
        if let Some((flag_name, bit)) = field.flag {
            let enabled = flags.get(flag_name).is_some_and(|value: &u32| value & (1 << bit) != 0);
            if !enabled {
                fields.push((field.name, TlValue::Null));
                continue;
            }
        }
        let value = decode_value(reader, field.ty)?;
        if let TlValue::Flags(value) = value {
            flags.insert(field.name, value);
        }
        fields.push((field.name, value));
    }
    Ok(TlObject { name: definition.name, constructor, fields })
}

fn decode_value(reader: &mut TlReader<'_>, ty: &TypeExpr) -> Result<TlValue, SchemaError> {
    Ok(match ty {
        TypeExpr::Flags => TlValue::Flags(reader.read_u32()?),
        TypeExpr::Int => TlValue::Int(reader.read_i32()?),
        TypeExpr::Long => TlValue::Long(reader.read_i64()?),
        TypeExpr::Double => TlValue::Double(reader.read_f64()?),
        TypeExpr::Int128 => TlValue::Int128(reader.read_int128()?),
        TypeExpr::Int256 => TlValue::Int256(reader.read_int256()?),
        TypeExpr::Bytes => TlValue::Bytes(reader.read_bytes()?.to_vec()),
        TypeExpr::String => TlValue::String(reader.read_string()?.into()),
        TypeExpr::Bool => TlValue::Bool(reader.read_bool()?),
        TypeExpr::True => TlValue::Bool(true),
        TypeExpr::Object(_) | TypeExpr::Generic => TlValue::Object(decode_object(reader)?),
        TypeExpr::Vector(inner) => {
            let count = reader.read_vector_header(4096)?;
            let mut values = Vec::with_capacity(count);
            for _ in 0..count {
                values.push(decode_value(reader, inner)?);
            }
            TlValue::Vector(values)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tl::TlWriter;

    #[test]
    fn generated_schema_is_complete_and_searchable() {
        assert_eq!(LAYER, 233);
        #[cfg(feature = "full-schema")]
        assert!(SCHEMA.len() > 1000);
        #[cfg(not(feature = "full-schema"))]
        assert!(SCHEMA.len() >= 8);
        let get_config = SCHEMA.iter().find(|definition| definition.name == "help.getConfig").unwrap();
        assert_eq!(get_config.id, 0xc4f9_186b);
        assert!(get_config.fields.is_empty());
        let body = [0x6b, 0x18, 0xf9, 0xc4];
        let object = decode(&body).unwrap();
        assert_eq!(object.name, "help.getConfig");
        assert_eq!(decode(&[0, 0, 0, 0]), Err(SchemaError::UnknownConstructor(0)));
    }

    #[test]
    fn generated_primitive_and_vector_decoding() {
        let mut writer = TlWriter::new();
        writer.write_constructor(0x6a1d_c4be); // inputPhoneContact, layer 233
        writer.write_u32(0);
        writer.write_i64(7);
        writer.write_string("+10000000000").unwrap();
        writer.write_string("Test").unwrap();
        writer.write_string("User").unwrap();
        let object = decode(writer.as_slice()).unwrap();
        assert_eq!(object.name, "inputPhoneContact");
        assert_eq!(object.field("client_id").unwrap().as_i64(), Some(7));
        assert_eq!(object.field("first_name").unwrap().as_str(), Some("Test"));
    }
}
