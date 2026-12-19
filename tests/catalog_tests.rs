//! D-07 catalog: discovery, deterministic bytes, drift gate, empty root.
//! Small fixtures in scratch temp dirs only; no real data root is touched.

#![cfg(feature = "catalog")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use tape_kit::{
    build_catalog, catalog_from_envelope_str, catalog_to_envelope_string,
    catalog_to_envelope_string_pretty, fred_dtb3_registry, registry_to_envelope_string, sha256_hex,
    to_envelope_string, validate_catalog, Candle, Catalog, CatalogDrift, CatalogEntry,
    CatalogError, CatalogSpan, DatasetKind, Provenance, Tape, TapeMeta, Timeframe,
};

const DAY: i64 = 86_400_000;
/// 2024-01-02T00:00:00Z.
const D1: i64 = 1_704_153_600_000;
const D2: i64 = D1 + DAY;
const D3: i64 = D2 + DAY;

const NOW: &str = "2026-12-15T00:00:00Z";

/// factors-kit envelope: `YYYYMMDD` integer date keys.
const FACTORS_ENVELOPE: &str = r#"{"fmt":"estate.data","ver":1,"kind":"quant.factors.v1","updatedAt":"2026-12-10T07:07:45Z","data":{"name":"ff-daily","days":[{"date":20240102,"mkt_rf":9,"smb":-23,"hml":-28,"rf":1},{"date":20240103,"mkt_rf":45,"smb":-34,"hml":-3,"rf":1}]}}"#;
/// factors-kit envelope: `[YYYYMMDD, value]` points.
const RATES_ENVELOPE: &str = r#"{"fmt":"estate.data","ver":1,"kind":"quant.rates.v1","updatedAt":"2026-12-10T07:07:45Z","data":{"name":"DGS3MO","points":[[20240102,540],[20240103,541]]}}"#;

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("tape-kit-catalog-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch dir");
        Self { path }
    }

    fn write(&self, rel: &str, contents: &str) -> PathBuf {
        let path = self.path.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent dir");
        }
        std::fs::write(&path, contents).expect("write fixture");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn tape_envelope(symbol: &str, source: &str, timestamps: &[i64]) -> String {
    let candles: Vec<Candle> = timestamps
        .iter()
        .map(|&ts| Candle::new(ts, 10, 12, 9, 11, 100).expect("candle"))
        .collect();
    let tape = Tape::new(TapeMeta::new(symbol, Timeframe::Daily, source), candles).expect("tape");
    to_envelope_string(&tape, "2026-01-01T00:00:00Z").expect("tape envelope")
}

fn registry_envelope() -> String {
    let csv = "observation_date,DTB3\n2024-01-02,5.40\n2024-01-03,5.41\n";
    let provenance = Provenance::new(
        "https://fred.stlouisfed.org/graph/fredgraph.csv?id=DTB3",
        "2024-01-09T00:00:00Z",
        &sha256_hex(csv.as_bytes()),
    );
    let registry = fred_dtb3_registry(csv, provenance).expect("registry");
    registry_to_envelope_string(&registry, "2024-01-09T00:00:00Z").expect("registry envelope")
}

fn entry<'a>(catalog: &'a Catalog, path: &str) -> &'a CatalogEntry {
    catalog
        .entries
        .iter()
        .find(|entry| entry.path == path)
        .expect("entry")
}

#[test]
fn discovers_every_dataset_kind() {
    let root = Scratch::new("discover");
    root.write(
        "tapes/SPY-1d.json",
        &tape_envelope("SPY", "ingest:yahoo", &[D1, D2]),
    );
    root.write(
        "tapes-hl/BTC-1h.json",
        &tape_envelope("BTC", "ingest:hl", &[D1, D1 + 3_600_000]),
    );
    root.write("factors/ff-daily.json", FACTORS_ENVELOPE);
    root.write("factors/dgs3mo.json", RATES_ENVELOPE);
    root.write("factors/dtb3.json", &registry_envelope());
    root.write(
        "fixtures/SPY-sample.json",
        &tape_envelope("SPY", "fixture:test", &[D1]),
    );

    let catalog = build_catalog(&root.path).expect("catalog");
    let paths: Vec<&str> = catalog
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![
            "factors/dgs3mo.json",
            "factors/dtb3.json",
            "factors/ff-daily.json",
            "fixtures/SPY-sample.json",
            "tapes-hl/BTC-1h.json",
            "tapes/SPY-1d.json",
        ]
    );

    assert_eq!(entry(&catalog, "tapes/SPY-1d.json").kind, DatasetKind::Tape);
    assert_eq!(
        entry(&catalog, "tapes-hl/BTC-1h.json").kind,
        DatasetKind::Hl
    );
    assert_eq!(
        entry(&catalog, "factors/ff-daily.json").kind,
        DatasetKind::Registry
    );
    assert_eq!(
        entry(&catalog, "fixtures/SPY-sample.json").kind,
        DatasetKind::Fixtures
    );

    let spy = entry(&catalog, "tapes/SPY-1d.json");
    assert_eq!(spy.name, "SPY-1d");
    assert_eq!(spy.envelope_kind.as_deref(), Some("quant.tape.v1"));
    assert_eq!(spy.provenance.source.as_deref(), Some("ingest:yahoo"));
    assert_eq!(
        spy.span,
        CatalogSpan {
            first_ts: Some(D1),
            last_ts: Some(D2),
            rows: 2,
        }
    );

    // Registry family: factors/rates carry YYYYMMDD keys, the tape-kit
    // registry carries day numbers; all normalize to unix milliseconds.
    let factors = entry(&catalog, "factors/ff-daily.json");
    assert_eq!(factors.envelope_kind.as_deref(), Some("quant.factors.v1"));
    assert_eq!(factors.span.first_ts, Some(D1));
    assert_eq!(factors.span.last_ts, Some(D2));
    assert_eq!(factors.span.rows, 2);
    assert_eq!(
        factors.provenance.fetched_at.as_deref(),
        Some("2026-12-10T07:07:45Z")
    );

    let rates = entry(&catalog, "factors/dgs3mo.json");
    assert_eq!(rates.envelope_kind.as_deref(), Some("quant.rates.v1"));
    assert_eq!(rates.span.last_ts, Some(D2));

    let registry = entry(&catalog, "factors/dtb3.json");
    assert_eq!(registry.envelope_kind.as_deref(), Some("quant.registry.v1"));
    assert_eq!(registry.span.first_ts, Some(D1));
    assert_eq!(registry.span.rows, 2);
    assert_eq!(
        registry.provenance.source.as_deref(),
        Some("https://fred.stlouisfed.org/graph/fredgraph.csv?id=DTB3")
    );
    assert_eq!(
        registry.provenance.fetched_at.as_deref(),
        Some("2024-01-09T00:00:00Z")
    );
}

#[test]
fn serialization_is_deterministic_and_roundtrips() {
    let root = Scratch::new("determinism");
    root.write(
        "tapes/QQQ-1d.json",
        &tape_envelope("QQQ", "ingest:yahoo", &[D1, D2, D3]),
    );
    root.write(
        "tapes/SPY-1d.json",
        &tape_envelope("SPY", "ingest:yahoo", &[D1, D2]),
    );
    root.write("factors/ff-daily.json", FACTORS_ENVELOPE);

    let first = build_catalog(&root.path).expect("first");
    let second = build_catalog(&root.path).expect("second");
    assert_eq!(first, second);

    let a = catalog_to_envelope_string(&first, NOW).expect("bytes");
    let b = catalog_to_envelope_string(&second, NOW).expect("bytes");
    assert_eq!(a, b);
    assert_eq!(catalog_from_envelope_str(&a).expect("roundtrip"), first);

    let pretty = catalog_to_envelope_string_pretty(&first, NOW).expect("pretty");
    assert_eq!(
        catalog_from_envelope_str(&pretty).expect("parse pretty"),
        first
    );

    // Newest recorded timestamp, the default updatedAt for regeneration.
    assert_eq!(first.data_as_of(), Some("2026-12-10T07:07:45Z"));
}

#[test]
fn drift_detects_mutation_missing_and_unexpected() {
    let root = Scratch::new("drift");
    let tape_path = root.write(
        "tapes/SPY-1d.json",
        &tape_envelope("SPY", "ingest:yahoo", &[D1, D2]),
    );
    root.write("factors/dgs3mo.json", RATES_ENVELOPE);

    let catalog = build_catalog(&root.path).expect("catalog");
    assert!(validate_catalog(&root.path, &catalog)
        .expect("clean")
        .is_empty());

    // Mutate one tape (still a valid envelope), remove one dataset, add one.
    std::fs::write(
        &tape_path,
        tape_envelope("SPY", "ingest:yahoo", &[D1, D2, D3]),
    )
    .expect("mutate");
    std::fs::remove_file(root.path.join("factors/dgs3mo.json")).expect("remove");
    root.write(
        "tapes/QQQ-1d.json",
        &tape_envelope("QQQ", "ingest:yahoo", &[D1]),
    );

    let drift = validate_catalog(&root.path, &catalog).expect("drift");
    assert!(drift.iter().any(
        |item| matches!(item, CatalogDrift::HashMismatch { path, .. } if path == "tapes/SPY-1d.json")
    ));
    assert!(drift.iter().any(
        |item| matches!(item, CatalogDrift::SpanMismatch { path, .. } if path == "tapes/SPY-1d.json")
    ));
    assert!(drift.iter().any(
        |item| matches!(item, CatalogDrift::Missing { path } if path == "factors/dgs3mo.json")
    ));
    assert!(drift.iter().any(
        |item| matches!(item, CatalogDrift::Unexpected { path } if path == "tapes/QQQ-1d.json")
    ));
}

#[test]
fn drift_detects_tampered_catalog_fields() {
    let root = Scratch::new("tampered");
    root.write(
        "tapes/SPY-1d.json",
        &tape_envelope("SPY", "ingest:yahoo", &[D1, D2]),
    );
    root.write(
        "tapes-hl/BTC-1h.json",
        &tape_envelope("BTC", "ingest:hl", &[D1, D1 + 3_600_000]),
    );
    let catalog = build_catalog(&root.path).expect("catalog");
    let target = |catalog: &mut Catalog| {
        catalog
            .entries
            .iter()
            .position(|entry| entry.path == "tapes-hl/BTC-1h.json")
            .expect("position")
    };

    let mut tampered = catalog.clone();
    let idx = target(&mut tampered);
    tampered.entries[idx].span.rows += 1;
    let drift = validate_catalog(&root.path, &tampered).expect("drift");
    assert!(matches!(
        &drift[0],
        CatalogDrift::SpanMismatch { path, .. } if path == "tapes-hl/BTC-1h.json"
    ));

    let mut tampered = catalog.clone();
    let idx = target(&mut tampered);
    tampered.entries[idx].kind = DatasetKind::Tape;
    let drift = validate_catalog(&root.path, &tampered).expect("drift");
    assert!(matches!(
        &drift[0],
        CatalogDrift::KindMismatch { path, .. } if path == "tapes-hl/BTC-1h.json"
    ));

    let mut tampered = catalog.clone();
    let duplicate = tampered.entries[0].clone();
    tampered.entries.insert(0, duplicate);
    let drift = validate_catalog(&root.path, &tampered).expect("drift");
    assert!(drift
        .iter()
        .any(|item| matches!(item, CatalogDrift::Duplicate { .. })));

    let mut tampered = catalog.clone();
    tampered.entries.reverse();
    let drift = validate_catalog(&root.path, &tampered).expect("drift");
    assert!(drift
        .iter()
        .any(|item| matches!(item, CatalogDrift::Unsorted { .. })));
}

#[test]
fn empty_root_builds_empty_catalog() {
    let root = Scratch::new("empty");
    let catalog = build_catalog(&root.path).expect("catalog");
    assert!(catalog.entries.is_empty());
    assert_eq!(catalog.data_as_of(), None);

    let envelope = catalog_to_envelope_string(&catalog, "1970-01-01T00:00:00Z").expect("bytes");
    assert_eq!(
        catalog_from_envelope_str(&envelope).expect("roundtrip"),
        catalog
    );
    assert!(validate_catalog(&root.path, &catalog)
        .expect("clean")
        .is_empty());

    let md = catalog.render_markdown();
    assert!(md.contains("| tape | 0 | 0 |"));
    assert!(md.contains("| fixtures | 0 | 0 |"));

    // An empty dataset directory is equally not an error.
    std::fs::create_dir_all(root.path.join("fixtures")).expect("fixtures");
    let catalog = build_catalog(&root.path).expect("catalog");
    assert!(catalog.entries.is_empty());
}

#[test]
fn rejects_non_dataset_files_in_typed_dirs() {
    let root = Scratch::new("reject");
    root.write("tapes/notes.txt", "not a dataset");
    let error = build_catalog(&root.path).expect_err("must reject");
    assert!(matches!(error, CatalogError::Unrecognized { .. }));

    let root = Scratch::new("reject-kind");
    root.write("tapes/registry.json", &registry_envelope());
    let error = build_catalog(&root.path).expect_err("must reject");
    assert!(matches!(
        error,
        CatalogError::Unrecognized { kind, .. } if kind == "quant.registry.v1"
    ));
}

#[test]
fn fixtures_tolerate_opaque_files() {
    let root = Scratch::new("fixtures");
    root.write("fixtures/blob.bin", "\u{0}\u{1}not json");
    root.write("fixtures/notes.txt", "hello");
    root.write(
        "fixtures/SPY-sample.json",
        &tape_envelope("SPY", "fixture:test", &[D1]),
    );

    let catalog = build_catalog(&root.path).expect("catalog");
    assert_eq!(catalog.entries.len(), 3);

    let opaque = entry(&catalog, "fixtures/notes.txt");
    assert_eq!(opaque.kind, DatasetKind::Fixtures);
    assert_eq!(opaque.envelope_kind, None);
    assert_eq!(opaque.span, CatalogSpan::default());

    let sample = entry(&catalog, "fixtures/SPY-sample.json");
    assert_eq!(sample.envelope_kind.as_deref(), Some("quant.tape.v1"));
    assert_eq!(sample.span.rows, 1);
}

#[test]
fn catalog_parser_rejects_wrong_kind_and_bad_json() {
    let wrong = r#"{"fmt":"estate.data","ver":1,"kind":"quant.tape.v1","updatedAt":"2024-01-01T00:00:00Z","data":{"root":"/x","entries":[]}}"#;
    assert!(matches!(
        catalog_from_envelope_str(wrong),
        Err(CatalogError::WrongKind { .. })
    ));

    assert!(matches!(
        catalog_from_envelope_str("{"),
        Err(CatalogError::BadEnvelope)
    ));

    let newer = r#"{"fmt":"estate.data","ver":2,"kind":"quant.catalog.v1","updatedAt":"2024-01-01T00:00:00Z","data":{"root":"/x","entries":[]}}"#;
    assert!(matches!(
        catalog_from_envelope_str(newer),
        Err(CatalogError::UnsupportedVersion { version: 2 })
    ));
}

#[test]
fn markdown_renders_summary_and_detail_tables() {
    let root = Scratch::new("markdown");
    root.write(
        "tapes/SPY-1d.json",
        &tape_envelope("SPY", "ingest:yahoo", &[D1, D2]),
    );
    root.write("factors/dgs3mo.json", RATES_ENVELOPE);

    let catalog = build_catalog(&root.path).expect("catalog");
    let md = catalog.render_markdown();
    assert!(md.contains("| tape | 1 | 2 |"));
    assert!(md.contains("| registry | 1 | 2 |"));
    assert!(md.contains("| hl | 0 | 0 |"));
    assert!(md.contains("## tape (1 datasets, 2 rows)"));
    assert!(md.contains(
        "| SPY-1d | `tapes/SPY-1d.json` | 2 | 2024-01-02T00:00:00Z | 2024-01-03T00:00:00Z | ingest:yahoo |"
    ));
}

// ---------------------------------------------------------------------
// Error, discovery and rendering edge paths
// ---------------------------------------------------------------------

#[test]
fn error_display_covers_every_variant() {
    let cases = [
        (
            CatalogError::Io {
                path: String::from("tapes/x.json"),
                error: String::from("permission denied"),
            },
            "catalog io error at tapes/x.json: permission denied",
        ),
        (CatalogError::BadEnvelope, "malformed catalog envelope"),
        (
            CatalogError::WrongKind {
                kind: String::from("quant.tape.v1"),
            },
            "wrong estate.data kind: quant.tape.v1",
        ),
        (
            CatalogError::UnsupportedVersion { version: 7 },
            "unsupported estate.data version 7",
        ),
        (
            CatalogError::Unrecognized {
                path: String::from("tapes/x.json"),
                kind: String::from("quant.foo.v1"),
            },
            "unrecognized dataset at tapes/x.json: quant.foo.v1",
        ),
        (
            CatalogError::BadEntry {
                path: String::from("tapes/x.json"),
                reason: String::from("bad payload"),
            },
            "bad dataset at tapes/x.json: bad payload",
        ),
    ];
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
    }
}

#[test]
fn drift_display_covers_every_variant() {
    let expected = CatalogSpan {
        first_ts: Some(D1),
        last_ts: Some(D2),
        rows: 2,
    };
    let found = CatalogSpan {
        first_ts: Some(D3),
        last_ts: Some(D3),
        rows: 1,
    };
    let cases: Vec<(CatalogDrift, String)> = vec![
        (
            CatalogDrift::Missing {
                path: String::from("a"),
            },
            String::from("missing from disk: a"),
        ),
        (
            CatalogDrift::Unexpected {
                path: String::from("a"),
            },
            String::from("not in catalog: a"),
        ),
        (
            CatalogDrift::Duplicate {
                path: String::from("a"),
            },
            String::from("duplicate catalog entry: a"),
        ),
        (
            CatalogDrift::Unsorted {
                path: String::from("a"),
            },
            String::from("catalog entries not sorted at: a"),
        ),
        (
            CatalogDrift::HashMismatch {
                path: String::from("a"),
                expected: String::from("e"),
                found: String::from("f"),
            },
            String::from("sha256 mismatch: a (catalog e, disk f)"),
        ),
        (
            CatalogDrift::SpanMismatch {
                path: String::from("a"),
                expected,
                found,
            },
            format!("span mismatch: a (catalog {expected:?}, disk {found:?})"),
        ),
        (
            CatalogDrift::KindMismatch {
                path: String::from("a"),
                expected: DatasetKind::Tape,
                found: DatasetKind::Hl,
            },
            String::from("kind mismatch: a (catalog tape, disk hl)"),
        ),
    ];
    for (drift, text) in cases {
        assert_eq!(drift.to_string(), text);
    }
}

#[test]
fn discovery_walks_nested_dirs_and_skips_hidden_files() {
    let root = Scratch::new("nested");
    root.write(
        "tapes/2024/SPY-1d.json",
        &tape_envelope("SPY", "ingest:yahoo", &[D1]),
    );
    root.write(
        "tapes/.hidden.json",
        &tape_envelope("QQQ", "ingest:yahoo", &[D1]),
    );

    let catalog = build_catalog(&root.path).expect("catalog");
    let paths: Vec<&str> = catalog
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(paths, vec!["tapes/2024/SPY-1d.json"]);
    assert_eq!(catalog.entries[0].name, "SPY-1d");
}

#[cfg(unix)]
#[test]
fn unreadable_directory_is_io_error() {
    use std::os::unix::fs::PermissionsExt;

    let root = Scratch::new("unreadable-dir");
    let locked = root.path.join("tapes/locked");
    std::fs::create_dir_all(&locked).expect("locked dir");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");

    if std::fs::read_dir(&locked).is_ok() {
        // Running as root: permission bits do not apply, nothing to assert.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore");
        return;
    }

    let error = build_catalog(&root.path).expect_err("unreadable dir");
    assert!(matches!(error, CatalogError::Io { .. }));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore");
}

#[cfg(unix)]
#[test]
fn unreadable_dataset_file_is_io_error() {
    use std::os::unix::fs::PermissionsExt;

    let root = Scratch::new("unreadable-file");
    let path = root.write(
        "tapes/SPY-1d.json",
        &tape_envelope("SPY", "ingest:yahoo", &[D1]),
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("chmod");

    if std::fs::read(&path).is_ok() {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("restore");
        return;
    }

    let error = build_catalog(&root.path).expect_err("unreadable file");
    assert!(matches!(error, CatalogError::Io { path, .. } if path == "tapes/SPY-1d.json"));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("restore");
}

#[test]
fn registry_dir_rejects_non_envelopes_and_foreign_envelopes() {
    let root = Scratch::new("registry-not-envelope");
    root.write("factors/notes.txt", "not a dataset");
    let error = build_catalog(&root.path).expect_err("must reject");
    assert!(matches!(
        error,
        CatalogError::Unrecognized { kind, .. } if kind == "<not-an-estate-envelope>"
    ));

    let root = Scratch::new("registry-wrong-fmt");
    root.write(
        "factors/raw.json",
        r#"{"fmt":"raw.payload","kind":"quant.factors.v1","data":{}}"#,
    );
    let error = build_catalog(&root.path).expect_err("must reject");
    assert!(matches!(
        error,
        CatalogError::Unrecognized { kind, .. } if kind == "quant.factors.v1"
    ));

    let root = Scratch::new("registry-unknown-kind");
    root.write(
        "factors/lichess.json",
        r#"{"fmt":"estate.data","ver":1,"kind":"quant.lichess.v1","updatedAt":"2024-01-01T00:00:00Z","data":{}}"#,
    );
    let error = build_catalog(&root.path).expect_err("must reject");
    assert!(matches!(
        error,
        CatalogError::Unrecognized { kind, .. } if kind == "quant.lichess.v1"
    ));
}

#[test]
fn fixtures_classify_registry_family_and_unknown_envelopes() {
    let root = Scratch::new("fixtures-family");
    root.write("fixtures/rates.json", RATES_ENVELOPE);
    root.write("fixtures/ff.json", FACTORS_ENVELOPE);
    root.write(
        "fixtures/unknown.json",
        r#"{"fmt":"estate.data","ver":1,"kind":"quant.lichess.v1","updatedAt":"2024-01-01T00:00:00Z","data":{}}"#,
    );

    let catalog = build_catalog(&root.path).expect("catalog");
    let rates = entry(&catalog, "fixtures/rates.json");
    assert_eq!(rates.envelope_kind.as_deref(), Some("quant.rates.v1"));
    assert_eq!(rates.span.rows, 2);
    let factors = entry(&catalog, "fixtures/ff.json");
    assert_eq!(factors.envelope_kind.as_deref(), Some("quant.factors.v1"));
    assert_eq!(factors.span.rows, 2);

    let unknown = entry(&catalog, "fixtures/unknown.json");
    assert_eq!(unknown.envelope_kind.as_deref(), Some("quant.lichess.v1"));
    assert_eq!(unknown.span, CatalogSpan::default());
    assert_eq!(unknown.provenance.fetched_at, None);
}

#[test]
fn malformed_envelopes_are_bad_entries() {
    // Tape header, undecodable payload.
    let root = Scratch::new("bad-tape");
    root.write(
        "tapes/SPY-1d.json",
        r#"{"fmt":"estate.data","ver":1,"kind":"quant.tape.v1","updatedAt":"2024-01-01T00:00:00Z","data":{"meta":{},"candles":[]}}"#,
    );
    let error = build_catalog(&root.path).expect_err("bad tape");
    assert!(matches!(
        error,
        CatalogError::BadEntry { path, .. } if path == "tapes/SPY-1d.json"
    ));

    // Registry header, undecodable payload.
    let root = Scratch::new("bad-registry");
    root.write(
        "factors/dtb3.json",
        r#"{"fmt":"estate.data","ver":1,"kind":"quant.registry.v1","updatedAt":"2024-01-01T00:00:00Z","data":{}}"#,
    );
    let error = build_catalog(&root.path).expect_err("bad registry");
    assert!(matches!(
        error,
        CatalogError::BadEntry { path, .. } if path == "factors/dtb3.json"
    ));

    // Factors envelope without the days array.
    let root = Scratch::new("bad-factors");
    root.write(
        "factors/ff.json",
        r#"{"fmt":"estate.data","ver":1,"kind":"quant.factors.v1","updatedAt":"2024-01-01T00:00:00Z","data":{}}"#,
    );
    let error = build_catalog(&root.path).expect_err("bad factors");
    assert!(matches!(error, CatalogError::BadEntry { .. }));

    // Rates envelope without the points array.
    let root = Scratch::new("bad-rates");
    root.write(
        "factors/dgs3mo.json",
        r#"{"fmt":"estate.data","ver":1,"kind":"quant.rates.v1","updatedAt":"2024-01-01T00:00:00Z","data":{}}"#,
    );
    let error = build_catalog(&root.path).expect_err("bad rates");
    assert!(matches!(error, CatalogError::BadEntry { .. }));

    // Compact date key that is not a civil date.
    let root = Scratch::new("bad-date");
    root.write(
        "factors/ff.json",
        r#"{"fmt":"estate.data","ver":1,"kind":"quant.factors.v1","updatedAt":"2024-01-01T00:00:00Z","data":{"days":[{"date":20241340}]}}"#,
    );
    let error = build_catalog(&root.path).expect_err("bad date");
    assert!(matches!(
        error,
        CatalogError::BadEntry { reason, .. } if reason.contains("bad date key")
    ));
}

#[test]
fn dates_span_is_order_independent_and_tolerates_non_integer_keys() {
    let root = Scratch::new("date-span");
    root.write(
        "factors/ff.json",
        r#"{"fmt":"estate.data","ver":1,"kind":"quant.factors.v1","updatedAt":"2024-01-01T00:00:00Z","data":{"days":[{"date":20240104},{"date":20240102},{"date":"n/a"}]}}"#,
    );
    let catalog = build_catalog(&root.path).expect("catalog");
    let factors = entry(&catalog, "factors/ff.json");
    assert_eq!(factors.span.first_ts, Some(D1));
    assert_eq!(factors.span.last_ts, Some(D3));
    // Rows count the array length, not the parsable date keys.
    assert_eq!(factors.span.rows, 3);
}

#[test]
fn catalog_parser_rejects_foreign_fmt() {
    let foreign = r#"{"fmt":"other.data","ver":1,"kind":"quant.catalog.v1","updatedAt":"2024-01-01T00:00:00Z","data":{"root":"/x","entries":[]}}"#;
    assert!(matches!(
        catalog_from_envelope_str(foreign),
        Err(CatalogError::BadEnvelope)
    ));
}
