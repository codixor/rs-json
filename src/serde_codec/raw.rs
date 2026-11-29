//! [`RawValue`]: a JSON value kept as its exact source text.

use super::{JsonSerdeError, JsonSerdeResult};
use alloc::borrow::Cow;
use core::fmt;
use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};
use serde::ser::{Serialize, Serializer};

/// Newtype name the codec recognizes for raw values.
pub(crate) const RAW_TOKEN: &str = "$rs_json::private::RawValue";

/// A JSON value kept as its source text, without decoding it.
///
/// Decoding from a byte or string slice borrows the text, so a field such
/// as `#[serde(borrow)] value: RawValue<'a>` copies nothing. Leading and
/// trailing whitespace around the value is not part of the text. Encoding
/// writes the text verbatim.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RawValue<'a> {
    json: Cow<'a, str>,
}

// A Serde name is a protocol marker, not proof of validation. Check raw text
// again at protocol boundaries, without imposing default size limits on a
// value that was accepted with caller-supplied limits.
pub(super) fn validate_text(text: &str) -> JsonSerdeResult<()> {
    let limits = crate::Limits {
        max_depth: super::de::MAX_DEPTH,
        max_document_bytes: u64::MAX,
        max_token_bytes: usize::MAX,
        ..crate::Limits::default()
    };
    super::from_str_with_limits::<de::IgnoredAny>(text, limits).map(|_| ())
}

impl<'a> RawValue<'a> {
    /// The JSON text.
    pub fn get(&self) -> &str {
        &self.json
    }

    /// An owned copy that does not borrow the source.
    pub fn into_owned(self) -> RawValue<'static> {
        RawValue {
            json: Cow::Owned(self.json.into_owned()),
        }
    }

    /// Wrap JSON text after checking that it is exactly one JSON value.
    ///
    /// # Errors
    /// Returns a decode error for text that is not one complete JSON value.
    pub fn new(json: &'a str) -> JsonSerdeResult<Self> {
        let trimmed = json.trim_matches([' ', '\t', '\n', '\r']);
        super::from_str::<de::IgnoredAny>(trimmed)?;
        Ok(Self {
            json: Cow::Borrowed(trimmed),
        })
    }

    /// Owned [`RawValue::new`].
    ///
    /// # Errors
    /// Returns a decode error for text that is not one complete JSON value.
    pub fn from_string(json: String) -> JsonSerdeResult<RawValue<'static>> {
        RawValue::new(&json)?;
        let trimmed = json.trim_matches([' ', '\t', '\n', '\r']);
        let json = if trimmed.len() == json.len() {
            json
        } else {
            String::from(trimmed)
        };
        Ok(RawValue {
            json: Cow::Owned(json),
        })
    }
}

/// Shows only the length: the text may be a secret.
impl fmt::Debug for RawValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RawValue({} bytes)", self.json.len())
    }
}

impl Serialize for RawValue<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_newtype_struct(RAW_TOKEN, &*self.json)
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for RawValue<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct RawVisitor;
        impl<'de> Visitor<'de> for RawVisitor {
            type Value = RawValue<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any valid JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RawValue<'de>, A::Error> {
                match map.next_key::<RawKey>()? {
                    Some(RawKey) => map.next_value_seed(RawText),
                    None => Err(de::Error::invalid_type(de::Unexpected::Map, &self)),
                }
            }
        }
        d.deserialize_newtype_struct(RAW_TOKEN, RawVisitor)
    }
}

/// An owned [`RawValue`] that decodes from any input, including a reader or a
/// [`JsonValue`](crate::JsonValue): the counterpart of `serde_json`'s
/// `Box<RawValue>`. It always copies the text.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RawValueBuf(RawValue<'static>);

impl RawValueBuf {
    /// The JSON text.
    pub fn get(&self) -> &str {
        self.0.get()
    }

    /// The text as a [`RawValue`].
    pub fn into_raw(self) -> RawValue<'static> {
        self.0
    }
}

impl From<RawValue<'_>> for RawValueBuf {
    fn from(raw: RawValue<'_>) -> Self {
        Self(raw.into_owned())
    }
}

impl core::ops::Deref for RawValueBuf {
    type Target = RawValue<'static>;
    fn deref(&self) -> &RawValue<'static> {
        &self.0
    }
}

/// Shows only the length: the text may be a secret.
impl fmt::Debug for RawValueBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl Serialize for RawValueBuf {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl<'de> Deserialize<'de> for RawValueBuf {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct BufVisitor;
        impl<'de> Visitor<'de> for BufVisitor {
            type Value = RawValueBuf;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any valid JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RawValueBuf, A::Error> {
                match map.next_key::<RawKey>()? {
                    Some(RawKey) => map
                        .next_value_seed(RawText)
                        .map(|raw| RawValueBuf(raw.into_owned())),
                    None => Err(de::Error::invalid_type(de::Unexpected::Map, &self)),
                }
            }
        }
        d.deserialize_newtype_struct(RAW_TOKEN, BufVisitor)
    }
}

/// The key the codec hands a raw-value visitor before the text.
struct RawKey;

impl<'de> Deserialize<'de> for RawKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = RawKey;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("raw value")
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<RawKey, E> {
                if s == RAW_TOKEN {
                    Ok(RawKey)
                } else {
                    Err(de::Error::invalid_value(de::Unexpected::Str(""), &self))
                }
            }
        }
        d.deserialize_identifier(KeyVisitor)
    }
}

struct RawText;

impl<'de> de::DeserializeSeed<'de> for RawText {
    type Value = RawValue<'de>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<RawValue<'de>, D::Error> {
        struct TextVisitor;
        impl<'de> Visitor<'de> for TextVisitor {
            type Value = RawValue<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("raw value")
            }
            fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> Result<RawValue<'de>, E> {
                validate_text(s).map_err(|_| E::custom("invalid raw JSON value"))?;
                Ok(RawValue {
                    json: Cow::Borrowed(s),
                })
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<RawValue<'de>, E> {
                self.visit_string(String::from(s))
            }
            fn visit_string<E: de::Error>(self, s: String) -> Result<RawValue<'de>, E> {
                validate_text(&s).map_err(|_| E::custom("invalid raw JSON value"))?;
                Ok(RawValue {
                    json: Cow::Owned(s),
                })
            }
        }
        d.deserialize_str(TextVisitor)
    }
}

/// Map access that yields the raw-value key, then the text.
pub(crate) struct RawAccess<'de> {
    pub(crate) text: Option<Cow<'de, str>>,
}

impl<'de> MapAccess<'de> for RawAccess<'de> {
    type Error = JsonSerdeError;

    fn next_key_seed<K: de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> JsonSerdeResult<Option<K::Value>> {
        if self.text.is_none() {
            return Ok(None);
        }
        seed.deserialize(de::value::BorrowedStrDeserializer::new(RAW_TOKEN))
            .map(Some)
    }

    fn next_value_seed<V: de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> JsonSerdeResult<V::Value> {
        match self.text.take() {
            Some(Cow::Borrowed(text)) => {
                seed.deserialize(de::value::BorrowedStrDeserializer::new(text))
            }
            Some(Cow::Owned(text)) => seed.deserialize(de::value::StringDeserializer::new(text)),
            None => Err(de::Error::custom("raw value read twice")),
        }
    }
}
