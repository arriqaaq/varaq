| | redb | varaq | varaq ÷ redb |
|---|---:|---:|---:|
| bulk load (key/s) * | 220K (149K–221K) | 132K (110K–142K) | 0.60× |
| individual writes (txn/s) | 3.85K (2.72K–5.17K) | 4.01K (3.09K–4.14K) | 1.04× |
| small batch writes (key/s) | 23.9K (19.3K–24.6K) | 106K (90.8K–108K) | 4.44× |
| sorted inserts (key/s) * | 1.54M (1.29M–1.59M) | 384K (77.2K–414K) | 0.25× |
| nosync writes (txn/s) | 36.9K (25.4K–37.7K) | 50.5K (45.2K–51.2K) | 1.37× |
| len() | 0 ms (0 ms–0 ms) | 757 ms (672 ms–849 ms) | 0.000× |
| random reads (key/s) | 411K (331K–425K) | 511K (460K–567K) | 1.24× |
| random range reads (scan/s) | 198K (179K–206K) | 178K (167K–198K) | 0.90× |
| random reads (4 threads) (key/s) | 1.40M (1.36M–1.49M) | 2.14M (2.09M–2.18M) | 1.53× |
| random reads (8 threads) (key/s) | 1.33M (1.24M–1.54M) | 2.22M (1.97M–2.23M) | 1.67× |
| random reads (16 threads) (key/s) | 1.42M (1.36M–1.51M) | 2.24M (2.04M–2.27M) | 1.58× |
| random reads (32 threads) (key/s) | 1.42M (1.37M–1.52M) | 2.29M (2.02M–2.40M) | 1.61× |
| removals (key/s) * | 142K (116K–154K) | 44.2K (43.8K–44.4K) | 0.31× |
| retain (key/s) * | 781K (459K–861K) | 117K (110K–119K) | 0.15× |
| extract_if (key/s) * | 610K (608K–648K) | 97.6K (79.7K–113K) | 0.16× |
| pop (key/s) * | 826K (599K–857K) | 3.41K (2.92K–3.46K) | 0.004× |
| uncompacted size | 4.00 GiB (4.00 GiB–4.00 GiB) | 41.40 GiB (41.40 GiB–41.40 GiB) |  |
| compacted size | 0.46 GiB (0.46 GiB–0.46 GiB) | N/A |  |

Files at the uncompacted-size measurement, median over runs:

| | length (what the harness reports) | allocated on disk |
|---|---:|---:|
| redb | 4.00 GiB | 2.70 GiB |
| varaq | 41.40 GiB | 2.91 GiB |

| run | engine | exit | peak RSS | wall | varaq chunks per big transaction |
|---|---|---:|---:|---:|---|
| run_1_redb.txt | redb | 0 | 2.8 GiB | 133 s |  |
| run_2_varaq.txt | varaq | 0 | 8.6 GiB | 242 s | 101, 52, 26, 26, 9, 9, 11, 11, 21 |
| run_3_varaq.txt | varaq | 0 | 8.6 GiB | 183 s | 101, 52, 26, 26, 9, 9, 11, 11, 21 |
| run_4_redb.txt | redb | 0 | 2.8 GiB | 104 s |  |
| run_5_redb.txt | redb | 0 | 2.8 GiB | 110 s |  |
| run_6_varaq.txt | varaq | 0 | 8.6 GiB | 180 s | 101, 52, 26, 26, 9, 9, 11, 11, 21 |
