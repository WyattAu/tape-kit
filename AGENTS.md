# AGENTS.md — tape-kit

Market data tape format (D-01 of the quant workshop). L0 estate kit.

## Hard rules

1. **No floats on the money-path storage layer.** Prices are i64 at
   PRICE_SCALE (1e8). Any float introduction is a spec violation.
2. Every public constructor validates (checked arithmetic — the
   OhlcInvariant/Overflow errors exist for this).
3. Breaking changes to the envelope (`quant.tape.v1`) bump the
   envelope version, never mutate v1 semantics.
4. CI is the shared rust-kit workflow, tier a. Never run heavy builds
   locally; CI only.
5. **Registry series (D-04) are statistics, not money.** `quant.registry.v1`
   entries store `f64` factor/rate values compared with the documented
   tolerance (`SERIES_ATOL`/`SERIES_RTOL`, NUMERIC-STANDARD NS-19..NS-25);
   a missing published value is `None`, never zero. Provenance (source
   URL, fetch time, SHA-256) is stamped from the raw payload bytes.

## Known traps

- GitHub create-tree rejects EMPTY tree arrays — build blob first,
  then a tree WITH entries (hit during landing provisioning).
- Daily-tape gap detection must be weekend-aware or equity tapes
  report false gaps every Monday.
