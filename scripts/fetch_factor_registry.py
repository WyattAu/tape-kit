#!/usr/bin/env python3
"""D-04: fetch the raw Fama-French daily-factor and FRED DTB3 payloads.

Network path only: this script downloads and unpacks the Dartmouth ZIP
and saves the FRED CSV. Parsing, normalizing, checksumming and storing
is the Rust registry (`cargo run --features registry --example
registry_tool`), which computes the SHA-256 provenance from the raw
bytes itself.

Usage: fetch_factor_registry.py <raw-dir>
"""
import io
import pathlib
import sys
import urllib.request
import zipfile

FF_URL = ("https://mba.tuck.dartmouth.edu/pages/faculty/ken.french/ftp/"
          "F-F_Research_Data_Factors_daily_CSV.zip")
FRED_URL = "https://fred.stlouisfed.org/graph/fredgraph.csv?id=DTB3"
UA = {"User-Agent": "wyatt-quant-registry/0.1"}


def get(url):
    req = urllib.request.Request(url, headers=UA)
    return urllib.request.urlopen(req, timeout=60).read()


def main():
    out = pathlib.Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    archive = zipfile.ZipFile(io.BytesIO(get(FF_URL)))
    members = [n for n in archive.namelist() if n.lower().endswith(".csv")]
    if not members:
        sys.exit(f"no CSV inside {FF_URL}")
    daily = next((n for n in members if "daily" in n.lower()), members[0])
    (out / pathlib.Path(daily).name).write_bytes(archive.read(daily))
    (out / "DTB3.csv").write_bytes(get(FRED_URL))
    print(f"wrote {out / pathlib.Path(daily).name} and {out / 'DTB3.csv'}")


if __name__ == "__main__":
    main()
