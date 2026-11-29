//! The JSON reader: a Serde `Deserializer` driven by rs-json's own pull
//! parser over a byte or string slice. Strings without escapes and raw
//! values borrow from the input.

use super::raw::{RAW_TOKEN, RawAccess};
use super::{Detail, JsonSerdeCategory, JsonSerdeError, JsonSerdeResult};
use crate::lex::Lexer;
use crate::lex::read::ReadLexer;
use crate::lex::slice::SliceLexer;
use crate::stack::Frame;
use crate::stream::{Event, PullParser};
use crate::{ErrorKind, Limits};
use alloc::borrow::Cow;
use core::marker::PhantomData;
use serde::de::{self, Deserialize, DeserializeSeed, IntoDeserializer, Unexpected, Visitor};
use std::io::Read;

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
pub struct Deserializer<'de, L: Lexer = SliceLexer<'de>> {
    src: Option<&'de [u8]>,
    // The whole input as text once it is known to be UTF-8, so string
    // content is sliced instead of validated again.
    text_src: Option<&'de str>,
    parser: PullParser<L>,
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
            src: Some(src),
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
        self.end_document()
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
}

pub(super) fn from_reader<T: de::DeserializeOwned, R: Read>(
    reader: R,
    limits: Limits,
) -> Result<T> {
    let lexer = ReadLexer::new(reader, crate::config::BufConfig::default(), limits);
    let mut de = Deserializer {
        src: None,
        text_src: None,
        parser: PullParser::new(lexer, capped(limits)),
        peeked: None,
        scratch: String::new(),
    };
    let value = T::deserialize(&mut de).map_err(|error| de.fix(error))?;
    de.end_document()?;
    Ok(value)
}

pub(super) trait Input: Lexer {
    fn cursor(&self) -> u64;
    fn integral(&self) -> bool;
    fn start_capture(&mut self, _event: Event) {}
    fn take_capture(&mut self) -> Option<Vec<u8>> {
        None
    }
}

impl Input for SliceLexer<'_> {
    fn cursor(&self) -> u64 {
        self.offset() as u64
    }
    fn integral(&self) -> bool {
        self.number_is_integer()
    }
}

impl<R: Read> Input for ReadLexer<R> {
    fn cursor(&self) -> u64 {
        self.offset()
    }
    fn integral(&self) -> bool {
        !self
            .content()
            .iter()
            .any(|b| matches!(b, b'.' | b'e' | b'E'))
    }
    fn start_capture(&mut self, first: Event) {
        // The first token was peeked before capture began. Preserve its exact lexical form.
        let prefix = match first {
            Event::ArrayStart => vec![b'['],
            Event::ObjectStart => vec![b'{'],
            Event::Str { .. } => [b"\"".as_slice(), self.content(), b"\""].concat(),
            Event::Num => self.content().to_vec(),
            Event::Bool(true) => b"true".to_vec(),
            Event::Bool(false) => b"false".to_vec(),
            Event::Null => b"null".to_vec(),
            _ => Vec::new(),
        };
        self.begin_raw(prefix);
    }
    fn take_capture(&mut self) -> Option<Vec<u8>> {
        self.finish_raw()
    }
}

#[allow(
    private_bounds,
    reason = "the public constructors select the slice backend"
)]
impl<'de, L: Input> Deserializer<'de, L> {
    fn end_document(&mut self) -> Result<()> {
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

    fn lexer(&self) -> &L {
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
        let pos = self.lexer().position(self.lexer().cursor());
        // The column of the last byte read.
        (pos.line as usize, (pos.col as usize).saturating_sub(1))
    }

    /// A syntax error at the byte at `offset`.
    fn syntax_at(&self, offset: u64, label: &'static str) -> JsonSerdeError {
        let pos = self.lexer().position(offset);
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

    // Borrow unescaped slice strings for 'de; reader strings last until the next refill.
    fn text_ref(&mut self, escaped: bool) -> Result<Text<'de, '_>> {
        let lexer = self.parser.lexer();
        let span = lexer.span();
        let start = usize::try_from(span.start).unwrap_or(usize::MAX);
        let range = start..start.saturating_add(span.len as usize);
        let borrowed = self
            .text_src
            .and_then(|s| s.get(range.clone()))
            .or_else(|| {
                let bytes = self.src?.get(range)?;
                core::str::from_utf8(bytes).ok()
            });
        let text = match borrowed {
            Some(text) if !escaped => return Ok(Text::Borrowed(text)),
            Some(text) => text,
            None => core::str::from_utf8(lexer.content())
                .map_err(|_| self.fixed_syntax("invalid string"))?,
        };
        if !escaped {
            return Ok(Text::Copied(text));
        }
        self.scratch.clear();
        crate::unescape::unescape_into(text, &mut self.scratch);
        Ok(Text::Copied(&self.scratch))
    }

    fn visit_text<V: Visitor<'de>>(&mut self, escaped: bool, visitor: V) -> Result<V::Value> {
        match self.text_ref(escaped)? {
            Text::Borrowed(s) => visitor.visit_borrowed_str(s),
            Text::Copied(s) => visitor.visit_str(s),
        }
    }

    fn visit_number<V: Visitor<'de>>(&mut self, visitor: V) -> Result<V::Value> {
        let lexer = self.lexer();
        let raw = lexer.content();
        if lexer.integral() {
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
        if !lexer.integral() {
            return self.visit_number(visitor);
        }
        let text = core::str::from_utf8(lexer.content()).unwrap_or_default();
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
        let text =
            core::str::from_utf8(self.lexer().content()).map_err(|_| Self::out_of_range())?;
        let value = text
            .parse::<f32>()
            .ok()
            .filter(|f| f.is_finite())
            .ok_or_else(Self::out_of_range)?;
        visitor.visit_f32(value)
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
        self.parser.lexer_mut().start_capture(first);
        self.skip()?;
        let text = if let Some(src) = self.src {
            let end = usize::try_from(self.lexer().cursor()).unwrap_or(usize::MAX);
            let text = src
                .get(start..end)
                .and_then(|b| core::str::from_utf8(b).ok())
                .ok_or_else(|| self.fixed_syntax("invalid string"))?;
            Cow::Borrowed(text)
        } else {
            let text = self
                .parser
                .lexer_mut()
                .take_capture()
                .and_then(|v| String::from_utf8(v).ok())
                .ok_or_else(|| self.fixed_syntax("invalid string"))?;
            Cow::Owned(text)
        };
        visitor.visit_map(RawAccess { text: Some(text) })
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
                pos: self.lexer().position(self.lexer().cursor()),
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

impl<'de, L: Input> de::Deserializer<'de> for &mut Deserializer<'de, L> {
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
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_any(visitor)
            .map_err(|error| error.verify_field(fields))
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let result = match self.peek()? {
            Event::Str { escaped } => {
                self.next()?;
                match self.text_ref(escaped)? {
                    Text::Borrowed(s) => visitor.visit_borrowed_bytes(s.as_bytes()),
                    Text::Copied(s) if escaped => visitor.visit_byte_buf(s.as_bytes().to_vec()),
                    Text::Copied(s) => visitor.visit_bytes(s.as_bytes()),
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

struct Seq<'a, 'de, L: Input> {
    de: &'a mut Deserializer<'de, L>,
}

impl<'de, L: Input> de::SeqAccess<'de> for Seq<'_, 'de, L> {
    type Error = JsonSerdeError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>> {
        if self.de.peek()? == Event::ArrayEnd {
            return Ok(None);
        }
        seed.deserialize(&mut *self.de).map(Some)
    }
}

struct Map<'a, 'de, L: Input> {
    de: &'a mut Deserializer<'de, L>,
}

impl<'de, L: Input> de::MapAccess<'de> for Map<'_, 'de, L> {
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
struct MapKey<'a, 'de, L: Input> {
    de: &'a mut Deserializer<'de, L>,
}

impl<'de, L: Input> MapKey<'_, 'de, L> {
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

impl<'de, L: Input> de::Deserializer<'de> for MapKey<'_, 'de, L> {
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
struct UnitOnly<'a, 'de, L: Input> {
    de: &'a mut Deserializer<'de, L>,
}

impl<'de, L: Input> de::EnumAccess<'de> for UnitOnly<'_, 'de, L> {
    type Error = JsonSerdeError;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self)> {
        let value = seed.deserialize(&mut *self.de)?;
        Ok((value, self))
    }
}

impl<'de, L: Input> de::VariantAccess<'de> for UnitOnly<'_, 'de, L> {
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
struct Variant<'a, 'de, L: Input> {
    de: &'a mut Deserializer<'de, L>,
}

impl<'de, L: Input> de::EnumAccess<'de> for Variant<'_, 'de, L> {
    type Error = JsonSerdeError;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self)> {
        let value = seed.deserialize(MapKey { de: &mut *self.de })?;
        Ok((value, self))
    }
}

impl<'de, L: Input> de::VariantAccess<'de> for Variant<'_, 'de, L> {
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
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        de::Deserializer::deserialize_struct(&mut *self.de, "", fields, visitor)
    }
}

fn is_scalar(event: Event) -> bool {
    matches!(event, Event::Num | Event::Bool(_) | Event::Null)
}

impl Deserializer<'_> {
    fn at_delimiter(&self) -> bool {
        matches!(
            self.src.and_then(|src| src.get(self.lexer().offset())),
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
