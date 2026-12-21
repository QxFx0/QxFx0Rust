#!/usr/bin/env python3
"""Fail closed: historical P1 generator for the legacy core-concepts-v1 pack.

This script predates the tracked curated packs. It reads the legacy
`data/concepts/concepts-v1.json` registry and an older argued-topics TSV
shape, so running it against the current tree would fail or overwrite
curated content in `data/packs/philosophy-core-v1`. Content additions go
through reviewed editorial wave ledgers (`tools/editorial_wave.py`); derived
packs are verified with `scripts/build_thematic_packs.py --check`.
"""

import sys


def main() -> int:
    print(
        "refusing to run: scripts/build_core_pack.py is a historical P1 "
        "generator for the legacy core-concepts-v1 registry and would "
        "clobber data/packs/philosophy-core-v1; use tools/editorial_wave.py "
        "for reviewed additions and scripts/build_thematic_packs.py --check "
        "for derived pack verification",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    sys.exit(main())
