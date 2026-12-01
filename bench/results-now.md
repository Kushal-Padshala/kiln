# kiln bench — now

2026-11-30 21:13 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 4.0 MB |  |
| cold start (empty): first frame | 5.25 ms | median, process start → frame on the tty |
| init.store | 1.23 ms |  |
| init.app | 2.17 ms |  |
| init.term | 0.27 ms |  |
| init.kbd | 0.09 ms |  |
| wall incl. exit + tmux | 90.64 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 9.17 ms | median, process start → frame on the tty |
| init.store | 1.16 ms |  |
| init.app | 5.43 ms |  |
| init.term | 0.27 ms |  |
| init.kbd | 0.09 ms |  |
| wall incl. exit + tmux | 90.89 ms |  |
| new thread → agent ready | 37.28 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.14 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.15 ms | sync, on the UI thread |
| first token → on screen | 9.52 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 10.08 ms |  |
| key → frame p50 idle | 0.25 ms | n=99 |
| key → frame p99 idle | 0.41 ms |  |
| draw p50 / p99 idle | 239 / 1129 µs |  |
| bytes per frame p50 idle | 90 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.22 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 0.72 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 333 / 846 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 105 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 7.6 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 7.4 MB | tree 53.0 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 111 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 212,909 chunks/s | 1060 KB/s |
| 20k tokens: draw p50 / max | 731 / 1121 µs | 11 frames |
| 20k tokens: draw first vs last fifth | 585 → 635 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 399 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 897 / 2415 µs | 405 frames |
| 50 KB markdown: draw first vs last fifth | 852 → 1003 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 200 ms | total |
| draw p50 / p99 / max | 656 / 5466 / 7952 µs | 335 frames |
| kiln RSS before / after scroll | 10.6 / 15.7 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 11.0 MB |  |
| kiln RSS (empty) | 5.9 MB |  |
| kiln RSS with 8 idle agents | 6.9 MB | tree 127.9 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
