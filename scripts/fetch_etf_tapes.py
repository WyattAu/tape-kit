#!/usr/bin/env python3
"""D-02: fetch 5y daily OHLCV for the estate ETF universe into tape-kit
envelopes (quant.tape.v1). Python writer + Rust reader conformance is
validated via examples/validate_tapes.rs (N-02 pattern).

Usage: fetch_etf_tapes.py <etf-database.json> <out-dir>
"""
import json, sys, time, urllib.request, datetime, pathlib

SCALE = 10**8
UA = {"User-Agent": "Mozilla/5.0 wyatt-tape-ingest/0.1"}

def to_fixed(x): return int(round(x * SCALE))

def fetch(sym):
    url = f"https://query1.finance.yahoo.com/v8/finance/chart/{sym}?range=5y&interval=1d"
    req = urllib.request.Request(url, headers=UA)
    return json.loads(urllib.request.urlopen(req, timeout=20).read())

def main():
    db_path, out = sys.argv[1], pathlib.Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    db = json.loads(db_path.read_text()) if hasattr(db_path, "read_text") else json.load(open(db_path))
    symbols = [e["ticker"] for e in db]
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    ok, failed, seen = [], [], {}
    for sym in symbols:
        if sym in seen:
            continue  # dedupe on ingest (the etf-db carries 3 duplicate entries)
        seen[sym] = True
        try:
            res = fetch(sym)["chart"]["result"][0]
            ts = res["timestamp"]; q = res["indicators"]["quote"][0]
            candles = []
            for j, t in enumerate(ts):
                o, h, l, c, v = (q[k][j] for k in ("open", "high", "low", "close", "volume"))
                if None in (o, h, l, c):
                    continue
                candles.append({"ts": t*1000, "o": to_fixed(o), "h": to_fixed(h),
                                "l": to_fixed(l), "c": to_fixed(c), "v": int(v or 0)})
            env = {"fmt": "estate.data", "ver": 1, "kind": "quant.tape.v1", "updatedAt": now,
                   "data": {"meta": {"symbol": sym, "timeframe": "1d", "source": "ingest:yahoo",
                                     "price_scale": SCALE},
                            "candles": candles}}
            (out / f"{sym}-1d.json").write_text(json.dumps(env, separators=(",", ":")))
            ok.append(sym)
        except Exception as e:
            failed.append((sym, str(e)[:60]))
        time.sleep(0.6)
    catalog = {"fmt": "estate.data", "ver": 1, "kind": "quant.catalog.v1", "updatedAt": now,
               "data": {"universe": "etf", "tapes": [{"symbol": s} for s in ok], "failed": dict(failed)}}
    (out.parent / "catalog.json").write_text(json.dumps(catalog, indent=1))
    print(f"ok: {len(ok)} failed: {failed}")

if __name__ == "__main__":
    main()
