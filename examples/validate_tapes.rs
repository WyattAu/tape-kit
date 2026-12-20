//! Conformance check (N-02 pattern, first live use): validate every
//! tape envelope produced by the Python ingestion against the Rust
//! reader's invariants.
//!
//! Usage: cargo run --features json --example validate-tapes <dir>

fn main() {
    let dir = std::env::args()
        .nth(1)
        .expect("usage: validate-tapes <dir>");
    let mut ok = 0;
    let mut bad = 0;
    let mut candles_total = 0u64;
    let mut files = vec![];
    for entry in std::fs::read_dir(&dir).expect("read dir") {
        files.push(entry.expect("entry").path());
    }
    files.sort();
    for f in files {
        if f.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let loaded = tape_kit::load::load_text(&f).expect("read");
        let s = loaded.as_str().expect("utf8");
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        match tape_kit::from_envelope_str(s) {
            Ok(tape) => {
                candles_total += tape.candles().len() as u64;
                ok += 1;
            }
            Err(e) => {
                bad += 1;
                println!("FAIL {name}: {e}");
            }
        }
    }
    println!("{ok} tapes PASS ({candles_total} candles), {bad} FAIL");
    if bad > 0 {
        std::process::exit(1);
    }
}
