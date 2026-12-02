# kiln bench — now

2026-12-01 18:13 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 4.3 MB |  |
| cold start (empty): first frame | 5.95 ms | median, process start → frame on the tty |
| init.store | 1.28 ms |  |
| init.app | 2.94 ms |  |
| init.term | 0.33 ms |  |
| init.kbd | 0.14 ms |  |
| wall incl. exit + tmux | 98.95 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 10.38 ms | median, process start → frame on the tty |
| init.store | 1.32 ms |  |
| init.app | 6.01 ms |  |
| init.term | 0.30 ms |  |
| init.kbd | 0.13 ms |  |
| wall incl. exit + tmux | 92.26 ms |  |
| new thread → agent ready | 106.05 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.23 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.35 ms | sync, on the UI thread |
| first token → on screen | 10.99 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 12.07 ms |  |
| key → frame p50 idle | 0.30 ms | n=109 |
| key → frame p99 idle | 2.42 ms |  |
| draw p50 / p99 idle | 299 / 1240 µs |  |
| bytes per frame p50 idle | 91 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.31 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 3.47 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 405 / 852 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 107 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 8.3 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 8.2 MB | tree 53.8 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 111 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 129,538 chunks/s | 645 KB/s |
| 20k tokens: draw p50 / max | 800 / 3637 µs | 15 frames |
| 20k tokens: draw first vs last fifth | 898 → 781 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 393 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1130 / 5585 µs | 401 frames |
| 50 KB markdown: draw first vs last fifth | 908 → 1276 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 240 ms | total |
| draw p50 / p99 / max | 884 / 5787 / 9101 µs | 362 frames |
| kiln RSS before / after scroll | 10.8 / 15.4 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 11.2 MB |  |
| kiln RSS (empty) | 6.0 MB |  |
| kiln RSS with 8 idle agents | 6.3 MB | tree 109.9 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
