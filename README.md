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
