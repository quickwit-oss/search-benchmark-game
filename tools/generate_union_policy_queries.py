#!/usr/bin/env python3
"""Generate union-policy benchmark queries in search-benchmark-game JSONL format.

Ports the deterministic workload selection from tantivy-query-benchmark's
`benches/union_policy.rs` and `benches/support/union_cases.rs`.

Usage:
    python3 tools/generate_union_policy_queries.py -o queries-union-policy.txt
    python3 tools/generate_union_policy_queries.py --seed 42 -o queries-union-policy-seed42.txt
    python3 tools/generate_union_policy_queries.py --syntax in -o queries-union-policy-in.txt
"""

import argparse
import json
from pathlib import Path
import sys

MASK64 = (1 << 64) - 1

ORIGINAL_WIDTHS = (2, 4, 8, 16, 53, 80)
SEEDED_WIDTHS = (2, 3, 4, 7, 8, 9, 12, 13, 16, 53, 80)
RETENTIONS = (1, 10, 100, 1000, 10000)

WIKI_VOCAB_100K = (Path(__file__).resolve().parent / "wiki_vocab_100k.txt").read_text().splitlines()
assert len(WIKI_VOCAB_100K) == 100_000

WIKI_VOCAB_FIELDS = {"str_uniform_card10000", "str_zipf_card10000", "str_uniform_card100000"}

WIKIPEDIA_WORDS = (
    "the of and in to a is was for on with as by at from it an that are be "
    "this which or also his has were its have not one their but first been new "
    "they he who had two other after all can time more into than only some "
    "over most such during when these between used there under city year where "
    "world through about part years many states known made people later "
    "including both name three state use before out became may university war "
    "north south born national united called number"
).split()

FIELDS = (
    ("str_uniform_card100", 100, 0),
    ("str_uniform_card1000", 1_000, 1),
    ("str_uniform_card10000", 10_000, 2),
    ("str_zipf_card10000", 10_000, 3),
    ("body", len(WIKIPEDIA_WORDS), 4),
)


def splitmix64_next(state: int) -> tuple[int, int]:
    state = (state + 0x9E3779B97F4A7C15) & MASK64
    value = state
    value = ((value ^ (value >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
    value = ((value ^ (value >> 27)) * 0x94D049BB133111EB) & MASK64
    value = (value ^ (value >> 31)) & MASK64
    return state, value


def term_order(length: int, seed: int | None, stream: int) -> list[int]:
    order = list(range(length))
    if seed is not None:
        state = (seed ^ ((stream * 0xD1B54A32D192ED03) & MASK64)) & MASK64
        for i in range(length - 1, 0, -1):
            state, rand_val = splitmix64_next(state)
            j = rand_val % (i + 1)
            order[i], order[j] = order[j], order[i]
    return order


def filter_value(cardinality: int, seed: int | None) -> int:
    if seed is None:
        return 0
    state = (seed ^ 0xA0761D6478BD642F ^ cardinality) & MASK64
    _, rand_val = splitmix64_next(state)
    return rand_val % cardinality


def format_query(field: str, terms: list[str], retention: int, filt: int, syntax: str) -> str:
    if syntax == "in":
        union_expr = f"{field}:IN [{' '.join(terms)}]"
    else:
        union_expr = f"{field}:({' OR '.join(terms)})"
    if retention == 1:
        return union_expr
    return f"+({union_expr}) +nested_filter_card{retention}:v{filt:04d}"


def generate_entries(seed: int | None, syntax: str) -> list[dict]:
    widths = SEEDED_WIDTHS if seed is not None else ORIGINAL_WIDTHS
    entries = []
    for field_name, vocab_len, stream in FIELDS:
        order = term_order(vocab_len, seed, stream)
        source_tag = "wikipedia" if field_name == "body" else "generated"
        for width in widths:
            terms = [
                WIKIPEDIA_WORDS[i]
                if field_name == "body"
                else (WIKI_VOCAB_100K[i] if field_name in WIKI_VOCAB_FIELDS else f"v{i:04d}")
                for i in order[:width]
            ]
            for retention in RETENTIONS:
                filt = filter_value(retention, seed)
                query = format_query(field_name, terms, retention, filt, syntax)
                tags = [
                    "union_policy",
                    source_tag,
                    "union",
                    f"field:{field_name}",
                    f"width:{width}",
                    f"retain:1of{retention}",
                ]
                if retention == 1:
                    tags.append("flat_union")
                else:
                    tags.extend(["nested", "intersection"])
                if seed is not None:
                    tags.append(f"seed:{seed}")
                entries.append({"query": query, "tags": tags})
    return entries


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate union-policy benchmark queries.")
    parser.add_argument(
        "--seed",
        type=int,
        default=None,
        help="Optional unsigned integer seed for reproducible term/filter sampling",
    )
    parser.add_argument(
        "--syntax",
        choices=("or", "in"),
        default="or",
        help="Query syntax for unions: 'or' (default, Lucene+Tantivy) or 'in' (Tantivy IN [...])",
    )
    parser.add_argument("-o", "--output", default=None, help="Output file (default: stdout)")
    args = parser.parse_args()

    if args.seed is not None and (args.seed < 0 or args.seed > MASK64):
        raise SystemExit("--seed must be an unsigned 64-bit integer")

    entries = generate_entries(args.seed, args.syntax)
    out = open(args.output, "w") if args.output else sys.stdout
    try:
        for entry in entries:
            out.write(json.dumps(entry) + "\n")
    finally:
        if args.output:
            out.close()


if __name__ == "__main__":
    main()
