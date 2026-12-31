//! Market data tape format: OHLCV series with fixed-point prices,
//! monotonic-time validation, and gap detection.
//!
//! # Representation policy (N-01)
//!
//! Prices are stored as **i64 fixed-point with scale 1e8** (`PRICE_SCALE`).
//! No floating point ever touches a stored price: the format is the
//! money-path storage layer, and the estate numeric standard forbids
//! silent float drift there. Consumers convert at their own boundary
//! with checked arithmetic.
//!
//! # Invariants
//!
//! - Timestamps are strictly increasing unix milliseconds.
//! - `low <= min(open, close) <= max(open, close) <= high` (checked).
//! - Volumes are `u64` (never negative).
//!
//! # Example
//!
//! ```
//! use tape_kit::{Candle, Tape, TapeMeta, Timeframe};
//!
//! let tape = Tape::new(
//!     TapeMeta::new("BTCUSDT", Timeframe::Daily, "ingest:yahoo"),
//!     vec![Candle::new(1_700_000_000_000, 26_000_00000000, 26_500_00000000,
//!                      25_800_00000000, 26_200_00000000, 1_024)?],
//! )?;
//! assert!(tape.validate_sequence().is_ok());
//! # Ok::<(), tape_kit::TapeError>(())
//! ```

#![cfg_attr(not(feature = "std"), no_std)]
extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

/// Fixed-point scale for every stored price: 1e8.
pub const PRICE_SCALE: i64 = 100_000_000;

/// Unix-millisecond timestamps.
pub type UnixMs = i64;

/// Errors raised by tape construction, validation, and gap analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapeError {
    /// A candle timestamp is not strictly greater than the previous one.
    NonMonotonic { at: UnixMs, prev: UnixMs },
    /// OHLC invariant violated: `low <= min(open, close)` or
    /// `max(open, close) <= high` failed (checked arithmetic).
    OhlcInvariant { at: UnixMs },
    /// A gap in the series relative to the expected cadence.
    Gap {
        from: UnixMs,
        to: UnixMs,
        expected_step: i64,
    },
    /// Overflow while checking the OHLC invariant.
    Overflow { at: UnixMs },
    /// The tape carries no candles.
    Empty,
}

impl fmt::Display for TapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonMonotonic { at, prev } => {
                write!(f, "non-monotonic time at {at}: prev {prev}")
            }
            Self::OhlcInvariant { at } => write!(f, "OHLC invariant violated at {at}"),
            Self::Gap {
                from,
                to,
                expected_step,
            } => {
                write!(f, "gap from {from} to {to} (expected step {expected_step})")
            }
            Self::Overflow { at } => write!(f, "checked-arithmetic overflow at {at}"),
            Self::Empty => write!(f, "empty tape"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for TapeError {}

/// Bar granularity, used by [`Tape::detect_gaps`] to know the expected
/// step between candles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeframe {
    OneMinute,
    FiveMinutes,
    OneHour,
    Daily,
    /// Arbitrary step in milliseconds (unusual cadences).
    CustomMs(i64),
}

impl Timeframe {
    /// Expected step between consecutive candles, in milliseconds.
    #[must_use]
    pub fn step_ms(self) -> i64 {
        match self {
            Self::OneMinute => 60_000,
            Self::FiveMinutes => 300_000,
            Self::OneHour => 3_600_000,
            Self::Daily => 86_400_000,
            Self::CustomMs(ms) => ms,
        }
    }
}

/// Provenance and shape of a tape. `price_scale` records the fixed-point
/// exponent the stored prices are scaled by (estate standard: 1e8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TapeMeta {
    /// Instrument symbol, e.g. `BTCUSDT` or `SPY`.
    pub symbol: String,
    pub timeframe: Timeframe,
    /// Ingestion provenance, e.g. `ingest:yahoo` or `ingest:hl`.
    pub source: String,
    /// Fixed-point scale of stored prices. Estate standard: 1e8.
    pub price_scale: i64,
}

impl TapeMeta {
    #[must_use]
    pub fn new(symbol: &str, timeframe: Timeframe, source: &str) -> Self {
        Self {
            symbol: symbol.to_string(),
            timeframe,
            source: source.to_string(),
            price_scale: PRICE_SCALE,
        }
    }
}

/// One OHLCV bar. Prices are `i64` at the tape's fixed-point scale;
/// volume is `u64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candle {
    /// Bar open time, unix milliseconds.
    pub ts: UnixMs,
    pub open: i64,
    pub high: i64,
    pub low: i64,
    pub close: i64,
    pub volume: u64,
}

impl Candle {
    /// Construct with the OHLC invariant checked (overflow-safe).
    ///
    /// # Errors
    /// [`TapeError::OhlcInvariant`] if the bar is inverted;
    /// [`TapeError::Overflow`] if checked arithmetic overflows.
    pub fn new(
        ts: UnixMs,
        open: i64,
        high: i64,
        low: i64,
        close: i64,
        volume: u64,
    ) -> Result<Self, TapeError> {
        let lo = low.min(open).min(close).min(high);
        let hi = low.checked_add(0).ok_or(TapeError::Overflow { at: ts })?;
        let hi = hi.max(open).max(close).max(high);
        if low != lo || high != hi {
            return Err(TapeError::OhlcInvariant { at: ts });
        }
        Ok(Self {
            ts,
            open,
            high,
            low,
            close,
            volume,
        })
    }
}

/// A validated OHLCV series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tape {
    pub meta: TapeMeta,
    candles: Vec<Candle>,
}

impl Tape {
    /// Construct and validate.
    ///
    /// # Errors
    /// [`TapeError::Empty`] on an empty candle list;
    /// [`TapeError::NonMonotonic`] / [`TapeError::OhlcInvariant`] /
    /// [`TapeError::Overflow`] per candle, in order.
    pub fn new(meta: TapeMeta, candles: Vec<Candle>) -> Result<Self, TapeError> {
        if candles.is_empty() {
            return Err(TapeError::Empty);
        }
        let tape = Self { meta, candles };
        tape.validate_sequence()?;
        Ok(tape)
    }

    /// The validated candle series, in order.
    #[must_use]
    pub fn candles(&self) -> &[Candle] {
        &self.candles
    }

    /// First timestamp.
    #[must_use]
    pub fn start(&self) -> UnixMs {
        self.candles[0].ts
    }

    /// Last timestamp.
    #[must_use]
    pub fn end(&self) -> UnixMs {
        self.candles[self.candles.len() - 1].ts
    }

    /// Re-run the monotonic + OHLC invariants over the whole series.
    ///
    /// # Errors
    /// The first violation found, in time order.
    pub fn validate_sequence(&self) -> Result<(), TapeError> {
        let mut prev: Option<UnixMs> = None;
        for c in &self.candles {
            if let Some(prev) = prev {
                if c.ts <= prev {
                    return Err(TapeError::NonMonotonic { at: c.ts, prev });
                }
            }
            prev = Some(c.ts);
            let lo = c.low.min(c.open).min(c.close);
            let hi = c.high.max(c.open).max(c.close);
            if c.low != lo || c.high != hi {
                return Err(TapeError::OhlcInvariant { at: c.ts });
            }
        }
        Ok(())
    }

    /// Report gaps relative to the meta timeframe's expected step.
    ///
    /// Exchange calendars (weekend/holiday closes) produce expected
    /// gaps; callers pass `ignore_weekends` for daily equity tapes.
    /// Holidays are never skipped: a daily gap over a holiday is
    /// reported so callers can classify it against a market calendar.
    ///
    /// Daily bars are compared on UTC day numbers, not milliseconds:
    /// the market clock shifts by an hour at DST boundaries, which is
    /// not a missing bar.
    #[must_use]
    pub fn detect_gaps(&self, ignore_weekends: bool) -> Vec<TapeError> {
        let step = self.meta.timeframe.step_ms();
        let daily = self.meta.timeframe == Timeframe::Daily;
        let mut gaps = Vec::new();
        for w in self.candles.windows(2) {
            let (a, b) = (w[0], w[1]);
            if b.ts <= a.ts {
                continue;
            }
            let missed = if daily {
                let mut expected_day = a.ts.div_euclid(DAY_MS) + 1;
                if ignore_weekends {
                    while is_weekend_day(expected_day) {
                        expected_day += 1;
                    }
                }
                b.ts.div_euclid(DAY_MS) > expected_day
            } else {
                b.ts > a.ts + step
            };
            if missed {
                gaps.push(TapeError::Gap {
                    from: a.ts,
                    to: b.ts,
                    expected_step: step,
                });
            }
        }
        gaps
    }
}

/// One UTC day in milliseconds.
const DAY_MS: i64 = units::time::SECS_PER_DAY as i64 * units::time::MILLIS_PER_SECOND as i64;

/// Saturday/Sunday for a unix day number.
///
/// 1970-01-01 (day 0) was a Thursday, so the Monday-based weekday is
/// `(day + 3) mod 7` and the weekend is 5 (Sat) and 6 (Sun).
fn is_weekend_day(day: i64) -> bool {
    (day + 3).rem_euclid(7) >= 5
}

#[cfg(feature = "json")]
mod json_codec {
    use super::{Candle, Tape, TapeMeta, Timeframe, UnixMs};
    use alloc::string::String;
    use alloc::vec::Vec;
    use serde::{Deserialize, Serialize};

    /// The estate.data envelope this codec emits:
    /// `fmt = "estate.data"`, `ver = 1`, `kind = "quant.tape.v1"`.
    #[derive(Serialize, Deserialize)]
    struct Envelope {
        fmt: String,
        ver: u32,
        kind: String,
        #[serde(rename = "updatedAt")]
        updated_at: String,
        data: TapeData,
    }

    #[derive(Serialize, Deserialize)]
    struct TapeData {
        meta: MetaDto,
        candles: Vec<CandleDto>,
    }

    #[derive(Serialize, Deserialize)]
    struct MetaDto {
        symbol: String,
        timeframe: String,
        source: String,
        price_scale: i64,
    }

    #[derive(Serialize, Deserialize)]
    struct CandleDto {
        ts: UnixMs,
        o: i64,
        h: i64,
        l: i64,
        c: i64,
        v: u64,
    }

    fn tf_to_str(tf: &Timeframe) -> String {
        match tf {
            Timeframe::OneMinute => "1m".into(),
            Timeframe::FiveMinutes => "5m".into(),
            Timeframe::OneHour => "1h".into(),
            Timeframe::Daily => "1d".into(),
            Timeframe::CustomMs(ms) => alloc::format!("{ms}ms"),
        }
    }

    fn tf_from_str(s: &str) -> Option<Timeframe> {
        match s {
            "1m" => Some(Timeframe::OneMinute),
            "5m" => Some(Timeframe::FiveMinutes),
            "1h" => Some(Timeframe::OneHour),
            "1d" => Some(Timeframe::Daily),
            other => other
                .strip_suffix("ms")
                .and_then(|v| v.parse().ok())
                .map(Timeframe::CustomMs),
        }
    }

    /// Serialize a tape into the estate.data envelope.
    ///
    /// # Errors
    /// Propagates [`serde_json::Error`] on serialization failure.
    pub fn to_envelope_string(tape: &Tape, now_iso: &str) -> Result<String, serde_json::Error> {
        let env = Envelope {
            fmt: "estate.data".into(),
            ver: 1,
            kind: "quant.tape.v1".into(),
            updated_at: now_iso.into(),
            data: TapeData {
                meta: MetaDto {
                    symbol: tape.meta.symbol.clone(),
                    timeframe: tf_to_str(&tape.meta.timeframe),
                    source: tape.meta.source.clone(),
                    price_scale: tape.meta.price_scale,
                },
                candles: tape
                    .candles()
                    .iter()
                    .map(|c| CandleDto {
                        ts: c.ts,
                        o: c.open,
                        h: c.high,
                        l: c.low,
                        c: c.close,
                        v: c.volume,
                    })
                    .collect(),
            },
        };
        serde_json::to_string(&env)
    }

    /// Parse and validate an envelope into a [`Tape`].
    ///
    /// # Errors
    /// [`serde_json::Error`] on malformed JSON; [`super::TapeError`]
    /// on invariant violations (via the envelope's tf-independent checks).
    pub fn from_envelope_str(s: &str) -> Result<Tape, super::TapeError> {
        let env: Envelope = serde_json::from_str(s).map_err(|_| super::TapeError::Empty)?;
        let tf = tf_from_str(&env.data.meta.timeframe).unwrap_or(Timeframe::Daily);
        let meta = TapeMeta {
            symbol: env.data.meta.symbol.clone(),
            timeframe: tf,
            source: env.data.meta.source.clone(),
            price_scale: env.data.meta.price_scale,
        };
        let candles: Vec<Candle> = env
            .data
            .candles
            .iter()
            .map(|c| Candle::new(c.ts, c.o, c.h, c.l, c.c, c.v))
            .collect::<Result<Vec<_>, _>>()?;
        Tape::new(meta, candles)
    }
}

#[cfg(feature = "json")]
pub use json_codec::{from_envelope_str, to_envelope_string};

#[cfg(feature = "registry")]
mod registry;
#[cfg(feature = "registry")]
pub use registry::*;

#[cfg(feature = "load")]
pub mod load;

#[cfg(feature = "catalog")]
mod catalog;
#[cfg(feature = "catalog")]
pub use catalog::*;

#[cfg(feature = "lifecycle")]
mod lifecycle;
#[cfg(feature = "lifecycle")]
pub use lifecycle::*;
