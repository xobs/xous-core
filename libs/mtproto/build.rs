use std::env;
use std::fs;
use std::path::PathBuf;

#[derive(Debug)]
struct Field {
    name: String,
    ty: String,
    flag: Option<(String, u8)>,
}

#[derive(Debug)]
struct Definition {
    id: u32,
    name: String,
    fields: Vec<Field>,
}

fn main() {
    println!("cargo:rerun-if-changed=telegram.tl");
    println!("cargo:rerun-if-changed=build.rs");
    let schema = fs::read_to_string("telegram.tl").expect("read Telegram TL schema");
    let layer = schema
        .lines()
        .find_map(|line| line.trim().strip_prefix("// Layer:"))
        .expect("schema layer")
        .trim()
        .parse::<u32>()
        .unwrap();
    let mut definitions = Vec::new();
    for line in schema.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with("---") {
            continue;
        }
        if let Some(definition) = parse_definition(line) {
            definitions.push(definition);
        }
    }
    definitions.sort_by_key(|definition| definition.id);
    if env::var_os("CARGO_FEATURE_FULL_SCHEMA").is_none() {
        const CORE: &[&str] = &[
            "initConnection",
            "invokeWithLayer",
            "help.getConfig",
            "config",
            "dcOption",
            "reactionEmpty",
            "reactionEmoji",
            "reactionCustomEmoji",
            "reactionPaid",
            "inputPhoneContact",
            "auth.sentCode",
            "auth.sentCodeTypeApp",
            "account.password",
            "passwordKdfAlgoUnknown",
            "passwordKdfAlgoSHA256SHA256PBKDF2HMACSHA512iter100000SHA256ModPow",
            "securePasswordKdfAlgoUnknown",
            "securePasswordKdfAlgoPBKDF2HMACSHA512iter100000",
        ];
        definitions.retain(|definition| CORE.contains(&definition.name.as_str()));
    }

    let mut output = String::new();
    output.push_str(&format!("pub const LAYER: u32 = {layer};\n"));
    for (index, definition) in definitions.iter().enumerate() {
        output.push_str(&format!("static FIELDS_{index}: &[FieldDef] = &[\n"));
        for field in &definition.fields {
            let flag = field.flag.as_ref().map_or("None".to_string(), |(name, bit)| {
                format!("Some(({:?}, {bit}))", name)
            });
            output.push_str(&format!(
                "    FieldDef {{ name: {:?}, ty: {}, flag: {} }},\n",
                field.name,
                type_expression(&field.ty),
                flag
            ));
        }
        output.push_str("];\n");
    }
    output.push_str("pub static SCHEMA: &[ConstructorDef] = &[\n");
    for (index, definition) in definitions.iter().enumerate() {
        output.push_str(&format!(
            "    ConstructorDef {{ id: 0x{:08x}, name: {:?}, fields: FIELDS_{index} }},\n",
            definition.id, definition.name
        ));
    }
    output.push_str("];\n");
    fs::write(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("telegram_schema.rs"), output).unwrap();
}

fn parse_definition(line: &str) -> Option<Definition> {
    let (left, _) = line.split_once('=')?;
    let mut tokens = left.trim().split_whitespace().peekable();
    let (name, id) = tokens.next()?.split_once('#')?;
    let id = u32::from_str_radix(id, 16).ok()?;
    let mut fields = Vec::new();
    for token in tokens {
        if token.starts_with('{') {
            continue;
        }
        let (name, mut ty) = token.split_once(':')?;
        let mut flag = None;
        if let Some((flags, actual)) = ty.split_once('?') {
            let (flags_name, bit) = flags.split_once('.')?;
            flag = Some((flags_name.to_string(), bit.parse().ok()?));
            ty = actual;
        }
        fields.push(Field { name: name.to_string(), ty: ty.to_string(), flag });
    }
    Some(Definition { id, name: name.to_string(), fields })
}

fn type_expression(ty: &str) -> String {
    let ty = ty.trim_start_matches('%');
    let expression = match ty {
        "#" => "TypeExpr::Flags".to_string(),
        "int" => "TypeExpr::Int".to_string(),
        "long" | "int53" => "TypeExpr::Long".to_string(),
        "double" => "TypeExpr::Double".to_string(),
        "int128" => "TypeExpr::Int128".to_string(),
        "int256" => "TypeExpr::Int256".to_string(),
        "bytes" => "TypeExpr::Bytes".to_string(),
        "string" => "TypeExpr::String".to_string(),
        "Bool" => "TypeExpr::Bool".to_string(),
        "true" => "TypeExpr::True".to_string(),
        _ if ty.starts_with('!') => "TypeExpr::Generic".to_string(),
        _ => {
            if let Some(inner) = ty.strip_prefix("Vector<").and_then(|value| value.strip_suffix('>')) {
                format!("TypeExpr::Vector({})", type_expression(inner))
            } else if let Some(inner) = ty.strip_prefix("vector<").and_then(|value| value.strip_suffix('>')) {
                format!("TypeExpr::Vector({})", type_expression(inner))
            } else {
                format!("TypeExpr::Object({ty:?})")
            }
        }
    };
    if matches!(expression.as_str(), "TypeExpr::Flags" | "TypeExpr::Int" | "TypeExpr::Long" | "TypeExpr::Double" | "TypeExpr::Int128" | "TypeExpr::Int256" | "TypeExpr::Bytes" | "TypeExpr::String" | "TypeExpr::Bool" | "TypeExpr::True" | "TypeExpr::Generic") {
        format!("&{expression}")
    } else if expression.starts_with("TypeExpr::Object") {
        format!("&{expression}")
    } else {
        // Vector references are recursively promoted to static storage.
        format!("&{expression}")
    }
}
