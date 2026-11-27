//! A deliberately tiny canonical JSON encoder for content identity.
//!
//! Content identities must never depend on how a derived `serde` implementation happens to lay
//! out a shared wire type, so identity inputs are built explicitly as [`CanonicalValue`] trees and
//! encoded with the following rules (a strict subset of RFC 8785, "JCS"):
//!
//! - UTF-8 output with no insignificant whitespace.
//! - Object members are sorted by the UTF-8 bytes of their keys; keys are unique by construction.
//! - Numbers are integers only (`u64`), written in shortest decimal form without sign, exponent,
//!   or leading zeros. Floating point values are not representable.
//! - Strings escape `"` and `\` with a backslash, use the short escapes `\b`, `\t`, `\n`, `\f`,
//!   and `\r`, write every other control character below U+0020 as `\u00xx` with lowercase hex,
//!   and emit every other scalar value literally.
//! - `null`, `true`, and `false` are written as their literal names.
//!
//! Every identity schema built on this encoder writes all of its keys on every encoding, using
//! `null` for absent optional values, so adding a key is always an explicit identity-version
//! change.

use std::collections::BTreeMap;

/// One node of a canonical JSON document.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CanonicalValue {
    Null,
    Bool(bool),
    Integer(u64),
    String(String),
    Array(Vec<Self>),
    Object(BTreeMap<String, Self>),
}

impl CanonicalValue {
    /// Builds a string node.
    #[must_use]
    pub fn string(value: impl Into<String>) -> Self {
        Self::String(value.into())
    }

    /// Builds a string node, or `null` when the value is absent.
    #[must_use]
    pub fn optional_string(value: Option<&str>) -> Self {
        value.map_or(Self::Null, Self::string)
    }

    /// Builds an object node from `(key, value)` members.
    #[must_use]
    pub fn object<const N: usize>(members: [(&str, Self); N]) -> Self {
        Self::Object(
            members
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    }

    /// Encodes this node using the canonical rules documented on the module.
    #[must_use]
    pub fn encode(&self) -> String {
        let mut output = String::new();
        self.write(&mut output);
        output
    }

    fn write(&self, output: &mut String) {
        match self {
            Self::Null => output.push_str("null"),
            Self::Bool(true) => output.push_str("true"),
            Self::Bool(false) => output.push_str("false"),
            Self::Integer(value) => output.push_str(&value.to_string()),
            Self::String(value) => write_string(value, output),
            Self::Array(values) => {
                output.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    value.write(output);
                }
                output.push(']');
            }
            Self::Object(members) => {
                output.push('{');
                for (index, (key, value)) in members.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    write_string(key, output);
                    output.push(':');
                    value.write(output);
                }
                output.push('}');
            }
        }
    }
}

fn write_string(value: &str, output: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\u{08}' => output.push_str("\\b"),
            '\t' => output.push_str("\\t"),
            '\n' => output.push_str("\\n"),
            '\u{0c}' => output.push_str("\\f"),
            '\r' => output.push_str("\\r"),
            control if u32::from(control) < 0x20 => {
                let code = u32::from(control) as usize;
                output.push_str("\\u00");
                output.push(char::from(HEX[code >> 4]));
                output.push(char::from(HEX[code & 0x0f]));
            }
            other => output.push(other),
        }
    }
    output.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_sort_keys_by_utf8_bytes_and_omit_whitespace() {
        let value = CanonicalValue::object([
            ("b", CanonicalValue::Integer(2)),
            ("a", CanonicalValue::Array(vec![CanonicalValue::Null])),
            ("é", CanonicalValue::Bool(true)),
            ("Z", CanonicalValue::Bool(false)),
        ]);
        assert_eq!(value.encode(), r#"{"Z":false,"a":[null],"b":2,"é":true}"#);
    }

    #[test]
    fn strings_use_the_documented_escapes() {
        let value = CanonicalValue::string("q\"b\\\u{08}\t\n\u{0c}\r\u{01}\u{1f}é/");
        assert_eq!(
            value.encode(),
            "\"q\\\"b\\\\\\b\\t\\n\\f\\r\\u0001\\u001fé/\""
        );
    }

    #[test]
    fn integers_are_plain_decimal() {
        assert_eq!(CanonicalValue::Integer(0).encode(), "0");
        assert_eq!(
            CanonicalValue::Integer(u64::MAX).encode(),
            "18446744073709551615"
        );
    }
}
