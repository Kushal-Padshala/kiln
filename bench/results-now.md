# kiln bench — now

2026-12-01 10:03 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 4.2 MB |  |
| cold start (empty): first frame | 5.45 ms | median, process start → frame on the tty |
| init.store | 1.03 ms |  |
| init.app | 2.01 ms |  |
| init.term | 0.27 ms |  |
| init.kbd | 0.18 ms |  |
| wall incl. exit + tmux | 81.78 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 7.68 ms | median, process start → frame on the tty |
| init.store | 0.91 ms |  |
| init.app | 4.46 ms |  |
| init.term | 0.25 ms |  |
| init.kbd | 0.18 ms |  |
| wall incl. exit + tmux | 75.76 ms |  |
| new thread → agent ready | 111.85 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.43 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.91 ms | sync, on the UI thread |
| first token → on screen | 9.82 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 11.77 ms |  |
| key → frame p50 idle | 0.31 ms | n=99 |
| key → frame p99 idle | 1.85 ms |  |
| draw p50 / p99 idle | 392 / 2115 µs |  |
| bytes per frame p50 idle | 260 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.19 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 0.95 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 257 / 785 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 107 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 8.6 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 7.7 MB | tree 52.9 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 115 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 185,173 chunks/s | 922 KB/s |
| 20k tokens: draw p50 / max | 672 / 1137 µs | 13 frames |
| 20k tokens: draw first vs last fifth | 687 → 662 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 401 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1273 / 2466 µs | 400 frames |
| 50 KB markdown: draw first vs last fifth | 948 → 1240 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 150 ms | total |
| draw p50 / p99 / max | 514 / 5920 / 8775 µs | 325 frames |
| kiln RSS before / after scroll | 10.9 / 15.2 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 11.2 MB |  |
| kiln RSS (empty) | 6.1 MB |  |
| kiln RSS with 8 idle agents | 7.2 MB | tree 127.7 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
