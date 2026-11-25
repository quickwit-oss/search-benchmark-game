#!/usr/bin/env python3
"""Generate queries-range-intersection.txt from tantivy's bool_queries_with_range matrix.

Covers 19 (term_selectivity, range_selectivity) pairs across both `uniform` and
`clustered` (3-octave AR(1) bursty) term layouts and all 4 numeric fields
(`num_rand`, `num_asc`, `num_rand_fast`, `num_asc_fast`), plus 3 `range ∩ range`
queries (`num_rand_fast AND num_asc_fast`).
"""

import json
from pathlib import Path

NUMERIC_NUM_VALUES = 1_000

SCENARIOS = [
    (0.0001, 0.8),
    (0.001, 0.8),
    (0.01, 0.8),
    (0.1, 0.8),
    (0.5, 0.8),
    (0.7, 0.8),
    (0.0001, 0.1),
    (0.001, 0.1),
    (0.01, 0.1),
    (0.1, 0.1),
    (0.5, 0.1),
    (0.7, 0.1),
    (0.0001, 0.0001),
    (0.001, 0.0001),
    (0.01, 0.0001),
    (0.1, 0.0001),
    (0.18, 0.0001),
    (0.5, 0.0001),
    (0.7, 0.0001),
]

TERM_TOKENS = {
    0.0001: ("p0d01pct", "0.01%"),
    0.001: ("p0d1pct", "0.1%"),
    0.01: ("p1pct", "1%"),
    0.1: ("p10pct", "10%"),
    0.18: ("p18pct", "18%"),
    0.5: ("p50pct", "50%"),
    0.7: ("p70pct", "70%"),
}

NUMERIC_FIELDS = [
    ("num_rand", "indexed_range", "dist:rand"),
    ("num_asc", "indexed_range", "dist:asc"),
    ("num_rand_fast", "fast_range", "dist:rand"),
    ("num_asc_fast", "fast_range", "dist:asc"),
]

LAYOUTS = [
    ("uniform", "term_uniform"),
    ("clustered", "term_clustered"),
]


def range_bounds(target: float) -> tuple[int, int, str]:
    count = max(1, round(target * NUMERIC_NUM_VALUES))
    actual_pct = count / NUMERIC_NUM_VALUES * 100.0
    label = f"{actual_pct:.0f}%" if actual_pct >= 1.0 else f"{actual_pct:.1f}%"
    return 0, count - 1, label


def build_queries() -> list[dict]:
    entries: list[dict] = []
    seen: set[str] = set()

    def add(query: str, tags: list[str]) -> None:
        if query in seen:
            raise ValueError(f"Duplicate query: {query}")
        seen.add(query)
        entries.append({"query": query, "tags": tags})

    for p_a, range_sel in SCENARIOS:
        token, term_label = TERM_TOKENS[p_a]
        low, high, range_label = range_bounds(range_sel)
        for layout, term_field in LAYOUTS:
            for num_field, range_kind, dist_tag in NUMERIC_FIELDS:
                query = f"+{term_field}:{token} +{num_field}:[{low} TO {high}]"
                tags = [
                    "range_intersection",
                    "intersection",
                    "term",
                    "range",
                    range_kind,
                    dist_tag,
                    f"field:{num_field}",
                    f"layout:{layout}",
                    f"term_selectivity:{term_label}",
                    f"range_selectivity:{range_label}",
                ]
                add(query, tags)

    seen_ranges: list[float] = []
    for _, range_sel in SCENARIOS:
        if range_sel not in seen_ranges:
            seen_ranges.append(range_sel)
    for range_sel in seen_ranges:
        low, high, range_label = range_bounds(range_sel)
        query = f"+num_rand_fast:[{low} TO {high}] +num_asc_fast:[{low} TO {high}]"
        tags = [
            "range_intersection",
            "range_and_range",
            "intersection",
            "range",
            "fast_range",
            f"range_selectivity:{range_label}",
        ]
        add(query, tags)

    return entries


def main() -> None:
    repo = Path(__file__).resolve().parent.parent
    out_path = repo / "queries-range-intersection.txt"
    entries = build_queries()

    existing: set[str] = set()
    for name in [
        "queries.txt",
        "queries-synthetic.txt",
        "queries-union-policy.txt",
        "queries-prod-logs.txt",
    ]:
        p = repo / name
        if p.exists():
            for line in p.read_text().splitlines():
                if line.strip():
                    existing.add(json.loads(line)["query"])
    overlap = [e["query"] for e in entries if e["query"] in existing]
    if overlap:
        raise SystemExit(f"Overlap with existing query files: {overlap[:5]}")

    with out_path.open("w") as f:
        for entry in entries:
            f.write(json.dumps(entry) + "\n")
    print(f"Wrote {len(entries)} queries to {out_path}")


if __name__ == "__main__":
    main()
