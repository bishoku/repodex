# Repodex 1.0.0 local comparison

Build both revisions with `cargo build --release --locked` and keep a separate executable for each. Run the following from the 1.0.0 checkout with Python 3.10+, Git and ps.

```sh
python3 scripts/benchmark.py /path/to/v0.2.4 /path/to/v1.0.0
```

One temporary Git upstream contains 1,500 Java files with 18,000 methods and a 50,000-line text file replaced at HEAD. The harness starts each server five times, alternating order. Each process uses a fresh data directory and a 1 MiB file limit. An outline request pays the initial clone cost. Cold refers to the first symbol scan, excluding the clone. Each remaining latency is the median of nine sequential localhost calls per process. The table reports the median across the five processes.

| Workload | v0.2.4 | v1.0.0 |
|---|---:|---:|
| Cold symbol search, 20 results | 40.14 ms | 38.53 ms |
| Warm symbol search, 20 results | 18.50 ms | 9.74 ms |
| Literal usage search, one matching file | 41.03 ms | 32.77 ms |
| Compact single-commit diff | 35.20 ms | 34.38 ms |
| Batch of 20 ranges in one file | 41.56 ms | 24.02 ms |
| Server RSS at end of workload | 40,688 KiB | 34,960 KiB |

Timings include HTTP and JSON decoding. Small differences in cold scans and diffs can reflect run-to-run noise. RSS is a single post-workload sample per process and excludes Git children. Peak usage can be higher, particularly for large diffs or concurrent scans. These synthetic local results do not predict Bitbucket network latency or cluster throughput.
