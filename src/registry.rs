//! Factor and macro data registry (quant roadmap D-04): keyed,
//! versioned, provenance-stamped series in the estate.data envelope
//! (`kind: quant.registry.v1`).
//!
//! # Representation policy (N-01 / NUMERIC-STANDARD)
//!
//! Factor returns and interest rates are statistics, not money, so they
//! are `f64` in the unit the publisher uses, compared with the documented
//! tolerance [`SERIES_ATOL`] / [`SERIES_RTOL`] (NS-19..NS-25). Never treat
//! them as a money path.
//!
//! - Fama-French factors ([`FF_DAILY_FACTORS_KEY`]) are **percent per
//!   day**: `0.09` means +0.09 %. The published missing-value sentinel
//!   `-99.99` becomes `None`, never a return.
//! - FRED `DTB3` ([`FRED_DTB3_KEY`]) is **percent per annum**: the
//!   3-month Treasury bill secondary-market rate, a discount-basis rate
//!   annualized on a 360-day year. Convert to a per-day decimal at the
//!   consumer's boundary (`pct / 100.0 / 360.0` for discount accrual, or
//!   `/ 365.0` for calendar-day accrual) and name the convention there.
//!   A `.` or an empty field in the FRED CSV becomes `None`.
//!
//! Dates are integer day numbers since 1970-01-01 (UTC) via the estate
//! `civil-date` core ([`Day`]). Tape alignment keys on the UTC calendar
//! day of each candle timestamp.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::fmt::Write as _;

use civil_date::{civil_from_days, CivilDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Tape, UnixMs};

/// estate.data kind of every registry envelope.
pub const REGISTRY_KIND: &str = "quant.registry.v1";
/// Registry payload schema version written by this crate.
pub const REGISTRY_VERSION: u32 = 1;
/// Registry key of the Fama-French daily factors (Mkt-RF, SMB, HML, RF).
pub const FF_DAILY_FACTORS_KEY: &str = "ff.daily.factors";
/// Registry key of the FRED 3M T-bill series (DTB3).
pub const FRED_DTB3_KEY: &str = "fred.DTB3";
/// Ken French Dartmouth daily-factor ZIP endpoint (contains the CSV).
pub const FF_DAILY_SOURCE_URL: &str =
    "https://mba.tuck.dartmouth.edu/pages/faculty/ken.french/ftp/F-F_Research_Data_Factors_daily_CSV.zip";
/// FRED CSV endpoint of the 3M Treasury bill secondary-market rate.
pub const FRED_DTB3_SOURCE_URL: &str = "https://fred.stlouisfed.org/graph/fredgraph.csv?id=DTB3";

/// Absolute tolerance for factor/rate comparisons (NS-20).
///
/// Both publishers print at most three decimals (1e-3); this tolerance
/// sits six orders of magnitude below the last published digit, so it
/// absorbs decimal-to-binary conversion without ever merging two
/// distinct published values.
pub const SERIES_ATOL: f64 = 1e-9;
/// Relative tolerance for factor/rate comparisons (NS-20, NS-22:
/// relative-only is forbidden near zero, hence the combined form).
pub const SERIES_RTOL: f64 = 1e-9;

/// Combined-form approximate comparison (NS-20):
/// `|a - b| <= atol + rtol * |b|`.
#[must_use]
pub fn series_close(a: f64, b: f64) -> bool {
    (a - b).abs() <= SERIES_ATOL + SERIES_RTOL * b.abs()
}

/// Days since 1970-01-01 (UTC), the registry's date index.
pub type Day = i64;

/// Milliseconds in one civil day.
const DAY_MS: i64 = units::time::SECS_PER_DAY as i64 * units::time::MILLIS_PER_SECOND as i64;

/// Parse `YYYY-MM-DD` into a [`Day`]; invalid civil dates are `None`.
#[must_use]
pub fn parse_iso_date(s: &str) -> Option<Day> {
    if s.len() != 10 || s.as_bytes().get(4) != Some(&b'-') || s.as_bytes().get(7) != Some(&b'-') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    Some(CivilDate::new(year, month, day)?.to_days())
}

/// Parse the Fama-French `YYYYMMDD` date form into a [`Day`].
#[must_use]
pub fn parse_compact_date(s: &str) -> Option<Day> {
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(4..6)?.parse().ok()?;
    let day: u32 = s.get(6..8)?.parse().ok()?;
    Some(CivilDate::new(year, month, day)?.to_days())
}

/// Render a [`Day`] as `YYYY-MM-DD`.
#[must_use]
pub fn format_day(day: Day) -> String {
    let (year, month, date) = civil_from_days(day);
    format!("{year:04}-{month:02}-{date:02}")
}

/// Midnight UTC of a [`Day`] as unix milliseconds, when representable.
#[must_use]
pub fn day_to_unix_ms(day: Day) -> Option<UnixMs> {
    day.checked_mul(DAY_MS)
}

/// UTC calendar day of a unix-millisecond timestamp.
#[must_use]
pub fn unix_ms_to_day(ts: UnixMs) -> Day {
    ts.div_euclid(DAY_MS)
}

/// Errors raised by registry parsing, validation, and envelope decoding.
#[derive(Debug, Clone, PartialEq)]
pub enum RegistryError {
    /// The series carries no rows.
    Empty,
    /// The CSV header names no expected column.
    BadHeader,
    /// A data row could not be parsed; `line` is 1-based.
    BadRow { line: usize },
    /// A parsed value was NaN or infinite (NS-23: rejected at the boundary).
    NonFinite,
    /// Rows are not strictly ascending in time.
    Unsorted { day: Day, prev: Day },
    /// Two rows share one day.
    DuplicateDay { day: Day },
    /// The JSON is malformed or not an estate.data envelope.
    BadEnvelope,
    /// The envelope carries another estate.data kind.
    WrongKind { kind: String },
    /// The envelope or payload version is newer than this crate knows.
    UnsupportedVersion { version: u32 },
    /// The key is empty.
    BadKey,
    /// Provenance is incomplete or the checksum is not lowercase SHA-256 hex.
    BadProvenance,
    /// A registry of the wrong series family was passed to an operation.
    WrongSeries {
        expected: &'static str,
        found: &'static str,
    },
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty registry series"),
            Self::BadHeader => write!(f, "unrecognized CSV header"),
            Self::BadRow { line } => write!(f, "bad registry row at line {line}"),
            Self::NonFinite => write!(f, "non-finite value in registry series"),
            Self::Unsorted { day, prev } => {
                write!(f, "unsorted registry rows: day {day} after {prev}")
            }
            Self::DuplicateDay { day } => write!(f, "duplicate registry day {day}"),
            Self::BadEnvelope => write!(f, "malformed registry envelope"),
            Self::WrongKind { kind } => write!(f, "wrong estate.data kind: {kind}"),
            Self::UnsupportedVersion { version } => {
                write!(f, "unsupported registry version {version}")
            }
            Self::BadKey => write!(f, "empty registry key"),
            Self::BadProvenance => write!(f, "bad provenance (need URL, fetch time, SHA-256 hex)"),
            Self::WrongSeries { expected, found } => {
                write!(
                    f,
                    "wrong registry series: expected {expected}, found {found}"
                )
            }
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for RegistryError {}

/// One Fama-French daily row. Factor values are percent per day;
/// `None` is the publisher's missing value (`-99.99` or blank).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FactorRow {
    pub day: Day,
    pub mkt_rf: Option<f64>,
    pub smb: Option<f64>,
    pub hml: Option<f64>,
    /// Risk-free rate, percent per day.
    pub rf: Option<f64>,
}

/// One macro-rate row. `pct_annual` is percent per annum; `None` is a
/// missing observation (`.` or blank in FRED).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RateRow {
    pub day: Day,
    pub pct_annual: Option<f64>,
}

/// The typed payload of a registry entry.
#[derive(Debug, Clone, PartialEq)]
pub enum Series {
    Factors(Vec<FactorRow>),
    Rate(Vec<RateRow>),
}

impl Series {
    /// Number of rows.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Factors(rows) => rows.len(),
            Self::Rate(rows) => rows.len(),
        }
    }

    /// Whether the series carries no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The series family tag as it appears in the envelope.
    #[must_use]
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Factors(_) => "factors",
            Self::Rate(_) => "rate",
        }
    }

    /// Days in ascending order.
    pub fn days(&self) -> impl Iterator<Item = Day> + '_ {
        let (f, r): (Option<&[FactorRow]>, Option<&[RateRow]>) = match self {
            Self::Factors(rows) => (Some(rows), None),
            Self::Rate(rows) => (None, Some(rows)),
        };
        f.map(|rows| rows.iter().map(|x| x.day))
            .into_iter()
            .flatten()
            .chain(
                r.map(|rows| rows.iter().map(|x| x.day))
                    .into_iter()
                    .flatten(),
            )
    }

    fn validate(&self) -> Result<(), RegistryError> {
        if self.is_empty() {
            return Err(RegistryError::Empty);
        }
        check_days(self.days())?;
        match self {
            Self::Factors(rows) => {
                for row in rows {
                    for value in [row.mkt_rf, row.smb, row.hml, row.rf].into_iter().flatten() {
                        if !value.is_finite() {
                            return Err(RegistryError::NonFinite);
                        }
                    }
                }
            }
            Self::Rate(rows) => {
                for value in rows.iter().filter_map(|row| row.pct_annual) {
                    if !value.is_finite() {
                        return Err(RegistryError::NonFinite);
                    }
                }
            }
        }
        Ok(())
    }
}

fn check_days(days: impl Iterator<Item = Day>) -> Result<(), RegistryError> {
    let mut prev: Option<Day> = None;
    for day in days {
        if let Some(prev_day) = prev {
            if day == prev_day {
                return Err(RegistryError::DuplicateDay { day });
            }
            if day < prev_day {
                return Err(RegistryError::Unsorted {
                    day,
                    prev: prev_day,
                });
            }
        }
        prev = Some(day);
    }
    Ok(())
}

/// Where a registry entry came from and what it hashed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    /// Source endpoint the raw payload was fetched from.
    pub source_url: String,
    /// RFC 3339 UTC timestamp of the fetch.
    pub fetched_at: String,
    /// SHA-256 of the raw payload, lowercase hex.
    pub sha256: String,
}

impl Provenance {
    #[must_use]
    pub fn new(source_url: &str, fetched_at: &str, sha256: &str) -> Self {
        Self {
            source_url: source_url.to_string(),
            fetched_at: fetched_at.to_string(),
            sha256: sha256.to_string(),
        }
    }

    fn validate(&self) -> Result<(), RegistryError> {
        if self.source_url.is_empty() || self.fetched_at.is_empty() || !is_sha256_hex(&self.sha256)
        {
            return Err(RegistryError::BadProvenance);
        }
        Ok(())
    }
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// A keyed, versioned, provenance-stamped series.
#[derive(Debug, Clone, PartialEq)]
pub struct Registry {
    /// Stable series key, e.g. `ff.daily.factors` or `fred.DTB3`.
    pub key: String,
    /// Payload schema version, `1..=`[`REGISTRY_VERSION`].
    pub version: u32,
    pub provenance: Provenance,
    pub series: Series,
}

impl Registry {
    /// Construct and validate an entry.
    ///
    /// # Errors
    /// [`RegistryError::BadKey`] on an empty key;
    /// [`RegistryError::UnsupportedVersion`] when `version` is `0` or
    /// newer than [`REGISTRY_VERSION`]; [`RegistryError::BadProvenance`];
    /// [`RegistryError::Empty`], [`RegistryError::Unsorted`],
    /// [`RegistryError::DuplicateDay`], [`RegistryError::NonFinite`]
    /// from the series validation.
    pub fn new(
        key: &str,
        version: u32,
        provenance: Provenance,
        series: Series,
    ) -> Result<Self, RegistryError> {
        if key.is_empty() {
            return Err(RegistryError::BadKey);
        }
        if version == 0 || version > REGISTRY_VERSION {
            return Err(RegistryError::UnsupportedVersion { version });
        }
        provenance.validate()?;
        series.validate()?;
        Ok(Self {
            key: key.to_string(),
            version,
            provenance,
            series,
        })
    }

    /// Number of rows.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.series.len()
    }

    /// First (oldest) day, if any.
    #[must_use]
    pub fn first_day(&self) -> Option<Day> {
        self.series.days().next()
    }

    /// Last (newest) day, if any.
    #[must_use]
    pub fn last_day(&self) -> Option<Day> {
        self.series.days().last()
    }

    /// Exact-day factor row, if this is a factor registry covering `day`.
    #[must_use]
    pub fn factor_on(&self, day: Day) -> Option<&FactorRow> {
        let Series::Factors(rows) = &self.series else {
            return None;
        };
        let idx = rows.binary_search_by_key(&day, |row| row.day).ok()?;
        rows.get(idx)
    }

    /// Last non-missing rate observation at or before `day`
    /// (carry-forward across weekends and holidays).
    #[must_use]
    pub fn rate_on_or_before(&self, day: Day) -> Option<f64> {
        let Series::Rate(rows) = &self.series else {
            return None;
        };
        let end = rows.partition_point(|row| row.day <= day);
        rows.get(..end)?.iter().rev().find_map(|row| row.pct_annual)
    }
}

/// SHA-256 of `bytes`, lowercase hex (the provenance checksum).
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn parse_ff_value(raw: Option<&str>, line: usize) -> Result<Option<f64>, RegistryError> {
    let Some(raw) = raw else {
        return Err(RegistryError::BadRow { line });
    };
    let text = raw.trim();
    if text.is_empty() || text == "-99.99" {
        return Ok(None);
    }
    let value: f64 = text.parse().map_err(|_| RegistryError::BadRow { line })?;
    if !value.is_finite() {
        return Err(RegistryError::NonFinite);
    }
    Ok(Some(value))
}

/// Parse the Fama-French daily factor CSV (the file inside the
/// Dartmouth ZIP; extract it before calling).
///
/// The daily block starts at the `,Mkt-RF,SMB,HML,RF` header and ends
/// at the first blank line or non-date row (the annual table that
/// follows is ignored).
///
/// # Errors
/// [`RegistryError::Empty`] when no daily rows are found;
/// [`RegistryError::BadRow`] / [`RegistryError::NonFinite`] per row;
/// [`RegistryError::Unsorted`] / [`RegistryError::DuplicateDay`] when
/// the publisher order is not strictly ascending.
pub fn parse_ff_daily_csv(csv: &str) -> Result<Vec<FactorRow>, RegistryError> {
    let mut rows: Vec<FactorRow> = Vec::new();
    let mut in_daily = false;
    for (idx, line) in csv.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if !in_daily {
            if trimmed.to_ascii_lowercase().contains("mkt-rf") {
                in_daily = true;
            }
            continue;
        }
        if trimmed.is_empty() {
            break;
        }
        let mut fields = trimmed.split(',');
        let Some(day) = fields.next().and_then(|s| parse_compact_date(s.trim())) else {
            break;
        };
        let mkt_rf = parse_ff_value(fields.next(), line_no)?;
        let smb = parse_ff_value(fields.next(), line_no)?;
        let hml = parse_ff_value(fields.next(), line_no)?;
        let rf = parse_ff_value(fields.next(), line_no)?;
        rows.push(FactorRow {
            day,
            mkt_rf,
            smb,
            hml,
            rf,
        });
    }
    if rows.is_empty() {
        return Err(RegistryError::Empty);
    }
    check_days(rows.iter().map(|row| row.day))?;
    Ok(rows)
}

/// Parse a FRED CSV (`observation_date,<series_id>` header, one
/// date/value pair per line; `.` or an empty value is a missing
/// observation).
///
/// # Errors
/// [`RegistryError::BadHeader`] when the header does not name
/// `series_id`; [`RegistryError::BadRow`] / [`RegistryError::NonFinite`]
/// per row; [`RegistryError::Unsorted`] / [`RegistryError::DuplicateDay`]
/// when the rows are not strictly ascending; [`RegistryError::Empty`]
/// when there are no rows.
pub fn parse_fred_csv(csv: &str, series_id: &str) -> Result<Vec<RateRow>, RegistryError> {
    let mut lines = csv.lines();
    let header = lines.next().ok_or(RegistryError::Empty)?;
    if !header.contains(series_id) {
        return Err(RegistryError::BadHeader);
    }
    let mut rows: Vec<RateRow> = Vec::new();
    for (idx, line) in lines.enumerate() {
        let line_no = idx + 2;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed.split(',');
        let day = fields
            .next()
            .and_then(|s| parse_iso_date(s.trim()))
            .ok_or(RegistryError::BadRow { line: line_no })?;
        let raw = fields.next().unwrap_or("").trim();
        let pct_annual = if raw.is_empty() || raw == "." {
            None
        } else {
            let value: f64 = raw
                .parse()
                .map_err(|_| RegistryError::BadRow { line: line_no })?;
            if !value.is_finite() {
                return Err(RegistryError::NonFinite);
            }
            Some(value)
        };
        rows.push(RateRow { day, pct_annual });
    }
    if rows.is_empty() {
        return Err(RegistryError::Empty);
    }
    check_days(rows.iter().map(|row| row.day))?;
    Ok(rows)
}

/// Package Fama-French daily rows as a registry entry.
///
/// # Errors
/// See [`parse_ff_daily_csv`] and [`Registry::new`].
pub fn ff_daily_registry(csv: &str, provenance: Provenance) -> Result<Registry, RegistryError> {
    let rows = parse_ff_daily_csv(csv)?;
    Registry::new(
        FF_DAILY_FACTORS_KEY,
        REGISTRY_VERSION,
        provenance,
        Series::Factors(rows),
    )
}

/// Package FRED DTB3 rows as a registry entry.
///
/// # Errors
/// See [`parse_fred_csv`] and [`Registry::new`].
pub fn fred_dtb3_registry(csv: &str, provenance: Provenance) -> Result<Registry, RegistryError> {
    let rows = parse_fred_csv(csv, "DTB3")?;
    Registry::new(
        FRED_DTB3_KEY,
        REGISTRY_VERSION,
        provenance,
        Series::Rate(rows),
    )
}

/// One tape bar joined against the registry series.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignedRow {
    /// Tape bar open time, unix milliseconds.
    pub ts: UnixMs,
    /// UTC civil day of `ts`.
    pub day: Day,
    /// Exact-day Fama-French row, when the factor registry covers `day`.
    pub factors: Option<FactorRow>,
    /// FRED DTB3 percent per annum, last non-missing observation at or
    /// before `day` (carry-forward across weekends and holidays).
    pub tbill_3m_pct: Option<f64>,
}

/// Join a tape window against the registries: factors on the exact
/// UTC day, the T-bill rate carried forward.
///
/// # Errors
/// [`RegistryError::WrongSeries`] when a registry of the wrong family
/// is passed for its slot.
pub fn align_window(
    tape: &Tape,
    factors: Option<&Registry>,
    rate: Option<&Registry>,
) -> Result<Vec<AlignedRow>, RegistryError> {
    if let Some(factors) = factors {
        if !matches!(factors.series, Series::Factors(_)) {
            return Err(RegistryError::WrongSeries {
                expected: "factors",
                found: factors.series.tag(),
            });
        }
    }
    if let Some(rate) = rate {
        if !matches!(rate.series, Series::Rate(_)) {
            return Err(RegistryError::WrongSeries {
                expected: "rate",
                found: rate.series.tag(),
            });
        }
    }
    Ok(tape
        .candles()
        .iter()
        .map(|candle| {
            let day = unix_ms_to_day(candle.ts);
            AlignedRow {
                ts: candle.ts,
                day,
                factors: factors.and_then(|reg| reg.factor_on(day)).copied(),
                tbill_3m_pct: rate.and_then(|reg| reg.rate_on_or_before(day)),
            }
        })
        .collect())
}

// ---------------------------------------------------------------------
// estate.data envelope codec (`kind: quant.registry.v1`)
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Envelope {
    fmt: String,
    ver: u32,
    kind: String,
    #[serde(rename = "updatedAt")]
    updated_at: String,
    data: RegistryData,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RegistryData {
    key: String,
    version: u32,
    provenance: ProvenanceDto,
    series: SeriesDto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProvenanceDto {
    source_url: String,
    fetched_at: String,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum SeriesDto {
    Factors { rows: Vec<FactorDto> },
    Rate { rows: Vec<RateDto> },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct FactorDto {
    /// Day number since 1970-01-01.
    d: Day,
    #[serde(skip_serializing_if = "Option::is_none")]
    mkt_rf: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    smb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hml: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rf: Option<f64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct RateDto {
    /// Day number since 1970-01-01.
    d: Day,
    #[serde(skip_serializing_if = "Option::is_none")]
    pct_annual: Option<f64>,
}

impl Registry {
    fn to_data(&self) -> RegistryData {
        RegistryData {
            key: self.key.clone(),
            version: self.version,
            provenance: ProvenanceDto {
                source_url: self.provenance.source_url.clone(),
                fetched_at: self.provenance.fetched_at.clone(),
                sha256: self.provenance.sha256.clone(),
            },
            series: match &self.series {
                Series::Factors(rows) => SeriesDto::Factors {
                    rows: rows
                        .iter()
                        .map(|row| FactorDto {
                            d: row.day,
                            mkt_rf: row.mkt_rf,
                            smb: row.smb,
                            hml: row.hml,
                            rf: row.rf,
                        })
                        .collect(),
                },
                Series::Rate(rows) => SeriesDto::Rate {
                    rows: rows
                        .iter()
                        .map(|row| RateDto {
                            d: row.day,
                            pct_annual: row.pct_annual,
                        })
                        .collect(),
                },
            },
        }
    }

    fn from_data(data: RegistryData) -> Result<Self, RegistryError> {
        let series = match data.series {
            SeriesDto::Factors { rows } => Series::Factors(
                rows.into_iter()
                    .map(|row| FactorRow {
                        day: row.d,
                        mkt_rf: row.mkt_rf,
                        smb: row.smb,
                        hml: row.hml,
                        rf: row.rf,
                    })
                    .collect(),
            ),
            SeriesDto::Rate { rows } => Series::Rate(
                rows.into_iter()
                    .map(|row| RateRow {
                        day: row.d,
                        pct_annual: row.pct_annual,
                    })
                    .collect(),
            ),
        };
        Registry::new(
            &data.key,
            data.version,
            Provenance {
                source_url: data.provenance.source_url,
                fetched_at: data.provenance.fetched_at,
                sha256: data.provenance.sha256,
            },
            series,
        )
    }
}

/// Serialize a registry entry into the estate.data envelope
/// (`fmt = "estate.data"`, `ver = 1`, `kind = "quant.registry.v1"`).
///
/// # Errors
/// Propagates [`serde_json::Error`] on serialization failure.
pub fn registry_to_envelope_string(
    registry: &Registry,
    now_iso: &str,
) -> Result<String, serde_json::Error> {
    let envelope = Envelope {
        fmt: "estate.data".into(),
        ver: 1,
        kind: REGISTRY_KIND.into(),
        updated_at: now_iso.into(),
        data: registry.to_data(),
    };
    serde_json::to_string(&envelope)
}

/// Parse and validate one registry envelope.
///
/// # Errors
/// [`RegistryError::BadEnvelope`] on malformed JSON;
/// [`RegistryError::UnsupportedVersion`] when the estate.data `ver` or
/// the payload version is newer than this crate knows;
/// [`RegistryError::WrongKind`] when `kind` is not
/// `quant.registry.v1`; plus every validation error of
/// [`Registry::new`].
pub fn registry_from_envelope_str(s: &str) -> Result<Registry, RegistryError> {
    let envelope: Envelope = serde_json::from_str(s).map_err(|_| RegistryError::BadEnvelope)?;
    if envelope.fmt != "estate.data" {
        return Err(RegistryError::BadEnvelope);
    }
    if envelope.ver != 1 {
        return Err(RegistryError::UnsupportedVersion {
            version: envelope.ver,
        });
    }
    if envelope.kind != REGISTRY_KIND {
        return Err(RegistryError::WrongKind {
            kind: envelope.kind,
        });
    }
    Registry::from_data(envelope.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_anchors_roundtrip() {
        assert_eq!(parse_iso_date("1970-01-01"), Some(0));
        assert_eq!(parse_iso_date("2024-01-02"), Some(19_724));
        assert_eq!(format_day(0), "1970-01-01");
        assert_eq!(format_day(19_724), "2024-01-02");
        assert_eq!(parse_compact_date("20240102"), Some(19_724));
        assert_eq!(day_to_unix_ms(19_724), Some(1_704_153_600_000));
        assert_eq!(unix_ms_to_day(1_704_153_600_000), 19_724);
    }

    #[test]
    fn invalid_dates_are_none() {
        assert_eq!(parse_iso_date("2024-02-30"), None);
        assert_eq!(parse_iso_date("not-a-date"), None);
        assert_eq!(parse_iso_date("2024-1-02"), None);
        assert_eq!(parse_compact_date("2024023"), None);
        assert_eq!(parse_compact_date("2024-1-2"), None);
    }

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn combined_tolerance_is_relative_near_zero() {
        assert!(series_close(5.4, 5.4));
        assert!(series_close(0.0, 1e-12));
        assert!(!series_close(0.021, 0.022));
    }

    #[test]
    fn ff_parser_handles_sentinel_and_annual_tail() {
        let csv = "\
This file was created by CMPT_ME_BEME_RETS.
,Mkt-RF,SMB,HML,RF
20240102,  -0.53,   0.32,  -0.11,   0.021
20240103,  -99.99,   0.18,   0.05,   0.022

Annual Factors: January through December
,Mkt-RF,SMB,HML,RF
1927,   29.47,  -2.39,  -3.09,   3.02
";
        let rows = parse_ff_daily_csv(csv).expect("parse");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.first().map(|r| r.day), Some(19_724));
        assert!(rows
            .first()
            .and_then(|r| r.mkt_rf)
            .is_some_and(|v| series_close(v, -0.53)));
        assert_eq!(rows.get(1).and_then(|r| r.mkt_rf), None);
    }

    #[test]
    fn fred_parser_handles_missing_values() {
        let csv = "observation_date,DTB3\n2024-01-02,5.40\n2024-01-03,.\n2024-01-04,\n";
        let rows = parse_fred_csv(csv, "DTB3").expect("parse");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows.get(1).and_then(|r| r.pct_annual), None);
        assert_eq!(rows.get(2).and_then(|r| r.pct_annual), None);
    }

    #[test]
    fn fred_parser_rejects_wrong_series_header() {
        let csv = "observation_date,DGS10\n2024-01-02,4.0\n";
        assert_eq!(parse_fred_csv(csv, "DTB3"), Err(RegistryError::BadHeader));
    }

    #[test]
    fn unsorted_and_duplicate_rows_rejected() {
        let dup = "observation_date,DTB3\n2024-01-02,5.40\n2024-01-02,5.41\n";
        assert_eq!(
            parse_fred_csv(dup, "DTB3"),
            Err(RegistryError::DuplicateDay { day: 19_724 })
        );
        let unsorted = "observation_date,DTB3\n2024-01-03,5.40\n2024-01-02,5.41\n";
        assert_eq!(
            parse_fred_csv(unsorted, "DTB3"),
            Err(RegistryError::Unsorted {
                day: 19_724,
                prev: 19_725
            })
        );
    }
}
