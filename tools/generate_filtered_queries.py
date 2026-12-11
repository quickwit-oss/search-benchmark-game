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


# ---------------------------------------------------------------------------
# Filter scenarios: realistic "search + structured filter" workload shapes with
# matched selectivities. Each entry is tagged `filter_scenario` plus
# `scenario:<name>`, and records its target selectivities as `term_sel:~X` /
# `filter_sel:~X` (measured with COUNT on the full 5.03M-doc corpus: army 3.6%,
# has 26.9%, of 75.5%, west|palm|beach|florida 10.2%, american|funds 12.2%,
# failure 1.0%, welcome 0.28%, the long question 86.7%).
#
# Filter building blocks:
#   recency          -> open-ended tail of date_noisy_asc (INDEXED|FAST, rises
#                       with doc order, like a creation timestamp)
#   low-card enum    -> str_uniform_card10 IN [...] (equality on a small enum)
#   keyword equality -> str_uniform_card100:v0000 (~1%)
#   numeric range    -> num_rand_fast (uniform 0..999, fast-field range path);
#                       sort_field (uniform u32, FAST) for bands below 0.1%
#   join-key filter  -> str_alnum IN [...]: a semi-join (e.g. "documents owned
#                       by users matching X") pushed into the index as a
#                       constant-score term set on the key. str_alnum has
#                       ~5 docs per value, like a typical owner/tenant key.
# ---------------------------------------------------------------------------

# Open-ended recency tails. Cutoffs assume ~5.03M docs (day = doc_id / 10_000 + U[0, 30]).
DATE_TAIL_27PCT = "date_noisy_asc:[2001-01-17T00:00:00Z TO *]"
DATE_TAIL_75PCT = "date_noisy_asc:[2000-05-20T00:00:00Z TO *]"

# Single body terms at ~4%, ~27% and ~75% document frequency.
TERM_4PCT = "body:army"
TERM_27PCT = "body:has"
TERM_75PCT = "body:of"

ENUM_40PCT = "str_uniform_card10:IN [v0000 v0001 v0002 v0003]"
RANGE_99PCT = "num_rand_fast:[0 TO 989]"
RANGE_72PCT = "num_rand_fast:[0 TO 719]"
KEYWORD_1PCT = "str_uniform_card100:v0000"

# Scored queries. The multi-term ones are real queries from queries.txt (AOL log).
OR4_10PCT = "body:west OR body:palm OR body:beach OR body:florida"  # 4-term OR, 10.2%
OR2_12PCT = "body:american OR body:funds"  # 2-term OR, 12.2%
TERM_1PCT = "body:failure"  # 1.0%
TWO_FIELD_RARE = "title:welcome OR body:welcome"  # same rare term on two fields, 0.28%
# Natural-language question as a long OR over title and body (18 clauses, 86.7%):
# common words give it reach, the topical words drive the score.
LONG_QUESTION_OR = " OR ".join(
    f"{field}:{term}"
    for field in ("title", "body")
    for term in "who was the first president of the united states".split()
)

# --- str_alnum values (Python port of corpus_transform's format_alnum_value) ---
_MASK64 = (1 << 64) - 1
ALNUM_STREAM_BASE = 5_000
ALNUM_CARDINALITY = 1_000_000
ALNUM_PREFIXES = [
    "api", "app", "auth", "cache", "db", "edge", "env", "gw", "host", "idx", "job", "k8s", "log",
    "mem", "net", "node", "pod", "req", "rpc", "svc", "tag", "uid", "url", "usr", "web",
]
ALNUM_MIDS = [
    "alpha", "beta", "core", "data", "east", "fast", "grid", "hash", "init", "join", "kern",
    "link", "main", "norm", "open", "pool", "quad", "root", "sync", "task", "unit", "view", "west",
    "xmit", "zone",
]


def deterministic_hash(value: int, stream: int) -> int:
    z = (value + 0x0707_0707_0707_0707 + stream * 0x9E37_79B9_7F4A_7C15) & _MASK64
    z = ((z ^ (z >> 30)) * 0xBF58_476D_1CE4_E5B9) & _MASK64
    z = ((z ^ (z >> 27)) * 0x94D0_49BB_1331_11EB) & _MASK64
    return z ^ (z >> 31)


def format_alnum_value(key_id: int) -> str:
    h = deterministic_hash(key_id, ALNUM_STREAM_BASE + 1)
    prefix = ALNUM_PREFIXES[h % len(ALNUM_PREFIXES)]
    mid = ALNUM_MIDS[(h >> 16) % len(ALNUM_MIDS)]
    if key_id % 20 == 0:
        v = key_id // 20
        tail = []
        for _ in range(6):
            tail.append(chr(ord("a") + v % 26))
            v //= 26
        return f"{prefix}_{mid}_{''.join(reversed(tail))}"
    d5 = (h >> 32) % 100_000
    d2 = (h >> 48) % 100
    r = key_id % 3
    if r == 0:
        return f"{prefix}_{mid}_{d5:05}"
    if r == 1:
        return f"{prefix}_{d5 % 1_000:03}_{mid}_{d2:02}"
    return f"{prefix}{d2:02}_{mid}_x{(h >> 20) & 0xFFFF:04x}"


def alnum_in_list(n_keys: int) -> str:
    """IN list of n_keys distinct str_alnum values spread across the key space.

    Every key in [0, 1M) occurs (doc k carries key k), plus ~4 uniform repeats,
    so each value matches ~5 docs and n_keys values match ~5 * n_keys docs.
    Keys are a multiplicative permutation of the key space (618_033 is coprime
    with 10^6), so the doc-k occurrences are not clustered at the start and the
    value shapes (which depend on key % 20 and key % 3) keep their corpus mix.
    """
    return "str_alnum:IN [" + " ".join(
        format_alnum_value((i * 618_033) % ALNUM_CARDINALITY) for i in range(n_keys)
    ) + "]"


def scenario_entries() -> list[dict]:
    KEYSET_0D3PCT = alnum_in_list(3_200)  # ~0.32% of docs
    KEYSET_3PCT = alnum_in_list(30_000)  # ~3%
    KEYSET_5D5PCT = alnum_in_list(55_000)  # ~5.5%
    specs = [
        # Top-k by score with a recency filter, across term selectivities.
        (TERM_4PCT, DATE_TAIL_27PCT, "recency_term_4pct",
         ["term", "date_range", "open_range", "term_sel:~4%", "filter_sel:~27%"]),
        (TERM_27PCT, DATE_TAIL_27PCT, "recency_term_27pct",
         ["term", "date_range", "open_range", "term_sel:~27%", "filter_sel:~27%"]),
        (TERM_75PCT, DATE_TAIL_27PCT, "recency_term_75pct",
         ["term", "date_range", "open_range", "term_sel:~75%", "filter_sel:~27%"]),
        # Two-predicate filters; meant for unordered LIMIT (FIRST_10) as well as top-k.
        (TERM_4PCT, f"+{KEYWORD_1PCT} +{DATE_TAIL_75PCT}", "keyword_and_recency",
         ["term", "date_range", "open_range", "compound_filter", "filter_sel:~0.75%"]),
        (TERM_4PCT, f"+{KEYWORD_1PCT} +{RANGE_99PCT}", "keyword_and_near_full_range",
         ["term", "range", "fast_range", "compound_filter", "filter_sel:~1%"]),
        # Broad term with enum + recency filters (analytics-style, run with COUNT).
        (TERM_75PCT, f"+{ENUM_40PCT} +{DATE_TAIL_27PCT}", "enum_and_recency_broad_term",
         ["term", "termset", "date_range", "open_range", "compound_filter", "filter_sel:~11%"]),
        # Permission / ownership filters: key sets of increasing width, then a
        # broad range where a key set would be impractical.
        (OR4_10PCT, KEYSET_0D3PCT, "join_keyset_0d3pct",
         ["union", "termset", "in_list", "join_key_filter", "width:3200",
          "term_sel:~10%", "filter_sel:~0.32%"]),
        (OR4_10PCT, KEYSET_5D5PCT, "join_keyset_5d5pct",
         ["union", "termset", "in_list", "join_key_filter", "width:55000",
          "term_sel:~10%", "filter_sel:~5.5%"]),
        (OR4_10PCT, RANGE_72PCT, "broad_range_72pct",
         ["union", "range", "fast_range", "term_sel:~10%", "filter_sel:72%"]),
        (OR2_12PCT, KEYSET_3PCT, "join_keyset_3pct",
         ["union", "termset", "in_list", "join_key_filter", "width:30000",
          "term_sel:~12%", "filter_sel:~3%"]),
        # Rare term, broad filter, sorted by a fast field (TOP_*_FF_MULTI).
        (TERM_1PCT, RANGE_72PCT, "rare_term_broad_range",
         ["term", "range", "fast_range", "term_sel:~1%", "filter_sel:72%"]),
        # Rare two-field disjunction under narrow-to-broad numeric bands.
        (TWO_FIELD_RARE, "sort_field:[0 TO 429496]", "two_field_rare_range_0d01pct",
         ["union", "range", "fast_range", "term_sel:~0.28%", "filter_sel:0.01%"]),
        (TWO_FIELD_RARE, "num_rand_fast:[42 TO 43]", "two_field_rare_range_0d2pct",
         ["union", "range", "fast_range", "term_sel:~0.28%", "filter_sel:0.2%"]),
        (TWO_FIELD_RARE, "num_rand_fast:[42 TO 153]", "two_field_rare_range_11pct",
         ["union", "range", "fast_range", "term_sel:~0.28%", "filter_sel:11.2%"]),
        # Lexical retrieval for a natural-language question (TOP_100), narrow and
        # broad (two-predicate) filters.
        (LONG_QUESTION_OR, "num_rand_fast:[0 TO 29]", "long_question_range_3pct",
         ["union", "range", "fast_range", "term_sel:~87%", "filter_sel:3%"]),
        (LONG_QUESTION_OR,
         "+str_uniform_card10:IN [v0000 v0001 v0002 v0003 v0004] +num_rand_fast:[0 TO 499]",
         "long_question_compound_25pct",
         ["union", "termset", "range", "fast_range", "compound_filter",
          "term_sel:~87%", "filter_sel:~25%"]),
    ]
    entries = []
    for query, filter_expr, name, extra_tags in specs:
        tags = ["filtered_scored", "filter_scenario", f"scenario:{name}", "wikipedia"]
        tags += [t for t in extra_tags if t not in tags]
        entries.append({"query": query, "filter": filter_expr, "tags": tags})
    return entries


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
    entries.extend(scenario_entries())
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
