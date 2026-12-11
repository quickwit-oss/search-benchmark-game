#!/usr/bin/env python3
"""Run an engine's `make index` target and record indexing throughput, peak RSS,
and on-disk index footprint to `engines/<engine>/index_stats.json`.

Usage:
    python3 tools/record_index_stats.py <engine> [--corpus path/to/corpus.json]
"""

import argparse
from collections import defaultdict
import json
import os
from pathlib import Path
import resource
import subprocess
import sys
import time


def measure_dir_footprint(idx_dir: Path) -> tuple[int, dict[str, int]]:
    total = 0
    by_ext: dict[str, int] = defaultdict(int)
    if not idx_dir.exists():
        return 0, {}
    for root, _dirs, files in os.walk(idx_dir):
        for name in files:
            p = Path(root) / name
            try:
                sz = p.stat().st_size
            except OSError:
                continue
            total += sz
            ext = p.suffix if p.suffix else "(none)"
            by_ext[ext] += sz
    return total, dict(sorted(by_ext.items(), key=lambda kv: (-kv[1], kv[0])))


def count_corpus_docs(corpus_path: Path | None) -> int | None:
    if corpus_path is None or not corpus_path.exists():
        return None
    count = 0
    with corpus_path.open("rb") as f:
        for line in f:
            if line.strip():
                count += 1
    return count


def main() -> None:
    parser = argparse.ArgumentParser(description="Run and measure engine indexing.")
    parser.add_argument("engine", help="Engine directory name under engines/")
    parser.add_argument(
        "--corpus",
        default=os.environ.get("CORPUS"),
        help="Path to corpus JSONL (defaults to $CORPUS)",
    )
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    engine_dir = repo_root / "engines" / args.engine
    if not engine_dir.is_dir():
        raise SystemExit(f"Engine directory not found: {engine_dir}")

    t0 = time.monotonic()
    subprocess.run(["make", "index"], cwd=engine_dir, check=True)
    elapsed = time.monotonic() - t0

    ru = resource.getrusage(resource.RUSAGE_CHILDREN)
    # macOS reports ru_maxrss in bytes; Linux reports KiB.
    peak_rss_bytes = int(ru.ru_maxrss if sys.platform == "darwin" else ru.ru_maxrss * 1024)

    corpus_path = Path(args.corpus) if args.corpus else None
    num_docs = count_corpus_docs(corpus_path)
    docs_per_sec = round(num_docs / elapsed, 2) if (num_docs and elapsed > 0) else None

    idx_dir = engine_dir / "idx"
    total_bytes, by_ext = measure_dir_footprint(idx_dir)

    stats = {
        "engine": args.engine,
        "elapsed_seconds": round(elapsed, 3),
        "num_docs": num_docs,
        "docs_per_sec": docs_per_sec,
        "peak_rss_bytes": peak_rss_bytes,
        "index_size_bytes": total_bytes,
        "size_by_ext": by_ext,
    }
    out_path = engine_dir / "index_stats.json"
    out_path.write_text(json.dumps(stats, indent=2) + "\n")

    mb = total_bytes / (1024 * 1024)
    rss_mb = peak_rss_bytes / (1024 * 1024)
    rate_str = f", {docs_per_sec:.0f} docs/s" if docs_per_sec is not None else ""
    print(
        f"[index_stats] {args.engine}: {elapsed:.2f}s{rate_str}, "
        f"peak RSS {rss_mb:.1f} MiB, index {mb:.1f} MiB -> {out_path}"
    )


if __name__ == "__main__":
    main()
