# kiln bench — now

2026-11-30 13:51 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 3.9 MB |  |
| cold start (empty): first frame | 3.97 ms | median, process start → frame on the tty |
| init.store | 0.92 ms |  |
| init.app | 1.67 ms |  |
| init.term | 0.20 ms |  |
| init.kbd | 0.07 ms |  |
| wall incl. exit + tmux | 66.13 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 6.97 ms | median, process start → frame on the tty |
| init.store | 0.94 ms |  |
| init.app | 4.15 ms |  |
| init.term | 0.28 ms |  |
| init.kbd | 0.09 ms |  |
| wall incl. exit + tmux | 69.56 ms |  |
| new thread → agent ready | 38.45 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.14 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.22 ms | sync, on the UI thread |
| first token → on screen | 11.52 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 12.20 ms |  |
| key → frame p50 idle | 0.29 ms | n=99 |
| key → frame p99 idle | 0.40 ms |  |
| draw p50 / p99 idle | 280 / 1039 µs |  |
| bytes per frame p50 idle | 90 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.28 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 0.74 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 309 / 714 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 105 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 5.0 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 7.3 MB | tree 51.9 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 108 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 242,990 chunks/s | 1210 KB/s |
| 20k tokens: draw p50 / max | 613 / 1187 µs | 10 frames |
| 20k tokens: draw first vs last fifth | 659 → 527 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 342 chunks/s | 8 KB/s |
| 50 KB markdown: draw p50 / max | 724 / 1449 µs | 499 frames |
| 50 KB markdown: draw first vs last fifth | 687 → 726 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 130 ms | total |
| draw p50 / p99 / max | 533 / 4947 / 6901 µs | 318 frames |
| kiln RSS before / after scroll | 10.5 / 15.7 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 10.7 MB |  |
| kiln RSS (empty) | 5.8 MB |  |
| kiln RSS with 8 idle agents | 6.8 MB | tree 126.1 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
