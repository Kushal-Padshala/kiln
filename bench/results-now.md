# kiln bench — ui

2026-12-01 17:57 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 4.3 MB |  |
| cold start (empty): first frame | 3.58 ms | median, process start → frame on the tty |
| init.store | 0.84 ms |  |
| init.app | 1.67 ms |  |
| init.term | 0.19 ms |  |
| init.kbd | 0.08 ms |  |
| wall incl. exit + tmux | 55.15 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 6.85 ms | median, process start → frame on the tty |
| init.store | 0.85 ms |  |
| init.app | 4.11 ms |  |
| init.term | 0.19 ms |  |
| init.kbd | 0.07 ms |  |
| wall incl. exit + tmux | 58.48 ms |  |
| new thread → agent ready | 52.48 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 0.13 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.19 ms | sync, on the UI thread |
| first token → on screen | 9.03 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 9.65 ms |  |
| key → frame p50 idle | 0.26 ms | n=99 |
| key → frame p99 idle | 4.52 ms |  |
| draw p50 / p99 idle | 260 / 930 µs |  |
| bytes per frame p50 idle | 91 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.27 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 0.85 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 381 / 809 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 108 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 8.3 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 7.8 MB | tree 53.2 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 111 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 182,872 chunks/s | 911 KB/s |
| 20k tokens: draw p50 / max | 709 / 947 µs | 13 frames |
| 20k tokens: draw first vs last fifth | 592 → 714 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 399 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1241 / 2281 µs | 401 frames |
| 50 KB markdown: draw first vs last fifth | 874 → 1382 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 180 ms | total |
| draw p50 / p99 / max | 554 / 5618 / 13914 µs | 333 frames |
| kiln RSS before / after scroll | 11.0 / 15.3 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 11.3 MB |  |
| kiln RSS (empty) | 6.2 MB |  |
| kiln RSS with 8 idle agents | 7.3 MB | tree 128.3 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |
