//! The JSON reader: a Serde `Deserializer` driven by rs-json's own pull
//! parser over a byte or string slice. Strings without escapes and raw
//! values borrow from the input.

use super::raw::{RAW_TOKEN, RawAccess};
use super::{Detail, JsonSerdeCategory, JsonSerdeError, JsonSerdeResult};
use crate::lex::Lexer;
use crate::lex::slice::SliceLexer;
use crate::stack::Frame;
use crate::stream::{Event, PullParser};
use crate::{ErrorKind, Limits, Pos};
use alloc::borrow::Cow;
use core::marker::PhantomData;
use serde::de::{self, Deserialize, DeserializeSeed, IntoDeserializer, Unexpected, Visitor};

type Result<T> = JsonSerdeResult<T>;

/// Typed decoding recurses on the call stack, so nesting is capped here
/// even when the requested limit is higher.
pub(crate) const MAX_DEPTH: u32 = 128;

fn capped(limits: Limits) -> Limits {
    Limits {
        max_depth: limits.max_depth.min(MAX_DEPTH),
        ..limits
    }
}

/// A JSON deserializer over a byte or string slice.
///
/// Decode one value with `T::deserialize(&mut de)` and then call
/// [`Deserializer::end`] to reject trailing input, or iterate over a
/// sequence of whitespace-separated values with [`Deserializer::into_iter`].
pub struct Deserializer<'de> {
    src: &'de [u8],
    // The whole input as text once it is known to be UTF-8, so string
    // content is sliced instead of validated again.
    text_src: Option<&'de str>,
    parser: PullParser<SliceLexer<'de>>,
    peeked: Option<Event>,
    scratch: String,
}

impl<'de> Deserializer<'de> {
    /// Read UTF-8 bytes with the default [`Limits`]. Strings are validated as they are read.
    pub fn from_slice(src: &'de [u8]) -> Self {
        Self::from_slice_with_limits(src, Limits::default())
    }

    /// Read a string with the default [`Limits`].
    #[expect(
        clippy::should_implement_trait,
        reason = "the name Rust JSON readers use"
    )]
    pub fn from_str(src: &'de str) -> Self {
        Self::from_str_with_limits(src, Limits::default())
    }

    /// Read UTF-8 bytes within `limits` (nesting is capped at 128).
    pub fn from_slice_with_limits(src: &'de [u8], limits: Limits) -> Self {
        // One vectorised check up front; invalid input keeps the lexer's
        // per-string validation so errors stay where they would be.
        match simdutf8::basic::from_utf8(src) {
            Ok(text) => Self::from_str_with_limits(text, limits),
            Err(_) => Self::new(src, None, SliceLexer::new(src, false), limits),
        }
    }

    /// Read a string within `limits` (nesting is capped at 128).
    pub fn from_str_with_limits(src: &'de str, limits: Limits) -> Self {
        Self::new(src.as_bytes(), Some(src), SliceLexer::from_str(src), limits)
    }

    fn new(
        src: &'de [u8],
        text_src: Option<&'de str>,
        lexer: SliceLexer<'de>,
        limits: Limits,
    ) -> Self {
        Self {
            src,
            text_src,
            parser: PullParser::new(lexer, capped(limits)),
            peeked: None,
            scratch: String::new(),
        }
    }

    /// Check that only whitespace follows the value just decoded.
    ///
    /// # Errors
    /// Returns a syntax error for trailing characters.
    pub fn end(&mut self) -> Result<()> {
        let mut event = self.next()?;
        if event == Event::End {
            event = self.next()?;
        }
        if event == Event::Eof {
            Ok(())
        } else {
            let span = self.lexer().span();
            let quote = u64::from(matches!(event, Event::Str { .. } | Event::Key { .. }));
            Err(self.syntax_at(span.start.saturating_sub(quote), "trailing characters"))
        }
    }

    /// Decode a sequence of JSON values separated by optional whitespace,
    /// such as newline-delimited JSON.
    #[expect(
        clippy::should_implement_trait,
        reason = "the name Rust JSON readers use"
    )]
    pub fn into_iter<T: Deserialize<'de>>(self) -> StreamDeserializer<'de, T> {
        let Self {
            src,
            text_src,
            parser,
            peeked,
            scratch,
        } = self;
        StreamDeserializer {
            de: Deserializer {
                src,
                text_src,
                parser: parser.multi_document(true),
                peeked,
                scratch,
            },
            failed: false,
            output: PhantomData,
        }
    }

    fn lexer(&self) -> &SliceLexer<'de> {
        self.parser.lexer()
    }

    fn next(&mut self) -> Result<Event> {
        if let Some(event) = self.peeked.take() {
            return Ok(event);
        }
        self.parser.next_event().map_err(|e| self.syntax(e))
    }

    fn peek(&mut self) -> Result<Event> {
        if let Some(event) = self.peeked {
            return Ok(event);
        }
        let event = self.next()?;
        self.peeked = Some(event);
        Ok(event)
    }

    fn syntax(&self, error: crate::Error) -> JsonSerdeError {
        let (category, label) = match error.kind {
            ErrorKind::DepthLimit | ErrorKind::SizeLimit => {
                return JsonSerdeError::Limit { pos: error.pos };
            }
            ErrorKind::Io => (JsonSerdeCategory::Io, None),
            ErrorKind::UnexpectedEof => (
                JsonSerdeCategory::Eof,
                Some(match self.parser.open_frame() {
                    Some(Frame::Array) => "EOF while parsing a list",
                    Some(Frame::Object) => "EOF while parsing an object",
                    None => "EOF while parsing a value",
                }),
            ),
            ErrorKind::InvalidToken => (JsonSerdeCategory::Syntax, Some("expected value")),
            ErrorKind::InvalidString => (JsonSerdeCategory::Syntax, Some("invalid string")),
            ErrorKind::LoneSurrogate => (
                JsonSerdeCategory::Syntax,
                Some("lone leading surrogate in hex escape"),
            ),
            ErrorKind::InvalidNumber => (JsonSerdeCategory::Syntax, Some("invalid number")),
            ErrorKind::InvalidObject => (JsonSerdeCategory::Syntax, Some("invalid object")),
            ErrorKind::InvalidArray => (JsonSerdeCategory::Syntax, Some("expected `,` or `]`")),
            ErrorKind::TrailingCharacters => {
                (JsonSerdeCategory::Syntax, Some("trailing characters"))
            }
        };
        JsonSerdeError::Deserialize {
            category,
            line: error.pos.line as usize,
            column: error.pos.col as usize,
            detail: label.map_or(Detail::NONE, Detail::fixed),
        }
    }

    fn here(&self) -> (usize, usize) {
        let pos = Pos::resolve(self.src, self.lexer().offset() as u64);
        // The column of the last byte read.
        (pos.line as usize, (pos.col as usize).saturating_sub(1))
    }

    /// A syntax error at the byte at `offset`.
    fn syntax_at(&self, offset: u64, label: &'static str) -> JsonSerdeError {
        let pos = Pos::resolve(self.src, offset);
        JsonSerdeError::Deserialize {
            category: JsonSerdeCategory::Syntax,
            line: pos.line as usize,
            column: pos.col as usize,
            detail: Detail::fixed(label),
        }
    }

    fn fixed_syntax(&self, label: &'static str) -> JsonSerdeError {
        let (line, column) = self.here();
        JsonSerdeError::Deserialize {
            category: JsonSerdeCategory::Syntax,
            line,
            column,
            detail: Detail::fixed(label),
        }
    }

    /// Give a positionless data error the place of the last token read.
    pub(crate) fn fix(&self, mut error: JsonSerdeError) -> JsonSerdeError {
        if let JsonSerdeError::Deserialize { line, column, .. } = &mut error
            && *line == 0
        {
            (*line, *column) = self.here();
        }
        error
    }

    // The last token's content as text with the input lifetime.
    fn content_str(&self) -> Result<&'de str> {
        if let Some(text) = self
            .text_src
            .and_then(|src| src.get(self.lexer().content_range()))
        {
            return Ok(text);
        }
        simdutf8::basic::from_utf8(self.lexer().content_a())
            .map_err(|_| self.fixed_syntax("invalid string"))
    }

    fn text(&mut self, escaped: bool) -> Result<Cow<'de, str>> {
        let text = self.content_str()?;
        if escaped {
            Ok(Cow::Owned(crate::unescape::unescape(text)))
        } else {
            Ok(Cow::Borrowed(text))
        }
    }

    // Borrowed text, or the decoded text in the scratch buffer.
    fn text_ref(&mut self, escaped: bool) -> Result<Text<'de, '_>> {
        let text = self.content_str()?;
        if escaped {
            self.scratch.clear();
            crate::unescape::unescape_into(text, &mut self.scratch);
            Ok(Text::Copied(&self.scratch))
        } else {
            Ok(Text::Borrowed(text))
        }
    }

    fn visit_text<V: Visitor<'de>>(&mut self, escaped: bool, visitor: V) -> Result<V::Value> {
        match self.text_ref(escaped)? {
            Text::Borrowed(s) => visitor.visit_borrowed_str(s),
            Text::Copied(s) => visitor.visit_str(s),
        }
    }

    fn visit_number<V: Visitor<'de>>(&mut self, visitor: V) -> Result<V::Value> {
        let lexer = self.lexer();
        let raw = lexer.content_a();
        if lexer.number_is_integer() {
            if raw.first() == Some(&b'-') {
                if raw == b"-0" {
                    return visitor.visit_f64(-0.0);
                }
                if let Some(i) = crate::num::parse_i64(raw) {
                    return visitor.visit_i64(i);
                }
            } else if let Some(u) = crate::num::parse_u64(raw) {
                return visitor.visit_u64(u);
            }
        }
        let float = core::str::from_utf8(raw)
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|f| f.is_finite());
        match float {
            Some(f) => visitor.visit_f64(f),
            None => Err(JsonSerdeError::Deserialize {
                category: JsonSerdeCategory::Data,
                line: 0,
                column: 0,
                detail: Detail::decode_number(),
            }),
        }
    }

    fn out_of_range() -> JsonSerdeError {
        JsonSerdeError::Deserialize {
            category: JsonSerdeCategory::Data,
            line: 0,
            column: 0,
            detail: Detail::decode_number(),
        }
    }

    // An integer token read whole as `i128`/`u128`; anything else as usual.
    fn wide_integer<V: Visitor<'de>>(&mut self, visitor: V, signed: bool) -> Result<V::Value> {
        if self.peek()? != Event::Num {
            return self.any(visitor);
        }
        self.next()?;
        let lexer = self.lexer();
        if !lexer.number_is_integer() {
            return self.visit_number(visitor);
        }
        let text = core::str::from_utf8(lexer.content_a()).unwrap_or_default();
        if signed {
            text.parse::<i128>()
                .map_err(|_| Self::out_of_range())
                .and_then(|i| visitor.visit_i128(i))
        } else if text.starts_with('-') {
            self.visit_number(visitor)
        } else {
            text.parse::<u128>()
                .map_err(|_| Self::out_of_range())
                .and_then(|u| visitor.visit_u128(u))
        }
    }

    // `f32` refuses a number beyond its range instead of becoming infinite.
    fn narrow_float<V: Visitor<'de>>(&mut self, visitor: V) -> Result<V::Value> {
        if self.peek()? != Event::Num {
            return self.any(visitor);
        }
        self.next()?;
        let lexer = self.lexer();
        let fits_64 = lexer.number_is_integer()
            && (crate::num::parse_u64(lexer.content_a()).is_some()
                || crate::num::parse_i64(lexer.content_a()).is_some());
        if !fits_64 {
            let wide = core::str::from_utf8(lexer.content_a())
                .ok()
                .and_then(|s| s.parse::<f64>().ok());
            #[expect(clippy::cast_possible_truncation, reason = "the range is checked")]
            if wide.is_some_and(|f| f.is_finite() && (f as f32).is_infinite()) {
                return Err(Self::out_of_range());
            }
        }
        self.visit_number(visitor)
    }

    // Strings and identifiers accept only a string token, as `serde_json` does.
    fn string_only<V: Visitor<'de>>(&mut self, visitor: V) -> Result<V::Value> {
        if let Event::Str { .. } = self.peek()? {
            return self.any(visitor);
        }
        let unexpected = self.unexpected()?;
        Err(de::Error::invalid_type(unexpected, &visitor))
    }

    /// Consume one whole value.
    fn skip(&mut self) -> Result<()> {
        let mut depth = 0u32;
        loop {
            match self.next()? {
                Event::ArrayStart | Event::ObjectStart => depth += 1,
                Event::ArrayEnd | Event::ObjectEnd => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| self.fixed_syntax("expected value"))?;
                }
                Event::Key { .. } => continue,
                Event::End | Event::Eof => return Err(self.fixed_syntax("expected value")),
                Event::Str { .. } | Event::Num | Event::Bool(_) | Event::Null => {}
            }
            if depth == 0 {
                return Ok(());
            }
        }
    }

    fn unexpected(&mut self) -> Result<Unexpected<'static>> {
        Ok(match self.peek()? {
            Event::Null => Unexpected::Unit,
            Event::Bool(b) => Unexpected::Bool(b),
            Event::Num => Unexpected::Other("number"),
            Event::Str { .. } => Unexpected::Str(""),
            Event::ArrayStart => Unexpected::Seq,
            Event::ObjectStart => Unexpected::Map,
            _ => Unexpected::Other("end of value"),
        })
    }

    fn raw<V: Visitor<'de>>(&mut self, visitor: V) -> Result<V::Value> {
        let first = self.peek()?;
        let span = self.lexer().span();
        let quote = u64::from(matches!(first, Event::Str { .. }));
        let start = usize::try_from(span.start.saturating_sub(quote)).unwrap_or(usize::MAX);
        self.skip()?;
        let end = self.lexer().offset();
        let text = self
            .src
            .get(start..end)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .ok_or_else(|| self.fixed_syntax("invalid string"))?;
        visitor.visit_map(RawAccess {
            text: Some(Cow::Borrowed(text)),
        })
    }

    fn end_container<T>(&mut self, value: T, close: Event) -> Result<T> {
        if self.next()? == close {
            Ok(value)
        } else {
            Err(de::Error::invalid_length(0, &"fewer elements"))
        }
    }

    fn any<V: Visitor<'de>>(&mut self, visitor: V) -> Result<V::Value> {
        match self.next()? {
            Event::Null => visitor.visit_unit(),
            Event::Bool(b) => visitor.visit_bool(b),
            Event::Num => self.visit_number(visitor),
            Event::Str { escaped } => self.visit_text(escaped, visitor),
            Event::ArrayStart => {
                let value = visitor.visit_seq(Seq { de: self })?;
                self.end_container(value, Event::ArrayEnd)
            }
            Event::ObjectStart => {
                let value = visitor.visit_map(Map { de: self })?;
                self.end_container(value, Event::ObjectEnd)
            }
            Event::Eof => Err(self.syntax(crate::Error {
                kind: ErrorKind::UnexpectedEof,
                pos: Pos::resolve(self.src, self.src.len() as u64),
            })),
            _ => Err(self.fixed_syntax("expected value")),
        }
    }
}

enum Text<'de, 's> {
    Borrowed(&'de str),
    Copied(&'s str),
}

impl core::ops::Deref for Text<'_, '_> {
    type Target = str;
    #[expect(clippy::match_same_arms, reason = "the arms differ in lifetime")]
    fn deref(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Copied(s) => s,
        }
    }
}

macro_rules! forward_to_any {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            self.deserialize_any(visitor)
        }
    )*};
}

impl<'de> de::Deserializer<'de> for &mut Deserializer<'de> {
    type Error = JsonSerdeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.any(visitor).map_err(|e| self.fix(e))
    }

    forward_to_any! {
        deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64
        deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64
        deserialize_f64 deserialize_char deserialize_unit deserialize_seq deserialize_map
    }

    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let result = self.wide_integer(visitor, true);
        result.map_err(|e| self.fix(e))
    }

    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let result = self.wide_integer(visitor, false);
        result.map_err(|e| self.fix(e))
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let result = self.narrow_float(visitor);
        result.map_err(|e| self.fix(e))
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let result = self.string_only(visitor);
        result.map_err(|e| self.fix(e))
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_any(visitor)
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value> {
        self.deserialize_any(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: usize,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_any(visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_any(visitor)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let result = match self.peek()? {
            Event::Str { escaped } => {
                self.next()?;
                if escaped {
                    match self.text(true)? {
                        Cow::Owned(s) => visitor.visit_byte_buf(s.into_bytes()),
                        Cow::Borrowed(s) => visitor.visit_borrowed_bytes(s.as_bytes()),
                    }
                } else {
                    visitor.visit_borrowed_bytes(self.lexer().content_a())
                }
            }
            _ => self.any(visitor),
        };
        result.map_err(|e| self.fix(e))
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let result = if self.peek()? == Event::Null {
            self.next()?;
            visitor.visit_none()
        } else {
            visitor.visit_some(&mut *self)
        };
        result.map_err(|e| self.fix(e))
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        let result = if name == RAW_TOKEN {
            self.raw(visitor)
        } else {
            visitor.visit_newtype_struct(&mut *self)
        };
        result.map_err(|e| self.fix(e))
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        let result = match self.peek()? {
            Event::Str { .. } => visitor.visit_enum(UnitOnly { de: self }),
            Event::ObjectStart => {
                self.next()?;
                match visitor.visit_enum(Variant { de: self }) {
                    Ok(value) => self.end_container(value, Event::ObjectEnd),
                    Err(e) => Err(e),
                }
            }
            _ => {
                let unexpected = self.unexpected()?;
                Err(de::Error::invalid_type(unexpected, &visitor))
            }
        };
        result.map_err(|e| self.fix(e))
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.skip()?;
        visitor.visit_unit()
    }
}

struct Seq<'a, 'de> {
    de: &'a mut Deserializer<'de>,
}

impl<'de> de::SeqAccess<'de> for Seq<'_, 'de> {
    type Error = JsonSerdeError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>> {
        if self.de.peek()? == Event::ArrayEnd {
            return Ok(None);
        }
        seed.deserialize(&mut *self.de).map(Some)
    }
}

struct Map<'a, 'de> {
    de: &'a mut Deserializer<'de>,
}

impl<'de> de::MapAccess<'de> for Map<'_, 'de> {
    type Error = JsonSerdeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        match self.de.peek()? {
            Event::ObjectEnd => Ok(None),
            _ => seed.deserialize(MapKey { de: &mut *self.de }).map(Some),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
        seed.deserialize(&mut *self.de)
    }
}

/// An object key. Keys are strings, but decode into numbers and booleans
/// when the target asks for one.
struct MapKey<'a, 'de> {
    de: &'a mut Deserializer<'de>,
}

impl<'de> MapKey<'_, 'de> {
    fn escaped(&mut self) -> Result<bool> {
        match self.de.next()? {
            Event::Key { escaped } => Ok(escaped),
            _ => Err(self.de.fixed_syntax("key must be a string")),
        }
    }

    fn text(&mut self) -> Result<Text<'de, '_>> {
        let escaped = self.escaped()?;
        self.de.text_ref(escaped)
    }

    // A key read as a number or bool: `serde_json` reads those from the
    // raw key, so an escaped key never matches.
    fn key(&mut self) -> Result<Text<'de, '_>> {
        if self.escaped()? {
            return Ok(Text::Borrowed(""));
        }
        self.de.text_ref(false)
    }
}

/// Whether a map key is a number in JSON's own grammar, as `serde_json`
/// requires (no `+`, no leading zeros, no `inf`); integer keys also refuse
/// a fraction, an exponent and `-0`.
pub(crate) fn key_is_number(s: &str, integer: bool) -> bool {
    let b = s.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'-'));
    let digits = |i: &mut usize| {
        let start = *i;
        while b.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i - start
    };
    match b.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            digits(&mut i);
        }
        _ => return false,
    }
    if integer {
        return i == b.len() && s != "-0";
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        if digits(&mut i) == 0 {
            return false;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

macro_rules! parse_key {
    ($($method:ident => $visit:ident: $ty:ty, $grammar:expr),* $(,)?) => {$(
        fn $method<V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value> {
            let text = self.key()?;
            let grammar: Option<bool> = $grammar;
            let parsed = match grammar {
                Some(integer) if !$crate::serde_codec::de::key_is_number(&text, integer) => None,
                _ => text.parse::<$ty>().ok(),
            };
            match parsed {
                Some(v) => visitor.$visit(v),
                None => Err(de::Error::invalid_type(Unexpected::Str(""), &visitor)),
            }
        }
    )*};
}
pub(crate) use parse_key;

impl<'de> de::Deserializer<'de> for MapKey<'_, 'de> {
    type Error = JsonSerdeError;

    fn deserialize_any<V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value> {
        let escaped = self.escaped()?;
        self.de.visit_text(escaped, visitor)
    }

    parse_key! {
        deserialize_bool => visit_bool: bool, None,
        deserialize_i8 => visit_i8: i8, Some(true),
        deserialize_i16 => visit_i16: i16, Some(true),
        deserialize_i32 => visit_i32: i32, Some(true),
        deserialize_i64 => visit_i64: i64, Some(true),
        deserialize_i128 => visit_i128: i128, Some(true),
        deserialize_u8 => visit_u8: u8, Some(true),
        deserialize_u16 => visit_u16: u16, Some(true),
        deserialize_u32 => visit_u32: u32, Some(true),
        deserialize_u64 => visit_u64: u64, Some(true),
        deserialize_u128 => visit_u128: u128, Some(true),
        deserialize_f32 => visit_f32: f32, Some(false),
        deserialize_f64 => visit_f64: f64, Some(false),
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        mut self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        match self.text()? {
            Text::Borrowed(s) => visitor.visit_enum(de::value::BorrowedStrDeserializer::new(s)),
            Text::Copied(s) => {
                visitor.visit_enum(IntoDeserializer::<JsonSerdeError>::into_deserializer(s))
            }
        }
    }

    serde::forward_to_deserialize_any! {
        char str string bytes byte_buf unit unit_struct seq tuple tuple_struct map struct
        identifier ignored_any
    }
}

/// A variant given as a bare string.
struct UnitOnly<'a, 'de> {
    de: &'a mut Deserializer<'de>,
}

impl<'de> de::EnumAccess<'de> for UnitOnly<'_, 'de> {
    type Error = JsonSerdeError;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self)> {
        let value = seed.deserialize(&mut *self.de)?;
        Ok((value, self))
    }
}

impl<'de> de::VariantAccess<'de> for UnitOnly<'_, 'de> {
    type Error = JsonSerdeError;

    fn unit_variant(self) -> Result<()> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, _: T) -> Result<T::Value> {
        Err(de::Error::invalid_type(
            Unexpected::UnitVariant,
            &"newtype variant",
        ))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value> {
        Err(de::Error::invalid_type(Unexpected::UnitVariant, &visitor))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        Err(de::Error::invalid_type(Unexpected::UnitVariant, &visitor))
    }
}

/// A variant given as `{"Name": content}`.
struct Variant<'a, 'de> {
    de: &'a mut Deserializer<'de>,
}

impl<'de> de::EnumAccess<'de> for Variant<'_, 'de> {
    type Error = JsonSerdeError;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self)> {
        let value = seed.deserialize(MapKey { de: &mut *self.de })?;
        Ok((value, self))
    }
}

impl<'de> de::VariantAccess<'de> for Variant<'_, 'de> {
    type Error = JsonSerdeError;

    fn unit_variant(self) -> Result<()> {
        <()>::deserialize(&mut *self.de)
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value> {
        seed.deserialize(&mut *self.de)
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value> {
        de::Deserializer::deserialize_seq(&mut *self.de, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        de::Deserializer::deserialize_map(&mut *self.de, visitor)
    }
}

fn is_scalar(event: Event) -> bool {
    matches!(event, Event::Num | Event::Bool(_) | Event::Null)
}

impl Deserializer<'_> {
    fn at_delimiter(&self) -> bool {
        matches!(
            self.src.get(self.lexer().offset()),
            None | Some(
                b' ' | b'\n' | b'\t' | b'\r' | b'"' | b'[' | b']' | b'{' | b'}' | b',' | b':'
            )
        )
    }
}

/// Decodes consecutive JSON values; see [`Deserializer::into_iter`].
/// After an error the iterator ends.
pub struct StreamDeserializer<'de, T> {
    de: Deserializer<'de>,
    failed: bool,
    output: PhantomData<fn() -> T>,
}

impl<'de, T: Deserialize<'de>> Iterator for StreamDeserializer<'de, T> {
    type Item = Result<T>;

    fn next(&mut self) -> Option<Result<T>> {
        if self.failed {
            return None;
        }
        let de = &mut self.de;
        let result = match de.peek() {
            Ok(Event::Eof) => return None,
            Ok(first) => T::deserialize(&mut *de)
                .map_err(|e| de.fix(e))
                .and_then(|value| match de.next()? {
                    // A number or literal must be followed by a delimiter,
                    // so `1a` is an error rather than `1` and then `a`.
                    Event::End if is_scalar(first) && !de.at_delimiter() => {
                        Err(de.syntax_at(de.lexer().offset() as u64, "trailing characters"))
                    }
                    Event::End => Ok(value),
                    _ => Err(de.fixed_syntax("trailing characters")),
                }),
            Err(e) => Err(e),
        };
        self.failed = result.is_err();
        Some(result)
    }
}
