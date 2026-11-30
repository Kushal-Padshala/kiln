# kiln bench — now

2026-11-30 10:08 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 3.5 MB |  |
| cold start (empty): first frame | 3.46 ms | median, process start → frame on the tty |
| init.store | 0.94 ms |  |
| init.app | 1.14 ms |  |
| init.term | 0.19 ms |  |
| init.kbd | 0.07 ms |  |
| wall incl. exit + tmux | 64.27 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 6.51 ms | median, process start → frame on the tty |
| init.store | 1.03 ms |  |
| init.app | 3.64 ms |  |
| init.term | 0.19 ms |  |
| init.kbd | 0.05 ms |  |
| wall incl. exit + tmux | 69.64 ms |  |
| new thread → agent ready | 65.04 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.06 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.27 ms | sync, on the UI thread |
| first token → on screen | 9.65 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 10.37 ms |  |
| key → frame p50 idle | 0.26 ms | n=99 |
| key → frame p99 idle | 0.45 ms |  |
| draw p50 / p99 idle | 260 / 1062 µs |  |
| bytes per frame p50 idle | 90 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.21 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 1.64 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 340 / 863 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 106 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 9.0 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 6.5 MB | tree 51.3 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 110 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 233,209 chunks/s | 1161 KB/s |
| 20k tokens: draw p50 / max | 575 / 1002 µs | 10 frames |
| 20k tokens: draw first vs last fifth | 534 → 552 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 400 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1097 / 2299 µs | 400 frames |
| 50 KB markdown: draw first vs last fifth | 762 → 1404 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 160 ms | total |
| draw p50 / p99 / max | 553 / 11987 / 23825 µs | 300 frames |
| kiln RSS before / after scroll | 10.0 / 9.9 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 10.2 MB |  |
| kiln RSS (empty) | 5.2 MB |  |
| kiln RSS with 8 idle agents | 6.0 MB | tree 124.7 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
