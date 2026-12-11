#!/usr/bin/env python3
"""Generate scored-query + non-scoring FILTER benchmark queries.

Each entry has a scored `"query"` and a separate non-scoring `"filter"` sent as
the 3rd tab-separated field to the engine (Tantivy ConstScoreQuery(0.0) / Lucene
BooleanClause.Occur.FILTER).

Usage:
    python3 tools/generate_filtered_queries.py -o queries-filtered.txt
"""

import argparse
import json
from pathlib import Path
import sys

WIKI_VOCAB_100K = (Path(__file__).resolve().parent / "wiki_vocab_100k.txt").read_text().splitlines()
assert len(WIKI_VOCAB_100K) == 100_000

TS_1PCT = "date_noisy_asc:[2000-06-01T00:00:00Z TO 2000-06-05T23:59:59Z]"
TS_10PCT = "date_noisy_asc:[2000-06-01T00:00:00Z TO 2000-07-20T23:59:59Z]"
TS_50PCT = "date_noisy_asc:[2000-03-01T00:00:00Z TO 2000-11-05T23:59:59Z]"

SCORED_QUERIES = [
    ("body:history", ["term", "wikipedia"], "single_term"),
    ("+body:united +body:states", ["intersection", "wikipedia"], "and2"),
    ("body:american OR body:british OR body:french", ["union", "wikipedia"], "or3"),
    ('body:"world war"', ["phrase", "wikipedia"], "phrase"),
    ('body:"united states"~2', ["sloppy_phrase", "phrase", "wikipedia"], "sloppy_phrase"),
    ("title:history OR body:history", ["union", "wikipedia"], "title_body"),
    ("MSM(2; body:united body:states body:american body:national body:history)", ["msm", "wikipedia"], "msm"),
]

FILTERS = [
    (TS_1PCT, ["date_range", "filter_sel:1%"], "ts_1pct"),
    (TS_10PCT, ["date_range", "filter_sel:10%"], "ts_10pct"),
    (TS_50PCT, ["date_range", "filter_sel:50%"], "ts_50pct"),
    ("num_rand:[0 TO 0]", ["range", "indexed_range", "filter_sel:0.1%"], "num_rand_0d1pct"),
    ("num_rand:[0 TO 99]", ["range", "indexed_range", "filter_sel:10%"], "num_rand_10pct"),
    ("num_rand:[0 TO 799]", ["range", "indexed_range", "filter_sel:80%"], "num_rand_80pct"),
    ("num_rand_fast:[0 TO 99]", ["range", "fast_range", "filter_sel:10%"], "num_rand_fast_10pct"),
    ("num_asc_fast:[0 TO 49]", ["range", "fast_range", "filter_sel:10%"], "num_asc_fast_10pct"),
    ("str_uniform_card10:v0000", ["term", "filter_sel:10%"], "card10_eq"),
    ("str_uniform_card100:v0000", ["term", "filter_sel:1%"], "card100_eq"),
    (
        "str_uniform_card100:IN [" + " ".join(f"v{i:04d}" for i in range(10)) + "]",
        ["termset", "in_list", "filter_sel:10%"],
        "card100_in10",
    ),
    (
        "str_uniform_card1000:IN [" + " ".join(f"v{i:04d}" for i in range(50)) + "]",
        ["termset", "in_list", "filter_sel:5%"],
        "card1000_in50",
    ),
    ("optional_10pct:*", ["exists", "filter_sel:10%"], "exists_10pct"),
    ("optional_90pct:*", ["exists", "filter_sel:90%"], "exists_90pct"),
    (f"str_zipf_card100000:{WIKI_VOCAB_100K[0]}", ["term", "field:str_zipf_card100000", "filter_sel:50%"], "zipf100k_head"),
    (
        f"+{TS_10PCT} +str_uniform_card100:IN [" + " ".join(f"v{i:04d}" for i in range(20)) + "] -str_uniform_card10:v0000",
        ["date_range", "termset", "negated", "compound_filter"],
        "compound_log_filter",
    ),
]


def generate_entries() -> list[dict]:
    entries = []
    # Full grid for primary scored queries against core filters, plus targeted combos
    for q_idx, (q_expr, q_tags, q_kind) in enumerate(SCORED_QUERIES):
        for f_idx, (f_expr, f_tags, f_kind) in enumerate(FILTERS):
            # Include full cross-product for first 3 scored queries, and representative
            # subset for the rest to keep the suite compact (~76 queries).
            if q_idx >= 3 and f_kind not in {
                "ts_1pct",
                "ts_10pct",
                "ts_50pct",
                "num_rand_10pct",
                "num_rand_fast_10pct",
                "card100_in10",
                "exists_10pct",
                "compound_log_filter",
            }:
                continue
            tags = ["filtered_scored", f"scored:{q_kind}", f"filter:{f_kind}"]
            for t in q_tags + f_tags:
                if t not in tags:
                    tags.append(t)
            entries.append({"query": q_expr, "filter": f_expr, "tags": tags})
    return entries


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate scored+FILTER queries.")
    parser.add_argument("-o", "--output", default=None, help="Output file (default: stdout)")
    args = parser.parse_args()

    entries = generate_entries()
    out = open(args.output, "w") if args.output else sys.stdout
    try:
        for entry in entries:
            out.write(json.dumps(entry) + "\n")
    finally:
        if args.output:
            out.close()


if __name__ == "__main__":
    main()
