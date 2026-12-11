#!/usr/bin/env python3
"""Generate TermSet (IN [...]) and missing-term lookup benchmark queries.

Mirrors the heavy OR chains from queries-union-policy.txt and queries-prod-logs.txt
using native `field:IN [t1 t2 ...]` syntax (Tantivy TermSetQuery / Lucene TermInSetQuery)
so OR vs IN can be compared directly, plus missing-term point/set lookups.

Usage:
    python3 tools/generate_termset_queries.py -o queries-termset.txt
"""

import argparse
import json
from pathlib import Path
import sys

WIKI_VOCAB_100K = (Path(__file__).resolve().parent / "wiki_vocab_100k.txt").read_text().splitlines()
assert len(WIKI_VOCAB_100K) == 100_000

WIKI_VOCAB_FIELDS = {
    "str_uniform_card10000",
    "str_zipf_card10000",
    "str_uniform_card100000",
    "str_zipf_card100000",
}

WIKIPEDIA_WORDS = (
    "the of and in to a is was for on with as by at from it an that are be "
    "this which or also his has were its have not one their but first been new "
    "they he who had two other after all can time more into than only some "
    "over most such during when these between used there under city year where "
    "world through about part years many states known made people later "
    "including both name three state use before out became may university war "
    "north south born national united called number"
).split()

UNION_FIELDS = (
    ("str_uniform_card100", 100),
    ("str_uniform_card1000", 1_000),
    ("str_uniform_card10000", 10_000),
    ("str_zipf_card10000", 10_000),
    ("body", len(WIKIPEDIA_WORDS)),
)

TS_10PCT = "date_noisy_asc:[2000-06-01T00:00:00Z TO 2000-07-20T23:59:59Z]"
TS_50PCT = "date_noisy_asc:[2000-03-01T00:00:00Z TO 2000-11-05T23:59:59Z]"


def vocab_terms(field: str, start: int, count: int) -> list[str]:
    if field == "body":
        return WIKIPEDIA_WORDS[start : start + count]
    if field in WIKI_VOCAB_FIELDS:
        return WIKI_VOCAB_100K[start : start + count]
    return [f"v{i:04d}" for i in range(start, start + count)]


def generate_entries() -> list[dict]:
    entries = []

    # 1. Direct IN [...] mirrors of union-policy heavy OR chains
    for field, _card in UNION_FIELDS:
        source_tag = "wikipedia" if field == "body" else "generated"
        for width in (8, 16, 53, 80):
            terms = vocab_terms(field, 0, width)
            in_expr = f"{field}:IN [{' '.join(terms)}]"
            for retention in (1, 10, 100, 10_000):
                if retention == 1:
                    q = in_expr
                    tags = [
                        "termset",
                        "in_list",
                        "union_policy_mirror",
                        source_tag,
                        "union",
                        "flat_union",
                        f"field:{field}",
                        f"width:{width}",
                        "retain:1of1",
                    ]
                else:
                    q = f"+({in_expr}) +nested_filter_card{retention}:v0000"
                    tags = [
                        "termset",
                        "in_list",
                        "union_policy_mirror",
                        source_tag,
                        "union",
                        "nested",
                        "intersection",
                        f"field:{field}",
                        f"width:{width}",
                        f"retain:1of{retention}",
                    ]
                entries.append({"query": q, "tags": tags})

    # 2. High-width IN [...] sets (256 and 1000 terms) on high-cardinality fields
    for field in ("str_uniform_card10000", "str_uniform_card100000", "str_zipf_card100000"):
        for width in (256, 1000):
            terms = vocab_terms(field, 0, width)
            in_expr = f"{field}:IN [{' '.join(terms)}]"
            entries.append(
                {
                    "query": in_expr,
                    "tags": [
                        "termset",
                        "in_list",
                        "generated",
                        "union",
                        "flat_union",
                        f"field:{field}",
                        f"width:{width}",
                    ],
                }
            )
            entries.append(
                {
                    "query": f"+({in_expr}) +nested_filter_card100:v0000",
                    "tags": [
                        "termset",
                        "in_list",
                        "generated",
                        "union",
                        "nested",
                        "intersection",
                        f"field:{field}",
                        f"width:{width}",
                        "retain:1of100",
                    ],
                }
            )

    # 3. Direct IN [...] mirrors of prod-logs date-range + heavy OR / negated OR chains
    for field, width, ts_expr, ts_tag in (
        ("str_uniform_card100", 20, TS_10PCT, "ts_window:10%"),
        ("str_uniform_card1000", 50, TS_50PCT, "ts_window:50%"),
        ("str_uniform_card1000", 100, TS_10PCT, "ts_window:10%"),
    ):
        terms = vocab_terms(field, 0, width)
        in_expr = f"{field}:IN [{' '.join(terms)}]"
        entries.append(
            {
                "query": f"+{ts_expr} +({in_expr})",
                "tags": [
                    "termset",
                    "in_list",
                    "prod_logs_mirror",
                    "date_range",
                    "intersection",
                    "union",
                    "nested",
                    ts_tag,
                    f"field:{field}",
                    f"width:{width}",
                ],
            }
        )
        entries.append(
            {
                "query": f"+{ts_expr} +str_uniform_card10:v0000 -({in_expr})",
                "tags": [
                    "termset",
                    "in_list",
                    "prod_logs_mirror",
                    "date_range",
                    "negated",
                    "nested_not",
                    ts_tag,
                    f"field:{field}",
                    f"width:{width}",
                ],
            }
        )

    # 4. Missing-term point lookups (before-min, mid-dictionary, after-max)
    single_misses = [
        ("body", "000absentterm", "before_min", "wikipedia"),
        ("body", "mmmnonexistentterm", "mid", "wikipedia"),
        ("body", "zzznonexistentterm", "after_max", "wikipedia"),
        ("str_unique", "00000000-0000-7000-8000-000000000000", "before_min", "generated"),
        ("str_unique", "01942000-0000-7000-8000-000000000000", "mid", "generated"),
        ("str_unique", "ffffffff-ffff-7fff-bfff-ffffffffffff", "after_max", "generated"),
        ("str_alnum", "aaa_absent_00000", "before_min", "generated"),
        ("str_alnum", "mid_absent_55555", "mid", "generated"),
        ("str_alnum", "zzz_absent_99999", "after_max", "generated"),
        ("str_uniform_card10000", "000missing", "before_min", "generated"),
        ("str_uniform_card10000", "mmmissing", "mid", "generated"),
        ("str_uniform_card10000", "zzzmissing", "after_max", "generated"),
        ("str_uniform_card100000", "000missing", "before_min", "generated"),
        ("str_uniform_card100000", "mmmissing", "mid", "generated"),
        ("str_uniform_card100000", "zzzmissing", "after_max", "generated"),
        ("str_zipf_card100000", "mmmissing", "mid", "generated"),
    ]
    for field, term, pos, src in single_misses:
        entries.append(
            {
                "query": f"{field}:{term}",
                "tags": ["missing_term", "zero_hits", "term", src, f"field:{field}", f"miss_pos:{pos}"],
            }
        )

    # Intersected missing terms (common clause + absent term)
    entries.extend(
        [
            {
                "query": "+body:the +body:zzznonexistentterm",
                "tags": ["missing_term", "zero_hits", "intersection", "wikipedia", "field:body"],
            },
            {
                "query": f"+{TS_10PCT} +str_uniform_card100000:mmmissing",
                "tags": ["missing_term", "zero_hits", "intersection", "date_range", "generated", "field:str_uniform_card100000"],
            },
            {
                "query": f"+{TS_50PCT} +str_unique:01942000-0000-7000-8000-000000000000",
                "tags": ["missing_term", "zero_hits", "intersection", "date_range", "generated", "field:str_unique"],
            },
        ]
    )

    # Missing-term TermSet / IN [...] lookups (100% miss and 90% miss / 10% hit)
    for field in ("str_uniform_card100000", "str_zipf_card100000"):
        for width in (8, 64, 512):
            miss_terms = [f"miss_{i:04d}_xyz" for i in range(width)]
            entries.append(
                {
                    "query": f"{field}:IN [{' '.join(miss_terms)}]",
                    "tags": [
                        "termset",
                        "in_list",
                        "missing_term",
                        "zero_hits",
                        "miss_rate:100%",
                        "generated",
                        f"field:{field}",
                        f"width:{width}",
                    ],
                }
            )
        for width in (64, 512):
            n_hits = max(1, width // 10)
            n_miss = width - n_hits
            mixed = vocab_terms(field, 100, n_hits) + [f"miss_{i:04d}_xyz" for i in range(n_miss)]
            entries.append(
                {
                    "query": f"{field}:IN [{' '.join(mixed)}]",
                    "tags": [
                        "termset",
                        "in_list",
                        "missing_term",
                        "miss_rate:90%",
                        "generated",
                        f"field:{field}",
                        f"width:{width}",
                    ],
                }
            )

    return entries


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate TermSet and missing-term queries.")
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
