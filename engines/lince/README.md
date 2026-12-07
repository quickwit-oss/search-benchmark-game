# lince

lince is a full-text search engine written from scratch in Rust for search-benchmark-game: an inverted index with block-compressed postings and positions, BM25 scoring, boolean and phrase queries, and top-k collection. It does not wrap or reuse the core of Tantivy, Lucene, PISA or any other engine; its only dependencies are `serde_json` and `memmap2`.

The Makefile provides the `compile`, `index`, `serve` and `clean` targets. `make index` builds `idx/` from `$(CORPUS)` and `make serve` answers the benchmark protocol on stdin/stdout. `target/release/lince-debug idx < queries.txt` prints the 10 best hits of each query as JSON lines.

## Tokenization

A token is a maximal run of Unicode alphanumeric characters, lowercased. A token longer than 255 characters is split into chunks of 255, which is what Lucene's `StandardTokenizer` does with its default `maxTokenLength`. There is no stemming and no stop word removal. Positions are consecutive from 0 in each document. On the benchmark corpus, whose text only contains `[a-z ]`, this amounts to splitting on spaces.

Queries are analyzed with the same tokenizer. A phrase with a single token is a term query.

## Scoring

BM25 computed in `f32` with `k1 = 1.2` and `b = 0.75`:

- `idf(t) = ln(1 + (N - df + 0.5) / (df + 0.5))`, where `N` is the number of documents in the index.
- `avgdl = total_tokens / N`.
- `dl` is the document length encoded in one byte with Lucene's `SmallFloat.intToByte4` and decoded with `byte4ToInt`; this table is identical to Tantivy's `FIELD_NORMS_TABLE`.
- Term: `idf * (k1 + 1) * tf / (tf + k1 * (1 - b + b * dl / avgdl))`.
- Phrase: the same formula, with `tf` the number of occurrences of the phrase and `idf` the sum of the idf of its terms.
- Boolean: the sum of the scores of the matching MUST and SHOULD clauses; MUST_NOT clauses do not score.

Ties in top-k are broken by the lower internal doc id, which is the line number of the document in the corpus.

## Differences from Lucene

- Scoring parameters: lince uses the defaults of Lucene's `BM25Similarity()` (`k1 = 1.2`, `b = 0.75`), which are also Tantivy's. The benchmark's Lucene engine uses `BM25Similarity(0.9, 0.4)`, so its top-k ranking can differ from lince's; counts are not affected. lince also keeps the constant `(k1 + 1)` factor that Lucene drops, which does not change the order of results.
- Long tokens: Tantivy's `default` tokenizer drops tokens of 40 bytes or more; lince keeps them, as Lucene does. On the benchmark corpus this can change the count of a query on such a token compared to Tantivy.
- Query language: lince supports a subset of Lucene's query syntax: terms, quoted phrases (slop 0) and the `+` (MUST) and `-` (MUST_NOT) prefixes; clauses without a prefix are SHOULD. If there is at least one MUST clause, SHOULD clauses only add to the score. A query with only MUST_NOT clauses matches nothing, as in Lucene. Any other syntax (parentheses, `field:`, `~`, `^`, wildcards, `AND`/`OR`/`NOT`) answers `UNSUPPORTED`. All queries in `queries.txt` fall within the subset.

## Documented count differences

There are no documented count differences with Tantivy 0.26 or Lucene 10.4.0 at this time.

## Results

One full run of the benchmark on 2026-12-06, on an AMD Ryzen 5 5600G with 14 GiB of RAM under Arch Linux, without CPU isolation: the full corpus (5,032,104 documents), the 962 queries of `queries.txt` and the seven commands, with `WARMUP_TIME=60` and `NUM_ITER=10`, against tantivy-0.26 and lucene-10.4.0 in the same run. Counts were identical to both engines for every query and command.

Mean latency ratio (lince / reference; the mean of all durations of the command; above 1 means lince took longer):

| Command | lince / tantivy-0.26 | lince / lucene-10.4.0 |
|---|---:|---:|
| COUNT | 1.50 | 1.47 |
| TOP_10 | 1.87 | 2.10 |
| TOP_100 | 1.99 | 1.92 |
| TOP_1000 | 1.92 | 1.83 |
| TOP_10_COUNT | 1.20 | 0.71 |
| TOP_100_COUNT | 1.20 | 0.69 |
| TOP_1000_COUNT | 1.19 | 0.69 |

With identical counts, `COUNT` and the `*_COUNT` commands answer the same question with the same result, so these ratios hold for this machine and this run. `TOP_10`, `TOP_100` and `TOP_1000` are comparable but not identical (top-k can differ, and the Lucene engine scores with `k1 = 0.9, b = 0.4`), so their ratios are a cost, not a speed ranking. This is a single run on a single machine: it is not a general claim that lince is faster or slower than any other engine.

