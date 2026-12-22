# Data lifecycle: `/fast` (quant roadmap D-06)

Status: ACTIVE. Owner: quant lane UU4. Tooling: `lifecycle` feature of
tape-kit (`examples/lifecycle_tool.rs`), catalog (D-07), and the root
checksum manifest.

`/fast` is the volatile compute volume (`nvme0n1p2`, btrfs, `nofail`
mount). It holds rebuildable working state, not primary storage: nothing
on it may be load-bearing for a running service, and the durable copies
of precious data live on the NAS. This document records the measured
layout, the retention policy per storage class, the checksum scheme, and
the crash-recovery behavior.

## Measured layout

Measured 2026-12-22 with `du -sh /fast/* | sort -h` and
`df -h /fast`: 931 GiB volume, 662 GiB used, 268 GiB available (72%).
`du` skips the root-only subtrees, which the lifecycle report counts
as unreadable dirs instead: `/fast/docker` and `/fast/ollama/.nv` on
2026-12-22, 2 in total.

| Path | Size | Class |
| --- | ---: | --- |
| `data/` | 220G | research (training corpora and runs: `lichess/` 109G, `shards/` 47G, `chessbench/` 45G, `runs/` 12G) |
| `cargo-target/` | 150G | build-cache |
| `skygauge-vh/` | 143G | unknown (owner review) |
| `trade-tester-data/` | 106G | capture (must-keep; `hl/` 18G, `archive/` 14G, `parquet/` 4.0G) |
| `lean-audit/` | 90G | unknown (owner review) |
| `reggap/` | 62G | unknown (owner review) |
| `quant-data/` | 30G | mixed quant root (see below) |
| `cargo-target-kestrel/` | 20G | build-cache |
| `cargo-target-tachyon/`, `cargo-target-tachyon-staging/` | 19G each | build-cache |
| `ollama/` | 18G | model-cache |
| `ocis-mirror/` | 18G | mirror |
| `trade-tester-archive/` | 18G | capture (retired) |
| `cargo-target-ii2/` | 14G | build-cache |
| `cargo-target-blocmarket/` | 12G | build-cache |
| `sccache/` | 11G | build-cache |

`du` reports disk blocks per path, so shared extents (reflinks,
snapshots, hardlinks) are counted once per path and the column can sum
above `df`'s used figure. The lifecycle report deduplicates hardlinks by
inode but cannot see reflinks; on 2026-12-22 it measured 1,960,003 files,
1.0 TiB logical across 76 units (2 overdue, 2 unreadable directories).
Treat `df` as the volume truth and per-path sizes as an upper bound.

### Quant data root (`/fast/quant-data`, 30G)

Reported by `lifecycle_tool report /fast/quant-data --depth 2` on
2026-12-22 (293 files, 29.9 GiB):

| Unit | Files | Size | Class |
| --- | ---: | ---: | --- |
| `tapes/` | 85 | 9.5 MiB | quant-tape (ETF daily OHLCV) |
| `tapes-hl/` | 194 | 11.4 MiB | quant-tape (Hyperliquid perps hourly) |
| `factors/` | 2 | 1.5 MiB | quant-registry (Fama-French, FRED DTB3) |
| `lichess/` | 4 | 28.7 GiB | foreign (raw PGN, D-05) |
| `lichess/shards/` | 4 | 1.1 GiB | foreign (D-05 shards) |
| `.` (meta) | 2 | 39.5 KiB | quant-meta (`catalog.json`, `MANIFEST.json`) |
| `.` (raw) | 2 | 357.3 KiB | quant-raw (`ff-daily.zip`, `fred-dgs3mo.csv`) |

## Directory map

- `quant-data/tapes/` - one `quant.tape.v1` envelope per ETF, daily
  OHLCV, fixed-point prices. Regenerable with `scripts/fetch_etf_tapes.py`.
- `quant-data/tapes-hl/` - Hyperliquid perps hourly tapes. Regenerable
  from the HL API with `scripts/import_hl_tapes.py`.
- `quant-data/factors/` - keyed, versioned, provenance-stamped registry
  envelopes (`quant.registry.v1`, `quant.factors.v1`, `quant.rates.v1`).
- `quant-data/lichess/` - raw Lichess PGN dump plus derived shards,
  owned by D-05 (`latent-oracle-data`), not by this package.
- `quant-data/catalog.json` - dataset summary envelope (patterns,
  counts, consumers). It predates the `entries` catalog format and is
  not usable as a checksum source; `MANIFEST.json` and the committed
  `docs/data-catalog.json` are.
- `quant-data/MANIFEST.json` - the per-file checksum ledger
  (`quant.data-manifest.v1`, see below).
- `quant-data/*.zip`, `*.csv` - raw publisher payloads kept for
  reproducibility of a registry rebuild.
- `trade-tester-data/` - live capture streams, journals, derived
  parquet, strategy/results databases. One-shot market observations:
  the source cannot be replayed.
- `trade-tester-archive/` - retired captures moved off the hot root.
- `data/` - model-training corpora and run outputs (not quant-owned).
- `cargo-target*/`, `sccache/` - compiler output, rebuildable.
- `docker/`, `worktrees/`, `bin/`, `tools/` - runtime state (the docker
  data-root is root-only).
- `ollama/`, vendor and mirror dirs - re-pullable or re-syncable.
- Everything else - unclassified until its owner assigns a class.

## Retention policy

Classes come from `classify_path`; retention from `RETENTION_POLICIES`
in `src/lifecycle.rs`. `keep_days` is an idle deadline measured from the
newest write in the unit, and it applies only where the class is
regenerable. Nothing here deletes anything: the report flags `OVERDUE`
and the operator decides.

| Class | Regenerable | Retention | Justification |
| --- | --- | --- | --- |
| quant-tape | yes | 30d idle | Rebuilt from source by the ingest scripts; superseded snapshots are cheap to drop. |
| quant-registry | yes | 30d idle | Publisher payloads refetchable; regenerate with `registry_tool`. |
| quant-raw | yes | 90d idle | ZIP/CSV can be refetched; kept long enough to reproduce a registry rebuild. |
| quant-meta | yes | 30d idle | Derived by `catalog_tool` and `quant-data-checksum.py`. |
| fixture | yes | keep | Tiny committed test assets, not runtime data. |
| foreign | no | never | Owned by another package (lichess shards, D-05). |
| capture | no | keep forever | Recorded market captures cannot be recreated. |
| research | no | manual | Training runs and downloaded corpora are expensive or irreproducible. |
| build-cache | yes | 14d idle | Cargo and sccache rebuild from source. |
| scratch | yes | 1d | Temporary by definition; the janitor reaps idle scratch dirs. |
| mirror | yes | 30d idle | Re-syncable from upstream. |
| model-cache | yes | 90d idle | Weights can be downloaded again. |
| runtime | no | manual | Docker state, worktrees (may hold uncommitted work), tools. |
| log | yes | 30d | Rotate; a month is enough for an incident trail. |
| unknown | no | manual | Unclassified: review before any deletion. |

The principle: **regenerable data is a cache, captures are the asset.**
Tapes, factors, shards, and build output can be recreated from a
recorded source and a script. Exchange captures and journals cannot be
replayed, so they are kept forever (cold copies move to
`trade-tester-archive` then the NAS). Delete a regenerable dataset only
after a successful rebuild and a clean `check`.

## Checksums

Every dataset is identified by the SHA-256 of its bytes, recorded in two
envelopes:

- `docs/data-catalog.json` (`quant.catalog.v1`, committed, 281 entries)
  - per-dataset sha256 plus span, kind, source, and fetch time. Built by
  `catalog_tool build /fast/quant-data`. Regenerates identical bytes for
  an unchanged root.
- `/fast/quant-data/MANIFEST.json` (`quant.data-manifest.v1`, 284
  files) - per-file sha256 and size, written by
  `engineering-standards/scripts/quant-data-checksum.py`. This is the
  ledger that covers raw payloads and meta envelopes too.

The gate re-hashes the disk and compares both sources:

```bash
cargo run --features lifecycle --example lifecycle_tool -- \
  check /fast/quant-data docs/data-catalog.json \
  --manifest /fast/quant-data/MANIFEST.json
```

It exits nonzero on catalog drift (hash, span, kind, missing, orphan,
duplicate, unsorted) or manifest drift (missing, unreadable, size,
hash). Last sweep 2026-12-22: PASS, 281 catalog and 284 manifest entries,
0 drift.

## Crash recovery

### Atomic publish

A writer must never leave a half-written dataset at its final path.
The pattern: write a sibling temp file in the same directory, fsync it,
`rename` it over the target, then fsync the directory. `atomic-write-kit`
is the estate standard for this; tape-kit's own tools use the same
tmp+rename shape (`write_atomic` in `examples/catalog_tool.rs`).

### What a partially written tape looks like

| Failure | On-disk shape | How it is detected |
| --- | --- | --- |
| Crash mid-write, no rename | truncated JSON | `Unrecognized` / `BadEntry` hard error from catalog discovery; `validate_tapes` parse error |
| Crash after rename of bad bytes | valid JSON, fewer candles | catalog `SpanMismatch` + `HashMismatch`; manifest `SizeMismatch` + `HashMismatch` |
| Wrong file renamed into place | valid envelope of another kind | catalog `Unrecognized` (kind mismatch) |
| Leftover temp file | `*.tmp` beside the dataset | catalog discovery hard error in a typed dir; orphan for the manifest walk |
| Zero-length file | empty | JSON parse error |

A truncated tape is a hard discovery failure, not silent drift: the
2026-12-22 drill below shows `check` refusing the root. That is
intentional - an unparseable dataset means the dataset set is corrupt,
and the gate must stop rather than report a partial picture.

### Restore drill (2026-12-22, scratch copy)

One real tape (`tapes/SPY-1d.json`) was copied to a scratch root with a
generated catalog and a checksum manifest, then corrupted and restored:

1. Clean copy: `check` PASS, exit 0.
2. `truncate -s 1000` the tape: `check` fails with
   `Catalog(Unrecognized { path: "tapes/SPY-1d.json", kind: "<not-an-estate-envelope>" })`,
   exit 1.
3. Copy the source tape back: `check` PASS, exit 0.

Recovery for regenerable classes is a re-ingest; for captures it is a
restore from `trade-tester-archive` or the NAS followed by a manifest
verification before the data is trusted again. Never restore into place
without re-running `check` afterwards.

## Tooling

```bash
# Operator view: size, age, class, retention status per unit.
lifecycle_tool report <root> [--depth N] [--now <unix-secs>]

# Gate: catalog drift + manifest checksums. Exit nonzero on drift.
lifecycle_tool check <root> <catalog.json> [--manifest <MANIFEST.json>]
```

The report is deterministic for a fixed `--now`. Unreadable subtrees
are counted and skipped rather than aborting the whole report:
`/fast/docker` and `/fast/ollama/.nv` are root-only, so the 2026-12-22
volume report shows 2 unreadable dirs. That same report flags two units
`OVERDUE`: `ocis-mirror` (108d idle, mirror) and `tmp` (4d idle, scratch).
