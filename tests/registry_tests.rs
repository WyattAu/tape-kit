//! D-04 registry: offline fixtures only. The network fetch path lives in
//! `scripts/fetch_factor_registry.py` and is deliberately not tested here.

#![cfg(feature = "registry")]

use tape_kit::{
    align_window, ff_daily_registry, fred_dtb3_registry, parse_ff_daily_csv, parse_fred_csv,
    registry_from_envelope_str, registry_to_envelope_string, series_close, sha256_hex, Provenance,
    Registry, RegistryError, Series, FF_DAILY_FACTORS_KEY, FRED_DTB3_KEY, REGISTRY_KIND,
    REGISTRY_VERSION,
};

const FF_CSV: &str = include_str!("fixtures/ff_daily_sample.csv");
const FRED_CSV: &str = include_str!("fixtures/fred_dtb3_sample.csv");
const SPY_TAPE: &str = include_str!("fixtures/SPY-1d-sample.json");

// 64 lowercase hex chars: shape-valid provenance for parsing tests.
const FAKE_SHA: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn provenance() -> Provenance {
    Provenance::new(
        "https://example.test/source.csv",
        "2024-01-09T00:00:00Z",
        FAKE_SHA,
    )
}

fn ff_registry() -> Registry {
    ff_daily_registry(FF_CSV, provenance()).expect("factor registry")
}

fn rate_registry() -> Registry {
    fred_dtb3_registry(FRED_CSV, provenance()).expect("rate registry")
}

#[test]
fn parses_ff_fixture() {
    let rows = parse_ff_daily_csv(FF_CSV).expect("parse");
    assert_eq!(rows.len(), 5);
    let first = rows.first().expect("row");
    assert_eq!(first.day, 19_724); // 2024-01-02
    assert!(series_close(first.mkt_rf.expect("mkt_rf"), -0.53));
    assert!(series_close(first.smb.expect("smb"), 0.32));
    assert!(series_close(first.hml.expect("hml"), -0.11));
    assert!(series_close(first.rf.expect("rf"), 0.021));
    // -99.99 is the publisher's missing sentinel, never a return
    assert_eq!(rows.get(3).and_then(|r| r.mkt_rf), None);
}

#[test]
fn parses_fred_fixture() {
    let rows = parse_fred_csv(FRED_CSV, "DTB3").expect("parse");
    assert_eq!(rows.len(), 5);
    assert!(series_close(
        rows.first().and_then(|r| r.pct_annual).expect("rate"),
        5.40
    ));
    // "." and the empty field are missing observations
    assert_eq!(rows.get(2).and_then(|r| r.pct_annual), None);
    assert_eq!(rows.get(3).and_then(|r| r.pct_annual), None);
}

#[test]
fn registry_accessors() {
    let ff = ff_registry();
    assert_eq!(ff.key, FF_DAILY_FACTORS_KEY);
    assert_eq!(ff.version, REGISTRY_VERSION);
    assert_eq!(ff.rows(), 5);
    assert_eq!(ff.first_day(), Some(19_724));
    assert_eq!(ff.last_day(), Some(19_730));
    let row = ff.factor_on(19_725).expect("factor row");
    assert!(series_close(row.mkt_rf.expect("mkt_rf"), -0.42));
    assert!(ff.factor_on(19_731).is_none()); // 2024-01-09: not published
}

#[test]
fn envelope_roundtrip() {
    let ff = ff_registry();
    let s = registry_to_envelope_string(&ff, "2024-01-09T00:00:00Z").expect("serialize");
    let v: serde_json::Value = serde_json::from_str(&s).expect("json");
    assert_eq!(v["fmt"], "estate.data");
    assert_eq!(v["ver"], 1);
    assert_eq!(v["kind"], REGISTRY_KIND);
    assert_eq!(v["data"]["key"], FF_DAILY_FACTORS_KEY);
    assert_eq!(v["data"]["version"], REGISTRY_VERSION);
    assert_eq!(v["data"]["provenance"]["sha256"], FAKE_SHA);
    assert_eq!(v["data"]["series"]["type"], "factors");
    let back = registry_from_envelope_str(&s).expect("parse");
    assert_eq!(back, ff);

    let rate = rate_registry();
    let s = registry_to_envelope_string(&rate, "2024-01-09T00:00:00Z").expect("serialize");
    assert_eq!(registry_from_envelope_str(&s).expect("parse"), rate);
}

#[test]
fn envelope_rejects_wrong_kind() {
    let mut v: serde_json::Value =
        serde_json::from_str(&registry_to_envelope_string(&ff_registry(), "now").expect("ser"))
            .expect("json");
    v["kind"] = "quant.tape.v1".into();
    let err = registry_from_envelope_str(&v.to_string()).unwrap_err();
    assert!(matches!(err, RegistryError::WrongKind { .. }));
}

#[test]
fn envelope_rejects_newer_payload_version() {
    let mut v: serde_json::Value =
        serde_json::from_str(&registry_to_envelope_string(&ff_registry(), "now").expect("ser"))
            .expect("json");
    v["data"]["version"] = (REGISTRY_VERSION + 1).into();
    let err = registry_from_envelope_str(&v.to_string()).unwrap_err();
    assert_eq!(
        err,
        RegistryError::UnsupportedVersion {
            version: REGISTRY_VERSION + 1
        }
    );
}

#[test]
fn envelope_rejects_bad_checksum() {
    let mut v: serde_json::Value =
        serde_json::from_str(&registry_to_envelope_string(&ff_registry(), "now").expect("ser"))
            .expect("json");
    v["data"]["provenance"]["sha256"] = "NOT-A-SHA".into();
    let err = registry_from_envelope_str(&v.to_string()).unwrap_err();
    assert_eq!(err, RegistryError::BadProvenance);
}

#[test]
fn envelope_rejects_unsorted_rows() {
    let mut v: serde_json::Value =
        serde_json::from_str(&registry_to_envelope_string(&ff_registry(), "now").expect("ser"))
            .expect("json");
    let rows = v["data"]["series"]["rows"].as_array_mut().expect("rows");
    rows.reverse();
    let err = registry_from_envelope_str(&v.to_string()).unwrap_err();
    assert!(matches!(err, RegistryError::Unsorted { .. }));
}

#[test]
fn sha_matches_fixture_bytes() {
    let sha = sha256_hex(FF_CSV.as_bytes());
    assert_eq!(sha.len(), 64);
    assert!(sha
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
}

#[test]
fn aligns_tape_with_factors_and_rate() {
    let tape = tape_kit::from_envelope_str(SPY_TAPE).expect("tape");
    let ff = ff_registry();
    let rate = rate_registry();
    let window = align_window(&tape, Some(&ff), Some(&rate)).expect("align");
    assert_eq!(window.len(), 5);

    // 2024-01-02: factor row exact, rate observed
    let first = window.first().expect("row");
    assert_eq!(first.day, 19_724);
    assert!(series_close(
        first.factors.expect("factors").mkt_rf.expect("mkt_rf"),
        -0.53
    ));
    assert!(series_close(first.tbill_3m_pct.expect("rate"), 5.40));

    // 2024-01-04 and 01-05: FRED missing -> carry forward 01-03's 5.39
    assert!(series_close(
        window.get(2).and_then(|r| r.tbill_3m_pct).expect("rate"),
        5.39
    ));
    assert!(series_close(
        window.get(3).and_then(|r| r.tbill_3m_pct).expect("rate"),
        5.39
    ));

    // every tape day is a factor day in the fixture
    assert!(window.iter().all(|r| r.factors.is_some()));

    // 2024-01-08: fresh observation
    assert!(series_close(
        window.get(4).and_then(|r| r.tbill_3m_pct).expect("rate"),
        5.38
    ));
}

#[test]
fn alignment_rejects_wrong_series() {
    let tape = tape_kit::from_envelope_str(SPY_TAPE).expect("tape");
    let ff = ff_registry();
    let rate = rate_registry();
    assert_eq!(
        align_window(&tape, Some(&rate), None).unwrap_err(),
        RegistryError::WrongSeries {
            expected: "factors",
            found: "rate"
        }
    );
    assert_eq!(
        align_window(&tape, None, Some(&ff)).unwrap_err(),
        RegistryError::WrongSeries {
            expected: "rate",
            found: "factors"
        }
    );
}

#[test]
fn rate_carry_forward_never_invents_a_value() {
    let rate = rate_registry();
    // before the first observation there is nothing to carry
    assert_eq!(rate.rate_on_or_before(19_723), None);
    assert!(series_close(
        rate.rate_on_or_before(19_726).expect("rate"),
        5.39
    ));
    assert_eq!(rate.factor_on(19_724), None);
    let ff = ff_registry();
    assert_eq!(ff.rate_on_or_before(19_724), None);
    assert_eq!(ff.series.tag(), "factors");
    assert_eq!(rate.series.tag(), "rate");
    assert!(matches!(ff.series, Series::Factors(_)));
    assert_eq!(rate.key, FRED_DTB3_KEY);
}
