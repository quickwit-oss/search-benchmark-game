# Benchmark TODO

## Concurrent Throughput (QPS) & Tail Latency

Measure multi-threaded query throughput and tail latency (p50 / p95 / p99) without Python/pipe IPC distortion:

- Add an in-process concurrent benchmark mode to each engine binary (e.g. `--qps --threads N --duration 30 --command <CMD> --queries <TSV>` or a dedicated command).
- Load the query schedule into memory, warm up all `N` worker threads for a fixed window (e.g. 10–15s), then run `N` threads (`1`, `4`, `8`, `num_cpus`) concurrently over a shared `Searcher` / `IndexSearcher` using deterministic per-thread shuffled schedules for a fixed duration (e.g. 30s).
- Record total completed queries / elapsed time (**QPS**) and per-query latency histograms (**p50 / p95 / p99**) into `results.json`.
- Decide whether to parse queries per request (end-to-end) or pre-parse before timing (execution-only), or support both via a flag.
