//! Whole-file loader with THP advice (HUGEPAGES-STANDARD).
//!
//! Mapping class (HP-1): short-lived, read-only, whole-file mappings on the
//! parse/hash load path. Files of at least [`HUGEPAGE_MIN_BYTES`] (2 MiB,
//! one PMD huge page) are memory mapped instead of copied into an owned
//! buffer, and the mapping is advised `MADV_SEQUENTIAL` (the load is one
//! sequential scan) plus best-effort `MADV_HUGEPAGE` (HP-2/HP-3: `madvise`
//! mode, the host policy decides whether the advice takes).
//!
//! HP-8 measured on the reference host (THP `enabled=[always]`,
//! `shmem_enabled=[advise]`, PMD 2 MiB, 10 MiB synthetic tape):
//!
//! - `MADV_HUGEPAGE` attaches the `hg` VmFlag but does not take on
//!   file-backed mappings here: `KernelPageSize` stays 4 kB and
//!   `FilePmdMapped` stays 0 on both tmpfs and btrfs read-only mappings.
//!   Unlike the shm-rings 64 MiB anon/shmem segment (d3212b1, 481x fewer
//!   minor faults), file THP does not materialize for regular read-only
//!   file pages on this kernel. HP-9: the advice is kept best-effort so
//!   hosts where file THP does apply (tmpfs configs, future kernels)
//!   benefit, and `tests/thp.rs` records the delta instead of asserting it.
//! - What the loader does win deterministically: the 10 MiB anon copy from
//!   `fs::read` disappears (RSS comes from page cache) and `MADV_SEQUENTIAL`
//!   doubles the kernel readahead window for the one-pass parse. Minor
//!   fault counts are comparable, not lower: on a THP=always host the anon
//!   copy itself gets THP-amortized, so `tests/thp.rs` records both arms
//!   rather than asserting an mmap-fewer-faults invariant.
//!
//! HP-8 reading 3 addendum (2026-12-28, dTLB mpki via `examples/thp_tlb.rs`:
//! one arm per process under `perf stat -e dTLB-load-misses,
//! dTLB-store-misses,instructions`, core-pinned; host enabled=[always],
//! defrag=[defer+madvise], khugepaged running; 15.3 MiB fixture):
//!
//! - THP off vs on over the file mapping (control `MADV_NOHUGEPAGE` vs
//!   treatment `MADV_HUGEPAGE`+`MADV_SEQUENTIAL`): dTLB-load mpki 129.35
//!   vs 129.35 (789.1k misses / 6.10M instructions both arms), 65 vs 65
//!   first-touch faults, scan means 0.030 vs 0.027 ms. A wash, as expected
//!   while file THP does not take (`hg` attached, `KernelPageSize` 4 kB,
//!   `FilePmdMapped` 0 — af9a8c0's finding reproduced).
//! - Status quo (`fs::read_to_string` copy) vs the loader: 13.71M vs 6.10M
//!   instructions (2.25x), 3412 vs 65 first-touch faults, 15.7 MiB vs 32 kB
//!   anonymous RSS delta — the RSS/fault/instruction case for mmap holds.
//!   Honest negative (MS-11): under THP `always` the copy arm is itself
//!   huge-page-backed and its dTLB mpki is lower (50.08 vs 129.35), so on
//!   this host the loader trades TLB coverage for RSS and fault count.
//!   The mpki gap can only close where file THP takes; on this kernel it
//!   does not, for read-only regular-file mappings (HP-9 keeps the advice
//!   best-effort; hosts where it does take get the collapse for free).
//!
//! Advice failure is never fatal (HP-2): it bumps [`madvise_failures`] and
//! the load continues on 4 KiB pages. The loader never panics.

use std::fs;
use std::io;
use std::ops::Deref;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Files at or above this size are memory mapped (2 MiB = one PMD huge
/// page, the HP threshold for a region worth advising).
pub const HUGEPAGE_MIN_BYTES: u64 = 2 * units::bytes::MIB;

static MADVISE_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Times best-effort `madvise` failed since process start (HP-2 counter:
/// failures fall through to plain 4 KiB pages, never fail the load).
#[must_use]
pub fn madvise_failures() -> u64 {
    MADVISE_FAILURES.load(Ordering::Relaxed)
}

/// A whole file loaded for parsing: memory mapped (>= 2 MiB) or owned bytes.
#[derive(Debug)]
pub struct LoadedText {
    inner: Backing,
    hugepage_advised: bool,
}

#[derive(Debug)]
enum Backing {
    /// Mapped pages backed by the file's page cache.
    #[cfg(not(target_family = "wasm"))]
    Mapped(memmap2::Mmap),
    /// Whole file read into memory (small files, and all files on wasm).
    Owned(Vec<u8>),
}

impl Deref for LoadedText {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl LoadedText {
    /// Raw payload bytes (the SHA-256 input on the catalog path).
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.inner {
            #[cfg(not(target_family = "wasm"))]
            Backing::Mapped(mmap) => mmap.deref(),
            Backing::Owned(bytes) => bytes,
        }
    }

    /// UTF-8 view, `None` when the payload is not valid UTF-8 (the catalog
    /// treats that as an unrecognized envelope, matching its `fs::read`
    /// behavior before the loader existed).
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        core::str::from_utf8(self.as_bytes()).ok()
    }

    /// Whether `MADV_HUGEPAGE` was attached to the mapping (mmap path only;
    /// attachment does not imply the kernel actually backed it with huge
    /// pages, see the module-level HP-8 notes).
    #[must_use]
    pub fn hugepage_advised(&self) -> bool {
        self.hugepage_advised
    }
}

/// Load a file for parsing: mmap + THP advice for files >= 2 MiB, plain
/// read for smaller ones. Advice failure never fails the load.
///
/// # Errors
/// Propagates I/O errors from opening, reading, or mapping `path`.
pub fn load_text(path: &Path) -> io::Result<LoadedText> {
    load_text_with_advice(path, true)
}

/// [`load_text`] with THP advice explicitly on or off (the HP-8 A/B arms
/// and the advice-off control in tests).
///
/// # Errors
/// Propagates I/O errors from opening, reading, or mapping `path`.
pub fn load_text_with_advice(path: &Path, hugepage: bool) -> io::Result<LoadedText> {
    let len = fs::metadata(path)?.len();
    if len >= HUGEPAGE_MIN_BYTES {
        #[cfg(not(target_family = "wasm"))]
        {
            return map_file(path, hugepage);
        }
    }
    Ok(LoadedText {
        inner: Backing::Owned(fs::read(path)?),
        hugepage_advised: false,
    })
}

/// Map the file read-only and advise it. The mapping is a snapshot of the
/// open file descriptor, exactly like the bytes `fs::read` would return.
#[cfg(not(target_family = "wasm"))]
fn map_file(path: &Path, hugepage: bool) -> io::Result<LoadedText> {
    let file = fs::File::open(path)?;
    // SAFETY: `file` is a read-only descriptor opened by this call; the
    // mapping is immutable for the lifetime of the `Mmap` value.
    let mmap = unsafe { memmap2::MmapOptions::new().map(&file)? };
    // Sequential first: always correct for the one-pass parse (doubles the
    // kernel readahead window). Hugepage second: best-effort (HP-9).
    advise(&mmap, memmap2::Advice::Sequential);
    let hugepage_advised = hugepage && advise(&mmap, memmap2::Advice::HugePage);
    Ok(LoadedText {
        inner: Backing::Mapped(mmap),
        hugepage_advised,
    })
}

/// Best-effort advice: `false` on failure, counting it. Never fatal.
#[cfg(not(target_family = "wasm"))]
fn advise(mmap: &memmap2::Mmap, advice: memmap2::Advice) -> bool {
    if mmap.advise(advice).is_ok() {
        true
    } else {
        MADVISE_FAILURES.fetch_add(1, Ordering::Relaxed);
        false
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tape-kit-load-{tag}-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn small_file_uses_owned_path_without_advice() {
        let dir = temp_dir("small");
        let path = dir.join("small.json");
        fs::write(&path, b"{\"fmt\":\"estate.data\"}").expect("write");
        let loaded = load_text(&path).expect("load");
        assert!(loaded.as_str().is_some());
        assert!(!loaded.hugepage_advised());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn invalid_utf8_is_none_not_panic() {
        let dir = temp_dir("utf8");
        let path = dir.join("bad.bin");
        fs::write(&path, [0xFF, 0xFE]).expect("write");
        let loaded = load_text(&path).expect("load");
        assert!(loaded.as_str().is_none());
        assert_eq!(loaded.as_bytes(), &[0xFF, 0xFE]);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn advice_failure_counts_but_does_not_fail() {
        // MADV_POPULATE_WRITE on a read-only mapping fails deterministically
        // (EFAULT: a PROT_READ mapping cannot take write faults), giving the
        // HP-2 non-fatal path a real syscall failure to exercise.
        let dir = temp_dir("advfail");
        let path = dir.join("probe.bin");
        fs::write(&path, [0u8; 8192]).expect("write");
        let file = fs::File::open(&path).expect("open");
        // SAFETY: read-only descriptor opened above; mapping is immutable.
        let mmap = unsafe { memmap2::MmapOptions::new().map(&file).expect("map") };
        let before = madvise_failures();
        assert!(!advise(&mmap, memmap2::Advice::PopulateWrite));
        assert_eq!(madvise_failures(), before + 1);
        // The mapping itself is untouched by the failed advice.
        assert_eq!(mmap.deref(), &[0u8; 8192][..]);
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
