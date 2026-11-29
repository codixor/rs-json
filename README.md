# rs-json

Parse JSON into a borrowed document, read a stream one event at a time, or
decode into a Rust type with Serde. Version 0.6.0 requires Rust 1.100 or newer.
[crates.io](https://crates.io/crates/rs-json/0.6.0) · [API reference](https://docs.rs/rs-json/0.6.0/rs_json/)

## Quick start

```sh
cargo add rs-json@0.6.0
```

```rust
use rs_json::parse;

fn main() -> Result<(), rs_json::Error> {
    let doc = parse(r#"{"service":"api","ports":[8080,8443]}"#)?;
    let root = doc.root();
    assert_eq!(root.get("service").unwrap().as_str().as_deref(), Some("api"));
    let port = root.get("ports").and_then(|v| v.at(1)).and_then(|v| v.as_i64());
    assert_eq!(port, Some(8443));
    Ok(())
}
```

Use `parse_bytes` for a UTF-8 byte slice and `Parser::parse` to reuse the
parser's buffers across documents. Both expose the same 16-byte tape nodes.

## Shared parser limits

Since version 0.4, the parser uses the inclusive defaults from `rs_format::Limits`.
Use `parse_with_limits`, `parse_bytes_with_limits`, `Parser::limits` or the
limits parameter on `PullParser`. With the `serde` feature, use
`from_str_with_limits`, `from_slice_with_limits` or `from_reader_with_limits`.
Their convenience counterparts use `Limits::default()`.

| Field | Default | JSON accounting |
| --- | ---: | --- |
| `max_depth` | 128 | Open objects and arrays. A scalar has depth zero. An empty root container has depth one. |
| `max_document_bytes` | 16 MiB | Encoded input bytes, including whitespace and delimiters. |
| `max_token_bytes` | 1 MiB | Encoded bytes of a string or key body, number, or `true`, `false` and `null` literal. Quotes are excluded and escape sequences count in full. |
| `max_expansion` | 32 Mi units | JSON has no expansion constructs. Escapes decode to the same or fewer bytes, so every document costs zero units. |

The native parser can use larger custom limits. Its tape stores 32-bit offsets
and individual token spans use 32-bit lengths. The typed text decoder
runs on rs-json's own pull parser with an inclusive hard ceiling of 128 open
containers to bound its call stack. A request for a larger typed depth still reports `Category::Limit`
at the 129th opener. A `from_value` conversion starts with an already-owned
value and has no encoded input to measure. The file helper takes a snapshot
before parsing. Use `FileDocument::document_with_limits` on that snapshot,
or a bounded `PullParser` to validate a file incrementally.

In 0.3 the default native depth was 512, the DOM document cap was `u32::MAX`
bytes, and reader strings and numbers allowed 64 MiB. Existing `Limits`
struct literals can use `..Limits::default()` to fill the new expansion field.

```rust
use rs_json::{ErrorKind, Parser};

let mut parser = Parser::new();
parser.limits.max_depth = 1;
assert!(parser.parse("[1, 2]").is_ok());
let error = parser.parse("[{}]").unwrap_err();
assert_eq!(error.kind, ErrorKind::DepthLimit);
assert_eq!(error.offset(), 1);
```

## Parsing a reader

Enable the `read` feature to use `PullParser::from_reader` with a `std::io::Read`
source. The parser borrows token bytes from its refill buffer and retains a
token that spans multiple reads. Skipped values obey the same limits.
With `multi_document(true)` each root starts a fresh byte budget immediately
after the previous root. Separator whitespace counts toward the next budget.
Positions stay relative to the beginning of the stream. Consecutive values and
newline-delimited JSON are supported. RFC 7464 record separators require external framing.

```rust
use rs_json::{Limits, config::BufConfig, stream::{Event, PullParser}};

fn main() -> Result<(), rs_json::Error> {
    let input = &b"{\"page\":1} {\"page\":2}"[..];
    let mut parser = PullParser::from_reader(input, BufConfig::default(), Limits::default())
        .multi_document(true);
    for _ in 0..2 {
        parser.skip_value()?;
        assert_eq!(parser.next_event()?, Event::End);
    }
    assert_eq!(parser.next_event()?, Event::Eof);
    Ok(())
}
```

## Optional APIs and migration

| Feature | API |
|---------|-----|
| `std` (default) | `input::parse_file` returns owned file bytes. Call `.document()?` to parse. |
| `simd` (default) | Portable 16-byte string scans. `simd-dyn` enables this path with `std`. |
| `read` | Synchronous, bounded-buffer reader events. |
| `mmap` | Enables [Codixor's rs-mmap](https://crates.io/crates/rs-mmap). On Unix and Windows, large ordinary files use anonymous mapped snapshots. `unsafe map_immutable_file` provides zero-copy input when the caller guarantees immutability. |
| `ndjson` | `lines` and `for_each_document` for newline-delimited records. |
| `pointer` | `stream::pointer::PointerSet::compile` and `.select` for streaming RFC 6901 matches. |
| `serde` | Native Serde encoder and decoder on rs-json's own parser and writer, with `JsonValue`, `JsonMap`, `JsonNumber`, `json!`, `RawValue` and `StreamDeserializer`, plus `Value::to_serde` for converting a native tape value. No `serde_json` dependency. |
| `ld` | The 0.1 JSON-LD document, array, object and Google profile builders. Enables `serde`. |
| `legacy` | Import `rs_json::legacy::parse` to keep 0.1 indexing, raw string bodies and missing-value behavior during migration. |

Since 0.2, the root `parse` function returns a `Document`. Use `doc.root().get("name")` for
fields, `.at(i)` for array elements and `.raw()` for the original token text.
String `.as_str()` returns decoded text. Errors provide a byte offset, line
and column. New code can use these diagnostics without storing source text.

Use `FormatError` for format-independent handling of native, typed and legacy
errors. It exposes a `Category` and the known coordinates in a `Position`.
Errors discard source text and custom Serde and I/O messages before callers
can format or traverse them. Native failures and typed limit failures carry
byte offsets and one-based byte columns. Typed decode failures carry the
line and column of the byte that failed. A numeric range error is classified as `Data`.
DOM-to-Serde conversion reports locations in the original document. An unavailable coordinate is `None`.

```rust
use rs_json::{Category, FormatError, Limits, parse_with_limits};

let limits = Limits { max_token_bytes: 2, ..Limits::default() };
let error = parse_with_limits(r#"{"long":0}"#, limits).unwrap_err();
let diagnostic: &dyn FormatError = &error;
assert_eq!(diagnostic.category(), Category::Limit);
assert_eq!(diagnostic.position().unwrap().offset, Some(4));
```

The existing `JsonSerdeError::category()` and `position()` accessors retain
their backend-specific return types. Use `FormatError::category(&error)` to
include encoding and limit failures. Code matching `Serialize { message }` can
now match `Serialize { category, .. }`. The legacy extract accessors return `None`.

## Safe Serde error detail

For the typed example below, enable the codec and Serde's derive macros.

```sh
cargo add rs-json@0.6.0 --features serde
cargo add serde@1 --features derive
```

With the `serde` feature, `JsonSerdeError::detail()` can identify a missing
or duplicate field, an unknown field or variant, the kinds involved in a type
mismatch, or a JSON grammar error. Every word of `detail()` comes from a fixed
set of labels. Field and variant names, input values, custom error text and
free-form type expectations are omitted from it. A custom decode error with
recognized wording can select the same labels. Unrecognized or oversized
messages yield `None`. `Display` and `Debug` preserve numeric position
metadata. Since 0.6, `Display` and `JsonSerdeError::field()` also name a
missing or duplicate field that the type declares ("missing field `auth`"),
when the name is at most 64 identifier-like characters. Serde's derives pass
that name from the type; a hand-written `Deserialize` that passes input text
to `missing_field` would defeat this, so do not do that. Two errors that
differ only in the field they name are no longer equal. On Serde decode errors,
the backend reports these coordinates, and custom errors can supply them.

```rust
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Args { port: u16 }

let error = rs_json::from_str::<Args>(r#"{"extra": 1}"#).unwrap_err();
assert_eq!(error.detail(), Some("unknown field"));
let error = rs_json::from_str::<Args>(r#"{"port": "demo"}"#).unwrap_err();
assert_eq!(error.detail(), Some("invalid type: a string, expected u16"));
let error = rs_json::from_str::<Args>("{}").unwrap_err();
assert_eq!(error.detail(), Some("missing field"));
```

I/O and limit errors have no detail. In 0.5, `JsonSerdeError::Serialize` and
`Deserialize` gained a `detail` field. Include `..` when matching only the
existing fields, and use `detail: JsonSerdeDetail::NONE` when constructing
an error without detail. The encoders (`to_vec`, `to_string`,
`to_writer`, `to_value` and the pretty forms) now accept unsized values such
as `&[T]` and `&str`.

## Native Serde codec

Since 0.6 the `serde` feature is a complete Serde codec of its own and no
longer depends on `serde_json`. It covers what a service usually takes from
`serde_json`:

| `serde_json` | rs-json 0.6 |
| --- | --- |
| `Value`, `Map`, `Number` | `JsonValue`, `JsonMap`, `JsonNumber` (same methods, indexing, `pointer`, `take`, `From` impls) |
| `json!` | `rs_json::json!` |
| `&RawValue` (borrowed) | `rs_json::RawValue<'a>` with `#[serde(borrow)]` |
| `Box<RawValue>` (owned) | `rs_json::RawValueBuf` (also decodes from a reader or a `JsonValue`) |
| `Deserializer::from_slice(..).end()`, `.into_iter()` | `rs_json::Deserializer`, `StreamDeserializer` |
| `from_slice`, `from_str`, `from_reader`, `from_value`, `to_*` | same names |

Encoded output is byte for byte what `serde_json` writes, including float
text (both use `zmij`), string escapes, pretty indentation and sorted map
keys, so hashes and signatures over encoded JSON do not change. A
differential fuzz of 1.5 million generated documents and 40 million floats
found no difference in encoded output or accepted input, apart from these
deliberate ones:

- invalid UTF-8 is rejected everywhere, also inside ignored fields;
- a `StreamDeserializer` stops after its first error;
- error text never quotes the input, a key, a value or a custom message;
- nesting stops at 128 levels (`serde_json` stops at 127), also inside
  skipped fields;
- error columns can differ by a byte or two from `serde_json`'s.

Not yet covered: a `Deserializer` over a reader, decoding several values
from one `Deserializer` without `into_iter`, `StreamDeserializer::byte_offset`,
and `serde_json::Map`'s `with_capacity` and `map::Entry` (`JsonMap` is a
`BTreeMap`).

```rust
use rs_json::{JsonValue, RawValue, json};

let doc = json!({"mount": "kv", "ttl": 3600, "tags": ["a", "b"]});
assert_eq!(doc["ttl"], 3600);
assert_eq!(rs_json::to_string(&doc).unwrap(), r#"{"mount":"kv","tags":["a","b"],"ttl":3600}"#);

#[derive(serde::Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    data: RawValue<'a>,
}
let env: Envelope = rs_json::from_str(r#"{"data": {"k": [1, 2]}}"#).unwrap();
assert_eq!(env.data.get(), r#"{"k": [1, 2]}"#);

let mut de = rs_json::Deserializer::from_str("[1] ");
let value: JsonValue = serde::Deserialize::deserialize(&mut de).unwrap();
de.end().unwrap();
assert_eq!(value, json!([1]));
```

Moving from 0.5: `JsonValue`, `JsonMap` and `JsonNumber` are now rs-json types
instead of `serde_json` aliases, and `JsonSerdeCategory` is rs-json's own enum
with the same `Io`, `Syntax`, `Data` and `Eof` variants.

## Benchmarks

The [0.6 Serde codec results](https://github.com/codixor/rs-json/blob/v0.6.0/docs/BENCH.md#06-native-serde-codec)
compare typed and `JsonValue` encoding and decoding with `serde_json` 1.0.154.

The [0.4 benchmark results](https://github.com/codixor/rs-json/blob/v0.5.0/docs/BENCH.md#04-shared-limits-on-arbi-pc) compare the
limited native slice parser with 0.3.0 on eight fixtures.

The [0.2.0 benchmark report](https://github.com/codixor/rs-json/blob/v0.2.0/docs/BENCH.md)
includes one-shot and reused parser results, reader peak RSS and corpus comparisons.

Licensed under MIT OR Apache-2.0.
