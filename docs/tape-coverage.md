# ETF tape coverage (quant D-02)

Data root: `/fast/quant-data/tapes` (outside this repo; only this manifest
is committed). Ingestion: `scripts/fetch_etf_tapes.py <etf-database.json>
<out-dir>` pulls 5y daily OHLCV from the Yahoo chart API into
`quant.tape.v1` envelopes. Universe source: the estate
`etf-database.json` (89 entries).

## Summary

| Universe entries | Unique tickers | Taped | Documented unavailable | Unknown |
|---|---|---|---|---|
| 89 | 86 (3 duplicates: EIS, EWO, EWT) | 85 | 1 (EWNZ) | 0 |

Every tape spans 1825 days (1254 trading days), last bar 2026-12-09.
Conformance: `cargo run --features json --example validate_tapes -- /fast/quant-data/tapes`
-> 85 tapes PASS (106590 candles), 0 FAIL.

`EWNZ` is not a tradable symbol: the Yahoo chart API answers "No data
found, symbol may be delisted" on both query hosts, and no EWNZ tape
exists anywhere in the fleet. The iShares MSCI New Zealand ETF actually
trades as `ENZL`, which is already in the universe with a tape, so New
Zealand exposure is covered. This is a documented finding, not an open
gap.

## Gap detection

`cargo run --features json --example gap_report -- /fast/quant-data/tapes`

- 85 tapes, 1254 bars each, span 2021-12-10 .. 2026-12-09, one shared
  calendar (the union of tape days equals every tape's day set).
- 50 weekday exchange closures in the span (NYSE holidays incl. observed
  shifts and the 2025-01-09 Carter funeral).
- `detect_gaps(ignore_weekends = true)`: 4250 gaps, all of them exactly
  closure days; 0 detector false positives, 0 real data gaps.
  Verdict: PASS.

Weekend handling: for daily tapes Sat/Sun are skipped (Monday-based
weekday from the unix day number; epoch day 0 is a Thursday). Holidays
are deliberately not skipped: they are reported as gaps and classified
against the shared calendar, so "gap report clean" means no gap outside
a known closure. Fixed in this change: the old weekend check used the
wrong weekday offset and reported every Friday -> Monday hop as a gap
(215 false gaps per tape); daily comparisons are now day-granular so
DST-shifted weekends (71h/73h) are not gaps either.

Incremental updates: re-running the fetch script refreshes the whole 5y
window per symbol. Hazard: it writes `catalog.json` into the output
directory's parent, which overwrites the `/fast/quant-data` dataset
index; keep a copy or regenerate it afterwards. EWNZ will always appear
in that catalog's `failed` map.

## Universe table

| Ticker | Status | Reason |
|---|---|---|
| SPY | tape |  |
| QQQ | tape |  |
| VTI | tape |  |
| VOO | tape |  |
| IVV | tape |  |
| AGG | tape |  |
| BND | tape |  |
| GLD | tape |  |
| IAU | tape |  |
| SLV | tape |  |
| VT | tape |  |
| VXUS | tape |  |
| EFA | tape |  |
| VWO | tape |  |
| EEM | tape |  |
| VEA | tape |  |
| IEF | tape |  |
| TLT | tape |  |
| LQD | tape |  |
| HYG | tape |  |
| XLF | tape |  |
| XLK | tape |  |
| XLV | tape |  |
| XLE | tape |  |
| XLI | tape |  |
| XLP | tape |  |
| XLY | tape |  |
| XLU | tape |  |
| XLRE | tape |  |
| XLB | tape |  |
| XLC | tape |  |
| ARKK | tape |  |
| SMH | tape |  |
| SOXX | tape |  |
| IBB | tape |  |
| VUG | tape |  |
| VTV | tape |  |
| VB | tape |  |
| VO | tape |  |
| DIA | tape |  |
| IWM | tape |  |
| QQQM | tape |  |
| SCHD | tape |  |
| VYM | tape |  |
| NOBL | tape |  |
| SPHD | tape |  |
| HDV | tape |  |
| RSP | tape |  |
| QUAL | tape |  |
| MTUM | tape |  |
| VLUE | tape |  |
| USMV | tape |  |
| BNDX | tape |  |
| TIP | tape |  |
| VCSH | tape |  |
| VGSH | tape |  |
| EWT | tape |  |
| EWJ | tape |  |
| EWZ | tape |  |
| INDA | tape |  |
| EWW | tape |  |
| EWT | tape | duplicate database entry (already ingested) |
| EWY | tape |  |
| EPOL | tape |  |
| THD | tape |  |
| TUR | tape |  |
| EZA | tape |  |
| EIS | tape |  |
| ILF | tape |  |
| EWN | tape |  |
| EWO | tape |  |
| EWP | tape |  |
| EIRL | tape |  |
| ENZL | tape |  |
| EPU | tape |  |
| EIS | tape | duplicate database entry (already ingested) |
| EWM | tape |  |
| EWNZ | unavailable | Yahoo chart API: Not Found, symbol may be delisted; no EWNZ tape exists; NZ exposure is covered by ENZL |
| EWO | tape | duplicate database entry (already ingested) |
| SPGP | tape |  |
| RPV | tape |  |
| RPD | tape |  |
| VFMF | tape |  |
| DGRW | tape |  |
| IWB | tape |  |
| IWF | tape |  |
| IWD | tape |  |
| EFV | tape |  |
| EFG | tape |  |
