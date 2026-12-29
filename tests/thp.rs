//! HP-8 measurement for tape-kit large loads (HUGEPAGES-STANDARD).
//!
//! The load path is `tape_kit::load::load_text`: files >= 2 MiB mmap
//! read-only with best-effort `MADV_HUGEPAGE` + `MADV_SEQUENTIAL`. This
//! test implements the HP-8 recipe against a large synthetic tape:
//!
//! - host THP state recorded, never assumed;
//! - minor-fault delta between a `MADV_NOHUGEPAGE` control arm and a
//!   `MADV_HUGEPAGE` + `MADV_SEQUENTIAL` treatment arm over the same
//!   file-backed mapping, plus `VmFlags`/`KernelPageSize`/`FilePmdMapped`
//!   from smaps (evidence the advice attached, and whether it took);
//! - the mmap loader against the `fs::read_to_string` status quo (faults
//!   recorded, the 10 MiB anon copy removed);
//! - the parse itself must be data-identical with and without advice.
//!
//! Known finding (HP-9, recorded rather than asserted): on the reference
//! host, `MADV_HUGEPAGE` attaches `hg` but does not take on file-backed
//! mappings (`KernelPageSize` stays 4 kB, `FilePmdMapped: 0`) on both tmpfs
//! and btrfs. The mmap win is the eliminated anon copy, not THP. If a host
//! does back file mappings with huge pages, the test asserts the THP
//! amortization (treatment faults below control).
//!
//! Run: `cargo test --all-features --test thp -- --nocapture`
//!
//! Reading 3 (TLB mpki) lives in `examples/thp_tlb.rs`: one arm per
//! process under `perf stat`, which this in-process test cannot attribute.

#![cfg(all(target_os = "linux", feature = "json", feature = "load"))]

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tape_kit::{Candle, Tape, TapeMeta, Timeframe};

const TARGET_BYTES: usize = 10 * 1024 * 1024;
const PAGE: usize = 4096;
const STEP_MS: i64 = 60_000;

/// Minor faults of the calling thread (thread-scoped: harness threads do
/// not pollute the delta).
fn thread_minflt() -> u64 {
    let stat = fs::read_to_string("/proc/thread-self/stat").expect("thread stat readable");
    let tail = stat.rsplit_once(')').expect("stat comm terminator").1;
    tail.split_whitespace()
        .nth(7)
        .expect("minflt field")
        .parse()
        .expect("minflt is numeric")
}

#[derive(Debug, Default)]
struct Mapping {
    kernel_page_size_kb: u64,
    file_pmd_mapped_kb: u64,
    vm_flags: String,
}

/// The smaps entry containing `addr`.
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

/// Sequential one-pass scan of the mapping, the shape the parser uses.
/// Returns the fault delta for the scan.
///
/// # Safety
/// `addr`..`addr+len` must be a live, page-aligned, read mapping the caller
/// owns (the arms map the fixture file they just wrote).
unsafe fn scan_faults(addr: usize, len: usize) -> u64 {
    let before = thread_minflt();
    let started = Instant::now();
    let mut checksum = 0u64;
    let mut offset = 0usize;
    while offset < len {
        // SAFETY: caller guarantees addr..addr+len is a live read mapping.
        checksum = checksum.wrapping_add(u64::from(*((addr + offset) as *const u8)));
        offset += PAGE;
    }
    std::hint::black_box(checksum);
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!("    scan_ms={elapsed_ms:.3}");
    thread_minflt() - before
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

struct Fixture {
    path: PathBuf,
    len: usize,
}

fn fixture(path: &Path) -> Fixture {
    // One-minute tape big enough to cross the 2 MiB THP threshold.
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
    let len = fs::metadata(path).expect("fixture metadata").len() as usize;
    assert!(
        len as u64 >= tape_kit::load::HUGEPAGE_MIN_BYTES,
        "fixture must cross the mmap threshold"
    );
    Fixture {
        path: path.to_path_buf(),
        len,
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[test]
fn thp_load_fault_delta_and_identical_parse() {
    let dir = std::env::temp_dir().join(format!("tape-kit-thp-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("temp dir");
    let fixture = fixture(&dir.join("probe_tape.json"));

    // HP-8 step 1: host state recorded, never assumed.
    println!(
        "host: enabled={} shmem={}",
        read_trimmed("/sys/kernel/mm/transparent_hugepage/enabled"),
        read_trimmed("/sys/kernel/mm/transparent_hugepage/shmem_enabled"),
    );
    println!(
        "fixture: {} bytes at {}",
        fixture.len,
        fixture.path.display()
    );

    // Identical parse: mmap loader (advice on) vs read_to_string status quo.
    let loaded = tape_kit::load::load_text(&fixture.path).expect("mmap load");
    assert!(
        loaded.hugepage_advised(),
        "large load must attach MADV_HUGEPAGE"
    );
    let expected = fs::read_to_string(&fixture.path).expect("string read");
    let via_mmap = tape_kit::from_envelope_str(loaded.as_str().expect("utf8")).expect("parse mmap");
    let via_string = tape_kit::from_envelope_str(&expected).expect("parse string");
    assert_eq!(
        via_mmap.candles(),
        via_string.candles(),
        "parse must be data-identical"
    );
    assert_eq!(
        via_mmap.meta, via_string.meta,
        "parse must be data-identical"
    );
    assert_eq!(
        loaded.as_bytes(),
        expected.as_bytes(),
        "bytes must be identical to the fs::read status quo"
    );

    // HP-8 arms over raw mappings of the same file.
    let file = fs::File::open(&fixture.path).expect("fixture opens");
    let len = fixture.len;

    // Control: MADV_NOHUGEPAGE (forced 4 KiB pages).
    // SAFETY: fresh private read mapping of the open fixture descriptor.
    let control_map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(control_map, libc::MAP_FAILED, "control mmap");
    let control_addr = control_map as usize;
    madvise(control_addr, len, libc::MADV_NOHUGEPAGE).expect("control madvise");
    let control_faults = unsafe { scan_faults(control_addr, len) };
    let control_mapping = mapping_for(control_addr).expect("control in smaps");
    // SAFETY: unmapping the mapping this test owns.
    unsafe { libc::munmap(control_map, len) };

    // Treatment: MADV_HUGEPAGE + MADV_SEQUENTIAL (what the loader does).
    // SAFETY: fresh private read mapping of the open fixture descriptor.
    let treatment_map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    let treatment_addr = treatment_map as usize;
    assert_ne!(treatment_map, libc::MAP_FAILED, "treatment mmap");
    madvise(treatment_addr, len, libc::MADV_HUGEPAGE).expect("treatment hugepage madvise");
    madvise(treatment_addr, len, libc::MADV_SEQUENTIAL).expect("treatment sequential madvise");
    // Fold synchronously when the kernel supports it (MADV_COLLAPSE, 6.1+).
    // Without this the fault scan races khugepaged: on CI the mapping showed
    // file_pmd_kb=14336 (folded AFTER the scan) while both arms read 11
    // faults — engagement without an observable delta, PF-19's trap. Best
    // effort: kernels without COLLAPSE fall back to the observed-engagement
    // gate below.
    match madvise(treatment_addr, len, libc::MADV_COLLAPSE) {
        Ok(()) => println!("madvise(MADV_COLLAPSE): folded synchronously pre-scan"),
        Err(e) => println!("madvise(MADV_COLLAPSE) unavailable ({e}); khugepaged timing applies"),
    }
    // Engagement snapshot BEFORE the scan: the gate must certify the state
    // the scan actually ran under. A khugepaged fold that lands after this
    // snapshot is unobservable by the scan (PF-19) and must not drive the
    // assertion.
    let treatment_mapping = mapping_for(treatment_addr).expect("treatment in smaps");
    let treatment_faults = unsafe { scan_faults(treatment_addr, len) };
    let treatment_mapping_after = mapping_for(treatment_addr).expect("treatment in smaps (post)");
    // SAFETY: unmapping the mapping this test owns.
    unsafe { libc::munmap(treatment_map, len) };

    // Status quo: read_to_string + page-touch (the anon copy we removed).
    let string_faults = {
        let before = thread_minflt();
        let text = fs::read_to_string(&fixture.path).expect("string arm");
        let mut checksum = 0u64;
        for chunk in text.as_bytes().chunks(PAGE) {
            checksum = checksum.wrapping_add(u64::from(chunk[0]));
        }
        std::hint::black_box(checksum);
        thread_minflt() - before
    };

    for (name, faults, mapping) in [
        ("control NOHUGEPAGE", control_faults, &control_mapping),
        ("treat HUGEPAGE+SEQ", treatment_faults, &treatment_mapping),
    ] {
        println!(
            "{name}: minflt={faults} kernel_page_kb={} file_pmd_kb={} vmflags=[{}]",
            mapping.kernel_page_size_kb, mapping.file_pmd_mapped_kb, mapping.vm_flags,
        );
    }
    println!("string read_to_string: minflt={string_faults}");

    // The advice must be attached (deterministic: madvise succeeded).
    let flags: Vec<&str> = treatment_mapping.vm_flags.split_whitespace().collect();
    assert!(
        flags.contains(&"hg"),
        "MADV_HUGEPAGE must show as hg, got [{}]",
        treatment_mapping.vm_flags
    );
    assert!(
        flags.contains(&"sr"),
        "MADV_SEQUENTIAL must show as sr, got [{}]",
        treatment_mapping.vm_flags
    );

    // HP-8 step 3: THP delta asserted only when (a) the treatment actually
    // took (HP-9: `hg` without huge pages is advice that did not take, a
    // finding, not a pass) AND (b) the control is a clean 4 KiB baseline —
    // a folded control has no headroom to amortize and strict `<` would be
    // meaningless (PF-19).
    let treatment_took =
        treatment_mapping.file_pmd_mapped_kb > 0 || treatment_mapping.kernel_page_size_kb > 4;
    let control_clean =
        control_mapping.file_pmd_mapped_kb == 0 && control_mapping.kernel_page_size_kb <= 4;
    if treatment_took && control_clean {
        println!(
            "delta: control {} - treatment {} = {} minor faults (ratio {}x)",
            control_faults,
            treatment_faults,
            control_faults.saturating_sub(treatment_faults),
            control_faults / treatment_faults.max(1),
        );
        assert!(
            treatment_faults < control_faults,
            "huge pages must amortize faults: treatment {} vs control {}",
            treatment_faults,
            control_faults
        );
    } else {
        eprintln!(
            "SKIP THP delta assertion: treatment_took={} pre-scan (kernel_page_kb={}, \
             file_pmd_kb={}; post-scan file_pmd_kb={}) control_clean={} (kernel_page_kb={}, \
             file_pmd_kb={}); advice stays best-effort by contract (HP-9), PF-19 requires \
             engagement before an assertion",
            treatment_took,
            treatment_mapping.kernel_page_size_kb,
            treatment_mapping.file_pmd_mapped_kb,
            treatment_mapping_after.file_pmd_mapped_kb,
            control_clean,
            control_mapping.kernel_page_size_kb,
            control_mapping.file_pmd_mapped_kb
        );
    }

    // The loader's win is the eliminated 10 MiB anon copy (memory) and the
    // readahead advice, not a deterministic fault reduction: on a THP=always
    // host the anon copy itself gets THP-amortized, so fault counts are
    // comparable across runs (recorded above, HP-8 evidence, not asserted).
    println!(
        "loader delta vs status quo: string {string_faults} - mmap {treatment_faults} = {} \
         minor faults (ratio {}x) -- recorded, not asserted: THP=always amortizes the copy",
        string_faults.saturating_sub(treatment_faults),
        string_faults / treatment_faults.max(1),
    );

    let _ = fs::remove_dir_all(&dir);
}

fn read_trimmed(path: &str) -> String {
    fs::read_to_string(path).map_or_else(|e| format!("unavailable ({e})"), |s| s.trim().to_string())
}
