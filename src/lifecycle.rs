//! Data lifecycle (quant roadmap D-06): storage classes, retention
//! policy, and checksum/orphan checks for a data root.
//!
//! # What this module owns
//!
//! - [`classify_path`] - one [`StorageClass`] per file under a data root
//!   (`/fast` itself, or `/fast/quant-data` on its own).
//! - [`RETENTION_POLICIES`] - per-class retention, the regenerable flag,
//!   and the justification. Regenerable data may be pruned on its
//!   deadline; captures and foreign datasets are keep-forever.
//! - [`report`] - a deterministic per-directory size/age/class table
//!   (the operator view).
//! - [`check`] - the gate. Re-discovers the data root and compares it
//!   with a stored `quant.catalog.v1` catalog (hash, span, kind, missing,
//!   unexpected, duplicate, unsorted), and verifies the root
//!   `quant.data-manifest.v1` checksum ledger when one is supplied.
//!
//! Nothing here deletes anything: retention is a policy the report
//! flags, and the check is the enforceable drift gate.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::catalog::{
    format_unix_ms, relative_path, validate_catalog, Catalog, CatalogDrift, CatalogError,
};

/// estate.data kind of the root checksum manifest.
pub const MANIFEST_KIND: &str = "quant.data-manifest.v1";

/// Seconds in one civil day.
const DAY_SECS: u64 = units::time::SECS_PER_DAY;

// ---------------------------------------------------------------------
// Storage classes
// ---------------------------------------------------------------------

/// Storage class of one file under a data root.
///
/// The class decides retention: regenerable classes carry a deadline,
/// everything that cannot be recreated is keep-forever or manual review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StorageClass {
    /// Daily ETF tape (`quant-data/tapes/`), regenerable from source.
    QuantTape,
    /// Factor and rate registry envelope (`quant-data/factors/`).
    QuantRegistry,
    /// Raw publisher payloads (ZIP/CSV) kept for reproducibility.
    QuantRaw,
    /// Derived meta envelopes (`catalog.json`, `MANIFEST.json`).
    QuantMeta,
    /// Test fixture committed with the repo.
    Fixture,
    /// Dataset owned by another package (lichess shards, D-05).
    Foreign,
    /// Recorded market capture (`trade-tester-data`, archives).
    Capture,
    /// Research corpora and generated runs (`/fast/data`).
    Research,
    /// Cargo/sccache build output.
    BuildCache,
    /// Scratch space (`/fast/tmp`).
    Scratch,
    /// Upstream mirrors and vendored sources.
    Mirror,
    /// Re-downloadable model weights (`ollama`).
    ModelCache,
    /// Runtime state: docker data-root, git worktrees, tools.
    Runtime,
    /// Logs and run markers.
    Log,
    /// Unrecognized: manual review before any deletion.
    Unknown,
}

impl StorageClass {
    /// The lowercase tag used in reports.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::QuantTape => "quant-tape",
            Self::QuantRegistry => "quant-registry",
            Self::QuantRaw => "quant-raw",
            Self::QuantMeta => "quant-meta",
            Self::Fixture => "fixture",
            Self::Foreign => "foreign",
            Self::Capture => "capture",
            Self::Research => "research",
            Self::BuildCache => "build-cache",
            Self::Scratch => "scratch",
            Self::Mirror => "mirror",
            Self::ModelCache => "model-cache",
            Self::Runtime => "runtime",
            Self::Log => "log",
            Self::Unknown => "unknown",
        }
    }
}

/// Every class, in display order (the policy-table completeness test).
#[cfg(test)]
const ALL_CLASSES: [StorageClass; 15] = [
    StorageClass::QuantTape,
    StorageClass::QuantRegistry,
    StorageClass::QuantRaw,
    StorageClass::QuantMeta,
    StorageClass::Fixture,
    StorageClass::Foreign,
    StorageClass::Capture,
    StorageClass::Research,
    StorageClass::BuildCache,
    StorageClass::Scratch,
    StorageClass::Mirror,
    StorageClass::ModelCache,
    StorageClass::Runtime,
    StorageClass::Log,
    StorageClass::Unknown,
];

/// Classify one file path, relative to the data root and `/`-separated.
///
/// Accepts both the volume root (`quant-data/tapes/...`, `trade-tester-data/...`)
/// and a quant data root on its own (`tapes/...`, `catalog.json`).
/// Classification never follows a path outside its first components: a
/// directory named `tapes` deep inside a build cache stays a build cache.
#[must_use]
pub fn classify_path(rel: &str) -> StorageClass {
    let comps: Vec<&str> = rel
        .split('/')
        .filter(|component| !component.is_empty() && *component != ".")
        .collect();
    let Some(&first) = comps.first() else {
        return StorageClass::Unknown;
    };
    if first == "quant-data" {
        return classify_quant(&comps[1..]);
    }
    if is_quant_root_entry(first) {
        return classify_quant(&comps);
    }
    classify_volume(first, &comps)
}

/// First components that only occur at a quant data root.
fn is_quant_root_entry(first: &str) -> bool {
    matches!(
        first,
        "tapes"
            | "tapes-hl"
            | "factors"
            | "fixtures"
            | "lichess"
            | "catalog.json"
            | "MANIFEST.json"
    )
}

fn classify_quant(comps: &[&str]) -> StorageClass {
    let Some(&first) = comps.first() else {
        return StorageClass::Unknown;
    };
    match first {
        "tapes" | "tapes-hl" => StorageClass::QuantTape,
        "factors" => StorageClass::QuantRegistry,
        "fixtures" => StorageClass::Fixture,
        "lichess" => StorageClass::Foreign,
        "catalog.json" | "MANIFEST.json" => StorageClass::QuantMeta,
        _ => {
            if comps.len() == 1 && (first.ends_with(".zip") || first.ends_with(".csv")) {
                StorageClass::QuantRaw
            } else {
                StorageClass::Unknown
            }
        }
    }
}

fn classify_volume(first: &str, comps: &[&str]) -> StorageClass {
    if comps.len() == 1 && (first.ends_with(".log") || first.ends_with(".ok")) {
        return StorageClass::Log;
    }
    // Publisher payloads (ZIP/CSV) sit at the root of a quant data root, so
    // they classify the same whether the root is the volume or `quant-data`.
    if comps.len() == 1 && (first.ends_with(".zip") || first.ends_with(".csv")) {
        return StorageClass::QuantRaw;
    }
    if first.starts_with("cargo-target") || first == "sccache" {
        StorageClass::BuildCache
    } else if first == "tmp" {
        StorageClass::Scratch
    } else if first == "trade-tester-data" || first == "trade-tester-archive" {
        StorageClass::Capture
    } else if first == "ollama" {
        StorageClass::ModelCache
    } else if first.ends_with("-mirror") || first.starts_with("mirrors") || first == "vendor" {
        StorageClass::Mirror
    } else if matches!(first, "docker" | "worktrees" | "bin" | "tools") {
        StorageClass::Runtime
    } else if first == "data" {
        StorageClass::Research
    } else {
        StorageClass::Unknown
    }
}

// ---------------------------------------------------------------------
// Retention policy
// ---------------------------------------------------------------------

/// Retention rule of one storage class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// Class this rule applies to.
    pub class: StorageClass,
    /// Whether the data can be rebuilt or re-fetched.
    pub regenerable: bool,
    /// Idle deadline in days; `None` means keep forever or manual review.
    pub keep_days: Option<u64>,
    /// Why the rule is what it is.
    pub justification: &'static str,
}

/// The retention policy table, one entry per [`StorageClass`].
pub const RETENTION_POLICIES: &[RetentionPolicy] = &[
    RetentionPolicy {
        class: StorageClass::QuantTape,
        regenerable: true,
        keep_days: Some(30),
        justification:
            "Rebuilt from source by the ingest scripts; superseded snapshots are cheap to drop.",
    },
    RetentionPolicy {
        class: StorageClass::QuantRegistry,
        regenerable: true,
        keep_days: Some(30),
        justification: "Refetchable publisher payloads; regenerate with registry_tool.",
    },
    RetentionPolicy {
        class: StorageClass::QuantRaw,
        regenerable: true,
        keep_days: Some(90),
        justification:
            "Publisher ZIP/CSV can be refetched; kept long enough to reproduce a registry rebuild.",
    },
    RetentionPolicy {
        class: StorageClass::QuantMeta,
        regenerable: true,
        keep_days: Some(30),
        justification:
            "Derived by catalog_tool and quant-data-checksum.py from the datasets themselves.",
    },
    RetentionPolicy {
        class: StorageClass::Fixture,
        regenerable: true,
        keep_days: None,
        justification: "Tiny committed test assets, not runtime data; they live with the repo.",
    },
    RetentionPolicy {
        class: StorageClass::Foreign,
        regenerable: false,
        keep_days: None,
        justification:
            "Owned by another package (lichess shards, D-05); this tool never prunes it.",
    },
    RetentionPolicy {
        class: StorageClass::Capture,
        regenerable: false,
        keep_days: None,
        justification: "Recorded market captures cannot be recreated; keep forever.",
    },
    RetentionPolicy {
        class: StorageClass::Research,
        regenerable: false,
        keep_days: None,
        justification:
            "Training runs and downloaded corpora are expensive or irreproducible; manual review.",
    },
    RetentionPolicy {
        class: StorageClass::BuildCache,
        regenerable: true,
        keep_days: Some(14),
        justification: "Cargo and sccache rebuild from source; prune after two idle weeks.",
    },
    RetentionPolicy {
        class: StorageClass::Scratch,
        regenerable: true,
        keep_days: Some(1),
        justification: "Temporary by definition; the janitor already reaps idle scratch dirs.",
    },
    RetentionPolicy {
        class: StorageClass::Mirror,
        regenerable: true,
        keep_days: Some(30),
        justification: "Re-syncable from upstream; drop a mirror that has been idle a month.",
    },
    RetentionPolicy {
        class: StorageClass::ModelCache,
        regenerable: true,
        keep_days: Some(90),
        justification: "Model weights can be downloaded again; keep while a model is in use.",
    },
    RetentionPolicy {
        class: StorageClass::Runtime,
        regenerable: false,
        keep_days: None,
        justification: "Docker state, git worktrees (may hold uncommitted work), and tools.",
    },
    RetentionPolicy {
        class: StorageClass::Log,
        regenerable: true,
        keep_days: Some(30),
        justification: "Rotate; a month of logs is enough for an incident trail.",
    },
    RetentionPolicy {
        class: StorageClass::Unknown,
        regenerable: false,
        keep_days: None,
        justification: "Unclassified: manual review before any deletion.",
    },
];

/// Retention rule for one class.
#[must_use]
pub fn retention_policy(class: StorageClass) -> &'static RetentionPolicy {
    RETENTION_POLICIES
        .iter()
        .find(|policy| policy.class == class)
        .expect("every StorageClass has one policy row")
}

// ---------------------------------------------------------------------
// Volume report
// ---------------------------------------------------------------------

/// Options for [`report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportOptions {
    /// Path components of each file's directory used as the aggregation
    /// unit. `1` groups by top-level entry; `2` splits
    /// `quant-data/tapes` from `quant-data/lichess`.
    pub depth: usize,
    /// Reference time for the idle columns, unix seconds.
    pub as_of_unix: u64,
}

impl ReportOptions {
    /// Options with a non-zero depth.
    #[must_use]
    pub fn new(depth: usize, as_of_unix: u64) -> Self {
        Self {
            depth: depth.max(1),
            as_of_unix,
        }
    }
}

/// Size and age of one aggregation unit (directory, class) pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirUsage {
    /// Aggregation unit, relative to the data root (`.` for root files).
    pub path: String,
    /// Storage class of the files in the unit.
    pub class: StorageClass,
    /// Regular files counted.
    pub files: u64,
    /// Total bytes of those files.
    pub bytes: u64,
    /// Oldest modification time, unix seconds.
    pub oldest_unix: u64,
    /// Newest modification time, unix seconds.
    pub newest_unix: u64,
}

impl DirUsage {
    /// Days since the newest write in the unit.
    #[must_use]
    pub fn idle_days(&self, as_of_unix: u64) -> u64 {
        as_of_unix.saturating_sub(self.newest_unix) / DAY_SECS
    }

    /// True when the unit is idle past its class deadline.
    #[must_use]
    pub fn overdue(&self, as_of_unix: u64) -> bool {
        retention_policy(self.class)
            .keep_days
            .is_some_and(|keep| self.idle_days(as_of_unix) > keep)
    }
}

/// One rendered report row: class, unit, files, size, newest, idle,
/// retention, status.
type Row = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    &'static str,
);

/// Whole-volume lifecycle report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleReport {
    /// Data root the report walked.
    pub root: String,
    /// Reference time used for the idle columns.
    pub as_of_unix: u64,
    /// Aggregation units, sorted by path then class.
    pub dirs: Vec<DirUsage>,
    /// Regular files counted.
    pub files: u64,
    /// Total bytes counted.
    pub bytes: u64,
    /// Directories skipped because they could not be read (permission
    /// denied, I/O error). The count keeps the walk honest instead of
    /// aborting the whole report on one root-only subtree.
    pub unreadable: u64,
}

impl LifecycleReport {
    /// Units past their class retention deadline.
    pub fn overdue(&self) -> impl Iterator<Item = &DirUsage> + '_ {
        self.dirs
            .iter()
            .filter(|unit| unit.overdue(self.as_of_unix))
    }

    /// Render the deterministic text table.
    #[must_use]
    pub fn render(&self) -> String {
        let as_of_ms = i64::try_from(self.as_of_unix.saturating_mul(1_000)).unwrap_or(i64::MAX);
        let mut out = format!(
            "DATA LIFECYCLE  root={}  as_of={}\n",
            self.root,
            format_unix_ms(as_of_ms)
        );
        let header = (
            "CLASS",
            "UNIT",
            "FILES",
            "SIZE",
            "NEWEST",
            "IDLE",
            "RETENTION",
            "STATUS",
        );
        let rows: Vec<Row> = self
            .dirs
            .iter()
            .map(|unit| {
                let policy = retention_policy(unit.class);
                let retention = match policy.keep_days {
                    Some(days) => format!("{days}d idle"),
                    None if policy.regenerable => String::from("keep"),
                    None => String::from("manual"),
                };
                let newest_ms =
                    i64::try_from(unit.newest_unix.saturating_mul(1_000)).unwrap_or(i64::MAX);
                (
                    unit.class.as_str().to_string(),
                    unit.path.clone(),
                    unit.files.to_string(),
                    human_bytes(unit.bytes),
                    format_unix_ms(newest_ms),
                    format!("{}d", unit.idle_days(self.as_of_unix)),
                    retention,
                    if unit.overdue(self.as_of_unix) {
                        "OVERDUE"
                    } else {
                        "ok"
                    },
                )
            })
            .collect();
        let widths = (
            rows.iter()
                .map(|row| row.0.len())
                .max()
                .unwrap_or(0)
                .max(header.0.len()),
            rows.iter()
                .map(|row| row.1.len())
                .max()
                .unwrap_or(0)
                .max(header.1.len()),
            rows.iter()
                .map(|row| row.2.len())
                .max()
                .unwrap_or(0)
                .max(header.2.len()),
            rows.iter()
                .map(|row| row.3.len())
                .max()
                .unwrap_or(0)
                .max(header.3.len()),
            rows.iter()
                .map(|row| row.4.len())
                .max()
                .unwrap_or(0)
                .max(header.4.len()),
            rows.iter()
                .map(|row| row.5.len())
                .max()
                .unwrap_or(0)
                .max(header.5.len()),
            rows.iter()
                .map(|row| row.6.len())
                .max()
                .unwrap_or(0)
                .max(header.6.len()),
        );
        let line = |r: (&str, &str, &str, &str, &str, &str, &str, &str)| {
            format!(
                "{:<w0$}  {:<w1$}  {:>w2$}  {:>w3$}  {:<w4$}  {:>w5$}  {:<w6$}  {}\n",
                r.0,
                r.1,
                r.2,
                r.3,
                r.4,
                r.5,
                r.6,
                r.7,
                w0 = widths.0,
                w1 = widths.1,
                w2 = widths.2,
                w3 = widths.3,
                w4 = widths.4,
                w5 = widths.5,
                w6 = widths.6,
            )
        };
        out.push_str(&line(header));
        for row in &rows {
            out.push_str(&line((
                &row.0, &row.1, &row.2, &row.3, &row.4, &row.5, &row.6, row.7,
            )));
        }
        out.push_str(&format!(
            "TOTAL {} files, {} across {} unit(s); {} overdue",
            self.files,
            human_bytes(self.bytes),
            self.dirs.len(),
            self.overdue().count()
        ));
        if self.unreadable > 0 {
            out.push_str(&format!("; {} unreadable dir(s)", self.unreadable));
        }
        out.push('\n');
        out
    }
}

/// Walk `root` and aggregate per (directory unit, storage class).
///
/// Symlinks are not followed; only regular files are counted.
///
/// # Errors
/// Propagates I/O errors from unreadable directories or entries.
pub fn report(root: &Path, options: ReportOptions) -> io::Result<LifecycleReport> {
    let mut units: BTreeMap<(String, StorageClass), DirUsage> = BTreeMap::new();
    let mut files = 0_u64;
    let mut bytes = 0_u64;
    let mut unreadable = 0_u64;
    // Hardlinked files (build caches are full of them) occupy one inode:
    // count each inode once, like `du`, or the report overstates usage.
    let mut seen: std::collections::BTreeSet<(u64, u64)> = std::collections::BTreeSet::new();
    walk(
        root,
        root,
        options.depth,
        &mut units,
        &mut files,
        &mut bytes,
        &mut unreadable,
        &mut seen,
    )?;
    let mut dirs: Vec<DirUsage> = units.into_values().collect();
    dirs.sort_by(|a, b| a.path.cmp(&b.path).then(a.class.cmp(&b.class)));
    Ok(LifecycleReport {
        root: root.display().to_string(),
        as_of_unix: options.as_of_unix,
        dirs,
        files,
        bytes,
        unreadable,
    })
}

#[allow(clippy::too_many_arguments)]
fn walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    units: &mut BTreeMap<(String, StorageClass), DirUsage>,
    files: &mut u64,
    bytes: &mut u64,
    unreadable: &mut u64,
    seen: &mut std::collections::BTreeSet<(u64, u64)>,
) -> io::Result<()> {
    // Sorted entries keep the first-seen owner of a shared inode stable.
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            // One unreadable subtree (root-owned docker state, for example)
            // is counted and skipped, never fatal to the whole report.
            if walk(root, &path, depth, units, files, bytes, unreadable, seen).is_err() {
                *unreadable += 1;
            }
        } else if file_type.is_file() {
            let metadata = entry.metadata()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                if !seen.insert((metadata.dev(), metadata.ino())) {
                    continue;
                }
            }
            #[cfg(not(unix))]
            let _ = &seen;
            let rel = relative_path(root, &path);
            let class = classify_path(&rel);
            let unit = unit_path(&rel, depth);
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_secs());
            let usage = units.entry((unit.clone(), class)).or_insert(DirUsage {
                path: unit,
                class,
                files: 0,
                bytes: 0,
                oldest_unix: mtime,
                newest_unix: mtime,
            });
            usage.files += 1;
            usage.bytes += metadata.len();
            usage.oldest_unix = usage.oldest_unix.min(mtime);
            usage.newest_unix = usage.newest_unix.max(mtime);
            *files += 1;
            *bytes += metadata.len();
        }
    }
    Ok(())
}

/// Aggregation unit of one relative file path: its parent directory
/// truncated to `depth` components (`.` for root files).
fn unit_path(rel: &str, depth: usize) -> String {
    let mut comps: Vec<&str> = rel.split('/').collect();
    comps.pop();
    comps.truncate(depth);
    if comps.is_empty() {
        String::from(".")
    } else {
        comps.join("/")
    }
}

/// Render a byte count with a binary unit and one decimal (integer math).
#[must_use]
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut unit = 0;
    let mut scale = 1_u64;
    while bytes / scale >= 1024 && unit + 1 < UNITS.len() {
        scale *= 1024;
        unit += 1;
    }
    if unit == 0 {
        return format!("{bytes} B");
    }
    let whole = bytes / scale;
    let tenth = (bytes % scale) * 10 / scale;
    format!("{whole}.{tenth} {}", UNITS[unit])
}

// ---------------------------------------------------------------------
// Checksum manifest (`quant.data-manifest.v1`)
// ---------------------------------------------------------------------

/// One hashed file in the root manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// SHA-256 of the file bytes, lowercase hex.
    pub sha256: String,
    /// File size in bytes at manifest time.
    pub size: u64,
}

/// Payload of the `quant.data-manifest.v1` envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Data root the manifest describes (provenance text).
    pub root: String,
    /// Relative path -> checksum and size.
    pub files: BTreeMap<String, ManifestEntry>,
}

/// Errors from manifest decoding and lifecycle checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleError {
    /// The text is not an estate.data envelope.
    BadEnvelope,
    /// The envelope carries another estate.data kind.
    WrongKind { kind: String },
    /// The estate.data envelope version is newer than this crate knows.
    UnsupportedVersion { version: u32 },
    /// Catalog discovery or validation failed.
    Catalog(CatalogError),
}

impl From<CatalogError> for LifecycleError {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadEnvelope => write!(f, "malformed estate.data envelope"),
            Self::WrongKind { kind } => write!(f, "wrong estate.data kind: {kind}"),
            Self::UnsupportedVersion { version } => {
                write!(f, "unsupported estate.data version {version}")
            }
            Self::Catalog(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for LifecycleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Catalog(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct ManifestEnvelope {
    fmt: String,
    ver: u32,
    kind: String,
    data: Manifest,
}

/// Parse and validate one `quant.data-manifest.v1` envelope.
///
/// # Errors
/// [`LifecycleError::BadEnvelope`] on malformed JSON;
/// [`LifecycleError::UnsupportedVersion`] when `ver` is newer than this
/// crate knows; [`LifecycleError::WrongKind`] for another kind.
pub fn manifest_from_envelope_str(s: &str) -> Result<Manifest, LifecycleError> {
    let envelope: ManifestEnvelope =
        serde_json::from_str(s).map_err(|_| LifecycleError::BadEnvelope)?;
    if envelope.fmt != "estate.data" {
        return Err(LifecycleError::BadEnvelope);
    }
    if envelope.ver != 1 {
        return Err(LifecycleError::UnsupportedVersion {
            version: envelope.ver,
        });
    }
    if envelope.kind != MANIFEST_KIND {
        return Err(LifecycleError::WrongKind {
            kind: envelope.kind,
        });
    }
    Ok(envelope.data)
}

/// One mismatch between a manifest and the files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestDrift {
    /// The manifest lists a file that is gone.
    Missing { path: String },
    /// The file exists but cannot be read.
    Unreadable { path: String, error: String },
    /// The file size changed (truncated or extended).
    SizeMismatch {
        path: String,
        expected: u64,
        found: u64,
    },
    /// The file bytes changed.
    HashMismatch {
        path: String,
        expected: String,
        found: String,
    },
}

impl ManifestDrift {
    /// Path the drift concerns.
    #[must_use]
    pub fn path(&self) -> &str {
        match self {
            Self::Missing { path }
            | Self::Unreadable { path, .. }
            | Self::SizeMismatch { path, .. }
            | Self::HashMismatch { path, .. } => path,
        }
    }
}

impl fmt::Display for ManifestDrift {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { path } => write!(f, "missing from disk: {path}"),
            Self::Unreadable { path, error } => write!(f, "unreadable: {path}: {error}"),
            Self::SizeMismatch {
                path,
                expected,
                found,
            } => write!(
                f,
                "size mismatch: {path} (manifest {expected}, disk {found})"
            ),
            Self::HashMismatch {
                path,
                expected,
                found,
            } => write!(
                f,
                "sha256 mismatch: {path} (manifest {expected}, disk {found})"
            ),
        }
    }
}

/// Result of one [`check`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    /// Data root checked.
    pub root: String,
    /// Catalog entries verified against disk.
    pub catalog_entries: u64,
    /// Manifest entries verified against disk (0 without a manifest).
    pub manifest_entries: u64,
    /// Catalog drift: hash, span, kind, missing, unexpected, duplicate, unsorted.
    pub catalog_drift: Vec<CatalogDrift>,
    /// Manifest drift: missing, unreadable, size, hash.
    pub manifest_drift: Vec<ManifestDrift>,
}

impl CheckReport {
    /// True when the catalog and the manifest both match the disk.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.catalog_drift.is_empty() && self.manifest_drift.is_empty()
    }

    /// Dataset files on disk that the catalog does not list (orphans).
    pub fn orphans(&self) -> impl Iterator<Item = &str> + '_ {
        self.catalog_drift.iter().filter_map(|drift| match drift {
            CatalogDrift::Unexpected { path } => Some(path.as_str()),
            _ => None,
        })
    }

    /// Catalog entries whose bytes no longer match the recorded hash.
    #[must_use]
    pub fn catalog_hash_mismatches(&self) -> usize {
        self.catalog_drift
            .iter()
            .filter(|drift| matches!(drift, CatalogDrift::HashMismatch { .. }))
            .count()
    }

    /// Render one line per drift plus a summary header.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = format!(
            "DATA CHECK  root={}  catalog={} entries  manifest={} entries\n",
            self.root, self.catalog_entries, self.manifest_entries
        );
        for drift in &self.catalog_drift {
            let label = match drift {
                CatalogDrift::Unexpected { .. } => "ORPHAN",
                _ => "DRIFT",
            };
            out.push_str(&format!("{label} {drift}\n"));
        }
        for drift in &self.manifest_drift {
            out.push_str(&format!("MANIFEST {drift}\n"));
        }
        out
    }
}

/// Validate a data root against a stored catalog and an optional
/// checksum manifest.
///
/// The catalog comparison re-discovers the typed dataset directories and
/// reports hash, span, kind, missing, unexpected (orphan), duplicate, and
/// unsorted drift. The manifest comparison re-hashes every listed file
/// and reports missing, unreadable, size, and hash drift.
///
/// # Errors
/// [`LifecycleError::Catalog`] when discovery itself fails (unreadable or
/// unrecognized dataset file), which is a hard failure, not drift.
pub fn check(
    root: &Path,
    catalog: &Catalog,
    manifest: Option<&Manifest>,
) -> Result<CheckReport, LifecycleError> {
    let catalog_drift = validate_catalog(root, catalog)?;
    let mut manifest_drift: Vec<ManifestDrift> = Vec::new();
    let mut manifest_entries = 0_u64;
    if let Some(manifest) = manifest {
        manifest_entries = u64::try_from(manifest.files.len()).unwrap_or(u64::MAX);
        for (rel, want) in &manifest.files {
            let path = root.join(rel);
            match fs::metadata(&path) {
                Err(_) => manifest_drift.push(ManifestDrift::Missing { path: rel.clone() }),
                Ok(metadata) if !metadata.is_file() => {
                    manifest_drift.push(ManifestDrift::Missing { path: rel.clone() });
                }
                Ok(_) => match sha256_file(&path) {
                    Err(error) => manifest_drift.push(ManifestDrift::Unreadable {
                        path: rel.clone(),
                        error: error.to_string(),
                    }),
                    Ok((found, size)) => {
                        if size != want.size {
                            manifest_drift.push(ManifestDrift::SizeMismatch {
                                path: rel.clone(),
                                expected: want.size,
                                found: size,
                            });
                        }
                        if found != want.sha256 {
                            manifest_drift.push(ManifestDrift::HashMismatch {
                                path: rel.clone(),
                                expected: want.sha256.clone(),
                                found,
                            });
                        }
                    }
                },
            }
        }
    }
    Ok(CheckReport {
        root: root.display().to_string(),
        catalog_entries: u64::try_from(catalog.entries.len()).unwrap_or(u64::MAX),
        manifest_entries,
        catalog_drift,
        manifest_drift,
    })
}

/// Streaming SHA-256 and size of one file.
fn sha256_file(path: &Path) -> io::Result<(String, u64)> {
    use sha2::{Digest, Sha256};

    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut size = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += u64::try_from(read).unwrap_or(0);
    }
    Ok((format!("{:x}", hasher.finalize()), size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_class_has_one_policy() {
        for class in ALL_CLASSES {
            let policy = retention_policy(class);
            assert_eq!(policy.class, class);
            assert_eq!(
                RETENTION_POLICIES
                    .iter()
                    .filter(|other| other.class == class)
                    .count(),
                1
            );
        }
        assert_eq!(RETENTION_POLICIES.len(), ALL_CLASSES.len());
    }

    #[test]
    fn captures_are_keep_forever() {
        let capture = retention_policy(StorageClass::Capture);
        assert!(!capture.regenerable);
        assert_eq!(capture.keep_days, None);
        let tape = retention_policy(StorageClass::QuantTape);
        assert!(tape.regenerable);
        assert_eq!(tape.keep_days, Some(30));
    }

    #[test]
    fn human_bytes_is_integer_math() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(1024), "1.0 KiB");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(30 * 1024 * 1024 * 1024), "30.0 GiB");
        assert_eq!(human_bytes(2 * 1024 * 1024 * 1024 * 1024), "2.0 TiB");
    }

    #[test]
    fn unit_path_truncates_to_depth() {
        assert_eq!(unit_path("catalog.json", 1), ".");
        assert_eq!(unit_path("tapes/SPY-1d.json", 1), "tapes");
        assert_eq!(
            unit_path("quant-data/lichess/shards/a.zst", 2),
            "quant-data/lichess"
        );
        assert_eq!(
            unit_path("quant-data/lichess/shards/a.zst", 9),
            "quant-data/lichess/shards"
        );
    }

    #[test]
    fn manifest_rejects_wrong_kind() {
        let envelope = r#"{"fmt":"estate.data","ver":1,"kind":"quant.catalog.v1","updatedAt":"2026-12-10T00:00:00Z","data":{"root":"/x","files":{}}}"#;
        assert_eq!(
            manifest_from_envelope_str(envelope),
            Err(LifecycleError::WrongKind {
                kind: String::from("quant.catalog.v1")
            })
        );
    }
}
