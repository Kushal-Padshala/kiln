# kiln bench — now

2026-12-06 16:33 · arm64 · Apple M6

| metric | value | note |
|---|---|---|
| binary size | 9.8 MB |  |
| cold start (empty): first frame | 3.83 ms | median, process start → frame on the tty |
| init.store | 0.50 ms |  |
| init.app | 0.70 ms |  |
| init.term | 0.12 ms |  |
| init.kbd | 0.06 ms |  |
| wall incl. exit + tmux | 557.11 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 4.54 ms | median, process start → frame on the tty |
| init.store | 0.38 ms |  |
| init.app | 1.65 ms |  |
| init.term | 0.09 ms |  |
| init.kbd | 0.05 ms |  |
| wall incl. exit + tmux | 1610.02 ms |  |
| new thread → agent ready | 14.76 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.06 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.10 ms | sync, on the UI thread |
| first token → on screen | 12.96 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 13.80 ms |  |
| key → frame p50 idle | 0.19 ms | n=88 |
| key → frame p99 idle | 0.55 ms |  |
| draw p50 / p99 idle | 270 / 3033 µs | render + terminal write |
| render p50 / p99 idle | 202 / 1602 µs | kiln's own CPU per frame |
| bytes per frame p50 idle | 91 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.23 ms | n=88 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 4.49 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 335 / 5206 µs | render + terminal write |
| render p50 / p99 under load (3 agents streaming 300 tok/s) | 256 / 4677 µs | kiln's own CPU per frame |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 406 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 9.6 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 22.8 MB | tree 69.7 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 102 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 502,121 chunks/s | 2501 KB/s |
| 20k tokens: render p50 / max | 888 / 3052 µs | 4 frames |
| 50 KB markdown: kiln ingest | 403 chunks/s | 9 KB/s |
| 50 KB markdown: render p50 / max | 594 / 7495 µs | 364 frames |
| 50 KB markdown: render first vs last fifth | 242 → 742 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 340 ms | total |
| render p50 / p99 / max | 1312 / 12681 / 15476 µs | 267 frames |
| kiln RSS before / after scroll | 13.3 / 25.0 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 22.3 MB |  |
| kiln RSS (empty) | 9.3 MB |  |
| kiln RSS with 8 idle agents | 24.2 MB | tree 318.7 MB (9 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % | 8 agents still up |
