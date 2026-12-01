#!/usr/bin/env python3
"""Generate production-inspired log search queries (queries-prod-logs.txt).

Covers patterns from production log search workloads mapped onto the enriched
5M-doc corpus schema:
  - Timestamp range windows (date_noisy_asc / date_asc) combined with filters,
    OR lists, full-text, phrases, exists, and negations
  - Negations & exclusions (missing fields, simple NOT, nested NOT-of-ORs with
    terms, phrases, and wildcards)
  - Wildcards (infix, suffix, multi, prefix, mid) including 0-hit misses and
    multi-field alias combinations
  - AND + nested OR combinations (multi-field alias, facet IN lists)
  - Focused numeric ranges (open-ended and closed, fast-field and indexed)
"""

import json
from pathlib import Path

TS_1PCT = "date_noisy_asc:[2000-06-01T00:00:00Z TO 2000-06-05T23:59:59Z]"
TS_10PCT = "date_noisy_asc:[2000-06-01T00:00:00Z TO 2000-07-20T23:59:59Z]"
TS_50PCT = "date_noisy_asc:[2000-03-01T00:00:00Z TO 2000-11-05T23:59:59Z]"
TS_RECENT_10PCT = "date_noisy_asc:[2001-03-20T00:00:00Z TO 2001-05-29T23:59:59Z]"
TS_ASC_10PCT = "date_asc:[2000-06-01T00:00:00Z TO 2000-07-20T23:59:59Z]"
TS_ASC_50PCT = "date_asc:[2000-03-01T00:00:00Z TO 2000-11-05T23:59:59Z]"
TS_EARLY_1PCT = "date_noisy_asc:[2000-02-01T00:00:00Z TO 2000-02-05T23:59:59Z]"
TS_EARLY_10PCT = "date_noisy_asc:[2000-01-10T00:00:00Z TO 2000-02-28T23:59:59Z]"
TS_SPAN_50PCT = "date_noisy_asc:[2000-01-01T00:00:00Z TO 2000-09-07T23:59:59Z]"


def vals_or(field: str, start: int, count: int) -> str:
    return "(" + " OR ".join(f"{field}:v{i:04d}" for i in range(start, start + count)) + ")"


def build_queries() -> list[dict]:
    queries: list[dict] = []

    def add(query: str, tags: list[str]) -> None:
        queries.append({"query": query, "tags": ["prod_logs", *tags]})

    # ------------------------------------------------------------------
    # 1. Timestamp / date ranges (standalone + combined with filters)
    # ------------------------------------------------------------------
    add(TS_1PCT, ["date_range", "range", "ts_window:1%", "clauses:1"])
    add(TS_10PCT, ["date_range", "range", "ts_window:10%", "clauses:1"])
    add(TS_50PCT, ["date_range", "range", "ts_window:50%", "clauses:1"])
    add(TS_RECENT_10PCT, ["date_range", "range", "ts_window:10%", "ts_tail", "clauses:1"])
    add(TS_ASC_10PCT, ["date_range", "range", "date_asc", "ts_window:10%", "clauses:1"])
    add(TS_ASC_50PCT, ["date_range", "range", "date_asc", "ts_window:50%", "clauses:1"])

    # ts + facet term filters
    add(f"+{TS_1PCT} +str_uniform_card10:v0000", ["date_range", "intersection", "ts_window:1%", "term"])
    add(f"+{TS_10PCT} +str_uniform_card10:v0000", ["date_range", "intersection", "ts_window:10%", "term"])
    add(f"+{TS_50PCT} +str_uniform_card10:v0000", ["date_range", "intersection", "ts_window:50%", "term"])
    add(f"+{TS_10PCT} +str_uniform_card100:v0000", ["date_range", "intersection", "ts_window:10%", "term"])
    add(f"+{TS_10PCT} +str_uniform_card1000:v0000", ["date_range", "intersection", "ts_window:10%", "term"])
    add(f"+{TS_10PCT} +str_zipf_card10:v0000", ["date_range", "intersection", "ts_window:10%", "term"])
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +str_uniform_card100:v0001",
        ["date_range", "intersection", "ts_window:10%", "term"],
    )
    add(
        f"+{TS_ASC_10PCT} +str_uniform_card10:v0000 +str_uniform_card100:v0001",
        ["date_range", "date_asc", "intersection", "ts_window:10%", "term"],
    )

    # ts + nested OR filters
    add(
        f"+{TS_10PCT} +{vals_or('str_uniform_card100', 0, 10)}",
        ["date_range", "intersection", "union", "nested", "ts_window:10%"],
    )
    add(
        f"+{TS_50PCT} +{vals_or('str_uniform_card1000', 0, 25)}",
        ["date_range", "intersection", "union", "nested", "ts_window:50%"],
    )
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +{vals_or('str_uniform_card1000', 0, 20)}",
        ["date_range", "intersection", "union", "nested", "ts_window:10%"],
    )

    # ts + full-text & phrases
    add(
        f"+{TS_10PCT} +body:united +body:states",
        ["date_range", "intersection", "ts_window:10%", "wikipedia"],
    )
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +body:observatory +body:telescope",
        ["date_range", "intersection", "ts_window:10%", "wikipedia"],
    )
    add(
        f'+{TS_10PCT} +body:"united states"',
        ["date_range", "intersection", "phrase", "ts_window:10%", "wikipedia"],
    )
    add(
        f'+{TS_50PCT} +str_uniform_card10:v0000 +body:"world war"',
        ["date_range", "intersection", "phrase", "ts_window:50%", "wikipedia"],
    )

    # ts + exists
    add(f"+{TS_10PCT} +optional_0d1pct:*", ["date_range", "intersection", "exists", "ts_window:10%"])
    add(f"+{TS_10PCT} +optional_10pct:*", ["date_range", "intersection", "exists", "ts_window:10%"])
    add(f"+{TS_10PCT} +optional_90pct:*", ["date_range", "intersection", "exists", "ts_window:10%"])
    add(
        f"+{TS_10PCT} +multiple_columns_10pct:*",
        ["date_range", "intersection", "exists", "ts_window:10%"],
    )
    add(
        f"+{TS_50PCT} +str_uniform_card10:v0000 +multiple_columns_90pct:*",
        ["date_range", "intersection", "exists", "ts_window:50%"],
    )

    # ------------------------------------------------------------------
    # 2. Negations & exclusions (missing, simple NOT, nested NOT-of-ORs)
    # ------------------------------------------------------------------
    # Missing (NOT exists)
    add(f"+{TS_10PCT} -optional_0d1pct:*", ["date_range", "negated", "missing", "exists", "ts_window:10%"])
    add(f"+{TS_10PCT} -optional_10pct:*", ["date_range", "negated", "missing", "exists", "ts_window:10%"])
    add(f"+{TS_10PCT} -optional_90pct:*", ["date_range", "negated", "missing", "exists", "ts_window:10%"])
    add(
        f"+{TS_10PCT} -multiple_columns_10pct:*",
        ["date_range", "negated", "missing", "exists", "ts_window:10%"],
    )
    add(
        f"+{TS_50PCT} +str_uniform_card10:v0000 -optional_90pct:*",
        ["date_range", "negated", "missing", "exists", "ts_window:50%"],
    )

    # Simple exclusions + ts
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 -str_uniform_card100:v0000",
        ["date_range", "negated", "intersection", "ts_window:10%"],
    )
    add(
        f"+{TS_50PCT} +body:american -body:united",
        ["date_range", "negated", "intersection", "ts_window:50%", "wikipedia"],
    )
    add(
        f'+{TS_50PCT} +str_zipf_card10:v0000 -body:"united states"',
        ["date_range", "negated", "phrase", "intersection", "ts_window:50%", "wikipedia"],
    )

    # Nested NOT-of-ORs (facets, terms, phrases, wildcards)
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 -{vals_or('str_uniform_card100', 0, 5)}",
        ["date_range", "negated", "nested_not", "union", "ts_window:10%"],
    )
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 -{vals_or('str_uniform_card100', 0, 20)}",
        ["date_range", "negated", "nested_not", "union", "ts_window:10%"],
    )
    add(
        f"+{TS_50PCT} +str_uniform_card10:v0000 -{vals_or('str_uniform_card1000', 0, 40)}",
        ["date_range", "negated", "nested_not", "union", "ts_window:50%"],
    )
    add(
        f"+{TS_10PCT} +body:history -(body:war OR body:united OR body:king OR body:church OR body:city OR body:world OR body:century OR body:new OR body:first OR body:state)",
        ["date_range", "negated", "nested_not", "union", "ts_window:10%", "wikipedia"],
    )
    add(
        f'+{TS_50PCT} +str_uniform_card10:v0000 -(body:"united states" OR body:"new york" OR body:"world war" OR body:"high school")',
        ["date_range", "negated", "nested_not", "phrase", "union", "ts_window:50%", "wikipedia"],
    )
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 -(body:/.*observ.*/ OR body:/.*astronom.*/ OR body:/.*telescop.*/)",
        ["date_range", "negated", "nested_not", "wildcard", "regex", "union", "ts_window:10%", "wikipedia"],
    )
    # Prod Shape D: ts + wide IN (16 values) + large nested NOT (terms + phrases + wildcards)
    not_terms = " OR ".join(
        f"body:{w}"
        for w in [
            "war", "city", "church", "king", "school", "university", "music", "album",
            "film", "football", "season", "league", "river", "county", "district", "village",
            "station", "road", "bridge", "island", "mountain", "species", "genus", "family", "party",
        ]
    )
    add(
        f'+{TS_10PCT} +{vals_or("str_uniform_card100", 0, 16)} -({not_terms} OR body:"united states" OR body:"new york" OR body:"world war" OR body:/.*observ.*/ OR body:/.*scopy/)',
        ["date_range", "negated", "nested_not", "wildcard", "phrase", "union", "shape_d", "ts_window:10%", "wikipedia"],
    )
    not_terms_large = " OR ".join(
        f"body:{w}"
        for w in [
            "war", "city", "church", "king", "school", "university", "music", "album",
            "film", "football", "season", "league", "river", "county", "district", "village",
            "station", "road", "bridge", "island", "mountain", "species", "genus", "family", "party",
            "president", "minister", "government", "military", "army", "navy", "battle", "treaty",
            "railway", "airport", "stadium", "museum", "library", "theatre", "hospital", "college",
            "award", "medal", "championship", "tournament", "player", "coach", "singer", "actor", "writer",
        ]
    )
    add(
        f'+{TS_50PCT} +{vals_or("str_uniform_card1000", 0, 36)} -({not_terms_large} OR body:"united states" OR body:"new york" OR body:"world war" OR body:"high school" OR body:/.*observ.*/ OR body:/.*scopy/ OR body:/.*qwzxjv.*/)',
        ["date_range", "negated", "nested_not", "wildcard", "phrase", "union", "shape_d", "ts_window:50%", "wikipedia"],
    )

    # ------------------------------------------------------------------
    # 3. Wildcards (DFA regex syntax: infix, suffix, multi, prefix, mid)
    #    including 0-hit misses + ts/filter/NOT combinations
    # ------------------------------------------------------------------
    # Standalone across wildcard shapes & selectivity (incl. 0-hit misses)
    add("body:/.*qwzxjv.*/", ["wildcard", "regex", "infix", "zero_hits", "wikipedia"])
    add("body:/.*zzzxq.*/", ["wildcard", "regex", "infix", "rare_hits", "wikipedia"])
    add("body:/.*telescop.*/", ["wildcard", "regex", "infix", "wikipedia"])
    add("body:/.*scopy/", ["wildcard", "regex", "suffix", "wikipedia"])
    add("body:/.*qwzxjv/", ["wildcard", "regex", "suffix", "zero_hits", "wikipedia"])
    add("body:/.*observ.*ed/", ["wildcard", "regex", "multi_wildcard", "wikipedia"])
    add("body:/.*qwz.*xjv/", ["wildcard", "regex", "multi_wildcard", "zero_hits", "wikipedia"])
    add("body:/observ.*y/", ["wildcard", "regex", "mid_wildcard", "wikipedia"])
    add("body:/qwzxjv.*/", ["wildcard", "regex", "prefix", "zero_hits", "wikipedia"])
    add("str_uniform_card10000:/u[n-p].*/", ["wildcard", "regex", "prefix", "generated"])
    add("str_uniform_card10000:/.*ark/", ["wildcard", "regex", "suffix", "generated"])

    # ts + filters + wildcards (incl. 0-hit miss)
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +body:/.*observ.*/",
        ["date_range", "wildcard", "regex", "infix", "intersection", "ts_window:10%", "wikipedia"],
    )
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +body:/.*qwzxjv.*/",
        ["date_range", "wildcard", "regex", "infix", "zero_hits", "intersection", "ts_window:10%", "wikipedia"],
    )
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +body:/.*scopy/",
        ["date_range", "wildcard", "regex", "suffix", "intersection", "ts_window:10%", "wikipedia"],
    )
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +body:/.*observ.*ed/",
        ["date_range", "wildcard", "regex", "multi_wildcard", "intersection", "ts_window:10%", "wikipedia"],
    )

    # Prod Shape B: ts + env + svc + multi-field wildcard alias + nested NOT
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +str_uniform_card100:v0001 +(title:/.*observ.*/ OR body:/.*observ.*/) -(title:/.*war.*/ OR body:/.*war.*/ OR body:/.*city.*/)",
        ["date_range", "wildcard", "regex", "infix", "negated", "nested_not", "union", "multi_field", "shape_b", "ts_window:10%", "wikipedia"],
    )
    add(
        f"+{TS_1PCT} +str_uniform_card10:v0000 +(title:/.*scopy/ OR body:/.*scopy/) -(body:/.*micro.*/ OR body:/.*astro.*/)",
        ["date_range", "wildcard", "regex", "suffix", "negated", "nested_not", "union", "multi_field", "shape_b", "ts_window:1%", "wikipedia"],
    )
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +(title:/.*qwzxjv.*/ OR body:/.*qwzxjv.*/)",
        ["date_range", "wildcard", "regex", "infix", "zero_hits", "union", "multi_field", "shape_b", "ts_window:10%", "wikipedia"],
    )

    # ------------------------------------------------------------------
    # 4. Prod Shape A (multi-field FTS + ts + filter + NOT) & AND+nested OR
    # ------------------------------------------------------------------
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +(title:(+united +states) OR body:(+united +states)) -str_uniform_card100:v0000",
        ["date_range", "intersection", "union", "negated", "multi_field", "shape_a", "ts_window:10%", "wikipedia"],
    )
    add(
        f"+{TS_1PCT} +str_uniform_card10:v0000 +(title:(+observatory +telescope) OR body:(+observatory +telescope)) -str_uniform_card100:v0001",
        ["date_range", "intersection", "union", "negated", "multi_field", "shape_a", "ts_window:1%", "wikipedia"],
    )
    add(
        f"+{TS_50PCT} +str_uniform_card10:v0000 +(log_message:(+java +nullpointerexception) OR body:(+java +nullpointerexception)) -str_uniform_card100:v0000",
        ["date_range", "intersection", "union", "negated", "multi_field", "log", "shape_a", "ts_window:50%"],
    )
    # AND + 2 nested ORs (e.g. env IN (...) AND svc IN (...))
    add(
        f"+{TS_10PCT} +{vals_or('str_uniform_card10', 0, 2)} +{vals_or('str_uniform_card100', 0, 4)}",
        ["date_range", "intersection", "union", "and_of_ors", "nested", "ts_window:10%"],
    )
    add(
        f"+{TS_50PCT} +{vals_or('str_uniform_card100', 0, 8)} +{vals_or('nested_filter_card100', 0, 8)} -optional_0d1pct:*",
        ["date_range", "intersection", "union", "and_of_ors", "nested", "negated", "missing", "ts_window:50%"],
    )

    # ------------------------------------------------------------------
    # 5. Focused numeric ranges + Prod Shape C (ts + range + phrase + prefix + exists)
    # ------------------------------------------------------------------
    add(
        f"+{TS_10PCT} +num_rand_fast:[500 TO *]",
        ["date_range", "numeric_range", "range", "open_range", "fast_range", "ts_window:10%"],
    )
    add(
        f"+{TS_10PCT} +num_rand_fast:[900 TO *] +str_uniform_card10:v0000",
        ["date_range", "numeric_range", "range", "open_range", "fast_range", "intersection", "ts_window:10%"],
    )
    add(
        f"+{TS_10PCT} +num_rand:[500 TO *]",
        ["date_range", "numeric_range", "range", "open_range", "indexed_range", "ts_window:10%"],
    )
    add(
        f"+{TS_10PCT} +num_rand:[100 TO 199] +str_uniform_card10:v0000",
        ["date_range", "numeric_range", "range", "indexed_range", "intersection", "ts_window:10%"],
    )
    add(
        f"+{TS_10PCT} +num_asc_fast:[2000000 TO 2500000]",
        ["date_range", "numeric_range", "range", "fast_range", "ts_window:10%"],
    )
    add(
        f"+{TS_10PCT} +num_asc:[2000000 TO 2500000]",
        ["date_range", "numeric_range", "range", "indexed_range", "ts_window:10%"],
    )
    # Prod Shape C: ts + open numeric range + phrase + prefix + exists
    add(
        f'+{TS_10PCT} +num_rand_fast:[500 TO *] +body:"united states" +str_uniform_card1000:/v00.*/ +optional_10pct:*',
        ["date_range", "numeric_range", "range", "open_range", "phrase", "wildcard", "prefix", "exists", "shape_c", "ts_window:10%", "wikipedia"],
    )
    add(
        f'+{TS_50PCT} +num_rand_fast:[800 TO *] +body:"new york" +body:/observ.*/ +optional_90pct:*',
        ["date_range", "numeric_range", "range", "open_range", "phrase", "wildcard", "prefix", "exists", "shape_c", "ts_window:50%", "wikipedia"],
    )

    # ------------------------------------------------------------------
    # 6. Phrase-prefix ("a b"*), slop phrases ("a b"~k), and prefix queries
    # ------------------------------------------------------------------
    # Standalone phrase-prefix (varying hit counts + 0-hit + log_message)
    add('body:"high schoo"*', ["phrase_prefix", "phrase", "wikipedia"])
    add('body:"prime minist"*', ["phrase_prefix", "phrase", "wikipedia"])
    add('body:"solar syste"*', ["phrase_prefix", "phrase", "wikipedia"])
    add('body:"national park"*', ["phrase_prefix", "phrase", "wikipedia"])
    add('body:"observatory qwzx"*', ["phrase_prefix", "phrase", "zero_hits", "wikipedia"])
    add('log_message:"java lang null"*', ["phrase_prefix", "phrase", "log"])

    # Phrase-prefix combined with ts, facets, multi-field alias, NOT, and wildcards
    add(
        f'+{TS_10PCT} +body:"high schoo"*',
        ["date_range", "phrase_prefix", "phrase", "intersection", "ts_window:10%", "wikipedia"],
    )
    add(
        f'+{TS_10PCT} +str_uniform_card10:v0000 +body:"prime minist"* -str_uniform_card100:v0000',
        ["date_range", "phrase_prefix", "phrase", "negated", "intersection", "ts_window:10%", "wikipedia"],
    )
    add(
        f'+{TS_10PCT} +str_uniform_card10:v0000 +(title:"south afric"* OR body:"south afric"*) -str_uniform_card100:v0000',
        ["date_range", "phrase_prefix", "phrase", "negated", "union", "multi_field", "ts_window:10%", "wikipedia"],
    )
    add(
        f'+{TS_50PCT} +str_uniform_card10:v0000 +body:"national park"* -(body:"united states"* OR body:"world war"*)',
        ["date_range", "phrase_prefix", "phrase", "negated", "nested_not", "union", "ts_window:50%", "wikipedia"],
    )
    add(
        f'+{TS_10PCT} +str_uniform_card10:v0000 +(body:"solar syste"* OR body:/.*observ.*/) -(body:"world war"* OR body:/.*city.*/)',
        ["date_range", "phrase_prefix", "phrase", "wildcard", "regex", "infix", "negated", "nested_not", "union", "ts_window:10%", "wikipedia"],
    )

    # Slop phrases (standalone + ts + NOT phrase-prefix)
    add('body:"united states"~2', ["phrase", "phrase_slop", "wikipedia"])
    add('body:"world war"~3', ["phrase", "phrase_slop", "wikipedia"])
    add(
        f'+{TS_10PCT} +body:"united states"~2',
        ["date_range", "phrase", "phrase_slop", "intersection", "ts_window:10%", "wikipedia"],
    )
    add(
        f'+{TS_10PCT} +str_uniform_card10:v0000 +body:"world war"~3 -body:"first world"*',
        ["date_range", "phrase", "phrase_slop", "phrase_prefix", "negated", "intersection", "ts_window:10%", "wikipedia"],
    )

    # Additional prefix queries
    add("body:/telescop.*/", ["wildcard", "regex", "prefix", "wikipedia"])
    add(
        f"+{TS_10PCT} +str_uniform_card10:v0000 +body:/observ.*/",
        ["date_range", "wildcard", "regex", "prefix", "intersection", "ts_window:10%", "wikipedia"],
    )

    # ------------------------------------------------------------------
    # 7. Log-like combinations (date_noisy_asc + facets + log_message +
    #    phrase / phrase-prefix / slop / wildcard / numeric / exists / NOT)
    # ------------------------------------------------------------------
    add(
        f'+{TS_EARLY_10PCT} +str_uniform_card10:v0000 +log_message:"java lang nullpointerexception"',
        ["date_range", "log", "phrase", "intersection", "ts_window:10%"],
    )
    add(
        f'+{TS_EARLY_1PCT} +str_uniform_card10:v0000 +str_uniform_card100:v0001 +log_message:"java lang null"*',
        ["date_range", "log", "phrase_prefix", "phrase", "intersection", "ts_window:1%"],
    )
    add(
        f"+{TS_EARLY_10PCT} +str_uniform_card10:v0000 +log_message:/.*nullpointer.*/ -str_uniform_card100:v0000",
        ["date_range", "log", "wildcard", "regex", "infix", "negated", "intersection", "ts_window:10%"],
    )
    add(
        f"+{TS_EARLY_10PCT} +str_uniform_card10:v0000 +log_message:/.*exception/ +optional_10pct:*",
        ["date_range", "log", "wildcard", "regex", "suffix", "exists", "intersection", "ts_window:10%"],
    )
    add(
        f'+{TS_SPAN_50PCT} +str_uniform_card10:v0000 +str_uniform_card100:v0001 +(log_message:"nullpointerexception at" OR body:"united states") -optional_0d1pct:*',
        ["date_range", "log", "phrase", "union", "multi_field", "negated", "missing", "exists", "ts_window:50%"],
    )
    add(
        f'+{TS_EARLY_10PCT} +{vals_or("str_uniform_card100", 0, 10)} +log_message:"java lang nullpointerexception" -optional_90pct:*',
        ["date_range", "log", "phrase", "union", "nested", "negated", "missing", "exists", "ts_window:10%"],
    )
    add(
        f'+{TS_EARLY_10PCT} +num_rand_fast:[500 TO *] +str_uniform_card10:v0000 +log_message:"java lang null"* +optional_10pct:*',
        ["date_range", "log", "numeric_range", "range", "open_range", "phrase_prefix", "phrase", "exists", "intersection", "ts_window:10%"],
    )
    add(
        f"+{TS_EARLY_10PCT} +str_uniform_card10:v0000 +log_message:nullpointerexception -{vals_or('str_uniform_card100', 0, 10)}",
        ["date_range", "log", "negated", "nested_not", "union", "intersection", "ts_window:10%"],
    )
    add(
        f'+{TS_SPAN_50PCT} +str_uniform_card10:v0000 +(log_message:/.*nullpointer.*/ OR body:/.*observ.*/) -(str_uniform_card100:v0000 OR str_uniform_card100:v0001 OR body:"world war")',
        ["date_range", "log", "wildcard", "regex", "infix", "phrase", "union", "multi_field", "negated", "nested_not", "ts_window:50%", "wikipedia"],
    )
    add(
        f'+{TS_EARLY_10PCT} +str_uniform_card10:v0000 +log_message:"java nullpointerexception"~2 -str_uniform_card100:v0000',
        ["date_range", "log", "phrase", "phrase_slop", "negated", "intersection", "ts_window:10%"],
    )

    return queries


def main() -> None:
    repo = Path(__file__).resolve().parent.parent
    queries = build_queries()

    # Check internal uniqueness and zero overlap with existing query files
    seen = set()
    for entry in queries:
        q = entry["query"]
        assert q not in seen, f"Duplicate generated query: {q}"
        seen.add(q)

    for existing_name in ("queries.txt", "queries-synthetic.txt", "queries-union-policy.txt"):
        existing_path = repo / existing_name
        if existing_path.exists():
            existing = {json.loads(line)["query"] for line in existing_path.read_text().splitlines() if line.strip()}
            overlap = seen & existing
            assert not overlap, f"Overlap with {existing_name}: {overlap}"

    out_path = repo / "queries-prod-logs.txt"
    with out_path.open("w") as f:
        for entry in queries:
            f.write(json.dumps(entry) + "\n")
    print(f"Wrote {len(queries)} queries to {out_path}")


if __name__ == "__main__":
    main()
