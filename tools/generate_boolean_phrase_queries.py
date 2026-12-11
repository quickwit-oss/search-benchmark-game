#!/usr/bin/env python3
"""Generate sloppy-phrase, minimum_should_match (MSM), and OR-of-ANDs queries.

Usage:
    python3 tools/generate_boolean_phrase_queries.py -o queries-boolean-phrase.txt
"""

import argparse
import json
import sys

TS_10PCT = "date_noisy_asc:[2000-06-01T00:00:00Z TO 2000-07-20T23:59:59Z]"


def generate_entries() -> list[dict]:
    entries = []

    # 1. Sloppy phrases
    sloppy_phrases = [
        ('body:"united states"~1', ["sloppy_phrase", "phrase", "slop:1", "wikipedia"]),
        ('body:"united states"~2', ["sloppy_phrase", "phrase", "slop:2", "wikipedia"]),
        ('body:"new york"~2', ["sloppy_phrase", "phrase", "slop:2", "wikipedia"]),
        ('body:"world war"~3', ["sloppy_phrase", "phrase", "slop:3", "wikipedia"]),
        ('body:"first world war"~2', ["sloppy_phrase", "phrase", "slop:2", "wikipedia"]),
        ('body:"american history"~4', ["sloppy_phrase", "phrase", "slop:4", "wikipedia"]),
        ('body:"national university"~3', ["sloppy_phrase", "phrase", "slop:3", "wikipedia"]),
        ('body:"south north"~5', ["sloppy_phrase", "phrase", "slop:5", "wikipedia"]),
        (f'+{TS_10PCT} +body:"united states"~2', ["sloppy_phrase", "phrase", "date_range", "intersection", "wikipedia"]),
        (f'+{TS_10PCT} +body:"world war"~3', ["sloppy_phrase", "phrase", "date_range", "intersection", "wikipedia"]),
        ('log_text:"upstream timeout"~2', ["sloppy_phrase", "phrase", "log_text", "slop:2"]),
        ('log_text:"nullpointerexception queryexecutor"~6', ["sloppy_phrase", "phrase", "log_text", "slop:6"]),
        ('log_text:"var datadog index"~4', ["sloppy_phrase", "phrase", "log_text", "slop:4"]),
        ('log_text:"timeoutexception sockettimeoutexception"~10', ["sloppy_phrase", "phrase", "log_text", "slop:10"]),
    ]
    for q, tags in sloppy_phrases:
        entries.append({"query": q, "tags": tags})

    # 2. minimum_should_match (MSM)
    msm_queries = [
        ("MSM(2; body:the body:of body:war body:king)", ["msm", "minimum_should_match", "msm:2of4", "wikipedia"]),
        ("MSM(3; body:the body:of body:war body:king)", ["msm", "minimum_should_match", "msm:3of4", "wikipedia"]),
        (
            "MSM(2; body:united body:states body:american body:national body:history body:world)",
            ["msm", "minimum_should_match", "msm:2of6", "wikipedia"],
        ),
        (
            "MSM(4; body:united body:states body:american body:national body:history body:world)",
            ["msm", "minimum_should_match", "msm:4of6", "wikipedia"],
        ),
        (
            "MSM(3; body:city body:year body:world body:states body:people body:university body:war body:national)",
            ["msm", "minimum_should_match", "msm:3of8", "wikipedia"],
        ),
        (
            "MSM(5; body:city body:year body:world body:states body:people body:university body:war body:national)",
            ["msm", "minimum_should_match", "msm:5of8", "wikipedia"],
        ),
        (
            "MSM(4; body:the body:of body:and body:in body:to body:is body:was body:for body:on body:with body:as body:by body:at body:from body:city body:war)",
            ["msm", "minimum_should_match", "msm:4of16", "wikipedia"],
        ),
        (
            "MSM(2; str_uniform_card10:v0000 str_uniform_card100:v0000 str_uniform_card1000:v0000 nested_filter_card10:v0000)",
            ["msm", "minimum_should_match", "msm:2of4", "generated"],
        ),
        (
            "MSM(2; log_text:error log_text:503 log_text:nullpointerexception log_text:timeoutexception log_text:münchen)",
            ["msm", "minimum_should_match", "msm:2of5", "log_text"],
        ),
        (
            "MSM(3; log_text:https log_text:checkout log_text:eu log_text:searcher log_text:ошибка log_text:café)",
            ["msm", "minimum_should_match", "msm:3of6", "log_text"],
        ),
    ]
    for q, tags in msm_queries:
        entries.append({"query": q, "tags": tags})

    # MSM + non-scoring filter
    entries.extend(
        [
            {
                "query": "MSM(2; body:united body:states body:american body:national body:history body:world)",
                "filter": TS_10PCT,
                "tags": ["msm", "minimum_should_match", "filtered_scored", "date_range", "wikipedia"],
            },
            {
                "query": "MSM(3; body:city body:year body:world body:states body:people body:university body:war body:national)",
                "filter": "str_uniform_card10:v0000",
                "tags": ["msm", "minimum_should_match", "filtered_scored", "wikipedia"],
            },
        ]
    )

    # 3. OR-of-ANDs boolean trees
    or_of_ands = [
        (
            "(+body:united +body:states) OR (+body:new +body:york)",
            ["or_of_ands", "nested", "union", "intersection", "branches:2", "wikipedia"],
        ),
        (
            "(+body:world +body:war) OR (+body:american +body:history) OR (+body:national +body:university)",
            ["or_of_ands", "nested", "union", "intersection", "branches:3", "wikipedia"],
        ),
        (
            "(+body:north +body:south +body:city) OR (+body:first +body:second +body:war) OR (+body:new +body:york +body:state) OR (+body:united +body:kingdom +body:king)",
            ["or_of_ands", "nested", "union", "intersection", "branches:4", "wikipedia"],
        ),
        (
            "(+str_uniform_card10:v0000 +str_uniform_card100:v0001) OR (+str_uniform_card10:v0002 +str_uniform_card100:v0003)",
            ["or_of_ands", "nested", "union", "intersection", "branches:2", "generated"],
        ),
        (
            "(+str_uniform_card10:v0000 +str_uniform_card100:v0001) OR (+str_uniform_card10:v0002 +str_uniform_card100:v0003) OR (+str_uniform_card10:v0004 +str_uniform_card100:v0005) OR (+str_uniform_card10:v0006 +str_uniform_card100:v0007)",
            ["or_of_ands", "nested", "union", "intersection", "branches:4", "generated"],
        ),
        (
            "(+body:war +str_uniform_card10:v0000) OR (+body:king +str_uniform_card10:v0001) OR (+body:city +str_uniform_card10:v0002)",
            ["or_of_ands", "nested", "union", "intersection", "branches:3", "wikipedia", "generated"],
        ),
        (
            f"+{TS_10PCT} +((+body:united +body:states) OR (+body:new +body:york) OR (+body:world +body:war))",
            ["or_of_ands", "nested", "union", "intersection", "date_range", "branches:3", "wikipedia"],
        ),
        (
            "(+log_text:error +log_text:checkout +log_text:503) OR (+log_text:warn +log_text:auth +log_text:404) OR (+log_text:error +log_text:searcher +log_text:timeoutexception)",
            ["or_of_ands", "nested", "union", "intersection", "branches:3", "log_text"],
        ),
        (
            "(+num_rand:[0 TO 99] +str_uniform_card100:v0000) OR (+num_rand:[500 TO 599] +str_uniform_card100:v0001)",
            ["or_of_ands", "nested", "union", "intersection", "range", "branches:2", "generated"],
        ),
    ]
    for q, tags in or_of_ands:
        entries.append({"query": q, "tags": tags})

    return entries


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate boolean and sloppy-phrase queries.")
    parser.add_argument("-o", "--output", default=None, help="Output file (default: stdout)")
    args = parser.parse_args()

    entries = generate_entries()
    out = open(args.output, "w") if args.output else sys.stdout
    try:
        for entry in entries:
            out.write(json.dumps(entry, ensure_ascii=False) + "\n")
    finally:
        if args.output:
            out.close()


if __name__ == "__main__":
    main()
