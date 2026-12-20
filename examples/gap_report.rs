//! D-02 gap report: weekend-aware gap detection over a directory of daily
//! tapes, with holiday classification and a cross-tape calendar check.
//!
//! Usage: cargo run --features json --example gap_report <dir>
//!
//! For every `*.json` tape the library's `detect_gaps(ignore_weekends =
//! true)` runs, and each missing weekday inside a reported gap is
//! classified:
//!
//! - closure: absent from every tape (exchange holiday/closure),
//! - real gap: present in other tapes but absent from this one,
//! - detector false positive: present in this tape too.
//!
//! The shared market calendar is the union of all tape days; a tape that
//! misses a union day is flagged directly, independent of gap detection.

use std::collections::{BTreeMap, BTreeSet};
use tape_kit::{from_envelope_str, Tape, TapeError};

const DAY_MS: i64 = 86_400_000;

fn day(ts: i64) -> i64 {
    ts.div_euclid(DAY_MS)
}

fn is_weekend_day(d: i64) -> bool {
    // 1970-01-01 (epoch day 0) was a Thursday: Monday-based weekday is
    // (d + 3) mod 7, so Saturday = 5 and Sunday = 6.
    (d + 3).rem_euclid(7) >= 5
}

/// ISO date for a unix day (Hinnant civil-from-days).
fn iso(d: i64) -> String {
    let z = d + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dd = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, dd)
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: gap_report <dir>");
    let mut tapes: BTreeMap<String, Tape> = BTreeMap::new();
    for entry in std::fs::read_dir(&dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let loaded = tape_kit::load::load_text(&path).expect("read");
        let s = loaded.as_str().expect("utf8");
        let tape = from_envelope_str(s).expect("valid tape envelope");
        tapes.insert(tape.meta.symbol.clone(), tape);
    }
    assert!(!tapes.is_empty(), "no tapes in {dir}");

    // Shared market calendar: any day some tape traded.
    let mut calendar: BTreeSet<i64> = BTreeSet::new();
    for tape in tapes.values() {
        calendar.extend(tape.candles().iter().map(|c| day(c.ts)));
    }
    let first = *calendar.first().expect("calendar");
    let last = *calendar.last().expect("calendar");
    let closures: Vec<i64> = (first..=last)
        .filter(|d| !is_weekend_day(*d) && !calendar.contains(d))
        .collect();

    let mut gap_total = 0usize;
    let mut gap_closures = 0usize;
    let mut gap_false_positives = 0usize;
    let mut gap_real: Vec<String> = Vec::new();
    let mut holiday_days: BTreeSet<i64> = BTreeSet::new();
    let mut short: Vec<String> = Vec::new();
    let mut late_end: Vec<String> = Vec::new();

    for (sym, tape) in &tapes {
        let days: BTreeSet<i64> = tape.candles().iter().map(|c| day(c.ts)).collect();
        // Direct calendar check: a union day this tape misses is a real gap.
        for d in calendar.difference(&days) {
            gap_real.push(format!("{sym} missing {}", iso(*d)));
        }
        let span_days = day(tape.end()) - day(tape.start());
        if span_days < 5 * 365 - 30 {
            short.push(format!("{sym} ({span_days}d)"));
        }
        if day(tape.end()) < last {
            late_end.push(format!("{sym} ends {}", iso(day(tape.end()))));
        }
        for g in tape.detect_gaps(true) {
            gap_total += 1;
            let TapeError::Gap { from, to, .. } = g else {
                continue;
            };
            let mut d = day(from) + 1;
            while d < day(to) {
                if !is_weekend_day(d) {
                    if !calendar.contains(&d) {
                        gap_closures += 1;
                        holiday_days.insert(d);
                    } else if days.contains(&d) {
                        gap_false_positives += 1;
                    } else {
                        gap_real.push(format!("{sym} gap {}..{}", iso(day(from)), iso(day(to))));
                    }
                }
                d += 1;
            }
        }
    }

    let points: Vec<usize> = tapes.values().map(|t| t.candles().len()).collect();
    println!("tapes: {}", tapes.len());
    println!(
        "span: {} .. {}  bars min {} max {}",
        iso(first),
        iso(last),
        points.iter().min().unwrap(),
        points.iter().max().unwrap()
    );
    println!(
        "market days: {}  weekday closures: {}",
        calendar.len(),
        closures.len()
    );
    println!(
        "detect_gaps(true): {gap_total} gaps, {gap_closures} closure days ({} distinct), {gap_false_positives} detector false positives, {} real",
        holiday_days.len(),
        gap_real.len()
    );
    println!(
        "closures: {}",
        closures
            .iter()
            .map(|d| iso(*d))
            .collect::<Vec<_>>()
            .join(" ")
    );
    if !short.is_empty() {
        println!("SHORT (<5y): {short:?}");
    }
    if !late_end.is_empty() {
        println!("EARLY END: {late_end:?}");
    }
    for r in &gap_real {
        println!("REAL GAP: {r}");
    }
    let verdict = if gap_real.is_empty() && short.is_empty() {
        "PASS"
    } else {
        "FAIL"
    };
    println!("verdict: {verdict}");
    if verdict == "FAIL" {
        std::process::exit(1);
    }
}
