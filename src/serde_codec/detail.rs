//! Optional diagnostic labels for typed codec errors. Serde exposes error
//! categories but reports value kinds and expectations through formatted text.
//! Treat every part of that text as untrusted, including a visitor's expectation.

use core::fmt;
use std::borrow::Cow;
use std::io::Write;

/// Upper bound on the character count of a diagnostic detail.
pub const MAX_DETAIL_CHARS: usize = 256;

/// Longest declared field name an error names.
const MAX_FIELD_CHARS: usize = 64;

/// A diagnostic assembled exclusively from the codec's fixed labels, plus,
/// for a missing or duplicate field, the field name the type declares.
/// Its `Debug` representation indicates only whether a detail is present.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Detail(Option<Box<Labels>>);

// Boxed so an error stays small: `Result`s carrying it sit in many async
// state machines, and an error is the rare path.
#[derive(Clone, PartialEq, Eq)]
struct Labels {
    text: Cow<'static, str>,
    field: Option<Field>,
}

#[derive(Clone, PartialEq, Eq)]
enum Field {
    Candidate(&'static str),
    Declared(&'static str),
}

impl Detail {
    fn new(text: Cow<'static, str>, field: Option<Field>) -> Self {
        Self(Some(Box::new(Labels { text, field })))
    }
}

const NUMBER_RANGE: &str = "number out of range";
const EXPECTATIONS: &[&str] = &[
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "f32",
    "f64",
    "a boolean",
    "a character",
    "a string",
    "a borrowed string",
    "a borrowed byte array",
    "byte array",
    "a sequence",
    "a map",
    "unit",
];

// Return a reference into the table, never the message that matched it.
fn lookup(message: &str, labels: &[&'static str]) -> Option<&'static str> {
    labels.iter().copied().find(|label| *label == message)
}

impl Detail {
    /// No detail.
    pub const NONE: Self = Self(None);

    /// The diagnostic labels, if any.
    pub fn as_str(&self) -> Option<&str> {
        self.0.as_ref().map(|labels| &*labels.text)
    }

    pub(crate) fn decode_number() -> Self {
        Self::fixed(NUMBER_RANGE)
    }

    /// A fixed label.
    pub(crate) fn fixed(label: &'static str) -> Self {
        Self::new(Cow::Borrowed(label), None)
    }

    // A Serde callback alone cannot establish provenance. Keep the candidate
    // private until the enclosing struct confirms its declared spelling.
    pub(crate) fn declared(label: &'static str, field: &'static str) -> Self {
        let plain = !field.is_empty()
            && field.len() <= MAX_FIELD_CHARS
            && field.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@' | b'$')
            });
        Self::new(
            Cow::Borrowed(label),
            plain.then_some(Field::Candidate(field)),
        )
    }

    /// The declared field name a missing- or duplicate-field error names.
    pub fn field(&self) -> Option<&'static str> {
        match self.0.as_deref()?.field {
            Some(Field::Declared(field)) => Some(field),
            _ => None,
        }
    }

    pub(super) fn verify_field(&mut self, fields: &'static [&'static str]) {
        if let Some(labels) = self.0.as_deref_mut()
            && let Some(Field::Candidate(candidate)) = labels.field
        {
            labels.field = fields
                .iter()
                .copied()
                .find(|&s| s == candidate)
                .map(Field::Declared);
        }
    }

    /// `invalid type: <kind>[, expected <label>]`. Only the kind of the
    /// unexpected value and a recognized expectation survive.
    pub(crate) fn invalid(
        prefix: &'static str,
        unexpected: &serde::de::Unexpected<'_>,
        expected: &dyn serde::de::Expected,
    ) -> Self {
        let kind = unexpected_kind(unexpected);
        let mut scratch = [0; MAX_DETAIL_CHARS];
        let label = bounded(&mut scratch, format_args!("{expected}"))
            .and_then(|text| lookup(text, EXPECTATIONS));
        Self::new(
            Cow::Owned(match label {
                Some(label) => format!("{prefix}{kind}, expected {label}"),
                None => format!("{prefix}{kind}"),
            }),
            None,
        )
    }

    /// A custom message can only select one of the fixed labels.
    pub(crate) fn custom(message: &dyn fmt::Display) -> Self {
        let mut scratch = [0; MAX_DETAIL_CHARS];
        bounded(&mut scratch, format_args!("{message}")).map_or(Self::NONE, Self::data)
    }

    fn data(message: &str) -> Self {
        for prefix in ["invalid type: ", "invalid value: "] {
            if let Some(rest) = message.strip_prefix(prefix) {
                let (unexpected, expectation) =
                    rest.rsplit_once(", expected ").unwrap_or((rest, ""));
                let kind = unexpected_text_kind(unexpected);
                let detail = match lookup(expectation, EXPECTATIONS) {
                    Some(label) => format!("{prefix}{kind}, expected {label}"),
                    None => format!("{prefix}{kind}"),
                };
                return Self::new(Cow::Owned(detail), None);
            }
        }
        if message == NUMBER_RANGE {
            return Self::decode_number();
        }
        for (prefix, label) in [
            ("missing field `", "missing field"),
            ("duplicate field `", "duplicate field"),
            ("unknown field `", "unknown field"),
            ("unknown variant `", "unknown variant"),
            ("invalid length ", "invalid length"),
            (
                "data did not match any variant of untagged enum ",
                "no matching enum variant",
            ),
            ("no variant of enum ", "no matching enum variant"),
        ] {
            if message.starts_with(prefix) {
                return Self::fixed(label);
            }
        }
        Self::NONE
    }
}

impl fmt::Debug for Detail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() {
            "Detail(..)"
        } else {
            "None"
        })
    }
}

// Format into a fixed buffer. A message that does not fit is never classified.
fn bounded<'a>(scratch: &'a mut [u8], args: fmt::Arguments<'_>) -> Option<&'a str> {
    let capacity = scratch.len();
    let mut writer = &mut *scratch;
    writer.write_fmt(args).ok()?;
    let used = capacity - writer.len();
    str::from_utf8(scratch.get(..used)?).ok()
}

fn unexpected_kind(unexpected: &serde::de::Unexpected<'_>) -> &'static str {
    use serde::de::Unexpected as U;
    match unexpected {
        U::Bool(_) => "a boolean",
        U::Unsigned(_) | U::Signed(_) => "an integer",
        U::Float(_) => "a floating point number",
        U::Char(_) => "a character",
        U::Str(_) => "a string",
        U::Bytes(_) => "a byte array",
        U::Unit => "null",
        U::Option => "an Option value",
        U::NewtypeStruct => "a newtype struct",
        U::Seq => "a sequence",
        U::Map => "a map",
        U::Enum => "an enum",
        U::UnitVariant => "a unit variant",
        U::NewtypeVariant => "a newtype variant",
        U::TupleVariant => "a tuple variant",
        U::StructVariant => "a struct variant",
        U::Other(_) => "a value",
    }
}

fn unexpected_text_kind(unexpected: &str) -> &'static str {
    for (prefix, kind) in [
        ("string ", "a string"),
        ("integer ", "an integer"),
        ("floating point ", "a floating point number"),
        ("boolean ", "a boolean"),
        ("character ", "a character"),
    ] {
        if unexpected.starts_with(prefix) {
            return kind;
        }
    }
    match unexpected {
        "null" => "null",
        "byte array" => "a byte array",
        "unit value" => "a unit value",
        "Option value" => "an Option value",
        "newtype struct" => "a newtype struct",
        "sequence" => "a sequence",
        "map" => "a map",
        "enum" => "an enum",
        "unit variant" => "a unit variant",
        "newtype variant" => "a newtype variant",
        "tuple variant" => "a tuple variant",
        "struct variant" => "a struct variant",
        _ => "a value",
    }
}
