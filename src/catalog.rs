//! Dataset catalog (quant roadmap D-07): every dataset under a data root
//! discoverable by name, kind, span, provenance, and envelope kind, in the
//! estate.data envelope (`kind: quant.catalog.v1`), plus drift validation
//! against the files on disk.
//!
//! # Discovery convention
//!
//! The catalog follows the data-root layout ([`DATASET_SPECS`]):
//!
//! - `tapes/` - ETF daily OHLCV, `quant.tape.v1` envelopes ([`DatasetKind::Tape`])
//! - `tapes-hl/` - Hyperliquid perps hourly OHLCV, `quant.tape.v1` ([`DatasetKind::Hl`])
//! - `factors/` - the registry family: `quant.registry.v1`,
//!   `quant.factors.v1`, `quant.rates.v1` ([`DatasetKind::Registry`])
//! - `fixtures/` - optional test assets, hashed for drift ([`DatasetKind::Fixtures`])
//!
//! Raw source payloads (ZIP/CSV), meta envelopes (`catalog.json`,
//! `MANIFEST.json`), and datasets owned by other packages (lichess shards,
//! D-05) are deliberately not catalogued.
//!
//! # Determinism and the gate
//!
//! Entries are sorted by path and serialized from fixed structs, so equal
//! data roots produce equal bytes ([`catalog_to_envelope_string`]).
//! [`validate_catalog`] rebuilds the catalog from disk and compares hash,
//! span, and kind per path, so a committed catalog is a gate, not a
//! snapshot: any added, removed, or mutated dataset is drift.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use civil_date::civil_from_days;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::registry::{
    day_to_unix_ms, parse_compact_date, registry_from_envelope_str, sha256_hex, REGISTRY_KIND,
};
use crate::{from_envelope_str, UnixMs};

/// estate.data kind of the dataset catalog envelope.
pub const CATALOG_KIND: &str = "quant.catalog.v1";
/// `quant.tape.v1` envelope kind (ETF and Hyperliquid tapes).
pub const TAPE_ENVELOPE_KIND: &str = "quant.tape.v1";
/// `quant.factors.v1` envelope kind (Fama-French factors, factors-kit).
pub const FACTORS_ENVELOPE_KIND: &str = "quant.factors.v1";
/// `quant.rates.v1` envelope kind (FRED rates, factors-kit).
pub const RATES_ENVELOPE_KIND: &str = "quant.rates.v1";

/// Milliseconds in one civil day.
const DAY_MS: i64 = units::time::SECS_PER_DAY as i64 * units::time::MILLIS_PER_SECOND as i64;

/// Category of one catalogued dataset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatasetKind {
    /// ETF daily tape (`tapes/`).
    Tape,
    /// Hyperliquid perps hourly tape (`tapes-hl/`).
    Hl,
    /// Registry-family envelope (`factors/`).
    Registry,
    /// Test fixture asset (`fixtures/`).
    Fixtures,
}

impl DatasetKind {
    /// The lowercase tag used in the envelope.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tape => "tape",
            Self::Hl => "hl",
            Self::Registry => "registry",
            Self::Fixtures => "fixtures",
        }
    }

    /// Order the kinds appear on the catalog page.
    const DISPLAY_ORDER: [Self; 4] = [Self::Tape, Self::Hl, Self::Registry, Self::Fixtures];
}

/// One discovered-directory convention of a data root.
#[derive(Debug, Clone, Copy)]
pub struct DatasetSpec {
    /// Directory relative to the root.
    pub dir: &'static str,
    /// Catalog kind assigned to every dataset found under it.
    pub kind: DatasetKind,
}

/// Layout convention of a quant data root.
pub const DATASET_SPECS: &[DatasetSpec] = &[
    DatasetSpec {
        dir: "tapes",
        kind: DatasetKind::Tape,
    },
    DatasetSpec {
        dir: "tapes-hl",
        kind: DatasetKind::Hl,
    },
    DatasetSpec {
        dir: "factors",
        kind: DatasetKind::Registry,
    },
    DatasetSpec {
        dir: "fixtures",
        kind: DatasetKind::Fixtures,
    },
];

/// Errors raised by catalog discovery, parsing, and envelope decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// Reading a file or directory failed.
    Io { path: String, error: String },
    /// The text is not a catalog estate.data envelope.
    BadEnvelope,
    /// The envelope carries another estate.data kind.
    WrongKind { kind: String },
    /// The estate.data envelope version is newer than this crate knows.
    UnsupportedVersion { version: u32 },
    /// A file in a typed dataset directory is not an envelope of that family.
    Unrecognized { path: String, kind: String },
    /// A dataset envelope failed its own validation.
    BadEntry { path: String, reason: String },
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, error } => write!(f, "catalog io error at {path}: {error}"),
            Self::BadEnvelope => write!(f, "malformed catalog envelope"),
            Self::WrongKind { kind } => write!(f, "wrong estate.data kind: {kind}"),
            Self::UnsupportedVersion { version } => {
                write!(f, "unsupported estate.data version {version}")
            }
            Self::Unrecognized { path, kind } => {
                write!(f, "unrecognized dataset at {path}: {kind}")
            }
            Self::BadEntry { path, reason } => write!(f, "bad dataset at {path}: {reason}"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for CatalogError {}

/// Time span and row count of one dataset.
///
/// `first_ts` / `last_ts` are unix milliseconds (registry day numbers are
/// converted to midnight UTC); they are absent for opaque fixture files
/// that carry no parsable series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CatalogSpan {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_ts: Option<UnixMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_ts: Option<UnixMs>,
    pub rows: u64,
}

/// Where one dataset came from and what its file hashed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogProvenance {
    /// Recorded source (`ingest:yahoo`, a registry source URL), when the
    /// envelope records one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Recorded fetch/update time, when the envelope records one (tape and
    /// factors/rates `updatedAt`, registry provenance `fetched_at`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
    /// SHA-256 of the dataset file bytes, lowercase hex.
    pub sha256: String,
}

/// One catalogued dataset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    /// Logical name (file stem, e.g. `SPY-1d`).
    pub name: String,
    /// Catalog category (directory convention).
    pub kind: DatasetKind,
    /// estate.data kind of the file, when it is an envelope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub envelope_kind: Option<String>,
    /// Path relative to the data root, `/`-separated.
    pub path: String,
    pub span: CatalogSpan,
    pub provenance: CatalogProvenance,
}

/// The dataset catalog payload (`data` of the `quant.catalog.v1` envelope).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    /// Data root the catalog was generated from (provenance text, not
    /// used by validation).
    pub root: String,
    /// Datasets in canonical order (sorted by path).
    pub entries: Vec<CatalogEntry>,
}

/// Per-kind dataset and row totals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KindSummary {
    pub datasets: u64,
    pub rows: u64,
}

impl Catalog {
    /// Sort entries into canonical order (by path).
    pub fn sort_entries(&mut self) {
        self.entries.sort_by(|a, b| a.path.cmp(&b.path));
    }

    /// Per-kind dataset and row totals.
    #[must_use]
    pub fn summary(&self) -> BTreeMap<DatasetKind, KindSummary> {
        let mut out: BTreeMap<DatasetKind, KindSummary> = BTreeMap::new();
        for entry in &self.entries {
            let summary = out.entry(entry.kind).or_default();
            summary.datasets += 1;
            summary.rows += entry.span.rows;
        }
        out
    }

    /// Newest recorded fetch time (RFC 3339 UTC, lexicographic max), if any.
    ///
    /// Deterministic regeneration uses this as `updatedAt`: an unchanged
    /// data root serializes to identical bytes.
    #[must_use]
    pub fn data_as_of(&self) -> Option<&str> {
        self.entries
            .iter()
            .filter_map(|entry| entry.provenance.fetched_at.as_deref())
            .max()
    }

    /// Render the catalog page source: markdown tables for the apex
    /// `/data` page, grouped by kind.
    #[must_use]
    pub fn render_markdown(&self) -> String {
        let mut md = String::new();
        md.push_str("# Quant data catalog\n\n");
        md.push_str(&format!(
            "Data root: `{}`. Generated from the `quant.catalog.v1` envelope \
             (`docs/data-catalog.json`) by `catalog_tool`; edit the tool, not this page.\n\n",
            self.root
        ));
        let summary = self.summary();
        md.push_str("| Kind | Datasets | Rows |\n| --- | ---: | ---: |\n");
        for kind in DatasetKind::DISPLAY_ORDER {
            let s = summary.get(&kind).copied().unwrap_or_default();
            md.push_str(&format!(
                "| {} | {} | {} |\n",
                kind.as_str(),
                s.datasets,
                s.rows
            ));
        }
        md.push_str(
            "\nNot catalogued: raw source payloads, meta envelopes \
             (`catalog.json`, `MANIFEST.json`), and datasets owned by other \
             packages (lichess shards, D-05). SHA-256 values are truncated to \
             12 hex chars in the tables; full hashes are in the JSON envelope.\n",
        );
        for kind in DatasetKind::DISPLAY_ORDER {
            let entries: Vec<&CatalogEntry> = self
                .entries
                .iter()
                .filter(|entry| entry.kind == kind)
                .collect();
            if entries.is_empty() {
                continue;
            }
            let s = summary.get(&kind).copied().unwrap_or_default();
            md.push_str(&format!(
                "\n## {} ({} datasets, {} rows)\n\n",
                kind.as_str(),
                s.datasets,
                s.rows
            ));
            md.push_str("| Name | Path | Rows | First | Last | Source | Fetched | SHA-256 |\n");
            md.push_str("| --- | --- | ---: | --- | --- | --- | --- | --- |\n");
            for entry in entries {
                md.push_str(&format!(
                    "| {} | `{}` | {} | {} | {} | {} | {} | `{}` |\n",
                    cell(&entry.name),
                    cell(&entry.path),
                    entry.span.rows,
                    entry
                        .span
                        .first_ts
                        .map_or_else(|| String::from("-"), format_unix_ms),
                    entry
                        .span
                        .last_ts
                        .map_or_else(|| String::from("-"), format_unix_ms),
                    cell(entry.provenance.source.as_deref().unwrap_or("-")),
                    cell(entry.provenance.fetched_at.as_deref().unwrap_or("-")),
                    &entry.provenance.sha256[..12.min(entry.provenance.sha256.len())],
                ));
            }
        }
        md
    }
}

/// Escape a markdown table cell.
fn cell(value: &str) -> String {
    value.replace('|', "\\|")
}

/// Render a unix-millisecond timestamp as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_unix_ms(ts: UnixMs) -> String {
    let day = ts.div_euclid(DAY_MS);
    let ms = ts.rem_euclid(DAY_MS);
    let (year, month, date) = civil_from_days(day);
    let secs = ms / 1_000;
    format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}Z",
        secs / 3_600,
        (secs / 60) % 60,
        secs % 60
    )
}

// ---------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------

/// Discover every dataset under `root` and build the catalog.
///
/// # Errors
/// [`CatalogError::Io`] when a directory or file cannot be read;
/// [`CatalogError::Unrecognized`] when a file in a typed directory is not
/// an envelope of that family; [`CatalogError::BadEntry`] when an envelope
/// fails its own validation.
pub fn build_catalog(root: &Path) -> Result<Catalog, CatalogError> {
    let mut entries: Vec<CatalogEntry> = Vec::new();
    for spec in DATASET_SPECS {
        let dir = root.join(spec.dir);
        if !dir.is_dir() {
            continue;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        walk_files(&dir, &mut files)?;
        files.sort();
        for file in files {
            entries.push(entry_for(root, spec, &file)?);
        }
    }
    let mut catalog = Catalog {
        root: root.display().to_string(),
        entries,
    };
    catalog.sort_entries();
    Ok(catalog)
}

/// Recursively collect regular files (hidden files skipped), sorted later.
fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CatalogError> {
    let read = fs::read_dir(dir).map_err(|error| CatalogError::Io {
        path: dir.display().to_string(),
        error: error.to_string(),
    })?;
    let mut subdirs: Vec<PathBuf> = Vec::new();
    for entry in read {
        let entry = entry.map_err(|error| CatalogError::Io {
            path: dir.display().to_string(),
            error: error.to_string(),
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|error| CatalogError::Io {
            path: path.display().to_string(),
            error: error.to_string(),
        })?;
        if file_type.is_dir() {
            subdirs.push(path);
        } else if file_type.is_file() && !is_hidden(&path) {
            out.push(path);
        }
    }
    subdirs.sort();
    for subdir in subdirs {
        walk_files(&subdir, out)?;
    }
    Ok(())
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
}

/// Relative, `/`-separated path of `path` under `root`.
pub(crate) fn relative_path(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<String>>()
        .join("/")
}

/// The header of any estate.data envelope: enough to classify a file
/// without decoding its payload.
#[derive(Debug, Clone, Deserialize)]
struct EnvelopeHeader {
    fmt: String,
    kind: String,
    #[serde(rename = "updatedAt")]
    updated_at: Option<String>,
    #[serde(default)]
    data: Value,
}

fn parse_header(text: &str) -> Option<EnvelopeHeader> {
    serde_json::from_str(text).ok()
}

/// Fields extracted from one dataset file.
#[derive(Default)]
struct Extracted {
    envelope_kind: Option<String>,
    span: CatalogSpan,
    source: Option<String>,
    fetched_at: Option<String>,
}

fn bad_entry(path: &str, reason: &str) -> CatalogError {
    CatalogError::BadEntry {
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

fn entry_for(root: &Path, spec: &DatasetSpec, path: &Path) -> Result<CatalogEntry, CatalogError> {
    let rel = relative_path(root, path);
    let name = path
        .file_stem()
        .map_or_else(|| rel.clone(), |stem| stem.to_string_lossy().into_owned());
    // Large tapes load through the mmap + THP-advice loader (HP standard);
    // bytes and UTF-8 view are identical to the previous `fs::read` result.
    let loaded = crate::load::load_text(path).map_err(|error| CatalogError::Io {
        path: rel.clone(),
        error: error.to_string(),
    })?;
    let bytes = loaded.as_bytes();
    let sha256 = sha256_hex(bytes);
    let text = loaded.as_str();
    let header = text.and_then(parse_header);

    let extracted = match spec.kind {
        DatasetKind::Tape | DatasetKind::Hl => {
            let (Some(text), Some(header)) = (text, header.as_ref()) else {
                return Err(CatalogError::Unrecognized {
                    path: rel,
                    kind: String::from("<not-an-estate-envelope>"),
                });
            };
            if header.fmt != "estate.data" || header.kind != TAPE_ENVELOPE_KIND {
                return Err(CatalogError::Unrecognized {
                    path: rel,
                    kind: header.kind.clone(),
                });
            }
            tape_dataset(text, header, &rel)?
        }
        DatasetKind::Registry => {
            let (Some(text), Some(header)) = (text, header.as_ref()) else {
                return Err(CatalogError::Unrecognized {
                    path: rel,
                    kind: String::from("<not-an-estate-envelope>"),
                });
            };
            if header.fmt != "estate.data" {
                return Err(CatalogError::Unrecognized {
                    path: rel,
                    kind: header.kind.clone(),
                });
            }
            registry_dataset(header, text, &rel)?
        }
        DatasetKind::Fixtures => match (text, header.as_ref()) {
            (Some(text), Some(header)) if header.fmt == "estate.data" => {
                match header.kind.as_str() {
                    TAPE_ENVELOPE_KIND => tape_dataset(text, header, &rel)?,
                    REGISTRY_KIND | FACTORS_ENVELOPE_KIND | RATES_ENVELOPE_KIND => {
                        registry_dataset(header, text, &rel)?
                    }
                    _ => Extracted {
                        envelope_kind: Some(header.kind.clone()),
                        ..Extracted::default()
                    },
                }
            }
            _ => Extracted::default(),
        },
    };

    Ok(CatalogEntry {
        name,
        kind: spec.kind,
        envelope_kind: extracted.envelope_kind,
        path: rel,
        span: extracted.span,
        provenance: CatalogProvenance {
            source: extracted.source,
            fetched_at: extracted.fetched_at,
            sha256,
        },
    })
}

fn tape_dataset(text: &str, header: &EnvelopeHeader, rel: &str) -> Result<Extracted, CatalogError> {
    let tape = from_envelope_str(text).map_err(|error| bad_entry(rel, &error.to_string()))?;
    Ok(Extracted {
        envelope_kind: Some(header.kind.clone()),
        span: CatalogSpan {
            first_ts: Some(tape.start()),
            last_ts: Some(tape.end()),
            rows: tape.candles().len() as u64,
        },
        source: Some(tape.meta.source.clone()),
        fetched_at: header.updated_at.clone(),
    })
}

fn registry_dataset(
    header: &EnvelopeHeader,
    text: &str,
    rel: &str,
) -> Result<Extracted, CatalogError> {
    match header.kind.as_str() {
        REGISTRY_KIND => {
            let registry = registry_from_envelope_str(text)
                .map_err(|error| bad_entry(rel, &error.to_string()))?;
            let span = CatalogSpan {
                first_ts: registry.first_day().and_then(day_to_unix_ms),
                last_ts: registry.last_day().and_then(day_to_unix_ms),
                rows: registry.rows() as u64,
            };
            Ok(Extracted {
                envelope_kind: Some(header.kind.clone()),
                span,
                source: Some(registry.provenance.source_url.clone()),
                fetched_at: Some(registry.provenance.fetched_at.clone()),
            })
        }
        FACTORS_ENVELOPE_KIND => {
            let days = header
                .data
                .get("days")
                .and_then(Value::as_array)
                .ok_or_else(|| bad_entry(rel, "quant.factors.v1 without a days array"))?;
            let dates = days
                .iter()
                .filter_map(|day| day.get("date").and_then(Value::as_i64));
            let span = span_from_compact_dates(dates, days.len(), rel)?;
            Ok(Extracted {
                envelope_kind: Some(header.kind.clone()),
                span,
                source: None,
                fetched_at: header.updated_at.clone(),
            })
        }
        RATES_ENVELOPE_KIND => {
            let points = header
                .data
                .get("points")
                .and_then(Value::as_array)
                .ok_or_else(|| bad_entry(rel, "quant.rates.v1 without a points array"))?;
            let dates = points
                .iter()
                .filter_map(|point| point.get(0).and_then(Value::as_i64));
            let span = span_from_compact_dates(dates, points.len(), rel)?;
            Ok(Extracted {
                envelope_kind: Some(header.kind.clone()),
                span,
                source: None,
                fetched_at: header.updated_at.clone(),
            })
        }
        other => Err(CatalogError::Unrecognized {
            path: rel.to_string(),
            kind: other.to_string(),
        }),
    }
}

/// Span from `YYYYMMDD` integer date keys (min/max, order-independent).
fn span_from_compact_dates(
    dates: impl Iterator<Item = i64>,
    rows: usize,
    rel: &str,
) -> Result<CatalogSpan, CatalogError> {
    let mut first: Option<UnixMs> = None;
    let mut last: Option<UnixMs> = None;
    for date in dates {
        let text = format!("{date:08}");
        let day = parse_compact_date(&text)
            .ok_or_else(|| bad_entry(rel, &format!("bad date key {date}")))?;
        let ts = day_to_unix_ms(day)
            .ok_or_else(|| bad_entry(rel, &format!("date key {date} out of range")))?;
        first = Some(first.map_or(ts, |value| value.min(ts)));
        last = Some(last.map_or(ts, |value| value.max(ts)));
    }
    Ok(CatalogSpan {
        first_ts: first,
        last_ts: last,
        rows: rows as u64,
    })
}

// ---------------------------------------------------------------------
// Drift validation
// ---------------------------------------------------------------------

/// One mismatch between a stored catalog and the data root on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogDrift {
    /// The catalog lists a file that is gone.
    Missing { path: String },
    /// The disk holds a dataset the catalog does not list.
    Unexpected { path: String },
    /// The catalog lists one path twice.
    Duplicate { path: String },
    /// Catalog entries are not in canonical (sorted) order.
    Unsorted { path: String },
    /// The file bytes changed.
    HashMismatch {
        path: String,
        expected: String,
        found: String,
    },
    /// The recorded span no longer matches the file.
    SpanMismatch {
        path: String,
        expected: CatalogSpan,
        found: CatalogSpan,
    },
    /// The recorded category no longer matches the discovery convention.
    KindMismatch {
        path: String,
        expected: DatasetKind,
        found: DatasetKind,
    },
}

impl CatalogDrift {
    fn path(&self) -> &str {
        match self {
            Self::Missing { path }
            | Self::Unexpected { path }
            | Self::Duplicate { path }
            | Self::Unsorted { path }
            | Self::HashMismatch { path, .. }
            | Self::SpanMismatch { path, .. }
            | Self::KindMismatch { path, .. } => path,
        }
    }
}

impl fmt::Display for CatalogDrift {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { path } => write!(f, "missing from disk: {path}"),
            Self::Unexpected { path } => write!(f, "not in catalog: {path}"),
            Self::Duplicate { path } => write!(f, "duplicate catalog entry: {path}"),
            Self::Unsorted { path } => write!(f, "catalog entries not sorted at: {path}"),
            Self::HashMismatch {
                path,
                expected,
                found,
            } => write!(
                f,
                "sha256 mismatch: {path} (catalog {expected}, disk {found})"
            ),
            Self::SpanMismatch {
                path,
                expected,
                found,
            } => write!(
                f,
                "span mismatch: {path} (catalog {expected:?}, disk {found:?})"
            ),
            Self::KindMismatch {
                path,
                expected,
                found,
            } => write!(
                f,
                "kind mismatch: {path} (catalog {}, disk {})",
                expected.as_str(),
                found.as_str()
            ),
        }
    }
}

/// Compare a stored catalog against the data root on disk.
///
/// Returns the drift list in path order; an empty list means every catalog
/// entry matches a file (hash, span, kind) and every dataset file is
/// catalogued. Use it as a gate: exit nonzero when the list is non-empty.
///
/// # Errors
/// Same as [`build_catalog`]: an unreadable or unrecognized dataset file
/// is itself a failure, not drift.
pub fn validate_catalog(root: &Path, catalog: &Catalog) -> Result<Vec<CatalogDrift>, CatalogError> {
    let found = build_catalog(root)?;
    let mut drift: Vec<CatalogDrift> = Vec::new();

    let mut expected: BTreeMap<&str, &CatalogEntry> = BTreeMap::new();
    let mut last: Option<&str> = None;
    for entry in &catalog.entries {
        if let Some(prev) = last {
            match entry.path.as_str().cmp(prev) {
                Ordering::Equal => {
                    drift.push(CatalogDrift::Duplicate {
                        path: entry.path.clone(),
                    });
                    continue;
                }
                Ordering::Less => drift.push(CatalogDrift::Unsorted {
                    path: entry.path.clone(),
                }),
                Ordering::Greater => {}
            }
        }
        last = Some(&entry.path);
        expected.insert(&entry.path, entry);
    }

    let found_map: BTreeMap<&str, &CatalogEntry> = found
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let mut paths: BTreeSet<&str> = BTreeSet::new();
    paths.extend(expected.keys().copied());
    paths.extend(found_map.keys().copied());

    for path in paths {
        match (expected.get(path), found_map.get(path)) {
            (Some(want), Some(have)) => {
                if want.provenance.sha256 != have.provenance.sha256 {
                    drift.push(CatalogDrift::HashMismatch {
                        path: path.to_string(),
                        expected: want.provenance.sha256.clone(),
                        found: have.provenance.sha256.clone(),
                    });
                }
                if want.span != have.span {
                    drift.push(CatalogDrift::SpanMismatch {
                        path: path.to_string(),
                        expected: want.span,
                        found: have.span,
                    });
                }
                if want.kind != have.kind {
                    drift.push(CatalogDrift::KindMismatch {
                        path: path.to_string(),
                        expected: want.kind,
                        found: have.kind,
                    });
                }
            }
            (Some(_), None) => drift.push(CatalogDrift::Missing {
                path: path.to_string(),
            }),
            (None, Some(_)) => drift.push(CatalogDrift::Unexpected {
                path: path.to_string(),
            }),
            (None, None) => {}
        }
    }

    drift.sort_by(|a, b| a.path().cmp(b.path()));
    Ok(drift)
}

// ---------------------------------------------------------------------
// estate.data envelope codec (`kind: quant.catalog.v1`)
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Envelope {
    fmt: String,
    ver: u32,
    kind: String,
    #[serde(rename = "updatedAt")]
    updated_at: String,
    data: Catalog,
}

fn envelope(catalog: &Catalog, now_iso: &str) -> Envelope {
    Envelope {
        fmt: String::from("estate.data"),
        ver: 1,
        kind: CATALOG_KIND.to_string(),
        updated_at: now_iso.to_string(),
        data: catalog.clone(),
    }
}

/// Serialize the catalog into the estate.data envelope
/// (`fmt = "estate.data"`, `ver = 1`, `kind = "quant.catalog.v1"`).
///
/// # Errors
/// Propagates [`serde_json::Error`] on serialization failure.
pub fn catalog_to_envelope_string(
    catalog: &Catalog,
    now_iso: &str,
) -> Result<String, serde_json::Error> {
    serde_json::to_string(&envelope(catalog, now_iso))
}

/// Pretty-printed form of [`catalog_to_envelope_string`] (diff-friendly
/// committed artifact; same deterministic field order).
///
/// # Errors
/// Propagates [`serde_json::Error`] on serialization failure.
pub fn catalog_to_envelope_string_pretty(
    catalog: &Catalog,
    now_iso: &str,
) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&envelope(catalog, now_iso))
}

/// Parse and validate one catalog envelope.
///
/// # Errors
/// [`CatalogError::BadEnvelope`] on malformed JSON;
/// [`CatalogError::UnsupportedVersion`] when the estate.data `ver` is
/// newer than this crate knows; [`CatalogError::WrongKind`] when `kind` is
/// not `quant.catalog.v1`.
pub fn catalog_from_envelope_str(s: &str) -> Result<Catalog, CatalogError> {
    let envelope: Envelope = serde_json::from_str(s).map_err(|_| CatalogError::BadEnvelope)?;
    if envelope.fmt != "estate.data" {
        return Err(CatalogError::BadEnvelope);
    }
    if envelope.ver != 1 {
        return Err(CatalogError::UnsupportedVersion {
            version: envelope.ver,
        });
    }
    if envelope.kind != CATALOG_KIND {
        return Err(CatalogError::WrongKind {
            kind: envelope.kind,
        });
    }
    Ok(envelope.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rfc3339_utc() {
        assert_eq!(format_unix_ms(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_ms(1_704_153_600_000), "2024-01-02T00:00:00Z");
        assert_eq!(format_unix_ms(1_704_157_200_000), "2024-01-02T01:00:00Z");
    }

    #[test]
    fn compact_dates_span_min_max() {
        let span = span_from_compact_dates([20240103, 20240102, 20240104].into_iter(), 3, "x")
            .expect("span");
        assert_eq!(span.first_ts, Some(1_704_153_600_000));
        assert_eq!(span.last_ts, Some(1_704_326_400_000));
        assert_eq!(span.rows, 3);
    }
}
