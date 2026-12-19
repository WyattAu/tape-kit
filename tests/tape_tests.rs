#[cfg(not(target_family = "wasm"))]
use proptest::prelude::*;
use tape_kit::{Candle, Tape, TapeError, TapeMeta, Timeframe};

fn meta() -> TapeMeta {
    TapeMeta::new("TEST", Timeframe::OneHour, "ingest:test")
}

fn candle(ts: i64, o: i64, h: i64, l: i64, c: i64) -> Candle {
    Candle::new(ts, o, h, l, c, 1).expect("valid candle")
}

fn raw(ts: i64, o: i64, h: i64, l: i64, c: i64) -> Result<Candle, TapeError> {
    Candle::new(ts, o, h, l, c, 1)
}

#[test]
fn roundtrip_monotonic_series() {
    let candles: Vec<Candle> = (0..24)
        .map(|h| candle(1_700_000_000_000 + h * 3_600_000, 100, 110, 90, 105))
        .collect();
    let tape = Tape::new(meta(), candles).expect("valid");
    assert_eq!(tape.candles().len(), 24);
    assert!(tape.validate_sequence().is_ok());
    assert!(tape.detect_gaps(false).is_empty());
}

#[test]
fn rejects_non_monotonic() {
    let err = Tape::new(
        meta(),
        vec![candle(2_000, 10, 11, 9, 10), candle(1_000, 10, 11, 9, 10)],
    )
    .unwrap_err();
    assert!(matches!(err, TapeError::NonMonotonic { .. }));
}

#[test]
fn rejects_inverted_ohlc() {
    let err = raw(1_000, 10, 9, 11, 10).unwrap_err();
    assert!(matches!(err, TapeError::OhlcInvariant { .. }));
}

#[test]
fn detects_weekend_gap_in_daily_tape() {
    // Fri 2026-12-04 14:30 UTC -> Mon 2026-12-07 14:30 UTC (market clock).
    let fri = 1_796_394_600_000_i64;
    let mon = 1_796_653_800_000_i64;
    let tape = Tape::new(
        TapeMeta::new("SPY", Timeframe::Daily, "ingest:yahoo"),
        vec![
            candle(fri, 600_00000000, 605_00000000, 595_00000000, 601_00000000),
            candle(mon, 601_00000000, 610_00000000, 599_00000000, 608_00000000),
        ],
    )
    .expect("valid");
    // the weekend hop is expected for daily equity tapes: no gap reported
    assert!(tape.detect_gaps(true).is_empty());
    // without weekend awareness: one gap
    assert_eq!(tape.detect_gaps(false).len(), 1);
}

#[test]
fn daily_gaps_ignore_dst_shift() {
    // Fri 2025-10-31 13:30 UTC -> Mon 2025-11-03 14:30 UTC: the US market
    // clock falls back one hour over the weekend; 73h is not a gap.
    let fri = 1_761_917_400_000_i64;
    let mon = 1_762_180_200_000_i64;
    assert_eq!(mon - fri, 73 * 3_600_000);
    let tape = Tape::new(
        TapeMeta::new("SPY", Timeframe::Daily, "ingest:yahoo"),
        vec![
            candle(fri, 600_00000000, 605_00000000, 595_00000000, 601_00000000),
            candle(mon, 601_00000000, 610_00000000, 599_00000000, 608_00000000),
        ],
    )
    .expect("valid");
    assert!(tape.detect_gaps(true).is_empty());
}

#[test]
fn daily_gaps_report_holidays() {
    let pair = |a: i64, b: i64| {
        Tape::new(
            TapeMeta::new("SPY", Timeframe::Daily, "ingest:yahoo"),
            vec![
                candle(a, 600_00000000, 605_00000000, 595_00000000, 601_00000000),
                candle(b, 601_00000000, 610_00000000, 599_00000000, 608_00000000),
            ],
        )
        .expect("valid")
    };
    // Thu 2026-07-02 -> Mon 2026-07-06: July 3 (observed) closed.
    assert_eq!(
        pair(1_783_002_600_000, 1_783_348_200_000)
            .detect_gaps(true)
            .len(),
        1
    );
    // Fri 2026-01-16 -> Tue 2026-01-20: MLK Monday closed.
    assert_eq!(
        pair(1_768_573_800_000, 1_768_919_400_000)
            .detect_gaps(true)
            .len(),
        1
    );
}

#[test]
fn empty_tape_rejected() {
    assert_eq!(Tape::new(meta(), vec![]).unwrap_err(), TapeError::Empty);
}

#[test]
fn every_error_variant_displays() {
    let errors = [
        TapeError::NonMonotonic { at: 2, prev: 1 },
        TapeError::OhlcInvariant { at: 3 },
        TapeError::Gap {
            from: 4,
            to: 9,
            expected_step: 5,
        },
        TapeError::Overflow { at: 6 },
        TapeError::Empty,
    ];
    for e in errors {
        assert!(!e.to_string().is_empty(), "empty display for {e:?}");
    }
}

#[cfg(not(target_family = "wasm"))]
proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]
    #[test]
    fn no_overflow_on_extreme_prices(o in i64::MIN/2..i64::MAX/2, h in 0..i64::MAX/2, l in -(i64::MAX/2)..0, c in i64::MIN/2..i64::MAX/2) {
        // must never panic; either Ok or the Overflow/Invariant error
        let _ = Candle::new(1, o, h, l, c, 1);
    }
}
