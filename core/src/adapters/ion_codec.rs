//! Plan § 7: JSON ↔ Amazon Ion for the filesystem store's optional Ion
//! formats (feature `ion`). JSON stays the format of the kernel and the
//! vectors; Ion is a storage encoding only.
//!
//! Without a schema, JSON maps to Ion one to one: integers to `int`, other
//! numbers to `float`, strings to `string`, and so on. A CIF schema (the
//! `cif_schema` object: field → `{type, children?, element?}`) adds types:
//! - `decimal`: a decimal string (`-?digits.digits`) → Ion `decimal`.
//! - `datetime`: a timestamp string → Ion `timestamp` (UTC as `Z`).
//! - `null` → a typed null (`null.decimal`, `null.string`, …).
//!
//! A string converts only if Ion prints it back unchanged, so the mapping
//! never loses digits or guesses a date. Reading maps `decimal` and
//! `timestamp` back to their text and every typed null to `null`.
//! Mirrors sdk/typescript/src/adapters/ionCodec.ts.

use crate::adapters::filesystem_ancestor::Format;
use ion_rs::{Element, IonType, Sequence, Struct, Value as Ion, v1_0};
use serde_json::{Map, Number, Value};

/// Encode `value` as Ion. `schema` is a `cif_schema` object (or `None`).
pub fn json_to_ion(value: &Value, schema: Option<&Value>, format: Format) -> Result<Vec<u8>, String> {
    let def = schema.map(|s| serde_json::json!({"type": "object", "children": s}));
    encode(value, def.as_ref(), format)
}

/// `value` in `format`, typed by the field definition `def`.
pub(crate) fn encode(value: &Value, def: Option<&Value>, format: Format) -> Result<Vec<u8>, String> {
    let e = to_element(value, def);
    match format {
        Format::IonText => e.encode_as(v1_0::Text).map(String::into_bytes),
        Format::IonBinary => e.encode_as(v1_0::Binary),
        Format::Json => return serde_json::to_vec(value).map_err(|e| e.to_string()),
    }
    .map_err(|e| e.to_string())
}

/// Decode one Ion value (text or binary) as JSON.
pub fn ion_to_json(bytes: &[u8]) -> Result<Value, String> {
    from_element(&Element::read_one(bytes).map_err(|e| e.to_string())?)
}

/// `value` as Ion, typed by the field definition `def`
/// (`{type, children?, element?}`).
fn to_element(value: &Value, def: Option<&Value>) -> Element {
    let ty = def.and_then(|d| d.get("type")).and_then(Value::as_str);
    match value {
        Value::Null => Ion::Null(match ty {
            Some("decimal") => IonType::Decimal,
            Some("datetime") => IonType::Timestamp,
            Some("string") => IonType::String,
            Some("number") => IonType::Float,
            Some("boolean") => IonType::Bool,
            Some("array") => IonType::List,
            Some("object") => IonType::Struct,
            _ => IonType::Null,
        })
        .into(),
        Value::Bool(b) => (*b).into(),
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => i.into(),
            (_, Some(u)) => u.into(),
            _ => n.as_f64().unwrap_or(f64::NAN).into(),
        },
        Value::String(s) => match ty {
            Some("decimal") if plain_decimal(s) => exact(s, IonType::Decimal),
            Some("datetime") => exact(s, IonType::Timestamp),
            _ => None,
        }
        .unwrap_or_else(|| s.as_str().into()),
        Value::Array(items) => {
            let el = def.and_then(|d| d.get("element"));
            Ion::List(items.iter().map(|v| to_element(v, el)).collect::<Sequence>()).into()
        }
        Value::Object(fields) => {
            let children = def.and_then(|d| d.get("children"));
            Ion::Struct(
                fields
                    .iter()
                    .map(|(k, v)| (k.as_str(), to_element(v, children.and_then(|c| c.get(k)))))
                    .collect::<Struct>(),
            )
            .into()
        }
    }
}

/// `-?digits.digits`: the decimal strings both runtimes print the same way.
fn plain_decimal(s: &str) -> bool {
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit());
    s.strip_prefix('-').unwrap_or(s).split_once('.').is_some_and(|(i, f)| digits(i) && digits(f))
}

/// `s` parsed as Ion text, if it is one value of type `ty` that prints back
/// as exactly `s`.
fn exact(s: &str, ty: IonType) -> Option<Element> {
    let e = Element::read_one(s.as_bytes()).ok()?;
    let printed = match e.value() {
        Ion::Decimal(d) if ty == IonType::Decimal => d.to_string(),
        Ion::Timestamp(t) if ty == IonType::Timestamp => timestamp_text(t),
        _ => return None,
    };
    (printed == s && e.annotations().is_empty()).then_some(e)
}

/// Ion text of `t`, with UTC as `Z` (as ion-js prints it). Ion does not
/// tell `Z` from `+00:00`, so only `Z` strings convert.
fn timestamp_text(t: &ion_rs::Timestamp) -> String {
    let s = t.to_string();
    match s.strip_suffix("+00:00") {
        Some(p) => format!("{p}Z"),
        None => s,
    }
}

fn from_element(e: &Element) -> Result<Value, String> {
    Ok(match e.value() {
        Ion::Null(_) => Value::Null,
        Ion::Bool(b) => Value::Bool(*b),
        Ion::Int(i) => match i.as_i128() {
            Some(n) if i64::try_from(n).is_ok() => Value::from(n as i64),
            Some(n) if u64::try_from(n).is_ok() => Value::from(n as u64),
            _ => return Err(format!("ion: int {i} out of range")),
        },
        Ion::Float(f) => Number::from_f64(*f).map(Value::Number).ok_or_else(|| format!("ion: float {f} is not JSON"))?,
        Ion::Decimal(d) => Value::String(d.to_string()),
        Ion::Timestamp(t) => Value::String(timestamp_text(t)),
        Ion::String(s) => Value::String(s.text().to_string()),
        Ion::Symbol(s) => Value::String(s.text().unwrap_or_default().to_string()),
        Ion::List(seq) | Ion::SExp(seq) => Value::Array(seq.iter().map(from_element).collect::<Result<_, _>>()?),
        Ion::Struct(st) => {
            let mut out = Map::new();
            for (k, v) in st.fields() {
                out.insert(k.text().unwrap_or_default().to_string(), from_element(v)?);
            }
            Value::Object(out)
        }
        Ion::Clob(_) | Ion::Blob(_) => return Err("ion: blobs have no JSON form".into()),
    })
}
