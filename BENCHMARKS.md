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

## v1.3.0 language coverage

Repeat the procedure above with v1.2.2 and v1.3.0 release builds on the same machine. Run a second pass with `python3 scripts/benchmark.py --mixed /path/to/v1.2.2 /path/to/v1.3.0`. The mixed fixture adds 300 unique files per new grammar to the original Java workload while keeping the same 18,000 symbol matches. Only v1.3.0 indexes those extra 1,500 files. Measurements below are local medians over five alternating runs.

| Fixture | Version | Cold search (ms) | Warm search (ms) | Usages (ms) | Diff (ms) | Batch (ms) | RSS (KiB) |
|---|---|---:|---:|---:|---:|---:|---:|
| Java | v1.2.2 | 46.91 | 11.97 | 37.76 | 40.65 | 29.98 | 35952 |
| Java | v1.3.0 | 42.76 | 11.53 | 36.37 | 40.48 | 28.02 | 35424 |
| Mixed | v1.2.2 | 43.22 | 11.27 | 44.74 | 37.21 | 25.94 | 35792 |
| Mixed | v1.3.0 | 48.06 | 11.53 | 42.4 | 38.63 | 28.05 | 44480 |

The additional grammars increase the local release executable from about 20 to 42 MiB. These small fixtures measure the cost of broader indexing. Large SQL migrations and deeply nested configuration files may have different memory profiles.

## v1.4.0 SQL statements and dependencies

The mixed fixture above uses the same files on both release builds. Median local measurements across five alternating runs follow.

| Fixture | Version | Cold search (ms) | Warm search (ms) | Usages (ms) | Diff (ms) | Batch (ms) | RSS (KiB) |
|---|---|---:|---:|---:|---:|---:|---:|
| Mixed | v1.3.0 | 55.67 | 13.47 | 49.06 | 41.31 | 29.74 | 44048 |
| Mixed | v1.4.0 | 52.45 | 12.37 | 48.72 | 40.54 | 28.60 | 44512 |
| SQL | v1.4.0 | 57.48 | 11.07 | 38.26 | 38.87 | 27.58 | 45232 |

Run `python3 scripts/benchmark.py --sql target/release/repodex` on v1.4.0 to add 300 SQL files with a CTE, join, UPDATE and INSERT SELECT plus a separate file with 5,000 adjacent VALUES inserts to the original Java fixture. Warm dependency search for `pay.orders` took 9.60 ms, including HTTP and JSON decoding. The benchmark checks that all 300 dependent files are counted before pagination. v1.3.0 lacks SQL dependency discovery. Small timing differences on the mixed fixture may reflect run-to-run variance.

## v1.5.0 Java persistence

Run the mixed benchmark above with v1.4.0 and v1.5.0 release builds. The second workload uses `python3 scripts/benchmark.py --persistence target/release/repodex` on v1.5.0. It adds one explicitly mapped entity and 300 repository interfaces to the original 1,500 Java files. Each interface declares a JPQL and a native query. The result filter excludes the entity file. All 300 repository files must be counted by the table dependency query.

| Fixture | Version | Cold search (ms) | Warm search (ms) | Usages (ms) | Diff (ms) | Batch (ms) | RSS (KiB) |
|---|---|---:|---:|---:|---:|---:|---:|
| Mixed | v1.4.0 | 49.73 | 11.23 | 44.33 | 37.44 | 26.19 | 43408 |
| Mixed | v1.5.0 | 49.33 | 11.78 | 43.46 | 37.01 | 26.57 | 47200 |
| Persistence | v1.5.0 | 44.51 | 10.87 | 36.69 | 37.36 | 26.24 | 42688 |

Median warm dependency latency was 10.25 ms for `pay.orders` over five local runs of nine requests. Timing and RSS vary between runs. The mixed fixture uses different inputs from the persistence fixture, so compare versions only within the mixed rows.

## JDBC extraction

The combined fixture includes the mixed languages, SQL and Java persistence workloads above. Run both optimized binaries against the same upstream. The separate JDBC fixture adds 300 DAO classes to the original Java workload. Each class contains a parameterized SELECT via a local string, malformed SQL, and an UPDATE. Each dependency request must count all 300 DAOs for `pay.orders`.

```sh
python3 scripts/benchmark.py --mixed --sql --persistence /path/to/v1.5.0 target/release/repodex
python3 scripts/benchmark.py --jdbc target/release/repodex
```

| Fixture | Build | Cold search (ms) | Warm search (ms) | Usages (ms) | Diff (ms) | Batch (ms) | RSS (KiB) |
|---|---|---:|---:|---:|---:|---:|---:|
| Combined | v1.5.0 | 78.55 | 13.96 | 56.88 | 47.71 | 35.16 | 58368 |
| Combined | JDBC | 75.35 | 14.56 | 57.50 | 43.59 | 28.75 | 58624 |
| JDBC | JDBC | 50.82 | 11.67 | 42.20 | 40.81 | 30.97 | 42304 |

Warm table dependency medians on the combined workload were 13.18 ms and 11.15 ms for SQL, and 13.34 ms and 11.56 ms for Java persistence, respectively. The dedicated JDBC workload took 11.02 ms for warm table dependency search. Only the combined rows are directly comparable. These are five-run local medians, with variation between runs. They do not establish production latency or a statistically significant speed change.
