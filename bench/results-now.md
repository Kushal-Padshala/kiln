# kiln bench — now

2026-12-04 15:28 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 4.4 MB |  |
| cold start (empty): first frame | 5.24 ms | median, process start → frame on the tty |
| init.store | 1.22 ms |  |
| init.app | 2.50 ms |  |
| init.term | 0.30 ms |  |
| init.kbd | 0.13 ms |  |
| wall incl. exit + tmux | 75.21 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 11.46 ms | median, process start → frame on the tty |
| init.store | 1.30 ms |  |
| init.app | 7.18 ms |  |
| init.term | 0.29 ms |  |
| init.kbd | 0.12 ms |  |
| wall incl. exit + tmux | 102.65 ms |  |
| new thread → agent ready | 110.22 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.47 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.36 ms | sync, on the UI thread |
| first token → on screen | 14.03 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 15.15 ms |  |
| key → frame p50 idle | 0.23 ms | n=109 |
| key → frame p99 idle | 1.08 ms |  |
| draw p50 / p99 idle | 220 / 824 µs |  |
| bytes per frame p50 idle | 91 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.27 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 1.96 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 444 / 1134 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 108 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 9.0 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 7.7 MB | tree 53.0 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 108 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 131,038 chunks/s | 653 KB/s |
| 20k tokens: draw p50 / max | 1109 / 5498 µs | 15 frames |
| 20k tokens: draw first vs last fifth | 709 → 808 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 398 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1122 / 2418 µs | 402 frames |
| 50 KB markdown: draw first vs last fifth | 884 → 1231 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 230 ms | total |
| draw p50 / p99 / max | 751 / 5648 / 8522 µs | 357 frames |
| kiln RSS before / after scroll | 11.0 / 15.3 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 11.2 MB |  |
| kiln RSS (empty) | 6.1 MB |  |
| kiln RSS with 8 idle agents | 7.2 MB | tree 128.6 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
