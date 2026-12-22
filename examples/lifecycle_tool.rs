//! D-06 lifecycle tool: storage-class report with retention flags, or a
//! checksum/orphan gate against a stored catalog and the root manifest.
//!
//! Usage:
//!   lifecycle_tool report <root> [--depth N] [--now <unix-secs>]
//!   lifecycle_tool check <root> <catalog.json> [--manifest <MANIFEST.json>]
//!
//! `report` walks the root and prints one row per (directory unit,
//! storage class): files, bytes, newest mtime, idle days, and the class
//! retention. `check` exits nonzero on any catalog drift (hash, span,
//! kind, missing, orphan, duplicate, unsorted entry) or manifest drift
//! (missing, unreadable, size, hash).

use std::error::Error;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use tape_kit::{
    catalog_from_envelope_str, check, manifest_from_envelope_str, report, ReportOptions,
};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("report") => run_report(&args),
        Some("check") => run_check(&args),
        _ => {
            print_usage();
            Ok(())
        }
    }
}

fn print_usage() {
    println!(
        "usage:
  lifecycle_tool report <root> [--depth N] [--now <unix-secs>]
  lifecycle_tool check <root> <catalog.json> [--manifest <MANIFEST.json>]"
    );
}

fn run_report(args: &[String]) -> Result<(), Box<dyn Error>> {
    let root = args.get(1).ok_or("report needs <root>")?;
    let depth = flag(args, "--depth")
        .map(str::parse)
        .transpose()?
        .unwrap_or(1);
    let now = flag(args, "--now")
        .map(str::parse)
        .transpose()?
        .unwrap_or_else(now_unix);
    let volume = report(Path::new(root), ReportOptions::new(depth, now))?;
    print!("{}", volume.render());
    Ok(())
}

fn run_check(args: &[String]) -> Result<(), Box<dyn Error>> {
    let root = args.get(1).ok_or("check needs <root>")?;
    let catalog_path = args.get(2).ok_or("check needs <catalog.json>")?;
    let catalog = catalog_from_envelope_str(&std::fs::read_to_string(catalog_path)?)?;
    let manifest = match flag(args, "--manifest") {
        Some(path) => Some(manifest_from_envelope_str(&std::fs::read_to_string(path)?)?),
        None => None,
    };
    let result = check(Path::new(root), &catalog, manifest.as_ref())?;
    print!("{}", result.render());
    if result.is_clean() {
        println!(
            "PASS: catalog and manifest match {root} ({} catalog entries, {} manifest entries)",
            result.catalog_entries, result.manifest_entries
        );
        Ok(())
    } else {
        Err(format!(
            "{} drift(s) against {root}: {} catalog, {} manifest",
            result.catalog_drift.len() + result.manifest_drift.len(),
            result.catalog_drift.len(),
            result.manifest_drift.len()
        )
        .into())
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let index = args.iter().position(|arg| arg == name)?;
    args.get(index + 1).map(String::as_str)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}
