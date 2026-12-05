# kiln bench — now

2026-12-05 01:16 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 4.6 MB |  |
| cold start (empty): first frame | 5.60 ms | median, process start → frame on the tty |
| init.store | 1.34 ms |  |
| init.app | 2.49 ms |  |
| init.term | 0.28 ms |  |
| init.kbd | 0.13 ms |  |
| wall incl. exit + tmux | 83.69 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 11.87 ms | median, process start → frame on the tty |
| init.store | 1.55 ms |  |
| init.app | 7.11 ms |  |
| init.term | 0.26 ms |  |
| init.kbd | 0.12 ms |  |
| wall incl. exit + tmux | 267.96 ms |  |
| new thread → agent ready | 111.11 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.20 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.40 ms | sync, on the UI thread |
| first token → on screen | 10.78 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 11.86 ms |  |
| key → frame p50 idle | 0.31 ms | n=109 |
| key → frame p99 idle | 1.79 ms |  |
| draw p50 / p99 idle | 292 / 1761 µs |  |
| bytes per frame p50 idle | 91 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.31 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 1.78 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 397 / 771 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 106 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 8.3 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 8.2 MB | tree 54.5 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 105 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 134,563 chunks/s | 670 KB/s |
| 20k tokens: draw p50 / max | 960 / 1574 µs | 7 frames |
| 20k tokens: draw first vs last fifth | 668 → 1574 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 336 chunks/s | 8 KB/s |
| 50 KB markdown: draw p50 / max | 1000 / 14769 µs | 469 frames |
| 50 KB markdown: draw first vs last fifth | 967 → 939 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 230 ms | total |
| draw p50 / p99 / max | 819 / 5640 / 8856 µs | 348 frames |
| kiln RSS before / after scroll | 11.5 / 15.1 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 11.8 MB |  |
| kiln RSS (empty) | 6.3 MB |  |
| kiln RSS with 8 idle agents | 8.0 MB | tree 131.4 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
