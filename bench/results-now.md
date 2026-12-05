# kiln bench — now

2026-12-05 00:33 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 4.6 MB |  |
| cold start (empty): first frame | 5.94 ms | median, process start → frame on the tty |
| init.store | 1.50 ms |  |
| init.app | 2.70 ms |  |
| init.term | 0.33 ms |  |
| init.kbd | 0.15 ms |  |
| wall incl. exit + tmux | 83.15 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 8.30 ms | median, process start → frame on the tty |
| init.store | 1.07 ms |  |
| init.app | 4.59 ms |  |
| init.term | 0.22 ms |  |
| init.kbd | 0.09 ms |  |
| wall incl. exit + tmux | 167.70 ms |  |
| new thread → agent ready | 129.39 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.21 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.33 ms | sync, on the UI thread |
| first token → on screen | 13.58 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 14.89 ms |  |
| key → frame p50 idle | 0.34 ms | n=109 |
| key → frame p99 idle | 10.03 ms |  |
| draw p50 / p99 idle | 327 / 10012 µs |  |
| bytes per frame p50 idle | 91 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.42 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 3.67 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 524 / 1642 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 108 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 10.3 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 8.0 MB | tree 53.6 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 107 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 104,502 chunks/s | 520 KB/s |
| 20k tokens: draw p50 / max | 1550 / 7376 µs | 12 frames |
| 20k tokens: draw first vs last fifth | 1959 → 1352 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 357 chunks/s | 8 KB/s |
| 50 KB markdown: draw p50 / max | 1315 / 40917 µs | 378 frames |
| 50 KB markdown: draw first vs last fifth | 1291 → 1469 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 330 ms | total |
| draw p50 / p99 / max | 1183 / 11436 / 20481 µs | 371 frames |
| kiln RSS before / after scroll | 11.2 / 14.9 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 11.4 MB |  |
| kiln RSS (empty) | 6.1 MB |  |
| kiln RSS with 8 idle agents | 7.5 MB | tree 128.8 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
