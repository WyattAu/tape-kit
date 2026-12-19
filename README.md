# tape-kit

Market data tape format: OHLCV series with **fixed-point prices**
(i64 @ 1e8 — no floats on the money-path storage layer), strictly
monotonic unix-millisecond timestamps, checked OHLC invariants, and
cadence-aware gap detection (weekend-aware for daily equity tapes).

Part of the [WyattAu](https://github.com/WyattAu) quant stack.
`#![no_std]` + `alloc` core; `json` feature adds the
[estate.data](https://github.com/WyattAu/engineering-standards)
envelope codec (`kind: quant.tape.v1`).

## Usage

```rust
use tape_kit::{Candle, Tape, TapeMeta, Timeframe};

let tape = Tape::new(
    TapeMeta::new("SPY", Timeframe::Daily, "ingest:yahoo"),
    vec![Candle::new(1_764_806_400_000, 600_00000000, 605_00000000, 595_00000000, 601_00000000, 42_000_000)?],
)?;
tape.detect_gaps(/* ignore_weekends */ true);
```

## MSRV

Rust 1.85. License: MIT OR Apache-2.0.

## Factor + macro registry (D-04)

The `registry` feature adds keyed, versioned, provenance-stamped datasets
in an estate.data envelope (`kind: quant.registry.v1`):

- `ff.daily.factors` - Fama-French daily Mkt-RF, SMB, HML, RF (percent
  per day; the publisher's `-99.99` sentinel is a missing value, never a
  return)
- `fred.DTB3` - FRED 3M T-bill secondary-market rate (percent per annum)

Fetch the raw payloads (network path), then parse, normalize, and store
with the CLI; the SHA-256 provenance is computed from the raw bytes:

```bash
python3 scripts/fetch_factor_registry.py /fast/quant/raw
cargo run --features registry --example registry_tool -- \
  import-ff /fast/quant/raw/F-F_Research_Data_Factors_daily.CSV \
  /fast/quant/registry 2026-12-15T00:00:00Z
cargo run --features registry --example registry_tool -- \
  import-fred /fast/quant/raw/DTB3.csv /fast/quant/registry 2026-12-15T00:00:00Z
cargo run --features registry --example registry_tool -- \
  align /fast/quant/registry /fast/quant/tapes/SPY-1d.json
```

`align_window` joins a tape against the registries: factors on the exact
UTC day, the T-bill rate carried forward from the last observation.

## Dataset catalog (D-07)

The `catalog` feature discovers every dataset under a data root and emits
the `quant.catalog.v1` estate.data envelope (`docs/data-catalog.json`,
rendered as `docs/data-catalog.md` for the apex `/data` page). Each entry
records name, kind (`tape` / `hl` / `registry` / `fixtures`), envelope
kind, path, span (first/last timestamp, rows), and provenance (source,
recorded fetch time, SHA-256). Entries are sorted by path, so an
unchanged root regenerates identical bytes.

`validate` is a gate, not a snapshot: it rebuilds the catalog from disk
and exits nonzero on any hash, span, kind, missing, unexpected,
duplicate, or unsorted-entry drift.

```bash
cargo run --features catalog --example catalog_tool -- \
  build /fast/quant-data --out docs/data-catalog.json --md docs/data-catalog.md
cargo run --features catalog --example catalog_tool -- \
  validate /fast/quant-data docs/data-catalog.json
```
