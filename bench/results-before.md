# hosh bench — before

2026-11-30 08:19 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 4.4 MB |  |
| cold start (empty): first frame | 5.58 ms | median, process start → frame on the tty |
| init.store | 1.41 ms |  |
| init.app | 1.80 ms |  |
| init.term | 0.26 ms |  |
| init.kbd | 0.14 ms |  |
| wall incl. exit + tmux | 103.41 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 60.89 ms | median, process start → frame on the tty |
| init.store | 1.57 ms |  |
| init.app | 9.55 ms |  |
| init.term | 0.26 ms |  |
| init.kbd | 0.14 ms |  |
| wall incl. exit + tmux | 170.38 ms |  |
| new thread → agent ready | 47.20 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.06 ms | hosh overhead before the agent sees it |
| of which sqlite save | 0.50 ms | sync, on the UI thread |
| first token → on screen | 10.77 ms | hosh overhead after the agent answers |
| enter → first word (fake) | 11.65 ms |  |
| key → frame p50 idle | 0.34 ms | n=99 |
| key → frame p99 idle | 0.42 ms |  |
| draw p50 / p99 idle | 338 / 1117 µs |  |
| bytes per frame p50 idle | 90 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.35 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 44.47 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 608 / 1599 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 107 B |  |
| hosh CPU under load (3 agents streaming 300 tok/s) | 16.6 % |  |
| hosh RSS under load (3 agents streaming 300 tok/s) | 6.8 MB | tree 50.9 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 104 | coalesced; cap 120 |
| 20k tokens: hosh ingest | 223,972 chunks/s | 1115 KB/s |
| 20k tokens: draw p50 / max | 1563 / 3148 µs | 10 frames |
| 20k tokens: draw early vs late | 726.0 → 2991.5 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: hosh ingest | 298,408 chunks/s | 6992 KB/s |
| 50 KB markdown: draw p50 / max | 608 / 608 µs | 1 frames |
| scroll 100 pages + 5 resizes: CPU | 320 ms | total |
| draw p50 / p99 / max | 574 / 41592 / 56425 µs | 306 frames |
| hosh RSS before / after scroll | 34.5 / 54.1 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| hosh RSS (40 threads loaded) | 37.0 MB |  |
| hosh RSS (empty) | 5.2 MB |  |
| hosh RSS with 8 idle agents | 5.9 MB | tree 124.0 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
