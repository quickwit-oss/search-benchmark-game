#!/usr/bin/env python3
"""Generate log_text benchmark queries covering URLs, file paths, stack traces,
and non-ASCII/Unicode tokens.

Usage:
    python3 tools/generate_log_text_queries.py -o queries-log-text.txt
"""

import argparse
import json
import sys

TS_10PCT = "date_noisy_asc:[2000-06-01T00:00:00Z TO 2000-07-20T23:59:59Z]"
TS_50PCT = "date_noisy_asc:[2000-03-01T00:00:00Z TO 2000-11-05T23:59:59Z]"


def generate_entries() -> list[dict]:
    log_text_queries = [
        # URLs
        ("+log_text:https +log_text:checkout +log_text:eu +log_text:503", ["log_text", "url", "intersection"]),
        ("+log_text:v2 +log_text:search +log_text:logs +log_text:retry", ["log_text", "url", "intersection"]),
        ('log_text:"v2 orders checkout"', ["log_text", "url", "phrase"]),
        # File paths
        ("+log_text:var +log_text:datadog +log_text:searcher", ["log_text", "filepath", "intersection"]),
        ('log_text:"opt quickwit src postings"', ["log_text", "filepath", "phrase"]),
        ("+log_text:srv +log_text:pipeline +log_text:214", ["log_text", "filepath", "intersection"]),
        # Stack traces
        ("log_text:nullpointerexception", ["log_text", "stacktrace", "term"]),
        ("+log_text:timeoutexception +log_text:sockettimeoutexception", ["log_text", "stacktrace", "intersection"]),
        ("+log_text:checksumexception +log_text:sstablereader", ["log_text", "stacktrace", "intersection"]),
        ('log_text:"com datadog search queryexecutor execute"', ["log_text", "stacktrace", "phrase"]),
        (f"+{TS_10PCT} +log_text:error +log_text:nullpointerexception", ["log_text", "stacktrace", "date_range", "intersection"]),
        ("log_text:/.*exception/", ["log_text", "stacktrace", "regex", "suffix"]),
        # Non-ASCII / Unicode (Latin accented, Cyrillic, Greek)
        ("log_text:münchen", ["log_text", "unicode", "term"]),
        ("log_text:café", ["log_text", "unicode", "term"]),
        ("log_text:straße", ["log_text", "unicode", "term"]),
        ("log_text:ошибка", ["log_text", "unicode", "cyrillic", "term"]),
        ("+log_text:ошибка +log_text:сервис +log_text:запрос", ["log_text", "unicode", "cyrillic", "intersection"]),
        ("log_text:σφάλμα", ["log_text", "unicode", "greek", "term"]),
        ("log_text:münchen OR log_text:zürich OR log_text:montréal OR log_text:kraków", ["log_text", "unicode", "union"]),
        ("log_text:IN [münchen zürich montréal kraków ошибка σφάλμα]", ["log_text", "unicode", "termset", "in_list"]),
        (f"+{TS_50PCT} +log_text:ошибка +log_text:error", ["log_text", "unicode", "cyrillic", "date_range", "intersection"]),
    ]
    return [{"query": q, "tags": tags} for q, tags in log_text_queries]


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate log_text benchmark queries.")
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
