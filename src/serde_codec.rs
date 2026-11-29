mod de;
mod detail;
mod macros;
mod number;
mod raw;
mod ser;
mod value;
mod value_de;
mod value_ser;

pub use de::{Deserializer, StreamDeserializer};
pub use detail::{Detail, MAX_DETAIL_CHARS};
pub use number::Number;
pub use raw::{RawValue, RawValueBuf};
pub use value::{Index, Map, Value};

use crate::{Category, FormatError, Limits, Pos, Position};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{Read, Write};

/// What kind of input a decode failure met.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsonSerdeCategory {
    /// The reader failed.
    Io,
    /// The input is not JSON.
    Syntax,
    /// The input is JSON, but not of the requested shape or range.
    Data,
    /// The input ended early.
    Eof,
}

/// Result type for typed JSON encoding and decoding.
pub type JsonSerdeResult<T> = Result<T, JsonSerdeError>;

/// The owned JSON value type.
pub type JsonValue = Value;

/// The JSON object type of [`JsonValue`].
pub type JsonMap<K = String, V = Value> = Map<K, V>;

/// The JSON number type of [`JsonValue`].
pub type JsonNumber = Number;

/// A Serde codec failure. Formatting preserves numeric position metadata.
/// [`JsonSerdeError::detail`] can supply fixed diagnostic labels for recognized
/// failures. See [`JsonSerdeError::position`] for the origin of coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonSerdeError {
    /// Encoding failed.
    Serialize {
        /// I/O for a failed writer, or Data for a value that cannot be encoded.
        category: Category,
        /// Fixed diagnostic for a recognized encoding failure.
        detail: Detail,
    },
    /// Decoding failed.
    Deserialize {
        /// Decode category, including Data for a number outside the requested representation.
        category: JsonSerdeCategory,
        /// Line reported by the codec. Zero indicates an unknown location.
        line: usize,
        /// Source column as reported by the codec. It can be zero at a line boundary.
        column: usize,
        /// Fixed diagnostic labels for a recognized decoding failure, plus the
        /// declared name of a missing or duplicate field.
        detail: Detail,
    },
    /// Encoded input exceeded a configured parser bound.
    Limit {
        /// Location of the first excess byte or container.
        pos: Pos,
    },
}

impl JsonSerdeError {
    /// Diagnostic text assembled exclusively from fixed codec labels, such as
    /// "missing field" or "invalid type: a string, expected u16". Field and
    /// variant names, input values and free-form expectations are omitted.
    /// A custom decode error with recognized wording can select these same
    /// labels. Limit, I/O, and unrecognized or oversized messages yield `None`.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Serialize { detail, .. } | Self::Deserialize { detail, .. } => detail.as_str(),
            Self::Limit { .. } => None,
        }
    }

    /// The declared field a missing- or duplicate-field error names: a
    /// short identifier-like name from the type, never input text.
    pub fn field(&self) -> Option<&'static str> {
        match self {
            Self::Serialize { detail, .. } | Self::Deserialize { detail, .. } => detail.field(),
            Self::Limit { .. } => None,
        }
    }

    /// The category of a decode failure. Encoding and limit errors return `None`.
    pub fn category(&self) -> Option<JsonSerdeCategory> {
        match self {
            Self::Deserialize { category, .. } => Some(*category),
            Self::Serialize { .. } | Self::Limit { .. } => None,
        }
    }

    /// The reported line and column, when available.
    ///
    /// For Serde decode failures, these numbers come from the backend. A custom
    /// deserializer error can supply them. Limit errors use the parser's position.
    pub fn position(&self) -> Option<(usize, usize)> {
        match self {
            Self::Deserialize { line, column, .. } if *line != 0 => Some((*line, *column)),
            Self::Limit { pos } => Some((pos.line as usize, pos.col as usize)),
            _ => None,
        }
    }
}

impl fmt::Display for JsonSerdeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Serialize { category, .. } => {
                write!(f, "failed to serialize JSON ({category:?})")
            }
            Self::Limit { pos } => write!(
                f,
                "JSON limit exceeded at line {} column {} (byte {})",
                pos.line, pos.col, pos.offset
            ),
            Self::Deserialize {
                category, detail, ..
            } => {
                write!(f, "failed to deserialize JSON ({category:?})")?;
                // Only a missing or duplicate field the type declares is
                // named; every other detail stays behind `detail()`.
                if let (Some(label), Some(field)) = (detail.as_str(), detail.field()) {
                    write!(f, ": {label} `{field}`")?;
                }
                if let Some((line, column)) = self.position() {
                    write!(f, " at line {line} column {column}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for JsonSerdeError {}

impl FormatError for JsonSerdeError {
    fn category(&self) -> Category {
        match self {
            Self::Serialize { category, .. } => *category,
            Self::Deserialize { category, .. } => match category {
                JsonSerdeCategory::Io => Category::Io,
                JsonSerdeCategory::Syntax => Category::Syntax,
                JsonSerdeCategory::Data => Category::Data,
                JsonSerdeCategory::Eof => Category::Eof,
            },
            Self::Limit { .. } => Category::Limit,
        }
    }

    fn position(&self) -> Option<Position> {
        if let Self::Limit { pos } = self {
            return Some((*pos).into());
        }
        let (line, column) = self.position()?;
        let position = Position {
            offset: None,
            line: u32::try_from(line)
                .ok()
                .and_then(core::num::NonZeroU32::new),
            column: u32::try_from(column)
                .ok()
                .and_then(core::num::NonZeroU32::new),
        };
        (position.line.is_some() || position.column.is_some()).then_some(position)
    }
}

impl serde::de::Error for JsonSerdeError {
    fn custom<T: fmt::Display>(message: T) -> Self {
        data_error(Detail::custom(&message))
    }

    fn invalid_type(
        unexpected: serde::de::Unexpected<'_>,
        expected: &dyn serde::de::Expected,
    ) -> Self {
        data_error(Detail::invalid("invalid type: ", &unexpected, expected))
    }

    fn invalid_value(
        unexpected: serde::de::Unexpected<'_>,
        expected: &dyn serde::de::Expected,
    ) -> Self {
        data_error(Detail::invalid("invalid value: ", &unexpected, expected))
    }

    fn invalid_length(_: usize, _: &dyn serde::de::Expected) -> Self {
        data_error(Detail::fixed("invalid length"))
    }

    fn unknown_variant(_: &str, _: &'static [&'static str]) -> Self {
        data_error(Detail::fixed("unknown variant"))
    }

    fn unknown_field(_: &str, _: &'static [&'static str]) -> Self {
        data_error(Detail::fixed("unknown field"))
    }

    fn missing_field(field: &'static str) -> Self {
        data_error(Detail::declared("missing field", field))
    }

    fn duplicate_field(field: &'static str) -> Self {
        data_error(Detail::declared("duplicate field", field))
    }
}

/// A custom encode message is dropped: it may quote the value.
impl serde::ser::Error for JsonSerdeError {
    fn custom<T: fmt::Display>(_: T) -> Self {
        Self::Serialize {
            category: Category::Data,
            detail: Detail::NONE,
        }
    }
}

fn data_error(detail: Detail) -> JsonSerdeError {
    JsonSerdeError::Deserialize {
        category: JsonSerdeCategory::Data,
        line: 0,
        column: 0,
        detail,
    }
}

/// Serialize a value to UTF-8 JSON bytes.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when serialization fails.
pub fn to_vec<T: ?Sized + Serialize>(value: &T) -> JsonSerdeResult<Vec<u8>> {
    let mut out = Vec::with_capacity(128);
    to_writer(&mut out, value)?;
    Ok(out)
}

/// Serialize a value to pretty UTF-8 JSON bytes.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when serialization fails.
pub fn to_vec_pretty<T: ?Sized + Serialize>(value: &T) -> JsonSerdeResult<Vec<u8>> {
    let mut out = Vec::with_capacity(128);
    to_writer_pretty(&mut out, value)?;
    Ok(out)
}

fn into_string(bytes: Vec<u8>) -> String {
    // The writer emits only UTF-8.
    String::from_utf8(bytes).unwrap_or_default()
}

/// Serialize a value to a JSON string.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when serialization fails.
pub fn to_string<T: ?Sized + Serialize>(value: &T) -> JsonSerdeResult<String> {
    to_vec(value).map(into_string)
}

/// Serialize a value to a pretty JSON string.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when serialization fails.
pub fn to_string_pretty<T: ?Sized + Serialize>(value: &T) -> JsonSerdeResult<String> {
    to_vec_pretty(value).map(into_string)
}

/// Serialize a value to a writer.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when serialization fails.
pub fn to_writer<T: ?Sized + Serialize, W: Write>(writer: W, value: &T) -> JsonSerdeResult<()> {
    value.serialize(&mut ser::Serializer::compact(writer))
}

/// Serialize a value to a pretty JSON writer.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when serialization fails.
pub fn to_writer_pretty<T: ?Sized + Serialize, W: Write>(
    writer: W,
    value: &T,
) -> JsonSerdeResult<()> {
    value.serialize(&mut ser::Serializer::pretty(writer))
}

/// Convert a typed value into a [`JsonValue`].
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when serialization fails.
pub fn to_value<T: ?Sized + Serialize>(value: &T) -> JsonSerdeResult<JsonValue> {
    value.serialize(value_ser::ValueSerializer)
}

/// Deserialize a value from UTF-8 JSON bytes.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when decoding fails.
pub fn from_slice<'de, T: Deserialize<'de>>(slice: &'de [u8]) -> JsonSerdeResult<T> {
    from_slice_with_limits(slice, Limits::default())
}

fn decode<'de, T: Deserialize<'de>>(mut de: Deserializer<'de>) -> JsonSerdeResult<T> {
    let value = T::deserialize(&mut de).map_err(|e| de.fix(e))?;
    de.end()?;
    Ok(value)
}

/// Decode a UTF-8 byte slice within inclusive bounds. Values can borrow from the slice.
/// Nesting is capped at 128 levels.
///
/// # Errors
/// Returns a limit or codec diagnostic.
pub fn from_slice_with_limits<'de, T: Deserialize<'de>>(
    slice: &'de [u8],
    limits: Limits,
) -> JsonSerdeResult<T> {
    decode(Deserializer::from_slice_with_limits(slice, limits))
}

/// Deserialize a value from a JSON string slice.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when decoding fails.
pub fn from_str<'de, T: Deserialize<'de>>(source: &'de str) -> JsonSerdeResult<T> {
    from_str_with_limits(source, Limits::default())
}

/// Decode a string within inclusive bounds. Nesting is capped at 128 levels.
///
/// # Errors
/// Returns a limit or codec diagnostic.
pub fn from_str_with_limits<'de, T: Deserialize<'de>>(
    source: &'de str,
    limits: Limits,
) -> JsonSerdeResult<T> {
    decode(Deserializer::from_str_with_limits(source, limits))
}

/// Longest escape (`\uXXXX\uXXXX`) plus a 4-byte UTF-8 sequence.
const READ_MARGIN: u64 = 16;

/// Deserialize a value from a reader.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when decoding fails.
pub fn from_reader<T: DeserializeOwned, R: Read>(reader: R) -> JsonSerdeResult<T> {
    from_reader_with_limits(reader, Limits::default())
}

/// Decode a reader within inclusive bounds. The reader is read into memory,
/// at most `max_document_bytes` of it, and then decoded as a slice.
///
/// # Errors
/// Returns a limit, I/O or codec diagnostic.
pub fn from_reader_with_limits<T: DeserializeOwned, R: Read>(
    reader: R,
    limits: Limits,
) -> JsonSerdeResult<T> {
    let mut buf = Vec::new();
    reader
        .take(limits.max_document_bytes.saturating_add(READ_MARGIN))
        .read_to_end(&mut buf)
        .map_err(|_| JsonSerdeError::Deserialize {
            category: JsonSerdeCategory::Io,
            line: 0,
            column: 0,
            detail: Detail::NONE,
        })?;
    // A few bytes past the bound are kept, so a token, escape or UTF-8
    // sequence that crosses it is still complete and the slice parser
    // reports the first exceeded limit where it would for the whole input.
    from_slice_with_limits(&buf, limits)
}

/// Convert a [`JsonValue`] into a typed value.
///
/// # Errors
///
/// Returns [`JsonSerdeError`] when decoding fails.
pub fn from_value<T: DeserializeOwned>(value: JsonValue) -> JsonSerdeResult<T> {
    T::deserialize(value)
}
