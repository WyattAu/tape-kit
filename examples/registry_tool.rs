//! D-04 registry tool: import Fama-French / FRED CSVs into registry
//! envelopes, validate a registry directory, and align a tape window.
//!
//! Usage:
//!   registry_tool import-ff <csv> <registry-dir> <fetched-at>
//!   registry_tool import-fred <csv> <registry-dir> <fetched-at>
//!   registry_tool validate <registry-dir>
//!   registry_tool align <registry-dir> <tape.json>
//!
//! `fetched-at` is an RFC 3339 UTC timestamp stamped into provenance;
//! the checksum is computed from the raw CSV bytes here, never passed
//! in by the caller.

use std::error::Error;
use std::path::{Path, PathBuf};

use tape_kit::{
    align_window, ff_daily_registry, format_day, fred_dtb3_registry, registry_from_envelope_str,
    registry_to_envelope_string, sha256_hex, Provenance, Registry, FF_DAILY_SOURCE_URL,
    FRED_DTB3_SOURCE_URL,
};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first() else {
        print_usage();
        return Ok(());
    };
    match command.as_str() {
        "import-ff" => import(&args, true),
        "import-fred" => import(&args, false),
        "validate" => validate(&args),
        "align" => align(&args),
        other => Err(format!("unknown command {other}").into()),
    }
}

fn print_usage() {
    println!(
        "usage:
  registry_tool import-ff <csv> <registry-dir> <fetched-at>
  registry_tool import-fred <csv> <registry-dir> <fetched-at>
  registry_tool validate <registry-dir>
  registry_tool align <registry-dir> <tape.json>"
    );
}

fn import(args: &[String], ff: bool) -> Result<(), Box<dyn Error>> {
    let csv_path = args.get(1).ok_or("import needs <csv>")?;
    let dir = args.get(2).ok_or("import needs <registry-dir>")?;
    let fetched_at = args.get(3).ok_or("import needs <fetched-at>")?;
    let bytes = std::fs::read(csv_path)?;
    let text = String::from_utf8(bytes.clone())?;
    let sha = sha256_hex(&bytes);
    let source_url = if ff {
        FF_DAILY_SOURCE_URL
    } else {
        FRED_DTB3_SOURCE_URL
    };
    let provenance = Provenance::new(source_url, fetched_at, &sha);
    let registry = if ff {
        ff_daily_registry(&text, provenance)?
    } else {
        fred_dtb3_registry(&text, provenance)?
    };
    std::fs::create_dir_all(dir)?;
    let out = Path::new(dir).join(format!("{}.json", registry.key));
    let envelope = registry_to_envelope_string(&registry, fetched_at)?;
    write_atomic(&out, &envelope)?;
    let span = match (registry.first_day(), registry.last_day()) {
        (Some(first), Some(last)) => format!("{}..{}", format_day(first), format_day(last)),
        _ => String::from("empty"),
    };
    println!(
        "wrote {} ({} rows, {span}, sha256 {sha})",
        out.display(),
        registry.rows()
    );
    Ok(())
}

fn validate(args: &[String]) -> Result<(), Box<dyn Error>> {
    let dir = args.get(1).ok_or("validate needs <registry-dir>")?;
    let mut checked = 0usize;
    let mut failed = 0usize;
    for path in json_files(dir)? {
        let text = std::fs::read_to_string(&path)?;
        match registry_from_envelope_str(&text) {
            Ok(registry) => {
                checked += 1;
                println!("PASS {} ({} rows)", path.display(), registry.rows());
            }
            Err(e) => {
                failed += 1;
                println!("FAIL {}: {e}", path.display());
            }
        }
    }
    println!("{checked} registry envelopes PASS, {failed} FAIL");
    if failed > 0 {
        return Err("registry validation failed".into());
    }
    Ok(())
}

fn align(args: &[String]) -> Result<(), Box<dyn Error>> {
    let dir = args.get(1).ok_or("align needs <registry-dir>")?;
    let tape_path = args.get(2).ok_or("align needs <tape.json>")?;
    let loaded = tape_kit::load::load_text(Path::new(tape_path))?;
    let tape = tape_kit::from_envelope_str(loaded.as_str().ok_or("tape file is not UTF-8")?)?;
    let mut factors: Option<Registry> = None;
    let mut rate: Option<Registry> = None;
    for path in json_files(dir)? {
        let text = std::fs::read_to_string(&path)?;
        let registry = registry_from_envelope_str(&text)?;
        match &registry.series {
            tape_kit::Series::Factors(_) => factors = Some(registry),
            tape_kit::Series::Rate(_) => rate = Some(registry),
        }
    }
    if factors.is_none() && rate.is_none() {
        return Err("no registry envelopes found".into());
    }
    let window = align_window(&tape, factors.as_ref(), rate.as_ref())?;
    println!("day         mkt_rf     smb     hml      rf  tbill3m");
    for row in &window {
        let f = row.factors;
        println!(
            "{:10} {:>7} {:>7} {:>7} {:>7} {:>8}",
            format_day(row.day),
            num(f.and_then(|x| x.mkt_rf)),
            num(f.and_then(|x| x.smb)),
            num(f.and_then(|x| x.hml)),
            num(f.and_then(|x| x.rf)),
            num(row.tbill_3m_pct),
        );
    }
    let factor_misses = window.iter().filter(|r| r.factors.is_none()).count();
    let rate_misses = window.iter().filter(|r| r.tbill_3m_pct.is_none()).count();
    println!(
        "{} bars, {factor_misses} without factors, {rate_misses} without a rate",
        window.len()
    );
    Ok(())
}

fn num(value: Option<f64>) -> String {
    value.map_or_else(|| "-".into(), |x| format!("{x:.4}"))
}

fn json_files(dir: &str) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    Ok(paths)
}

/// estate.data standard: atomic write (tmp + rename), never a torn file.
fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}
