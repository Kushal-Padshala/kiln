# hosh bench — after

2026-11-30 08:43 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 3.4 MB |  |
| cold start (empty): first frame | 6.62 ms | median, process start → frame on the tty |
| init.store | 2.48 ms |  |
| init.app | 2.11 ms |  |
| init.term | 0.32 ms |  |
| init.kbd | 0.12 ms |  |
| wall incl. exit + tmux | 128.08 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 9.68 ms | median, process start → frame on the tty |
| init.store | 1.46 ms |  |
| init.app | 5.12 ms |  |
| init.term | 0.40 ms |  |
| init.kbd | 0.31 ms |  |
| wall incl. exit + tmux | 112.87 ms |  |
| new thread → agent ready | 45.46 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.05 ms | hosh overhead before the agent sees it |
| of which sqlite save | 0.31 ms | sync, on the UI thread |
| first token → on screen | 9.91 ms | hosh overhead after the agent answers |
| enter → first word (fake) | 10.69 ms |  |
| key → frame p50 idle | 0.33 ms | n=99 |
| key → frame p99 idle | 1.60 ms |  |
| draw p50 / p99 idle | 328 / 1818 µs |  |
| bytes per frame p50 idle | 90 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.32 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 1.54 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 526 / 1563 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 106 B |  |
| hosh CPU under load (3 agents streaming 300 tok/s) | 11.0 % |  |
| hosh RSS under load (3 agents streaming 300 tok/s) | 5.6 MB | tree 44.0 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 100 | coalesced; cap 120 |
| 20k tokens: hosh ingest | 218,374 chunks/s | 1088 KB/s |
| 20k tokens: draw p50 / max | 810 / 1478 µs | 11 frames |
| 20k tokens: draw first vs last fifth | 659 → 1204 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: hosh ingest | 393 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1314 / 17139 µs | 396 frames |
| 50 KB markdown: draw first vs last fifth | 1283 → 1362 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 220 ms | total |
| draw p50 / p99 / max | 745 / 5154 / 9110 µs | 325 frames |
| hosh RSS before / after scroll | 9.6 / 14.9 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| hosh RSS (40 threads loaded) | 9.9 MB |  |
| hosh RSS (empty) | 5.0 MB |  |
| hosh RSS with 8 idle agents | 5.7 MB | tree 124.7 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
