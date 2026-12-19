//! The estate.data envelope round-trip is the D-01 deliverable: a tape
//! that survives serialize -> parse must be invariant-identical.

#![cfg(feature = "json")]

use tape_kit::{Candle, Tape, TapeMeta, Timeframe};

#[test]
fn envelope_roundtrip_preserves_tape() {
    let tape = Tape::new(
        TapeMeta::new("BTCUSDT", Timeframe::OneHour, "ingest:hl"),
        vec![
            Candle::new(
                1_765_000_000_000,
                9_600_000_000_000,
                9_650_000_000_000,
                9_580_000_000_000,
                9_620_000_000_000,
                1_204,
            )
            .expect("valid"),
            Candle::new(
                1_765_000_360_000,
                9_620_000_000_000,
                9_690_000_000_000,
                9_610_000_000_000,
                9_680_000_000_000,
                987,
            )
            .expect("valid"),
        ],
    )
    .expect("valid");

    let s = tape_kit::to_envelope_string(&tape, "2026-12-10T00:00:00Z").expect("serialize");
    // envelope shape per the estate.data standard
    let v: serde_json::Value = serde_json::from_str(&s).expect("json");
    assert_eq!(v["fmt"], "estate.data");
    assert_eq!(v["ver"], 1);
    assert_eq!(v["kind"], "quant.tape.v1");

    let back = tape_kit::from_envelope_str(&s).expect("parse");
    assert_eq!(back, tape);
}

#[test]
fn envelope_roundtrip_custom_timeframe() {
    let tf = Timeframe::CustomMs(90_000);
    assert_eq!(tf.step_ms(), 90_000);
    let tape = Tape::new(
        TapeMeta::new("XAUUSD", tf, "ingest:test"),
        vec![Candle::new(1_000, 10, 12, 9, 11, 5).expect("valid")],
    )
    .expect("valid");

    let s = tape_kit::to_envelope_string(&tape, "2026-12-10T00:00:00Z").expect("serialize");
    let back = tape_kit::from_envelope_str(&s).expect("parse");
    assert_eq!(back, tape);
}

#[test]
fn envelope_rejects_malformed_json() {
    assert_eq!(
        tape_kit::from_envelope_str("not an envelope"),
        Err(tape_kit::TapeError::Empty)
    );
}

#[test]
fn envelope_rejects_invariant_violation_on_parse() {
    // a hand-crafted envelope with an inverted candle must fail at parse
    let bad = r#"{
      "fmt": "estate.data", "ver": 1, "kind": "quant.tape.v1",
      "updatedAt": "2026-12-10T00:00:00Z",
      "data": {"meta": {"symbol": "X", "timeframe": "1h", "source": "t", "price_scale": 100000000},
               "candles": [{"ts": 1, "o": 10, "h": 9, "l": 11, "c": 10, "v": 1}]}
    }"#;
    assert!(tape_kit::from_envelope_str(bad).is_err());
}
