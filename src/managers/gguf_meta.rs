//! Format reference: GGUF v2/v3,
//! little-endian. v1 (32-bit lengths) is not supported; every transcribe-cpp
//! model is v3.

use std::collections::HashMap;

const GGUF_MAGIC: u32 = 0x4655_4747;

const T_UINT8: u32 = 0;
const T_INT8: u32 = 1;
const T_UINT16: u32 = 2;
const T_INT16: u32 = 3;
const T_UINT32: u32 = 4;
const T_INT32: u32 = 5;
const T_FLOAT32: u32 = 6;
const T_BOOL: u32 = 7;
const T_STRING: u32 = 8;
const T_ARRAY: u32 = 9;
const T_UINT64: u32 = 10;
const T_INT64: u32 = 11;
const T_FLOAT64: u32 = 12;

const MAX_STRING_LEN: usize = 64 * 1024 * 1024;
const MAX_ARRAY_LEN: u64 = 16 * 1024 * 1024;
const MAX_STORED_ARRAY_LEN: u64 = 4096;
const MAX_KV_COUNT: u64 = 1_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum GgufValue {
    Bool(bool),
    String(String),
    Array(Vec<GgufValue>),
    UnreadNumber,
}

impl GgufValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            GgufValue::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            GgufValue::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_string_array(&self) -> Option<Vec<String>> {
        match self {
            GgufValue::Array(items) => items
                .iter()
                .map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GgufMetadata {
    pub kv: HashMap<String, GgufValue>,
}

impl GgufMetadata {
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.kv.get(key).and_then(GgufValue::as_str)
    }
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.kv.get(key).and_then(GgufValue::as_bool)
    }
    pub fn get_string_array(&self, key: &str) -> Option<Vec<String>> {
        self.kv.get(key).and_then(GgufValue::as_string_array)
    }
}

#[derive(Debug)]
pub enum GgufError {
    NotGguf,
    UnsupportedVersion(u32),
    Truncated { needed: usize },
    Malformed(&'static str),
}

impl std::fmt::Display for GgufError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GgufError::NotGguf => write!(f, "not a GGUF file"),
            GgufError::UnsupportedVersion(v) => write!(f, "unsupported GGUF version {v}"),
            GgufError::Truncated { needed } => {
                write!(f, "buffer truncated, need at least {needed} bytes")
            }
            GgufError::Malformed(why) => write!(f, "malformed GGUF: {why}"),
        }
    }
}
impl std::error::Error for GgufError {}

struct ByteCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        ByteCursor { buf, pos: 0 }
    }

    fn truncated(&self, more: usize) -> GgufError {
        GgufError::Truncated {
            needed: self.pos.saturating_add(more),
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], GgufError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(GgufError::Malformed("length overflow"))?;
        if end > self.buf.len() {
            return Err(self.truncated(n));
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, GgufError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, GgufError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn string_len(&mut self) -> Result<usize, GgufError> {
        let len = usize::try_from(self.u64()?)
            .map_err(|_| GgufError::Malformed("string length too large"))?;
        if len > MAX_STRING_LEN {
            return Err(GgufError::Malformed("string length too large"));
        }
        Ok(len)
    }

    /// A GGUF string: u64 length followed by that many UTF-8 bytes.
    fn string(&mut self) -> Result<String, GgufError> {
        let len = self.string_len()?;
        let bytes = self.take(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn skip_string(&mut self) -> Result<(), GgufError> {
        let len = self.string_len()?;
        self.take(len)?;
        Ok(())
    }
}

fn read_value(cur: &mut ByteCursor, value_type: u32) -> Result<GgufValue, GgufError> {
    Ok(match value_type {
        // GGUF stores bools as a single byte; some producers use a small integer type instead.
        T_BOOL | T_UINT8 | T_INT8 => GgufValue::Bool(cur.take(1)?[0] != 0),
        T_UINT32 | T_INT32 => GgufValue::Bool(cur.u32()? != 0),
        T_STRING => GgufValue::String(cur.string()?),
        T_ARRAY => {
            let elem_type = cur.u32()?;
            if elem_type == T_ARRAY {
                return Err(GgufError::Malformed("nested arrays are not allowed"));
            }
            let len = cur.u64()?;
            if len > MAX_STORED_ARRAY_LEN {
                return Err(GgufError::Malformed("stored array length too large"));
            }
            let mut items = Vec::with_capacity(len.min(1024) as usize);
            for _ in 0..len {
                items.push(read_value(cur, elem_type)?);
            }
            GgufValue::Array(items)
        }
        _ => {
            skip_value(cur, value_type)?;
            GgufValue::UnreadNumber
        }
    })
}

fn scalar_size(value_type: u32) -> Option<usize> {
    match value_type {
        T_UINT8 | T_INT8 | T_BOOL => Some(1),
        T_UINT16 | T_INT16 => Some(2),
        T_UINT32 | T_INT32 | T_FLOAT32 => Some(4),
        T_UINT64 | T_INT64 | T_FLOAT64 => Some(8),
        _ => None,
    }
}

fn skip_value(cur: &mut ByteCursor, value_type: u32) -> Result<(), GgufError> {
    if let Some(size) = scalar_size(value_type) {
        cur.take(size)?;
        return Ok(());
    }

    match value_type {
        T_STRING => cur.skip_string(),
        T_ARRAY => {
            let elem_type = cur.u32()?;
            if elem_type == T_ARRAY {
                return Err(GgufError::Malformed("nested arrays are not allowed"));
            }
            let len = cur.u64()?;
            if len > MAX_ARRAY_LEN {
                return Err(GgufError::Malformed("array length too large"));
            }

            if let Some(size) = scalar_size(elem_type) {
                let bytes = usize::try_from(len)
                    .ok()
                    .and_then(|len| len.checked_mul(size))
                    .ok_or(GgufError::Malformed("length overflow"))?;
                cur.take(bytes)?;
            } else if elem_type == T_STRING {
                for _ in 0..len {
                    cur.skip_string()?;
                }
            } else {
                return Err(GgufError::Malformed("unknown array element type"));
            }
            Ok(())
        }
        _ => Err(GgufError::Malformed("unknown value type")),
    }
}

#[cfg(test)]
pub fn parse_header(bytes: &[u8], wanted_keys: &[&str]) -> Result<GgufMetadata, GgufError> {
    parse_header_while(bytes, wanted_keys, |_, _| true)
}

/// Reads the `wanted_keys` and skips the rest. It returns once it has them all, or once
/// `keep_going` returns false for one, with that key as the last it read.
pub fn parse_header_while(
    bytes: &[u8],
    wanted_keys: &[&str],
    keep_going: impl Fn(&str, &GgufValue) -> bool,
) -> Result<GgufMetadata, GgufError> {
    let mut cur = ByteCursor::new(bytes);

    let magic = cur.u32()?;
    if magic != GGUF_MAGIC {
        return Err(GgufError::NotGguf);
    }
    let version = cur.u32()?;
    if version != 2 && version != 3 {
        return Err(GgufError::UnsupportedVersion(version));
    }
    cur.u64()?;
    let kv_count = cur.u64()?;
    if kv_count > MAX_KV_COUNT {
        return Err(GgufError::Malformed("absurd metadata kv count"));
    }

    let mut kv = HashMap::with_capacity(wanted_keys.len());
    for _ in 0..kv_count {
        let key = cur.string()?;
        let value_type = cur.u32()?;
        if wanted_keys.contains(&key.as_str()) {
            let value = read_value(&mut cur, value_type)?;
            let stop = !keep_going(&key, &value);
            kv.insert(key, value);
            if stop || kv.len() == wanted_keys.len() {
                break;
            }
        } else {
            skip_value(&mut cur, value_type)?;
        }
    }

    Ok(GgufMetadata { kv })
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn push_str(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&(s.len() as u64).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }

    fn write_value(out: &mut Vec<u8>, v: &GgufValue) {
        match v {
            GgufValue::Bool(b) => {
                out.extend_from_slice(&T_BOOL.to_le_bytes());
                out.push(*b as u8);
            }
            GgufValue::String(s) => {
                out.extend_from_slice(&T_STRING.to_le_bytes());
                push_str(out, s);
            }
            GgufValue::Array(items) => {
                out.extend_from_slice(&T_ARRAY.to_le_bytes());
                out.extend_from_slice(&T_STRING.to_le_bytes());
                out.extend_from_slice(&(items.len() as u64).to_le_bytes());
                for it in items {
                    if let GgufValue::String(s) = it {
                        push_str(out, s);
                    }
                }
            }
            GgufValue::UnreadNumber => {
                out.extend_from_slice(&T_UINT32.to_le_bytes());
                out.extend_from_slice(&32u32.to_le_bytes());
            }
        }
    }

    pub(crate) fn build_gguf(kvs: &[(&str, GgufValue)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&GGUF_MAGIC.to_le_bytes());
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&(kvs.len() as u64).to_le_bytes());
        for (k, v) in kvs {
            push_str(&mut out, k);
            write_value(&mut out, v);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{build_gguf, push_str};
    use super::*;

    #[test]
    fn parses_basic_kv() {
        let data = build_gguf(&[
            ("general.architecture", GgufValue::String("whisper".into())),
            ("stt.capability.translate", GgufValue::Bool(true)),
            (
                "general.languages",
                GgufValue::Array(vec![
                    GgufValue::String("en".into()),
                    GgufValue::String("de".into()),
                ]),
            ),
        ]);
        let meta = parse_header(
            &data,
            &[
                "general.architecture",
                "stt.capability.translate",
                "general.languages",
            ],
        )
        .unwrap();
        assert_eq!(meta.get_str("general.architecture"), Some("whisper"));
        assert_eq!(meta.get_bool("stt.capability.translate"), Some(true));
        assert_eq!(
            meta.get_string_array("general.languages"),
            Some(vec!["en".to_string(), "de".to_string()])
        );
        assert_eq!(meta.get_str("missing.key"), None);
    }

    #[test]
    fn reads_bools_stored_as_small_integers() {
        let keys = ["byte", "word", "float"];
        let mut data = build_gguf(&[]);
        data[16..24].copy_from_slice(&3u64.to_le_bytes());
        push_str(&mut data, "byte");
        data.extend_from_slice(&T_UINT8.to_le_bytes());
        data.push(0);
        push_str(&mut data, "word");
        data.extend_from_slice(&T_UINT32.to_le_bytes());
        data.extend_from_slice(&256u32.to_le_bytes());
        push_str(&mut data, "float");
        data.extend_from_slice(&T_FLOAT32.to_le_bytes());
        data.extend_from_slice(&1f32.to_le_bytes());

        let meta = parse_header(&data, &keys).unwrap();
        assert_eq!(
            keys.map(|key| meta.get_bool(key)),
            [Some(false), Some(true), None]
        );
    }

    #[test]
    fn rejects_non_gguf() {
        assert!(matches!(
            parse_header(b"not a gguf file at all", &["general.architecture"]),
            Err(GgufError::NotGguf)
        ));
    }

    #[test]
    fn reports_truncation_with_hint() {
        let data = build_gguf(&[("general.architecture", GgufValue::String("whisper".into()))]);
        let err = parse_header(&data[..data.len() - 3], &["general.architecture"]).unwrap_err();
        match err {
            GgufError::Truncated { needed } => assert!(needed >= data.len() - 3),
            other => panic!("expected Truncated, got {other:?}"),
        }
    }

    #[test]
    fn stops_after_wanted_keys_without_reading_later_large_arrays() {
        let mut data = build_gguf(&[("general.architecture", GgufValue::String("whisper".into()))]);
        data[16..24].copy_from_slice(&2u64.to_le_bytes());
        push_str(&mut data, "tokenizer.ggml.tokens");
        data.extend_from_slice(&T_ARRAY.to_le_bytes());
        data.extend_from_slice(&T_STRING.to_le_bytes());
        data.extend_from_slice(&MAX_ARRAY_LEN.to_le_bytes());

        let meta = parse_header(&data, &["general.architecture"]).unwrap();
        assert_eq!(meta.get_str("general.architecture"), Some("whisper"));
    }

    #[test]
    fn stops_at_a_wanted_key_that_keep_going_turns_down() {
        let mut data = build_gguf(&[
            ("general.name", GgufValue::String("LLM".into())),
            ("general.architecture", GgufValue::String("llama".into())),
        ]);
        data[16..24].copy_from_slice(&3u64.to_le_bytes());
        push_str(&mut data, "tokenizer.ggml.tokens");

        let wanted = ["general.architecture", "general.name", "general.languages"];
        let meta = parse_header_while(&data, &wanted, |_, value| value.as_str() != Some("llama"));
        assert_eq!(meta.unwrap().kv.len(), 2);
        assert!(matches!(
            parse_header(&data, &wanted),
            Err(GgufError::Truncated { .. })
        ));
    }

    #[test]
    fn skips_unwanted_arrays_without_storing_them() {
        let mut data = Vec::new();
        data.extend_from_slice(&GGUF_MAGIC.to_le_bytes());
        data.extend_from_slice(&3u32.to_le_bytes());
        data.extend_from_slice(&0u64.to_le_bytes());
        data.extend_from_slice(&2u64.to_le_bytes());

        push_str(&mut data, "unwanted.bytes");
        data.extend_from_slice(&T_ARRAY.to_le_bytes());
        data.extend_from_slice(&T_UINT8.to_le_bytes());
        data.extend_from_slice(&(MAX_STORED_ARRAY_LEN + 1).to_le_bytes());
        data.extend(std::iter::repeat_n(0, (MAX_STORED_ARRAY_LEN + 1) as usize));

        push_str(&mut data, "general.architecture");
        data.extend_from_slice(&T_STRING.to_le_bytes());
        push_str(&mut data, "whisper");

        let meta = parse_header(&data, &["general.architecture"]).unwrap();
        assert_eq!(meta.get_str("general.architecture"), Some("whisper"));
        assert_eq!(meta.kv.len(), 1);
    }
}
