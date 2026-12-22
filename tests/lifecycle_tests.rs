//! D-06 lifecycle: classification, per-directory report, catalog and
//! manifest drift gates. Small fixtures in scratch temp dirs only; no
//! real data root is touched.

#![cfg(feature = "lifecycle")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tape_kit::{
    build_catalog, check, classify_path, manifest_from_envelope_str, report, sha256_hex,
    to_envelope_string, Candle, CatalogDrift, CatalogError, LifecycleError, ManifestDrift,
    ReportOptions, StorageClass, Tape, TapeMeta, Timeframe,
};

const DAY: i64 = 86_400_000;
/// 2024-01-02T00:00:00Z.
const D1: i64 = 1_704_153_600_000;
const D2: i64 = D1 + DAY;
const D3: i64 = D2 + DAY;

const NOW: &str = "2026-12-15T00:00:00Z";

/// factors-kit envelope: `[YYYYMMDD, value]` points.
const RATES_ENVELOPE: &str = r#"{"fmt":"estate.data","ver":1,"kind":"quant.rates.v1","updatedAt":"2026-12-10T07:07:45Z","data":{"name":"DGS3MO","points":[[20240102,540],[20240103,541]]}}"#;

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tape-kit-lifecycle-{}-{tag}-{n}",
            std::process::id()
        ));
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

fn tape_envelope(symbol: &str, timestamps: &[i64]) -> String {
    let candles: Vec<Candle> = timestamps
        .iter()
        .map(|&ts| Candle::new(ts, 10, 12, 9, 11, 100).expect("candle"))
        .collect();
    let tape = Tape::new(
        TapeMeta::new(symbol, Timeframe::Daily, "ingest:yahoo"),
        candles,
    )
    .expect("tape");
    to_envelope_string(&tape, NOW).expect("tape envelope")
}

/// `quant.data-manifest.v1` envelope hashing the given files as they are
/// on disk right now.
fn manifest_envelope(root: &Path, rels: &[&str]) -> String {
    let mut files = serde_json::Map::new();
    for rel in rels {
        let bytes = std::fs::read(root.join(rel)).expect("manifest fixture");
        files.insert(
            (*rel).to_string(),
            serde_json::json!({
                "sha256": sha256_hex(&bytes),
                "size": bytes.len(),
            }),
        );
    }
    serde_json::json!({
        "fmt": "estate.data",
        "ver": 1,
        "kind": "quant.data-manifest.v1",
        "updatedAt": NOW,
        "data": { "root": root.display().to_string(), "files": files },
    })
    .to_string()
}

#[test]
fn classifies_volume_and_quant_roots() {
    use StorageClass::*;
    assert_eq!(classify_path("quant-data/tapes/SPY-1d.json"), QuantTape);
    assert_eq!(classify_path("tapes/SPY-1d.json"), QuantTape);
    assert_eq!(classify_path("quant-data/tapes-hl/BTC-1h.json"), QuantTape);
    assert_eq!(
        classify_path("quant-data/factors/ff-daily.json"),
        QuantRegistry
    );
    assert_eq!(classify_path("quant-data/catalog.json"), QuantMeta);
    assert_eq!(classify_path("quant-data/MANIFEST.json"), QuantMeta);
    assert_eq!(classify_path("quant-data/ff-daily.zip"), QuantRaw);
    assert_eq!(classify_path("quant-data/fred-dgs3mo.csv"), QuantRaw);
    assert_eq!(classify_path("ff-daily.zip"), QuantRaw);
    assert_eq!(classify_path("quant-data/lichess/shards/a.zst"), Foreign);
    assert_eq!(classify_path("trade-tester-data/updown/x.parquet"), Capture);
    assert_eq!(classify_path("trade-tester-archive/hl/x"), Capture);
    assert_eq!(classify_path("cargo-target-uu4/debug/x"), BuildCache);
    assert_eq!(classify_path("sccache/x"), BuildCache);
    assert_eq!(classify_path("tmp/opencode/x"), Scratch);
    assert_eq!(classify_path("ollama/blobs/x"), ModelCache);
    assert_eq!(classify_path("mirrors48/x"), Mirror);
    assert_eq!(classify_path("ocis-mirror/x"), Mirror);
    assert_eq!(classify_path("vendor/a/x"), Mirror);
    assert_eq!(classify_path("worktrees/x"), Runtime);
    assert_eq!(classify_path("data/runs/x"), Research);
    assert_eq!(classify_path("nas-backup.log"), Log);
    assert_eq!(classify_path("reggap/x"), Unknown);
    assert_eq!(classify_path(""), Unknown);
}

#[test]
fn report_aggregates_by_unit_and_class() {
    let root = Scratch::new("report");
    root.write("tapes/a.json", "0123456789"); // 10 B
    root.write("tapes/sub/b.json", "01234567890123456789"); // 20 B
    root.write("trade-tester-data/updown/capture.bin", "01234"); // 5 B
    root.write("cargo-target/debug/artifact", "0123456"); // 7 B
    root.write("quant-data/lichess/shards/a.zst", "012"); // 3 B
    root.write("quant-data/tapes/c.json", "0123"); // 4 B

    let shallow = report(&root.path, ReportOptions::new(1, 4_000_000_000)).expect("report");
    assert_eq!(shallow.files, 6);
    assert_eq!(shallow.bytes, 49);
    let rows: Vec<(&str, StorageClass, u64, u64)> = shallow
        .dirs
        .iter()
        .map(|unit| (unit.path.as_str(), unit.class, unit.files, unit.bytes))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("cargo-target", StorageClass::BuildCache, 1, 7),
            ("quant-data", StorageClass::QuantTape, 1, 4),
            ("quant-data", StorageClass::Foreign, 1, 3),
            ("tapes", StorageClass::QuantTape, 2, 30),
            ("trade-tester-data", StorageClass::Capture, 1, 5),
        ]
    );
    // Every unit carries a real mtime, so it is not idle at a 2026 reference.
    assert_eq!(shallow.overdue().count(), 3); // build cache, tapes, quant-tape unit

    let deep = report(&root.path, ReportOptions::new(2, 4_000_000_000)).expect("report");
    let paths: Vec<&str> = deep.dirs.iter().map(|unit| unit.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "cargo-target/debug",
            "quant-data/lichess",
            "quant-data/tapes",
            "tapes",
            "tapes/sub",
            "trade-tester-data/updown",
        ]
    );
    assert_eq!(deep.files, 6);
    assert_eq!(deep.bytes, 49);
}

#[test]
fn report_flags_overdue_only_for_regenerable_classes() {
    let root = Scratch::new("overdue");
    root.write("cargo-target/debug/x", "0");
    root.write("trade-tester-data/updown/x", "0");
    let volume = report(&root.path, ReportOptions::new(1, 4_000_000_000)).expect("report");
    let cache = volume
        .dirs
        .iter()
        .find(|unit| unit.class == StorageClass::BuildCache)
        .expect("cache unit");
    let capture = volume
        .dirs
        .iter()
        .find(|unit| unit.class == StorageClass::Capture)
        .expect("capture unit");
    assert!(cache.overdue(4_000_000_000));
    assert!(!capture.overdue(4_000_000_000));
    let rendered = volume.render();
    assert!(rendered.contains("build-cache"));
    assert!(rendered.contains("OVERDUE"));
    assert!(rendered.contains("TOTAL 2 files, 2 B"));
}

#[test]
fn check_flags_hash_orphan_and_missing() {
    let root = Scratch::new("check");
    root.write("tapes/SPY-1d.json", &tape_envelope("SPY", &[D1, D2]));
    root.write("factors/dgs3mo.json", RATES_ENVELOPE);
    let catalog = build_catalog(&root.path).expect("catalog");

    let clean = check(&root.path, &catalog, None).expect("check");
    assert!(clean.is_clean());
    assert_eq!(clean.orphans().count(), 0);

    // Byte drift: same file, one more row.
    root.write("tapes/SPY-1d.json", &tape_envelope("SPY", &[D1, D2, D3]));
    let drifted = check(&root.path, &catalog, None).expect("check");
    assert!(drifted.catalog_drift.iter().any(|drift| matches!(
        drift,
        CatalogDrift::HashMismatch { path, .. } if path == "tapes/SPY-1d.json"
    )));
    assert_eq!(drifted.catalog_hash_mismatches(), 1);

    // Orphan: a typed-directory file the catalog never listed.
    root.write("tapes/QQQ-1d.json", &tape_envelope("QQQ", &[D1]));
    let drifted = check(&root.path, &catalog, None).expect("check");
    assert_eq!(
        drifted.orphans().collect::<Vec<&str>>(),
        vec!["tapes/QQQ-1d.json"]
    );

    // Missing: a catalogued file removed from disk.
    std::fs::remove_file(root.path.join("factors/dgs3mo.json")).expect("remove");
    let drifted = check(&root.path, &catalog, None).expect("check");
    assert!(drifted.catalog_drift.iter().any(|drift| matches!(
        drift,
        CatalogDrift::Missing { path } if path == "factors/dgs3mo.json"
    )));
}

#[test]
fn manifest_check_detects_size_hash_and_missing() {
    let root = Scratch::new("manifest");
    root.write("tapes/SPY-1d.json", &tape_envelope("SPY", &[D1, D2]));
    root.write("raw/ff-daily.zip", "zip-bytes");
    let catalog = build_catalog(&root.path).expect("catalog");
    let envelope = manifest_envelope(&root.path, &["tapes/SPY-1d.json", "raw/ff-daily.zip"]);
    let manifest = manifest_from_envelope_str(&envelope).expect("manifest");

    let clean = check(&root.path, &catalog, Some(&manifest)).expect("check");
    assert!(clean.is_clean());
    assert_eq!(clean.manifest_entries, 2);

    // Byte drift on a still-valid envelope: size and hash both drift.
    root.write(
        "tapes/SPY-1d.json",
        &format!("{}\n", tape_envelope("SPY", &[D1, D2])),
    );
    let drifted = check(&root.path, &catalog, Some(&manifest)).expect("check");
    assert!(drifted.manifest_drift.iter().any(|drift| matches!(
        drift,
        ManifestDrift::SizeMismatch { path, .. } if path == "tapes/SPY-1d.json"
    )));
    assert!(drifted.manifest_drift.iter().any(|drift| matches!(
        drift,
        ManifestDrift::HashMismatch { path, .. } if path == "tapes/SPY-1d.json"
    )));

    // Size-only drift: the manifest entry is wrong, the bytes are right.
    let mut tampered = manifest.clone();
    tampered
        .files
        .get_mut("raw/ff-daily.zip")
        .expect("entry")
        .size += 1;
    let drifted = check(&root.path, &catalog, Some(&tampered)).expect("check");
    assert!(drifted.manifest_drift.iter().any(|drift| matches!(
        drift,
        ManifestDrift::SizeMismatch { path, .. } if path == "raw/ff-daily.zip"
    )));

    // Missing: a manifest-listed file removed from disk.
    std::fs::remove_file(root.path.join("raw/ff-daily.zip")).expect("remove");
    let drifted = check(&root.path, &catalog, Some(&manifest)).expect("check");
    assert!(drifted.manifest_drift.iter().any(|drift| matches!(
        drift,
        ManifestDrift::Missing { path } if path == "raw/ff-daily.zip"
    )));

    // A truncated tape (crash mid-write) fails discovery hard: an
    // unrecognized file in a typed directory is a hard error, not drift.
    root.write("tapes/SPY-1d.json", "{}");
    let error = check(&root.path, &catalog, Some(&manifest)).expect_err("truncated tape");
    assert!(matches!(
        error,
        LifecycleError::Catalog(CatalogError::Unrecognized { .. })
    ));
}

#[test]
fn manifest_rejects_malformed_and_newer_envelopes() {
    assert_eq!(
        manifest_from_envelope_str("not json"),
        Err(LifecycleError::BadEnvelope)
    );
    let newer = r#"{"fmt":"estate.data","ver":2,"kind":"quant.data-manifest.v1","updatedAt":"2026-12-15T00:00:00Z","data":{"root":"/x","files":{}}}"#;
    assert_eq!(
        manifest_from_envelope_str(newer),
        Err(LifecycleError::UnsupportedVersion { version: 2 })
    );
}

#[cfg(unix)]
#[test]
fn report_counts_unreadable_subtree_instead_of_failing() {
    use std::os::unix::fs::PermissionsExt;

    let root = Scratch::new("unreadable");
    root.write("tapes/a.json", "0123");
    let locked = root.path.join("locked");
    std::fs::create_dir_all(&locked).expect("locked dir");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");

    if std::fs::read_dir(&locked).is_ok() {
        // Running as root: permission bits do not apply, nothing to assert.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore");
        return;
    }

    let volume = report(&root.path, ReportOptions::new(1, 0)).expect("report");
    assert_eq!(volume.unreadable, 1);
    assert_eq!(volume.files, 1);
    assert!(volume.render().contains("1 unreadable dir(s)"));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore");
}

#[cfg(unix)]
#[test]
fn report_counts_hardlinked_inodes_once() {
    let root = Scratch::new("hardlink");
    let first = root.write("cargo-target-a/blob", "0123456789");
    std::fs::create_dir_all(root.path.join("cargo-target-b")).expect("dir");
    std::fs::hard_link(&first, root.path.join("cargo-target-b/blob")).expect("hardlink");

    let volume = report(&root.path, ReportOptions::new(1, 0)).expect("report");
    assert_eq!(volume.files, 1);
    assert_eq!(volume.bytes, 10);
}
