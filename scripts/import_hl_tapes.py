#!/usr/bin/env python3
"""D-03: Hyperliquid candle JSONL -> tape-kit envelopes.

Input: trade-tester's `data/hl/candles-<interval>-<COIN>.jsonl`, one row
per bar: {"coin","t","o","h","l","c","v","n"} with float prices.

Output: quant.tape.v1 envelopes named `<COIN>-<interval>.json`, prices as
i64 fixed-point @1e8 (N-01: no floats on the money-path storage layer).

Usage: import_hl_tapes.py <hl-data-dir> <out-dir>
"""
import glob
import json
import os
import pathlib
import sys

SCALE = 10 ** 8


def fixed(x: float) -> int:
    # HL prices carry <= 6 decimals; @1e8 is exact for them
    return int(round(x * SCALE))


def main() -> None:
    src_dir, out_dir = sys.argv[1], pathlib.Path(sys.argv[2])
    out_dir.mkdir(parents=True, exist_ok=True)
    files = sorted(glob.glob(os.path.join(src_dir, "candles-*-*.jsonl")))
    ok, skipped = 0, 0
    for f in files:
        base = os.path.basename(f)[len("candles-"):-len(".jsonl")]
        interval, coin = base.split("-", 1)
        rows = []
        for line in open(f):
            line = line.strip()
            if not line:
                continue
            r = json.loads(line)
            rows.append({"ts": int(r["t"]), "o": fixed(r["o"]), "h": fixed(r["h"]),
                         "l": fixed(r["l"]), "c": fixed(r["c"]),
                         "v": int(round(r["v"]))})
        rows.sort(key=lambda r: r["ts"])
        # dedupe on ts (re-subscribes can repeat the last bar)
        deduped, prev = [], None
        for r in rows:
            if r["ts"] != prev:
                deduped.append(r)
                prev = r["ts"]
        if not deduped:
            skipped += 1
            continue
        env = {"fmt": "estate.data", "ver": 1, "kind": "quant.tape.v1",
               "updatedAt": "2026-12-10T00:00:00Z",
               "data": {"meta": {"symbol": coin, "timeframe": interval,
                                 "source": "ingest:hl", "price_scale": SCALE},
                        "candles": deduped}}
        (out_dir / f"{coin}-{interval}.json").write_text(json.dumps(env, separators=(",", ":")))
        ok += 1
    print(f"converted {ok} tapes ({skipped} empty) from {len(files)} files into {out_dir}")


if __name__ == "__main__":
    main()
