//! The native codec against `serde_json` (a dev-dependency only): same
//! accept/reject decisions, same decoded values, byte-identical output.
#![allow(clippy::indexing_slicing, reason = "fixed test fixtures")]
use proptest::prelude::*;
use rs_json::{JsonMap, JsonValue, RawValue, json};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

fn arb_json() -> impl Strategy<Value = serde_json::Value> {
    let leaf = prop_oneof![
        Just(serde_json::Value::Null),
        any::<bool>().prop_map(serde_json::Value::Bool),
        any::<i64>().prop_map(serde_json::Value::from),
        any::<u64>().prop_map(serde_json::Value::from),
        any::<f64>().prop_map(serde_json::Value::from),
        any::<f32>().prop_map(|f| serde_json::Value::from(f64::from(f))),
        "\\PC*".prop_map(serde_json::Value::String),
        any::<String>().prop_map(serde_json::Value::String),
    ];
    leaf.prop_recursive(6, 64, 8, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..8).prop_map(serde_json::Value::Array),
            prop::collection::btree_map(any::<String>(), inner, 0..8)
                .prop_map(|m| serde_json::Value::Object(m.into_iter().collect())),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    #[test]
    fn encoding_is_byte_identical(value in arb_json()) {
        let text = serde_json::to_string(&value).unwrap();
        let ours: JsonValue = rs_json::from_str(&text).unwrap();
        prop_assert_eq!(rs_json::to_string(&ours).unwrap(), text.clone());
        prop_assert_eq!(
            rs_json::to_string_pretty(&ours).unwrap(),
            serde_json::to_string_pretty(&value).unwrap()
        );
        prop_assert_eq!(ours.to_string(), text.clone());
        // The value serializer agrees with the text path.
        prop_assert_eq!(rs_json::to_value(&value).unwrap(), ours.clone());
        // And decoding the serde_json value through our Value is lossless.
        let back: serde_json::Value = rs_json::from_value(ours).unwrap();
        prop_assert_eq!(back, value);
    }

    #[test]
    fn floats_print_the_same(f in any::<f64>(), g in any::<f32>()) {
        prop_assert_eq!(rs_json::to_string(&f).unwrap(), serde_json::to_string(&f).unwrap());
        prop_assert_eq!(rs_json::to_string(&g).unwrap(), serde_json::to_string(&g).unwrap());
        if f.is_finite() {
            let text = rs_json::to_string(&f).unwrap();
            prop_assert_eq!(rs_json::from_str::<f64>(&text).unwrap().to_bits(), f.to_bits());
        }
    }

    #[test]
    fn strings_escape_the_same(s in any::<String>()) {
        prop_assert_eq!(rs_json::to_string(&s).unwrap(), serde_json::to_string(&s).unwrap());
        let text = serde_json::to_string(&s).unwrap();
        prop_assert_eq!(rs_json::from_str::<String>(&text).unwrap(), s);
    }

    #[test]
    fn mutated_text_is_accepted_alike(value in arb_json(), cut in any::<usize>(), byte in any::<u8>()) {
        let mut bytes = serde_json::to_vec(&value).unwrap();
        if !bytes.is_empty() {
            let at = cut % bytes.len();
            bytes[at] = byte;
        }
        let theirs = serde_json::from_slice::<serde_json::Value>(&bytes);
        let ours = rs_json::from_slice::<JsonValue>(&bytes);
        match (theirs, ours) {
            (Ok(t), Ok(o)) => prop_assert_eq!(rs_json::to_string(&o).unwrap(), serde_json::to_string(&t).unwrap()),
            (Err(_), Err(_)) => {}
            (Ok(_), Err(e)) => prop_assert!(false, "rejected valid input: {e}"),
            (Err(e), Ok(_)) => prop_assert!(false, "accepted invalid input: {e}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Shape {
    Unit,
    Newtype(u32),
    Tuple(i8, String),
    Struct { a: Option<bool>, b: Vec<f64> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Tagged {
    One { x: u8 },
    Two(Inner),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Untagged {
    Int(i64),
    Text(String),
    List(Vec<Untagged>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Inner {
    y: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Everything {
    shapes: Vec<Shape>,
    tagged: Vec<Tagged>,
    untagged: Vec<Untagged>,
    by_number: BTreeMap<u64, String>,
    by_signed: HashMap<i32, bool>,
    flags: BTreeMap<bool, u8>,
    #[serde(with = "serde_bytes_like")]
    bytes: Vec<u8>,
    unit: (),
    tuple: (u8, char, String),
    nested: Option<Box<Everything>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    absent: Option<u8>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

mod serde_bytes_like {
    pub(super) fn serialize<S: serde::Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }
    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        serde::Deserialize::deserialize(d)
    }
}

fn everything() -> Everything {
    let mut extra = BTreeMap::new();
    extra.insert(
        "zeta".to_owned(),
        serde_json::json!({"deep": [1, 2.5, "x"]}),
    );
    Everything {
        shapes: vec![
            Shape::Unit,
            Shape::Newtype(7),
            Shape::Tuple(-3, "t\n\"q\"".into()),
            Shape::Struct {
                a: None,
                b: vec![0.1, -0.0, 1e300, 5e-324],
            },
        ],
        tagged: vec![Tagged::One { x: 1 }, Tagged::Two(Inner { y: "é".into() })],
        untagged: vec![
            Untagged::Int(-9),
            Untagged::Text("s".into()),
            Untagged::List(vec![Untagged::Int(1)]),
        ],
        by_number: [(u64::MAX, "max".to_owned()), (0, "zero".to_owned())].into(),
        by_signed: [(-1, true)].into(),
        flags: [(true, 1), (false, 0)].into(),
        bytes: vec![0, 255, 34],
        unit: (),
        tuple: (1, '\u{1F600}', "\u{7f}\u{0}".into()),
        nested: Some(Box::new(Everything {
            shapes: vec![],
            tagged: vec![],
            untagged: vec![],
            by_number: BTreeMap::new(),
            by_signed: HashMap::new(),
            flags: BTreeMap::new(),
            bytes: vec![],
            unit: (),
            tuple: (0, 'a', String::new()),
            nested: None,
            absent: Some(3),
            extra: BTreeMap::new(),
        })),
        absent: None,
        extra,
    }
}

#[test]
fn typed_values_encode_and_decode_like_serde_json() {
    let value = everything();
    let theirs = serde_json::to_string(&value).unwrap();
    let ours = rs_json::to_string(&value).unwrap();
    assert_eq!(ours, theirs);
    assert_eq!(
        rs_json::to_string_pretty(&value).unwrap(),
        serde_json::to_string_pretty(&value).unwrap()
    );
    assert_eq!(rs_json::from_str::<Everything>(&ours).unwrap(), value);
    assert_eq!(
        rs_json::from_slice::<Everything>(ours.as_bytes()).unwrap(),
        value
    );
    assert_eq!(
        rs_json::from_reader::<Everything, _>(ours.as_bytes()).unwrap(),
        value
    );
    let tree = rs_json::to_value(&value).unwrap();
    assert_eq!(
        tree.to_string(),
        serde_json::to_value(&value).unwrap().to_string()
    );
    assert_eq!(rs_json::from_value::<Everything>(tree).unwrap(), value);
}

#[test]
fn json_macro_matches_serde_json() {
    let name = "alice";
    let n = 5u8;
    let ours = json!({
        "name": name,
        "n": n,
        "list": [1, -2, 3.5, null, true, false, [], {}, [n, {"k": name}]],
        (format!("dyn{n}")): {"inner": null},
        "trailing": [1, 2,],
    });
    let theirs = serde_json::json!({
        "name": name,
        "n": n,
        "list": [1, -2, 3.5, null, true, false, [], {}, [n, {"k": name}]],
        (format!("dyn{n}")): {"inner": null},
        "trailing": [1, 2,],
    });
    assert_eq!(ours.to_string(), theirs.to_string());
    assert_eq!(json!(null), JsonValue::Null);
    assert_eq!(json!([]), JsonValue::Array(vec![]));
    assert_eq!(json!({}), JsonValue::Object(JsonMap::new()));
    assert_eq!(json!("x"), "x");
    assert_eq!(json!(1.5), 1.5);
}

#[test]
fn value_api() {
    let mut v = json!({"a": {"b": [10, {"c": "d"}]}, "e/f": 1, "m~n": 2});
    assert_eq!(v["a"]["b"][0], 10);
    assert_eq!(v["a"]["b"][1]["c"], "d");
    assert!(v["missing"]["deeper"].is_null());
    assert_eq!(v.pointer("/a/b/1/c").and_then(JsonValue::as_str), Some("d"));
    assert_eq!(v.pointer("/e~1f"), Some(&json!(1)));
    assert_eq!(v.pointer("/m~0n"), Some(&json!(2)));
    assert_eq!(v.pointer("/a/b/01"), None);
    v["new"]["key"] = json!(true);
    assert_eq!(v["new"]["key"], true);
    *v.pointer_mut("/a/b/0").unwrap() = json!("x");
    assert_eq!(v["a"]["b"][0], "x");
    assert_eq!(
        v.get("a")
            .and_then(|a| a.get("b"))
            .map(|b| b.as_array().unwrap().len()),
        Some(2)
    );
    assert_eq!(v["a"].take(), json!({"b": ["x", {"c": "d"}]}));
    assert!(v["a"].is_null());
    assert_eq!(
        format!("{:#}", json!({"k": [1]})),
        "{\n  \"k\": [\n    1\n  ]\n}"
    );
    let parsed: JsonValue = "[1, 2]".parse().unwrap();
    assert_eq!(parsed, json!([1, 2]));
    assert_eq!(JsonValue::from(f64::NAN), JsonValue::Null);
    assert_eq!(json!(u64::MAX).as_u64(), Some(u64::MAX));
    assert_eq!(json!(-1).as_i64(), Some(-1));
    assert_eq!(json!(-1).as_u64(), None);
    assert_eq!(json!(2).as_f64(), Some(2.0));
    assert!(json!(1.0).is_f64());
    assert_eq!(rs_json::JsonNumber::from_f64(f64::INFINITY), None);
    let collected: JsonValue = vec![("a", 1), ("b", 2)].into_iter().collect();
    assert_eq!(collected, json!({"a": 1, "b": 2}));
    // -0 decodes as a float, like serde_json.
    assert_eq!(
        rs_json::from_str::<JsonValue>("-0").unwrap().to_string(),
        "-0.0"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>("-0")
            .unwrap()
            .to_string(),
        "-0.0"
    );
    // Integers past u64 become floats.
    assert_eq!(
        rs_json::from_str::<JsonValue>("18446744073709551616")
            .unwrap()
            .to_string(),
        serde_json::from_str::<serde_json::Value>("18446744073709551616")
            .unwrap()
            .to_string()
    );
}

#[test]
fn raw_values_borrow_and_round_trip() {
    #[derive(Deserialize, Serialize)]
    struct Read<'a> {
        #[serde(borrow)]
        value: RawValue<'a>,
        other: Option<RawValue<'a>>,
        n: u8,
    }
    let text = r#"{"value": {"secret": "s\"3", "list": [1, 2]} , "other": "x", "n": 4}"#;
    let read: Read<'_> = rs_json::from_str(text).unwrap();
    assert_eq!(read.value.get(), r#"{"secret": "s\"3", "list": [1, 2]}"#);
    assert_eq!(read.other.as_ref().unwrap().get(), r#""x""#);
    assert_eq!(read.n, 4);
    let start = text.as_ptr() as usize;
    let at = read.value.get().as_ptr() as usize;
    assert!(
        (start..start + text.len()).contains(&at),
        "borrowed from the input"
    );
    assert_eq!(
        rs_json::to_string(&read).unwrap(),
        r#"{"value":{"secret": "s\"3", "list": [1, 2]},"other":"x","n":4}"#
    );
    assert_eq!(format!("{:?}", read.value), "RawValue(34 bytes)");
    let tree = rs_json::to_value(&read).unwrap();
    assert_eq!(tree["value"]["list"][1], 2);
    let owned = RawValue::deserialize(json!({"k": [true]}))
        .unwrap()
        .into_owned();
    assert_eq!(owned.get(), r#"{"k":[true]}"#);
    let scalar: RawValue<'_> = rs_json::from_str(" 12.5 ").unwrap();
    assert_eq!(scalar.get(), "12.5");
    assert!(RawValue::new("{").is_err());
    assert_eq!(RawValue::from_string(" [1] ".into()).unwrap().get(), "[1]");
}

#[test]
fn streaming_deserializer_and_end() {
    let text = "{\"a\":1}\n[2] 3 \"four\"\n";
    let values: Vec<JsonValue> = rs_json::Deserializer::from_str(text)
        .into_iter::<JsonValue>()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        values,
        vec![json!({"a": 1}), json!([2]), json!(3), json!("four")]
    );
    let mut stream = rs_json::Deserializer::from_slice(b"1 [").into_iter::<JsonValue>();
    assert_eq!(stream.next().unwrap().unwrap(), json!(1));
    assert!(stream.next().unwrap().is_err());
    assert!(stream.next().is_none());
    assert_eq!(
        rs_json::Deserializer::from_str("  ")
            .into_iter::<JsonValue>()
            .count(),
        0
    );

    let mut de = rs_json::Deserializer::from_slice(b" {\"k\": [1]} ");
    let value = JsonValue::deserialize(&mut de).unwrap();
    de.end().unwrap();
    assert_eq!(value, json!({"k": [1]}));
    let mut de = rs_json::Deserializer::from_slice(b"1 2");
    u8::deserialize(&mut de).unwrap();
    let error = de.end().unwrap_err();
    assert_eq!(error.category(), Some(rs_json::JsonSerdeCategory::Syntax));
}

#[test]
fn no_error_text_quotes_input() {
    const SECRET: &str = "hunter2-SECRET";
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Args {
        port: u16,
        mode: Mode,
        map: BTreeMap<u32, u8>,
    }
    #[derive(Debug, Deserialize)]
    enum Mode {
        Read,
    }
    for input in [
        format!(r#"{{"port": "{SECRET}"}}"#),
        format!(r#"{{"{SECRET}": 1}}"#),
        format!(r#"{{"port": 1, "mode": "{SECRET}"}}"#),
        format!(r#"{{"port": 1, "mode": {{"{SECRET}": 1}}}}"#),
        format!(r#"{{"port": 1, "mode": "Read", "map": {{"{SECRET}": 1}}}}"#),
        format!(r#"{{"port": 1, "mode": "Read", "map": {{"1": "{SECRET}"}}}}"#),
        format!(r#"{{"port": 1{SECRET}"#),
        format!(r#"["{SECRET}"#),
        format!(r#"{{"port": 99999999999999999999999{SECRET}}}"#),
    ] {
        let error = rs_json::from_str::<Args>(&input).unwrap_err();
        for text in [
            error.to_string(),
            format!("{error:?}"),
            error.detail().unwrap_or_default().to_owned(),
        ] {
            assert!(!text.contains(SECRET), "{input}: {text}");
        }
        let error = rs_json::from_value::<Args>(rs_json::from_str(&input).unwrap_or(json!(SECRET)))
            .unwrap_err();
        assert!(!error.to_string().contains(SECRET));
        assert!(!format!("{error:?}").contains(SECRET));
    }
}

#[test]
fn map_keys_follow_serde_json() {
    let mut floats = BTreeMap::new();
    floats.insert("k", 1);
    assert_eq!(rs_json::to_string(&floats).unwrap(), r#"{"k":1}"#);
    let ints: BTreeMap<i64, u8> = [(-5, 1), (7, 2)].into();
    assert_eq!(
        rs_json::to_string(&ints).unwrap(),
        serde_json::to_string(&ints).unwrap()
    );
    assert_eq!(rs_json::to_value(&ints).unwrap(), json!({"-5": 1, "7": 2}));
    let chars: BTreeMap<char, u8> = [('x', 1)].into();
    assert_eq!(
        rs_json::to_string(&chars).unwrap(),
        serde_json::to_string(&chars).unwrap()
    );
    let back: BTreeMap<i64, u8> = rs_json::from_value(json!({"-5": 1, "7": 2})).unwrap();
    assert_eq!(back, ints);
    let unit_key: BTreeMap<(), u8> = [((), 1)].into();
    assert!(rs_json::to_string(&unit_key).is_err());
    assert!(serde_json::to_string(&unit_key).is_err());
}

#[test]
fn readme_native_codec_example() {
    use rs_json::{JsonValue, RawValue, json};

    #[derive(serde::Deserialize)]
    struct Envelope<'a> {
        #[serde(borrow)]
        data: RawValue<'a>,
    }

    let doc = json!({"mount": "kv", "ttl": 3600, "tags": ["a", "b"]});
    assert_eq!(doc["ttl"], 3600);
    assert_eq!(
        rs_json::to_string(&doc).unwrap(),
        r#"{"mount":"kv","tags":["a","b"],"ttl":3600}"#
    );

    let env: Envelope = rs_json::from_str(r#"{"data": {"k": [1, 2]}}"#).unwrap();
    assert_eq!(env.data.get(), r#"{"k": [1, 2]}"#);

    let mut de = rs_json::Deserializer::from_str("[1] ");
    let value: JsonValue = serde::Deserialize::deserialize(&mut de).unwrap();
    de.end().unwrap();
    assert_eq!(value, json!([1]));
}

#[test]
fn review_fixes_match_serde_json() {
    use std::collections::{BTreeMap, HashMap};

    // 128-bit integers decode whole.
    for text in [
        "18446744073709551616",
        "340282366920938463463374607431768211455",
        "0",
    ] {
        assert_eq!(
            rs_json::from_str::<u128>(text).ok(),
            serde_json::from_str::<u128>(text).ok()
        );
    }
    for text in [
        "-0",
        "-170141183460469231731687303715884105728",
        "170141183460469231731687303715884105727",
    ] {
        assert_eq!(
            rs_json::from_str::<i128>(text).ok(),
            serde_json::from_str::<i128>(text).ok()
        );
    }
    assert_eq!(
        rs_json::from_str::<u128>(&rs_json::to_string(&u128::MAX).unwrap()).unwrap(),
        u128::MAX
    );

    // An Option map key writes its inner key.
    let map: BTreeMap<Option<u8>, u8> = [(Some(1), 1)].into_iter().collect();
    assert_eq!(
        rs_json::to_string(&map).unwrap(),
        serde_json::to_string(&map).unwrap()
    );
    let none: BTreeMap<Option<u8>, u8> = [(None, 1)].into_iter().collect();
    assert!(rs_json::to_string(&none).is_err() && serde_json::to_string(&none).is_err());

    // Numeric keys follow JSON's number grammar.
    for text in [
        r#"{"+1":2}"#,
        r#"{"01":2}"#,
        r#"{" 1":2}"#,
        r#"{"1":2}"#,
        r#"{"1.0":2}"#,
        r#"{"1":2}"#,
    ] {
        assert_eq!(
            rs_json::from_str::<HashMap<u32, u8>>(text).is_ok(),
            serde_json::from_str::<HashMap<u32, u8>>(text).is_ok(),
            "{text}"
        );
    }
    for text in [r#"{"-0":2}"#, r#"{"-1":2}"#] {
        assert_eq!(
            rs_json::from_str::<HashMap<i8, u8>>(text).is_ok(),
            serde_json::from_str::<HashMap<i8, u8>>(text).is_ok(),
            "{text}"
        );
    }
    for text in [
        r#"{"inf":2}"#,
        r#"{"NaN":2}"#,
        r#"{"1.5e3":2}"#,
        r#"{"-0.5":2}"#,
        r#"{".5":2}"#,
    ] {
        assert_eq!(
            rs_json::from_str::<HashMap<FloatKey, u8>>(text).is_ok(),
            serde_json::from_str::<HashMap<FloatKey, u8>>(text).is_ok(),
            "{text}"
        );
    }

    // An identifier is a string, never a variant index.
    assert!(serde_json::from_str::<TagOnly>("[1]").is_err());
    assert!(rs_json::from_str::<TagOnly>("[1]").is_err());
    assert!(rs_json::from_str::<String>("1").is_err());

    // f32 refuses a value beyond its range.
    assert!(serde_json::from_str::<f32>("1.7976931348623157e308").is_err());
    assert!(rs_json::from_str::<f32>("1.7976931348623157e308").is_err());
    assert_eq!(
        rs_json::from_str::<f32>("0.1").unwrap(),
        serde_json::from_str::<f32>("0.1").unwrap()
    );

    // A custom error at the top level keeps a position.
    let error = rs_json::from_str::<Refuse>("\n 7").err().unwrap();
    assert!(error.to_string().contains("line 2"), "{error}");
    assert!(!format!("{error} {error:?}").contains("secret-text"));

    // An owned raw value decodes from a reader and from a value.
    let buf: rs_json::RawValueBuf = rs_json::from_reader(&b" {\"a\": [1]} "[..]).unwrap();
    assert_eq!(buf.get(), r#"{"a": [1]}"#);
    let buf: rs_json::RawValueBuf = rs_json::from_value(rs_json::json!({"a": [1]})).unwrap();
    assert_eq!(buf.get(), r#"{"a":[1]}"#);
    assert_eq!(rs_json::to_string(&buf).unwrap(), r#"{"a":[1]}"#);
}

/// A float map key, decoded through `deserialize_f64`.
#[derive(Debug)]
struct FloatKey(f64);
impl PartialEq for FloatKey {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}
impl Eq for FloatKey {}
impl std::hash::Hash for FloatKey {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.0.to_bits().hash(h);
    }
}
impl<'de> serde::Deserialize<'de> for FloatKey {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        f64::deserialize(d).map(FloatKey)
    }
}

#[derive(serde::Deserialize, Debug)]
#[serde(tag = "t")]
#[expect(dead_code, reason = "only the decode result matters")]
enum TagOnly {
    X { a: u8 },
    Y,
}

struct Refuse;
impl<'de> serde::Deserialize<'de> for Refuse {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let _ = <u8 as serde::Deserialize>::deserialize(d)?;
        Err(serde::de::Error::custom("secret-text"))
    }
}

#[test]
fn schema_fields_are_available_only_by_explicit_lookup() {
    #[derive(serde::Deserialize, Debug)]
    #[expect(dead_code, reason = "only the error matters")]
    struct Envelope {
        auth: u8,
    }
    let error = rs_json::from_str::<Envelope>(r#"{"other": "secret-value"}"#).unwrap_err();
    assert_eq!(error.detail(), Some("missing field"));
    let text = error.to_string();
    assert_eq!(error.field(), Some("auth"));
    assert!(!text.contains("auth"), "{text}");
    assert!(
        !text.contains("secret") && !text.contains("other"),
        "{text}"
    );
    let error = rs_json::from_str::<Envelope>(r#"{"auth": 1, "auth": 2}"#).unwrap_err();
    assert_eq!(error.field(), Some("auth"));
    assert_eq!(error.detail(), Some("duplicate field"));
    assert!(!error.to_string().contains("auth"));
}

#[test]
fn only_plain_declared_names_are_named() {
    #[derive(serde::Deserialize, Debug)]
    #[expect(dead_code, reason = "only the error matters")]
    struct Envelope {
        auth: u8,
    }
    use serde::de::Error as _;
    let plain = rs_json::JsonSerdeError::missing_field("auth");
    assert_eq!(plain.field(), None);
    assert!(!plain.to_string().contains("auth"));
    assert!(!format!("{plain:?}").contains("auth"));
    for odd in ["we`ird\nname", "", "a b", "x\u{e9}"] {
        let error =
            rs_json::JsonSerdeError::missing_field(Box::leak(odd.to_owned().into_boxed_str()));
        assert_eq!(error.field(), None);
        assert!(!error.to_string().contains('`'), "{error}");
    }
    let long: &'static str = Box::leak("a".repeat(65).into_boxed_str());
    assert_eq!(rs_json::JsonSerdeError::duplicate_field(long).field(), None);
    let unchecked = rs_json::JsonSerdeError::duplicate_field("unverified_identifier");
    assert_eq!(unchecked.field(), None);
    assert_eq!(unchecked.detail(), Some("duplicate field"));
    assert!(!format!("{unchecked} {unchecked:?}").contains("unverified_identifier"));
    // A custom message shaped like the label names nothing.
    let custom = rs_json::JsonSerdeError::custom("missing field `SECRET`");
    assert_eq!(custom.field(), None);
    assert!(!custom.to_string().contains("SECRET"));
    // The value decoder names the field too.
    let error = rs_json::from_value::<Envelope>(rs_json::json!({})).unwrap_err();
    assert_eq!(error.field(), Some("auth"));
    assert!(!error.to_string().contains("auth"));
}

#[test]
fn errors_stay_small() {
    // Results carrying the error sit in callers' async state machines.
    assert!(
        size_of::<rs_json::JsonSerdeError>() <= 32,
        "{}",
        size_of::<rs_json::JsonSerdeError>()
    );
    assert_eq!(size_of::<rs_json::JsonSerdeDetail>(), size_of::<usize>());
}

#[test]
fn raw_protocol_requires_one_complete_json_value() {
    use serde::de::value::{Error, MapDeserializer};

    #[derive(Serialize)]
    #[serde(rename = "$rs_json::private::RawValue")]
    struct RawPayload<'a>(&'a str);

    let valid = [("$rs_json::private::RawValue", "[1, 2]")];
    let foreign = MapDeserializer::<_, Error>::new(valid.into_iter());
    assert_eq!(RawValue::deserialize(foreign).unwrap().get(), "[1, 2]");
    assert_eq!(rs_json::to_string(&RawPayload("[1, 2]")).unwrap(), "[1, 2]");
    for text in ["", "[", "1 2"] {
        let entries = [("$rs_json::private::RawValue", text)];
        let foreign = MapDeserializer::<_, Error>::new(entries.into_iter());
        assert!(rs_json::RawValueBuf::deserialize(foreign).is_err());
        let foreign = MapDeserializer::<_, Error>::new(entries.into_iter());
        assert!(RawValue::deserialize(foreign).is_err());
        let mut output = Vec::new();
        assert!(rs_json::to_writer(&mut output, &RawPayload(text)).is_err());
        assert_eq!(output.as_slice(), b"");
    }
}

#[test]
fn struct_schema_filters_custom_field_candidates() {
    fn reject<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
        u8::deserialize(d)?;
        Err(serde::de::Error::missing_field("unverified_identifier"))
    }
    #[derive(Debug, Deserialize)]
    struct Record {
        #[serde(rename = "item", deserialize_with = "reject")]
        _item: u8,
    }
    let value = json!({"item": 1});
    for error in [
        rs_json::from_str::<Record>(r#"{"item":1}"#).unwrap_err(),
        Record::deserialize(&value).unwrap_err(),
        rs_json::from_value::<Record>(value).unwrap_err(),
    ] {
        assert_eq!(error.field(), None);
        assert_eq!(error.detail(), Some("missing field"));
        assert!(!format!("{error} {error:?}").contains("unverified_identifier"));
    }
}

#[test]
fn reader_reports_the_first_parse_error_before_requesting_more_bytes() {
    use std::io::{self, Read};
    struct NoMoreReads;
    impl Read for NoMoreReads {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("unexpected read after the error was already known");
        }
    }
    for (input, expected) in [
        (b"?".as_slice(), rs_json::JsonSerdeCategory::Syntax),
        (b"[".as_slice(), rs_json::JsonSerdeCategory::Data),
    ] {
        let error = rs_json::from_reader::<bool, _>(input.chain(NoMoreReads)).unwrap_err();
        assert_eq!(error.category(), Some(expected));
    }
    let limit = rs_json::Limits {
        max_depth: 0,
        ..rs_json::Limits::default()
    };
    let error =
        rs_json::from_reader_with_limits::<JsonValue, _>(b"[".as_slice().chain(NoMoreReads), limit)
            .unwrap_err();
    assert!(matches!(error, rs_json::JsonSerdeError::Limit { .. }));
}

#[test]
fn reader_raw_value_preserves_spelling_across_refills() {
    use std::io::{self, Read};
    struct Chunks<'a>(&'a [u8], usize);
    impl Read for Chunks<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(self.1);
            self.0.read(&mut buf[..n])
        }
    }
    let text = "{ \"items\" : [ 1.2000,\n \"a\\u0062\", true ] }";
    for n in [1, 7, 64, 8192] {
        let raw: rs_json::RawValueBuf = rs_json::from_reader(Chunks(text.as_bytes(), n)).unwrap();
        assert_eq!(raw.get(), text);
    }
}

#[test]
fn f32_rounds_once_at_the_requested_precision() {
    for text in ["1.0000000596046448", "-1.0000000596046448", "-0", "1e-45"] {
        let expected = text.parse::<f32>().unwrap().to_bits();
        assert_eq!(rs_json::from_str::<f32>(text).unwrap().to_bits(), expected);
        assert_eq!(
            rs_json::from_reader::<f32, _>(text.as_bytes())
                .unwrap()
                .to_bits(),
            expected
        );
    }
}

#[test]
fn nested_strings_and_map_keys_borrow_from_json_value() {
    #[derive(Deserialize)]
    struct Row<'a> {
        label: &'a str,
    }
    #[derive(Deserialize)]
    enum Item<'a> {
        Named(#[serde(borrow)] Row<'a>),
    }
    let value = json!({"key": [{"Named": {"label": "sample"}}]});
    let result = BTreeMap::<&str, Vec<Item<'_>>>::deserialize(&value).unwrap();
    let (key, items) = result.first_key_value().unwrap();
    let Item::Named(row) = &items[0];
    let original_key = value.as_object().unwrap().first_key_value().unwrap().0;
    assert_eq!(key.as_ptr(), original_key.as_ptr());
    let original = value
        .pointer("/key/0/Named/label")
        .unwrap()
        .as_str()
        .unwrap();
    assert_eq!(row.label.as_ptr(), original.as_ptr());
}
