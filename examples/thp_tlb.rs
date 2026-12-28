//! HP-8 reading 3 for tape-kit loads: per-arm TLB mpki, minor faults, RSS,
//! and scan latency (HUGEPAGES-STANDARD measurement recipe, step 4).
//!
//! `perf stat` needs one process per arm to attribute counters cleanly, and
//! rt-perf's `PerfCounters` is a value type (perf_event_open is out of scope
//! there and the crate is not published), so this example is the HP-8-blessed
//! `perf stat` shape: one arm per invocation, counters wrap exactly that arm.
//!
//! Arms (all over the same fixture file):
//!
//! - `setup`     build + write the 10 MiB synthetic tape once;
//! - `control`   mmap + `MADV_NOHUGEPAGE` (forced 4 KiB pages);
//! - `treatment` mmap + `MADV_HUGEPAGE` + `MADV_SEQUENTIAL` (what
//!   [`tape_kit::load::load_text`] does);
//! - `read`      `fs::read_to_string` + page-touch (the pre-loader status
//!   quo: the 10 MiB anon copy the mmap loader removed).
//!
//! Recipe (HP-8 steps 1-4; run on the same host, recorded host state in
//! `tests/thp.rs` step 1):
//!
//! ```sh
//! cargo build --release --example thp_tlb --features json,load
//! target/release/examples/thp_tlb setup /fast/tmp/tape-thp.json
//! perf stat -e dTLB-load-misses,dTLB-store-misses,instructions \
//!     -- target/release/examples/thp_tlb read /fast/tmp/tape-thp.json
//! perf stat -e dTLB-load-misses,dTLB-store-misses,instructions \
//!     -- target/release/examples/thp_tlb control /fast/tmp/tape-thp.json
//! perf stat -e dTLB-load-misses,dTLB-store-misses,instructions \
//!     -- target/release/examples/thp_tlb treatment /fast/tmp/tape-thp.json
//! ```
//!
//! mpki = misses / instructions * 1000 (HP-8 step 4).
//!
//! What this harness is allowed to prove (MS-13): the per-arm backing
//! (`smaps`: `KernelPageSize`, `FilePmdMapped`, `VmFlags`), minor-fault
//! amortization on first touch, the RSS cost of the status-quo anon copy
//! (`Anonymous` delta from `smaps_rollup`), and dTLB miss rates over a
//! fixed 10 MiB one-pass scan (`black_box`ed checksum, 200 repetitions).
//! Scan wall-clock is `feed` class (MS-3): recorded, never gating.

#![cfg(all(target_os = "linux", not(target_family = "wasm")))]

use std::fs;
use std::hint;
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tape_kit::{Candle, Tape, TapeMeta, Timeframe};

/// Same fixture shape as `tests/thp.rs`: one-minute tape over the 2 MiB
/// THP threshold (10 MiB).
const TARGET_BYTES: usize = 10 * 1024 * 1024;
const PAGE: usize = 4096;
const STEP_MS: i64 = 60_000;
const SCANS: usize = 200;

/// Minor faults of the calling thread (`/proc/thread-self/stat`).
fn thread_minflt() -> u64 {
    let stat = fs::read_to_string("/proc/thread-self/stat").expect("thread stat readable");
    let tail = stat.rsplit_once(')').expect("stat comm terminator").1;
    tail.split_whitespace()
        .nth(7)
        .expect("minflt field")
        .parse()
        .expect("minflt is numeric")
}

/// Anonymous resident set (`Anonymous` from `/proc/self/smaps_rollup`,
/// kB): the metric that isolates the status-quo anon copy — file-backed
/// pages count toward `Rss` but not `Anonymous`.
fn anon_kb() -> u64 {
    let rollup = fs::read_to_string("/proc/self/smaps_rollup").expect("smaps_rollup readable");
    for line in rollup.lines() {
        if let Some(v) = line.strip_prefix("Anonymous:") {
            return v
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

#[derive(Debug, Default)]
struct Mapping {
    kernel_page_size_kb: u64,
    file_pmd_mapped_kb: u64,
    vm_flags: String,
}

/// The smaps entry containing `addr` (kept in step with `tests/thp.rs`).
fn mapping_for(addr: usize) -> Option<Mapping> {
    let smaps = fs::read_to_string("/proc/self/smaps").expect("smaps readable");
    let mut inside = false;
    let mut found: Option<Mapping> = None;
    for line in smaps.lines() {
        if let Some((range, _)) = line.split_once(' ') {
            if let Some((start, end)) = range.split_once('-') {
                if let (Ok(start), Ok(end)) = (
                    usize::from_str_radix(start, 16),
                    usize::from_str_radix(end, 16),
                ) {
                    if found.is_some() {
                        break;
                    }
                    inside = addr >= start && addr < end;
                    continue;
                }
            }
        }
        if inside {
            let mapping = found.get_or_insert_with(Mapping::default);
            if let Some(v) = line.strip_prefix("KernelPageSize:") {
                mapping.kernel_page_size_kb = kb(v);
            } else if let Some(v) = line.strip_prefix("FilePmdMapped:") {
                mapping.file_pmd_mapped_kb = kb(v);
            } else if let Some(v) = line.strip_prefix("VmFlags:") {
                mapping.vm_flags = v.trim().to_string();
            }
        }
    }
    found
}

fn kb(field: &str) -> u64 {
    field
        .split_whitespace()
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn madvise(addr: usize, len: usize, advice: libc::c_int) -> io::Result<()> {
    // SAFETY: addr/len describe a page-aligned, non-empty mapping owned by
    // the caller; madvise changes advice only, never contents or validity.
    let rc = unsafe { libc::madvise(addr as *mut libc::c_void, len, advice) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// One page-stride checksum pass over `addr..addr+len`, the shape the
/// parser uses. Returns (minor faults, elapsed ms) for the pass.
///
/// # Safety
/// `addr`..`addr+len` must be a live, page-aligned, read mapping the caller
/// owns.
unsafe fn scan_once(addr: usize, len: usize) -> (u64, f64) {
    let before = thread_minflt();
    let started = Instant::now();
    let mut checksum = 0u64;
    let mut offset = 0usize;
    while offset < len {
        // SAFETY: caller guarantees addr..addr+len is a live read mapping.
        checksum = checksum.wrapping_add(u64::from(*((addr + offset) as *const u8)));
        offset += PAGE;
    }
    hint::black_box(checksum);
    (
        thread_minflt() - before,
        started.elapsed().as_secs_f64() * 1000.0,
    )
}

/// One page-stride checksum pass over an owned buffer (the `read` arm's
/// scan of the anon copy).
fn scan_buf(bytes: &[u8]) -> f64 {
    let started = Instant::now();
    let mut checksum = 0u64;
    for chunk in bytes.chunks(PAGE) {
        checksum = checksum.wrapping_add(u64::from(chunk[0]));
    }
    hint::black_box(checksum);
    started.elapsed().as_secs_f64() * 1000.0
}

/// Build the 10 MiB synthetic tape (identical shape to `tests/thp.rs`).
fn setup(path: &Path) {
    let per_candle = 64usize;
    let candles = TARGET_BYTES / per_candle;
    let series: Vec<Candle> = (0..candles)
        .map(|i| {
            let ts = 1_700_000_000_000 + i as i64 * STEP_MS;
            let o = 100_000_000_000 + (i as i64 % 10_000) * 1_000;
            Candle::new(ts, o, o + 5_000, o - 4_000, o + 1_000, 1_024).expect("valid candle")
        })
        .collect();
    let tape = Tape::new(
        TapeMeta::new("PROBE", Timeframe::OneMinute, "thp:fixture"),
        series,
    )
    .expect("valid tape");
    let text =
        tape_kit::to_envelope_string(&tape, "2026-12-20T00:00:00Z").expect("serialize fixture");
    fs::write(path, &text).expect("write fixture");
    println!(
        "arm=setup file={} bytes={}",
        path.display(),
        fs::metadata(path).expect("fixture metadata").len()
    );
}

/// The `read` arm: the pre-loader status quo (owned anon copy).
fn read_arm(path: &Path) {
    let anon_before = anon_kb();
    let before = thread_minflt();
    let started = Instant::now();
    let text = fs::read_to_string(path).expect("read arm");
    let read_ms = started.elapsed().as_secs_f64() * 1000.0;
    let faults = thread_minflt() - before;
    let mut min_ms = f64::MAX;
    let mut total_ms = 0.0;
    for _ in 0..SCANS {
        let ms = scan_buf(text.as_bytes());
        min_ms = min_ms.min(ms);
        total_ms += ms;
    }
    let anon_peak = anon_kb();
    let scans = u32::try_from(SCANS).expect("SCANS fits u32");
    println!(
        "arm=read file={} bytes={} read_ms={:.3} first_minflt={} scans={} \
         min_ms={:.3} mean_ms={:.3} anon_before_kb={} anon_peak_kb={} anon_delta_kb={}",
        path.display(),
        text.len(),
        read_ms,
        faults,
        SCANS,
        min_ms,
        total_ms / f64::from(scans),
        anon_before,
        anon_peak,
        anon_peak.saturating_sub(anon_before),
    );
}

/// The mmap arms: control (forced 4 KiB) and treatment (what the loader does).
fn mmap_arm(name: &str, path: &Path, hugepage: bool) -> io::Result<()> {
    let len = usize::try_from(fs::metadata(path)?.len()).expect("fixture fits usize");
    assert!(
        len as u64 >= tape_kit::load::HUGEPAGE_MIN_BYTES,
        "fixture must cross the mmap threshold"
    );
    let file = fs::File::open(path)?;
    let anon_before = anon_kb();
    // SAFETY: fresh private read mapping of the open fixture descriptor.
    let map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(map, libc::MAP_FAILED, "mmap");
    let addr = map as usize;
    if hugepage {
        madvise(addr, len, libc::MADV_HUGEPAGE).expect("treatment hugepage madvise");
        madvise(addr, len, libc::MADV_SEQUENTIAL).expect("treatment sequential madvise");
    } else {
        madvise(addr, len, libc::MADV_NOHUGEPAGE).expect("control madvise");
    }
    let mapping = mapping_for(addr).expect("mapping in smaps");
    let (first_faults, first_ms) = // SAFETY: mapping owned by this arm.
        unsafe { scan_once(addr, len) };
    let mut min_ms = f64::MAX;
    let mut total_ms = 0.0;
    for _ in 1..SCANS {
        // SAFETY: mapping owned by this arm.
        let (_, ms) = unsafe { scan_once(addr, len) };
        min_ms = min_ms.min(ms);
        total_ms += ms;
    }
    let anon_peak = anon_kb();
    let scans = u32::try_from(SCANS - 1).expect("SCANS > 1");
    println!(
        "arm={} file={} bytes={} kernel_page_kb={} file_pmd_kb={} vmflags=[{}] \
         first_minflt={} first_ms={:.3} scans={} min_ms={:.3} mean_ms={:.3} \
         anon_before_kb={} anon_peak_kb={} anon_delta_kb={}",
        name,
        path.display(),
        len,
        mapping.kernel_page_size_kb,
        mapping.file_pmd_mapped_kb,
        mapping.vm_flags,
        first_faults,
        first_ms,
        SCANS - 1,
        min_ms,
        total_ms / f64::from(scans),
        anon_before,
        anon_peak,
        anon_peak.saturating_sub(anon_before),
    );
    // SAFETY: unmapping the mapping this arm owns.
    unsafe { libc::munmap(map, len) };
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arm = args.get(1).map(String::as_str);
    let path: Option<PathBuf> = args.get(2).map(PathBuf::from);
    match (arm, path.as_deref()) {
        (Some("setup"), Some(path)) => setup(path),
        (Some("read"), Some(path)) => read_arm(path),
        (Some("control"), Some(path)) => mmap_arm("control", path, false).expect("control arm"),
        (Some("treatment"), Some(path)) => {
            mmap_arm("treatment", path, true).expect("treatment arm")
        }
        _ => {
            eprintln!(
                "usage: thp_tlb setup|read|control|treatment <fixture-path> \
                 (setup first; perf stat wraps control/treatment/read)"
            );
            std::process::exit(2);
        }
    }
}
