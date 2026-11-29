//! The JSON writer: a Serde `Serializer` over any `io::Write`, compact or
//! pretty. Output matches the de facto layout of Rust JSON encoders: no
//! spaces in compact form, two-space indents in pretty form, only `"`, `\`
//! and control characters escaped, floats in shortest round-trip form and
//! non-finite floats as `null`.

use super::number::FloatText;
use super::raw::RAW_TOKEN;
use super::{Detail, JsonSerdeError, JsonSerdeResult};
use crate::Category;
use serde::ser::{self, Impossible, Serialize};
use std::io::{self, Write};

type Result<T> = JsonSerdeResult<T>;

pub(crate) fn io_error(_: io::Error) -> JsonSerdeError {
    JsonSerdeError::Serialize {
        category: Category::Io,
        detail: Detail::NONE,
    }
}

pub(crate) fn key_error() -> JsonSerdeError {
    JsonSerdeError::Serialize {
        category: Category::Data,
        detail: Detail::fixed("key must be a string"),
    }
}

pub(crate) fn float_key_error() -> JsonSerdeError {
    JsonSerdeError::Serialize {
        category: Category::Data,
        detail: Detail::fixed("float key must be finite (got NaN or +/-inf)"),
    }
}

/// Layout hooks: compact or pretty.
pub(crate) trait Formatter {
    fn begin_array<W: Write>(&mut self, w: &mut W) -> io::Result<()>;
    fn end_array<W: Write>(&mut self, w: &mut W) -> io::Result<()>;
    fn begin_array_value<W: Write>(&mut self, w: &mut W, first: bool) -> io::Result<()>;
    fn end_array_value(&mut self) {}
    fn begin_object<W: Write>(&mut self, w: &mut W) -> io::Result<()>;
    fn end_object<W: Write>(&mut self, w: &mut W) -> io::Result<()>;
    fn begin_object_key<W: Write>(&mut self, w: &mut W, first: bool) -> io::Result<()>;
    fn begin_object_value<W: Write>(&mut self, w: &mut W) -> io::Result<()>;
    fn end_object_value(&mut self) {}
}

pub(crate) struct Compact;

impl Formatter for Compact {
    fn begin_array<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b"[")
    }
    fn end_array<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b"]")
    }
    fn begin_array_value<W: Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b",") }
    }
    fn begin_object<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b"{")
    }
    fn end_object<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b"}")
    }
    fn begin_object_key<W: Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b",") }
    }
    fn begin_object_value<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b":")
    }
}

#[derive(Default)]
pub(crate) struct Pretty {
    indent: usize,
    has_value: bool,
}

impl Pretty {
    fn newline_indent<W: Write>(&self, w: &mut W) -> io::Result<()> {
        w.write_all(b"\n")?;
        for _ in 0..self.indent {
            w.write_all(b"  ")?;
        }
        Ok(())
    }
}

impl Formatter for Pretty {
    fn begin_array<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.indent += 1;
        self.has_value = false;
        w.write_all(b"[")
    }
    fn end_array<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.indent -= 1;
        if self.has_value {
            self.newline_indent(w)?;
        }
        w.write_all(b"]")
    }
    fn begin_array_value<W: Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if !first {
            w.write_all(b",")?;
        }
        self.newline_indent(w)
    }
    fn end_array_value(&mut self) {
        self.has_value = true;
    }
    fn begin_object<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.indent += 1;
        self.has_value = false;
        w.write_all(b"{")
    }
    fn end_object<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.indent -= 1;
        if self.has_value {
            self.newline_indent(w)?;
        }
        w.write_all(b"}")
    }
    fn begin_object_key<W: Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if !first {
            w.write_all(b",")?;
        }
        self.newline_indent(w)
    }
    fn begin_object_value<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
    fn end_object_value(&mut self) {
        self.has_value = true;
    }
}

// 0 = write as is; otherwise the escape letter, or `u` for `\u00XX`.
#[expect(clippy::indexing_slicing, reason = "bytes index a 256-entry table")]
const ESCAPE: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 0x20 {
        table[i] = b'u';
        i += 1;
    }
    table[0x08] = b'b';
    table[0x09] = b't';
    table[0x0a] = b'n';
    table[0x0c] = b'f';
    table[0x0d] = b'r';
    table[b'"' as usize] = b'"';
    table[b'\\' as usize] = b'\\';
    table
};

/// Write `s` as a quoted, escaped JSON string.
#[expect(
    clippy::indexing_slicing,
    reason = "a byte indexes 256 entries, a nibble 16"
)]
pub(crate) fn write_str<W: Write>(w: &mut W, s: &str) -> io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    w.write_all(b"\"")?;
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &byte) in bytes.iter().enumerate() {
        let escape = ESCAPE[usize::from(byte)];
        if escape == 0 {
            continue;
        }
        if start < i {
            w.write_all(bytes.get(start..i).unwrap_or_default())?;
        }
        if escape == b'u' {
            let hex = [
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[usize::from(byte >> 4)],
                HEX[usize::from(byte & 0xf)],
            ];
            w.write_all(&hex)?;
        } else {
            w.write_all(&[b'\\', escape])?;
        }
        start = i + 1;
    }
    if start < bytes.len() {
        w.write_all(bytes.get(start..).unwrap_or_default())?;
    }
    w.write_all(b"\"")
}

fn write_u64<W: Write>(w: &mut W, n: u64) -> io::Result<()> {
    w.write_all(itoa::Buffer::new().format(n).as_bytes())
}

fn write_i64<W: Write>(w: &mut W, n: i64) -> io::Result<()> {
    w.write_all(itoa::Buffer::new().format(n).as_bytes())
}

pub(crate) fn write_f64<W: Write>(w: &mut W, f: f64) -> io::Result<()> {
    if f.is_finite() {
        w.write_all(FloatText::f64(f).as_bytes())
    } else {
        w.write_all(b"null")
    }
}

fn write_f32<W: Write>(w: &mut W, f: f32) -> io::Result<()> {
    if f.is_finite() {
        w.write_all(FloatText::f32(f).as_bytes())
    } else {
        w.write_all(b"null")
    }
}

/// A Serde serializer writing JSON text.
pub(crate) struct Serializer<W, F> {
    writer: W,
    formatter: F,
}

impl<W: Write> Serializer<W, Compact> {
    pub(crate) fn compact(writer: W) -> Self {
        Self {
            writer,
            formatter: Compact,
        }
    }
}

impl<W: Write> Serializer<W, Pretty> {
    pub(crate) fn pretty(writer: W) -> Self {
        Self {
            writer,
            formatter: Pretty::default(),
        }
    }
}

impl<W: Write, F: Formatter> Serializer<W, F> {
    fn io<T>(r: io::Result<T>) -> Result<T> {
        r.map_err(io_error)
    }

    fn begin_object(&mut self) -> Result<()> {
        Self::io(self.formatter.begin_object(&mut self.writer))
    }

    fn end_object(&mut self) -> Result<()> {
        Self::io(self.formatter.end_object(&mut self.writer))
    }

    fn key(&mut self, first: bool, key: &str) -> Result<()> {
        Self::io(self.formatter.begin_object_key(&mut self.writer, first))?;
        Self::io(write_str(&mut self.writer, key))?;
        Self::io(self.formatter.begin_object_value(&mut self.writer))
    }
}

/// An open array or object.
pub(crate) struct Compound<'a, W, F> {
    ser: &'a mut Serializer<W, F>,
    first: bool,
    /// Close an extra object (a variant wrapper) after the container.
    variant: bool,
    closed: bool,
}

impl<'a, W: Write, F: Formatter> ser::Serializer for &'a mut Serializer<W, F> {
    type Ok = ();
    type Error = JsonSerdeError;
    type SerializeSeq = Compound<'a, W, F>;
    type SerializeTuple = Compound<'a, W, F>;
    type SerializeTupleStruct = Compound<'a, W, F>;
    type SerializeTupleVariant = Compound<'a, W, F>;
    type SerializeMap = Compound<'a, W, F>;
    type SerializeStruct = Compound<'a, W, F>;
    type SerializeStructVariant = Compound<'a, W, F>;

    fn serialize_bool(self, v: bool) -> Result<()> {
        Serializer::<W, F>::io(self.writer.write_all(if v { b"true" } else { b"false" }))
    }
    fn serialize_i8(self, v: i8) -> Result<()> {
        self.serialize_i64(i64::from(v))
    }
    fn serialize_i16(self, v: i16) -> Result<()> {
        self.serialize_i64(i64::from(v))
    }
    fn serialize_i32(self, v: i32) -> Result<()> {
        self.serialize_i64(i64::from(v))
    }
    fn serialize_i64(self, v: i64) -> Result<()> {
        Serializer::<W, F>::io(write_i64(&mut self.writer, v))
    }
    fn serialize_i128(self, v: i128) -> Result<()> {
        Serializer::<W, F>::io(write!(self.writer, "{v}"))
    }
    fn serialize_u8(self, v: u8) -> Result<()> {
        self.serialize_u64(u64::from(v))
    }
    fn serialize_u16(self, v: u16) -> Result<()> {
        self.serialize_u64(u64::from(v))
    }
    fn serialize_u32(self, v: u32) -> Result<()> {
        self.serialize_u64(u64::from(v))
    }
    fn serialize_u64(self, v: u64) -> Result<()> {
        Serializer::<W, F>::io(write_u64(&mut self.writer, v))
    }
    fn serialize_u128(self, v: u128) -> Result<()> {
        Serializer::<W, F>::io(write!(self.writer, "{v}"))
    }
    fn serialize_f32(self, v: f32) -> Result<()> {
        Serializer::<W, F>::io(write_f32(&mut self.writer, v))
    }
    fn serialize_f64(self, v: f64) -> Result<()> {
        Serializer::<W, F>::io(write_f64(&mut self.writer, v))
    }
    fn serialize_char(self, v: char) -> Result<()> {
        let mut buf = [0u8; 4];
        self.serialize_str(v.encode_utf8(&mut buf))
    }
    fn serialize_str(self, v: &str) -> Result<()> {
        Serializer::<W, F>::io(write_str(&mut self.writer, v))
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<()> {
        use ser::SerializeSeq;
        let mut seq = self.serialize_seq(Some(v.len()))?;
        for byte in v {
            seq.serialize_element(byte)?;
        }
        seq.end()
    }
    fn serialize_none(self) -> Result<()> {
        self.serialize_unit()
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<()> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<()> {
        Serializer::<W, F>::io(self.writer.write_all(b"null"))
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<()> {
        self.serialize_unit()
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<()> {
        self.serialize_str(variant)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<()> {
        if name == RAW_TOKEN {
            return value.serialize(RawWriter(&mut self.writer));
        }
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<()> {
        self.begin_object()?;
        self.key(true, variant)?;
        value.serialize(&mut *self)?;
        self.formatter.end_object_value();
        self.end_object()
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq> {
        Serializer::<W, F>::io(self.formatter.begin_array(&mut self.writer))?;
        if len == Some(0) {
            Serializer::<W, F>::io(self.formatter.end_array(&mut self.writer))?;
            return Ok(Compound {
                ser: self,
                first: false,
                variant: false,
                closed: true,
            });
        }
        Ok(Compound {
            ser: self,
            first: true,
            variant: false,
            closed: false,
        })
    }
    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple> {
        self.serialize_seq(Some(len))
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct> {
        self.serialize_seq(Some(len))
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant> {
        self.begin_object()?;
        self.key(true, variant)?;
        let mut compound = self.serialize_seq(Some(len))?;
        compound.variant = true;
        Ok(compound)
    }
    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap> {
        self.begin_object()?;
        if len == Some(0) {
            self.end_object()?;
            return Ok(Compound {
                ser: self,
                first: false,
                variant: false,
                closed: true,
            });
        }
        Ok(Compound {
            ser: self,
            first: true,
            variant: false,
            closed: false,
        })
    }
    fn serialize_struct(self, _: &'static str, len: usize) -> Result<Self::SerializeStruct> {
        self.serialize_map(Some(len))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant> {
        self.begin_object()?;
        self.key(true, variant)?;
        let mut compound = self.serialize_map(Some(len))?;
        compound.variant = true;
        Ok(compound)
    }
    fn collect_str<T: ?Sized + core::fmt::Display>(self, value: &T) -> Result<()> {
        self.serialize_str(&value.to_string())
    }
}

impl<W: Write, F: Formatter> Compound<'_, W, F> {
    fn element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        Serializer::<W, F>::io(
            self.ser
                .formatter
                .begin_array_value(&mut self.ser.writer, self.first),
        )?;
        self.first = false;
        value.serialize(&mut *self.ser)?;
        self.ser.formatter.end_array_value();
        Ok(())
    }

    fn end_array(self) -> Result<()> {
        if !self.closed {
            Serializer::<W, F>::io(self.ser.formatter.end_array(&mut self.ser.writer))?;
        }
        if self.variant {
            self.ser.formatter.end_object_value();
            self.ser.end_object()?;
        }
        Ok(())
    }

    fn field<T: ?Sized + Serialize>(&mut self, key: &str, value: &T) -> Result<()> {
        let first = self.first;
        self.first = false;
        self.ser.key(first, key)?;
        value.serialize(&mut *self.ser)?;
        self.ser.formatter.end_object_value();
        Ok(())
    }

    fn end_map(self) -> Result<()> {
        if !self.closed {
            self.ser.end_object()?;
        }
        if self.variant {
            self.ser.formatter.end_object_value();
            self.ser.end_object()?;
        }
        Ok(())
    }
}

impl<W: Write, F: Formatter> ser::SerializeSeq for Compound<'_, W, F> {
    type Ok = ();
    type Error = JsonSerdeError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.element(value)
    }
    fn end(self) -> Result<()> {
        self.end_array()
    }
}

impl<W: Write, F: Formatter> ser::SerializeTuple for Compound<'_, W, F> {
    type Ok = ();
    type Error = JsonSerdeError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.element(value)
    }
    fn end(self) -> Result<()> {
        self.end_array()
    }
}

impl<W: Write, F: Formatter> ser::SerializeTupleStruct for Compound<'_, W, F> {
    type Ok = ();
    type Error = JsonSerdeError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.element(value)
    }
    fn end(self) -> Result<()> {
        self.end_array()
    }
}

impl<W: Write, F: Formatter> ser::SerializeTupleVariant for Compound<'_, W, F> {
    type Ok = ();
    type Error = JsonSerdeError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.element(value)
    }
    fn end(self) -> Result<()> {
        self.end_array()
    }
}

impl<W: Write, F: Formatter> ser::SerializeMap for Compound<'_, W, F> {
    type Ok = ();
    type Error = JsonSerdeError;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<()> {
        let first = self.first;
        self.first = false;
        Serializer::<W, F>::io(
            self.ser
                .formatter
                .begin_object_key(&mut self.ser.writer, first),
        )?;
        key.serialize(KeyWriter(&mut self.ser.writer))?;
        Serializer::<W, F>::io(self.ser.formatter.begin_object_value(&mut self.ser.writer))
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        value.serialize(&mut *self.ser)?;
        self.ser.formatter.end_object_value();
        Ok(())
    }
    fn end(self) -> Result<()> {
        self.end_map()
    }
}

impl<W: Write, F: Formatter> ser::SerializeStruct for Compound<'_, W, F> {
    type Ok = ();
    type Error = JsonSerdeError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<()> {
        self.field(key, value)
    }
    fn end(self) -> Result<()> {
        self.end_map()
    }
}

impl<W: Write, F: Formatter> ser::SerializeStructVariant for Compound<'_, W, F> {
    type Ok = ();
    type Error = JsonSerdeError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<()> {
        self.field(key, value)
    }
    fn end(self) -> Result<()> {
        self.end_map()
    }
}

macro_rules! reject_scalars {
    () => {
        fn serialize_bool(self, _: bool) -> Result<()> {
            Err(key_error())
        }
        fn serialize_i8(self, _: i8) -> Result<()> {
            Err(key_error())
        }
        fn serialize_i16(self, _: i16) -> Result<()> {
            Err(key_error())
        }
        fn serialize_i32(self, _: i32) -> Result<()> {
            Err(key_error())
        }
        fn serialize_i64(self, _: i64) -> Result<()> {
            Err(key_error())
        }
        fn serialize_u8(self, _: u8) -> Result<()> {
            Err(key_error())
        }
        fn serialize_u16(self, _: u16) -> Result<()> {
            Err(key_error())
        }
        fn serialize_u32(self, _: u32) -> Result<()> {
            Err(key_error())
        }
        fn serialize_u64(self, _: u64) -> Result<()> {
            Err(key_error())
        }
        fn serialize_f32(self, _: f32) -> Result<()> {
            Err(key_error())
        }
        fn serialize_f64(self, _: f64) -> Result<()> {
            Err(key_error())
        }
        fn serialize_char(self, _: char) -> Result<()> {
            Err(key_error())
        }
        fn serialize_unit_variant(self, _: &'static str, _: u32, _: &'static str) -> Result<()> {
            Err(key_error())
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: &T,
        ) -> Result<()> {
            Err(key_error())
        }
    };
}

/// Rejects every non-scalar; shared by the key and raw writers.
macro_rules! reject_compounds {
    () => {
        fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<()> {
            Err(key_error())
        }
        reject_compounds!(some);
    };
    (some) => {
        fn serialize_bytes(self, _: &[u8]) -> Result<()> {
            Err(key_error())
        }
        fn serialize_none(self) -> Result<()> {
            Err(key_error())
        }
        fn serialize_unit(self) -> Result<()> {
            Err(key_error())
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<()> {
            Err(key_error())
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<()> {
            Err(key_error())
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq> {
            Err(key_error())
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple> {
            Err(key_error())
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct> {
            Err(key_error())
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant> {
            Err(key_error())
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap> {
            Err(key_error())
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct> {
            Err(key_error())
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant> {
            Err(key_error())
        }
    };
}

/// Map keys: strings, or scalars written as quoted strings.
struct KeyWriter<'a, W>(&'a mut W);

macro_rules! quoted_key {
    ($($method:ident: $ty:ty => $write:expr;)*) => {$(
        fn $method(self, v: $ty) -> Result<()> {
            let w = self.0;
            (|| -> io::Result<()> {
                w.write_all(b"\"")?;
                $write(&mut *w, v)?;
                w.write_all(b"\"")
            })()
            .map_err(io_error)
        }
    )*};
}

impl<W: Write> ser::Serializer for KeyWriter<'_, W> {
    type Ok = ();
    type Error = JsonSerdeError;
    type SerializeSeq = Impossible<(), JsonSerdeError>;
    type SerializeTuple = Impossible<(), JsonSerdeError>;
    type SerializeTupleStruct = Impossible<(), JsonSerdeError>;
    type SerializeTupleVariant = Impossible<(), JsonSerdeError>;
    type SerializeMap = Impossible<(), JsonSerdeError>;
    type SerializeStruct = Impossible<(), JsonSerdeError>;
    type SerializeStructVariant = Impossible<(), JsonSerdeError>;

    fn serialize_str(self, v: &str) -> Result<()> {
        write_str(self.0, v).map_err(io_error)
    }
    fn serialize_char(self, v: char) -> Result<()> {
        let mut buf = [0u8; 4];
        self.serialize_str(v.encode_utf8(&mut buf))
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<()> {
        self.serialize_str(variant)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<()> {
        value.serialize(self)
    }
    quoted_key! {
        serialize_bool: bool => |w: &mut W, v: bool| w.write_all(if v { b"true" } else { b"false" });
        serialize_i8: i8 => |w: &mut W, v: i8| write_i64(w, i64::from(v));
        serialize_i16: i16 => |w: &mut W, v: i16| write_i64(w, i64::from(v));
        serialize_i32: i32 => |w: &mut W, v: i32| write_i64(w, i64::from(v));
        serialize_i64: i64 => |w: &mut W, v: i64| write_i64(w, v);
        serialize_i128: i128 => |w: &mut W, v: i128| write!(w, "{v}");
        serialize_u8: u8 => |w: &mut W, v: u8| write_u64(w, u64::from(v));
        serialize_u16: u16 => |w: &mut W, v: u16| write_u64(w, u64::from(v));
        serialize_u32: u32 => |w: &mut W, v: u32| write_u64(w, u64::from(v));
        serialize_u64: u64 => |w: &mut W, v: u64| write_u64(w, v);
        serialize_u128: u128 => |w: &mut W, v: u128| write!(w, "{v}");
    }
    fn serialize_f32(self, v: f32) -> Result<()> {
        if !v.is_finite() {
            return Err(float_key_error());
        }
        let w = self.0;
        (|| -> io::Result<()> {
            w.write_all(b"\"")?;
            write_f32(w, v)?;
            w.write_all(b"\"")
        })()
        .map_err(io_error)
    }
    fn serialize_f64(self, v: f64) -> Result<()> {
        if !v.is_finite() {
            return Err(float_key_error());
        }
        let w = self.0;
        (|| -> io::Result<()> {
            w.write_all(b"\"")?;
            write_f64(w, v)?;
            w.write_all(b"\"")
        })()
        .map_err(io_error)
    }
    // `serde_json` writes `Some(k)` as the key `k`; `None` is refused.
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<()> {
        value.serialize(self)
    }
    reject_compounds!(some);
    fn collect_str<T: ?Sized + core::fmt::Display>(self, value: &T) -> Result<()> {
        self.serialize_str(&value.to_string())
    }
}

/// Validates the raw-value protocol payload before writing it verbatim.
struct RawWriter<'a, W>(&'a mut W);

impl<W: Write> ser::Serializer for RawWriter<'_, W> {
    type Ok = ();
    type Error = JsonSerdeError;
    type SerializeSeq = Impossible<(), JsonSerdeError>;
    type SerializeTuple = Impossible<(), JsonSerdeError>;
    type SerializeTupleStruct = Impossible<(), JsonSerdeError>;
    type SerializeTupleVariant = Impossible<(), JsonSerdeError>;
    type SerializeMap = Impossible<(), JsonSerdeError>;
    type SerializeStruct = Impossible<(), JsonSerdeError>;
    type SerializeStructVariant = Impossible<(), JsonSerdeError>;

    fn serialize_str(self, v: &str) -> Result<()> {
        super::raw::validate_text(v).map_err(|_| JsonSerdeError::Serialize {
            category: Category::Data,
            detail: Detail::fixed("invalid raw JSON value"),
        })?;
        self.0.write_all(v.as_bytes()).map_err(io_error)
    }
    reject_scalars!();
    reject_compounds!();
}
