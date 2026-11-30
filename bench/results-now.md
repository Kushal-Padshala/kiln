# kiln bench — now

2026-11-30 12:02 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 3.8 MB |  |
| cold start (empty): first frame | 16.96 ms | median, process start → frame on the tty |
| init.store | 4.49 ms |  |
| init.app | 5.73 ms |  |
| init.term | 1.36 ms |  |
| init.kbd | 1.49 ms |  |
| wall incl. exit + tmux | 313.22 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 20.56 ms | median, process start → frame on the tty |
| init.store | 2.86 ms |  |
| init.app | 12.71 ms |  |
| init.term | 0.61 ms |  |
| init.kbd | 0.26 ms |  |
| wall incl. exit + tmux | 281.80 ms |  |
| new thread → agent ready | 312.52 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.55 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.49 ms | sync, on the UI thread |
| first token → on screen | 89.39 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 91.22 ms |  |
| key → frame p50 idle | 0.47 ms | n=99 |
| key → frame p99 idle | 7.10 ms |  |
| draw p50 / p99 idle | 461 / 19787 µs |  |
| bytes per frame p50 idle | 90 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.53 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 6.74 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 635 / 4750 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 107 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 9.9 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 7.1 MB | tree 50.2 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 82 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 80,409 chunks/s | 400 KB/s |
| 20k tokens: draw p50 / max | 1145 / 9367 µs | 9 frames |
| 20k tokens: draw first vs last fifth | 695 → 9367 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 373 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1460 / 7196 µs | 393 frames |
| 50 KB markdown: draw first vs last fifth | 1472 → 1470 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 380 ms | total |
| draw p50 / p99 / max | 1348 / 11843 / 21442 µs | 382 frames |
| kiln RSS before / after scroll | 10.2 / 15.5 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 10.4 MB |  |
| kiln RSS (empty) | 5.4 MB |  |
| kiln RSS with 8 idle agents | 6.5 MB | tree 125.8 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |

> Run on 2026-11-30 with machine load average 15–30 from unrelated processes (next-server, node); timings are noisier than earlier runs. Idle CPU and the 50 KB streaming row (400 frames) are the stable signals.
