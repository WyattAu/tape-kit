//! D-07 catalog tool: discover every dataset under a data root, emit the
//! `quant.catalog.v1` estate.data envelope (and the markdown page source),
//! or validate a stored catalog against the files on disk.
//!
//! Usage:
//!   catalog_tool build <root> [--out <catalog.json>] [--md <catalog.md>] [--now <rfc3339>]
//!   catalog_tool validate <root> <catalog.json>
//!
//! `build` defaults `updatedAt` to the newest recorded dataset timestamp
//! ([`Catalog::data_as_of`]), so an unchanged root regenerates identical
//! bytes. `validate` exits nonzero on any drift (hash, span, kind, missing,
//! unexpected, duplicate, or unsorted entries).

use std::error::Error;
use std::path::Path;

use tape_kit::{
    build_catalog, catalog_from_envelope_str, catalog_to_envelope_string_pretty, validate_catalog,
};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("build") => build(&args),
        Some("validate") => validate(&args),
        _ => {
            print_usage();
            Ok(())
        }
    }
}

fn print_usage() {
    println!(
        "usage:
  catalog_tool build <root> [--out <catalog.json>] [--md <catalog.md>] [--now <rfc3339>]
  catalog_tool validate <root> <catalog.json>"
    );
}

fn build(args: &[String]) -> Result<(), Box<dyn Error>> {
    let root = args.get(1).ok_or("build needs <root>")?;
    let out = flag(args, "--out");
    let md = flag(args, "--md");
    let catalog = build_catalog(Path::new(root))?;
    let now = flag(args, "--now")
        .map(str::to_string)
        .or_else(|| catalog.data_as_of().map(str::to_string))
        .unwrap_or_else(|| String::from("1970-01-01T00:00:00Z"));
    let envelope = catalog_to_envelope_string_pretty(&catalog, &now)?;
    match out {
        Some(path) => write_atomic(Path::new(path), &envelope)?,
        None => println!("{envelope}"),
    }
    if let Some(path) = md {
        write_atomic(Path::new(path), &catalog.render_markdown())?;
    }
    let summary = catalog.summary();
    let kinds: Vec<String> = summary
        .iter()
        .map(|(kind, s)| format!("{} {}", s.datasets, kind.as_str()))
        .collect();
    eprintln!(
        "{} datasets ({}), updatedAt {now}",
        catalog.entries.len(),
        kinds.join(", ")
    );
    Ok(())
}

fn validate(args: &[String]) -> Result<(), Box<dyn Error>> {
    let root = args.get(1).ok_or("validate needs <root>")?;
    let catalog_path = args.get(2).ok_or("validate needs <catalog.json>")?;
    let text = std::fs::read_to_string(catalog_path)?;
    let catalog = catalog_from_envelope_str(&text)?;
    let drift = validate_catalog(Path::new(root), &catalog)?;
    for item in &drift {
        println!("DRIFT {item}");
    }
    if drift.is_empty() {
        println!(
            "PASS: {} catalog entries match {root}",
            catalog.entries.len()
        );
        Ok(())
    } else {
        Err(format!("{} catalog drift(s) against {root}", drift.len()).into())
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let index = args.iter().position(|arg| arg == name)?;
    args.get(index + 1).map(String::as_str)
}

/// estate.data standard: atomic write (tmp + rename), never a torn file.
fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}
