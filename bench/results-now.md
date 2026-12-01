# kiln bench — now

2026-12-01 10:08 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 4.2 MB |  |
| cold start (empty): first frame | 4.79 ms | median, process start → frame on the tty |
| init.store | 0.92 ms |  |
| init.app | 1.82 ms |  |
| init.term | 0.21 ms |  |
| init.kbd | 0.11 ms |  |
| wall incl. exit + tmux | 73.96 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 10.28 ms | median, process start → frame on the tty |
| init.store | 1.00 ms |  |
| init.app | 6.84 ms |  |
| init.term | 0.26 ms |  |
| init.kbd | 0.15 ms |  |
| wall incl. exit + tmux | 88.92 ms |  |
| new thread → agent ready | 99.62 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 1.75 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.69 ms | sync, on the UI thread |
| first token → on screen | 10.94 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 13.94 ms |  |
| key → frame p50 idle | 0.22 ms | n=99 |
| key → frame p99 idle | 1.00 ms |  |
| draw p50 / p99 idle | 277 / 9946 µs |  |
| bytes per frame p50 idle | 176 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.19 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 1.04 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 277 / 789 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 108 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 8.6 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 7.5 MB | tree 53.0 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 115 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 230,494 chunks/s | 1148 KB/s |
| 20k tokens: draw p50 / max | 675 / 1160 µs | 10 frames |
| 20k tokens: draw first vs last fifth | 515 → 538 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 401 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1014 / 2298 µs | 401 frames |
| 50 KB markdown: draw first vs last fifth | 877 → 1236 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 150 ms | total |
| draw p50 / p99 / max | 528 / 5814 / 9335 µs | 322 frames |
| kiln RSS before / after scroll | 10.8 / 15.1 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 11.2 MB |  |
| kiln RSS (empty) | 6.1 MB |  |
| kiln RSS with 8 idle agents | 7.2 MB | tree 128.2 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
