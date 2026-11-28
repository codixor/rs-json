//! Native Serde codec against `serde_json`: typed decode and encode, `Value`
//! decode and encode, and borrowed-string decode. Inputs are generated once
//! so every function measures the same bytes.

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, hint::black_box};

#[derive(Serialize, Deserialize, Clone)]
struct Lease {
    id: String,
    ttl: u64,
    renewable: bool,
    ratio: f64,
    policies: Vec<String>,
    meta: BTreeMap<String, String>,
    parent: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct Page {
    keys: Vec<Lease>,
}

#[derive(Deserialize)]
struct Borrowed<'a> {
    #[serde(borrow)]
    #[expect(dead_code, reason = "decoded to measure borrowing")]
    id: &'a str,
    ttl: u64,
}

fn page(n: usize) -> Page {
    let keys = (0..n)
        .map(|i| Lease {
            id: format!("auth/token/create/{i:08x}"),
            ttl: 3600 + i as u64,
            renewable: i % 2 == 0,
            ratio: f64::from(u32::try_from(i).unwrap_or(0)) / 7.0,
            policies: vec!["default".into(), format!("team-{}", i % 13)],
            meta: [
                ("owner".to_string(), format!("user{i}")),
                ("path".into(), "kv/data/app".into()),
            ]
            .into_iter()
            .collect(),
            parent: (i % 3 == 0).then_some(i as u64),
        })
        .collect();
    Page { keys }
}

fn bench(c: &mut Criterion) {
    for n in [1usize, 100, 5000] {
        let doc = page(n);
        let text = serde_json::to_string(&doc).unwrap();
        assert_eq!(text, rs_json::to_string(&doc).unwrap());
        let mut g = c.benchmark_group(format!("serde/{n}"));
        g.throughput(Throughput::Bytes(text.len() as u64));
        g.bench_function("decode typed/serde_json", |b| {
            b.iter(|| serde_json::from_str::<Page>(black_box(&text)).unwrap());
        });
        g.bench_function("decode typed/rs_json", |b| {
            b.iter(|| rs_json::from_str::<Page>(black_box(&text)).unwrap());
        });
        g.bench_function("encode typed/serde_json", |b| {
            b.iter(|| serde_json::to_vec(black_box(&doc)).unwrap());
        });
        g.bench_function("encode typed/rs_json", |b| {
            b.iter(|| rs_json::to_vec(black_box(&doc)).unwrap());
        });
        g.bench_function("decode Value/serde_json", |b| {
            b.iter(|| serde_json::from_str::<serde_json::Value>(black_box(&text)).unwrap());
        });
        g.bench_function("decode Value/rs_json", |b| {
            b.iter(|| rs_json::from_str::<rs_json::JsonValue>(black_box(&text)).unwrap());
        });
        let sv: serde_json::Value = serde_json::from_str(&text).unwrap();
        let rv: rs_json::JsonValue = rs_json::from_str(&text).unwrap();
        g.bench_function("encode Value/serde_json", |b| {
            b.iter(|| serde_json::to_vec(black_box(&sv)).unwrap());
        });
        g.bench_function("encode Value/rs_json", |b| {
            b.iter(|| rs_json::to_vec(black_box(&rv)).unwrap());
        });
        g.finish();
    }
    let small = r#"{"id":"auth/token/create/0000002a","ttl":3600}"#;
    let mut g = c.benchmark_group("serde/borrowed");
    g.throughput(Throughput::Bytes(small.len() as u64));
    g.bench_function("serde_json", |b| {
        b.iter(|| {
            serde_json::from_str::<Borrowed<'_>>(black_box(small))
                .unwrap()
                .ttl
        });
    });
    g.bench_function("rs_json", |b| {
        b.iter(|| {
            rs_json::from_str::<Borrowed<'_>>(black_box(small))
                .unwrap()
                .ttl
        });
    });
    g.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
