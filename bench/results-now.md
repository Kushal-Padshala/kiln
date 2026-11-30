# hosh bench — now

2026-11-30 09:53 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 3.5 MB |  |
| cold start (empty): first frame | 5.52 ms | median, process start → frame on the tty |
| init.store | 1.51 ms |  |
| init.app | 1.89 ms |  |
| init.term | 0.36 ms |  |
| init.kbd | 0.12 ms |  |
| wall incl. exit + tmux | 112.36 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 6.27 ms | median, process start → frame on the tty |
| init.store | 0.96 ms |  |
| init.app | 3.49 ms |  |
| init.term | 0.19 ms |  |
| init.kbd | 0.06 ms |  |
| wall incl. exit + tmux | 67.99 ms |  |
| new thread → agent ready | 54.58 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.04 ms | hosh overhead before the agent sees it |
| of which sqlite save | 0.21 ms | sync, on the UI thread |
| first token → on screen | 10.61 ms | hosh overhead after the agent answers |
| enter → first word (fake) | 11.23 ms |  |
| key → frame p50 idle | 0.30 ms | n=99 |
| key → frame p99 idle | 1.34 ms |  |
| draw p50 / p99 idle | 297 / 1264 µs |  |
| bytes per frame p50 idle | 90 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.22 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 0.89 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 362 / 848 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 106 B |  |
| hosh CPU under load (3 agents streaming 300 tok/s) | 9.0 % |  |
| hosh RSS under load (3 agents streaming 300 tok/s) | 6.6 MB | tree 51.1 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 110 | coalesced; cap 120 |
| 20k tokens: hosh ingest | 236,801 chunks/s | 1179 KB/s |
| 20k tokens: draw p50 / max | 556 / 644 µs | 10 frames |
| 20k tokens: draw first vs last fifth | 525 → 500 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: hosh ingest | 400 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1342 / 2456 µs | 398 frames |
| 50 KB markdown: draw first vs last fifth | 1338 → 1369 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 130 ms | total |
| draw p50 / p99 / max | 537 / 5295 / 10436 µs | 302 frames |
| hosh RSS before / after scroll | 10.0 / 15.1 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| hosh RSS (40 threads loaded) | 10.1 MB |  |
| hosh RSS (empty) | 5.3 MB |  |
| hosh RSS with 8 idle agents | 6.1 MB | tree 124.8 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
