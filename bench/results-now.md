# kiln bench — now

2026-11-30 11:20 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 3.7 MB |  |
| cold start (empty): first frame | 8.76 ms | median, process start → frame on the tty |
| init.store | 2.54 ms |  |
| init.app | 2.49 ms |  |
| init.term | 0.75 ms |  |
| init.kbd | 0.25 ms |  |
| wall incl. exit + tmux | 169.39 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 11.72 ms | median, process start → frame on the tty |
| init.store | 1.84 ms |  |
| init.app | 6.72 ms |  |
| init.term | 0.48 ms |  |
| init.kbd | 0.11 ms |  |
| wall incl. exit + tmux | 140.75 ms |  |
| new thread → agent ready | 98.30 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.07 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.32 ms | sync, on the UI thread |
| first token → on screen | 11.03 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 11.96 ms |  |
| key → frame p50 idle | 0.41 ms | n=99 |
| key → frame p99 idle | 1.66 ms |  |
| draw p50 / p99 idle | 406 / 1834 µs |  |
| bytes per frame p50 idle | 90 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.50 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 2.05 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 593 / 1906 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 107 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 10.6 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 6.2 MB | tree 39.2 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 98 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 123,066 chunks/s | 613 KB/s |
| 20k tokens: draw p50 / max | 1031 / 1767 µs | 17 frames |
| 20k tokens: draw first vs last fifth | 897 → 1032 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 380 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1432 / 6770 µs | 393 frames |
| 50 KB markdown: draw first vs last fifth | 1320 → 1288 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 320 ms | total |
| draw p50 / p99 / max | 1114 / 7270 / 10509 µs | 340 frames |
| kiln RSS before / after scroll | 10.1 / 15.4 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 10.3 MB |  |
| kiln RSS (empty) | 5.5 MB |  |
| kiln RSS with 8 idle agents | 5.9 MB | tree 126.1 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
