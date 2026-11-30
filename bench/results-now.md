# kiln bench — now

2026-11-30 12:18 · arm64 · Apple M4

| metric | value | note |
|---|---|---|
| binary size | 3.8 MB |  |
| cold start (empty): first frame | 8.11 ms | median, process start → frame on the tty |
| init.store | 2.47 ms |  |
| init.app | 2.54 ms |  |
| init.term | 0.55 ms |  |
| init.kbd | 0.12 ms |  |
| wall incl. exit + tmux | 164.56 ms |  |
| relaunch (40 threads, 7.5k blocks): first frame | 15.59 ms | median, process start → frame on the tty |
| init.store | 2.71 ms |  |
| init.app | 7.97 ms |  |
| init.term | 0.45 ms |  |
| init.kbd | 0.13 ms |  |
| wall incl. exit + tmux | 176.62 ms |  |
| new thread → agent ready | 99.19 ms | spawn + initialize + session/new (python agent) |
| enter → prompt on agent stdin | 1.43 ms | kiln overhead before the agent sees it |
| of which sqlite save | 0.95 ms | sync, on the UI thread |
| first token → on screen | 10.39 ms | kiln overhead after the agent answers |
| enter → first word (fake) | 13.42 ms |  |
| key → frame p50 idle | 0.53 ms | n=99 |
| key → frame p99 idle | 3.15 ms |  |
| draw p50 / p99 idle | 525 / 3144 µs |  |
| bytes per frame p50 idle | 90 B |  |
| key → frame p50 under load (3 agents streaming 300 tok/s) | 0.58 ms | n=177 |
| key → frame p99 under load (3 agents streaming 300 tok/s) | 2.89 ms |  |
| draw p50 / p99 under load (3 agents streaming 300 tok/s) | 655 / 2244 µs |  |
| bytes per frame p50 under load (3 agents streaming 300 tok/s) | 107 B |  |
| kiln CPU under load (3 agents streaming 300 tok/s) | 9.6 % |  |
| kiln RSS under load (3 agents streaming 300 tok/s) | 7.0 MB | tree 51.8 MB |
| frames/s under load (3 agents streaming 300 tok/s) | 89 | coalesced; cap 120 |
| 20k tokens: kiln ingest | 103,708 chunks/s | 517 KB/s |
| 20k tokens: draw p50 / max | 1138 / 2588 µs | 13 frames |
| 20k tokens: draw first vs last fifth | 966 → 1338 µs | flat = linear; growing = re-rendering whole reply |
| 50 KB markdown: kiln ingest | 366 chunks/s | 9 KB/s |
| 50 KB markdown: draw p50 / max | 1520 / 7751 µs | 377 frames |
| 50 KB markdown: draw first vs last fifth | 1447 → 1459 µs | flat = linear; growing = re-rendering whole reply |
| scroll 100 pages + 5 resizes: CPU | 410 ms | total |
| draw p50 / p99 / max | 1310 / 13080 / 108166 µs | 386 frames |
| kiln RSS before / after scroll | 10.1 / 15.2 MB |  |
| idle CPU (40 threads loaded) | 0.00 % | 10 s window |
| kiln RSS (40 threads loaded) | 10.3 MB |  |
| kiln RSS (empty) | 5.5 MB |  |
| kiln RSS with 8 idle agents | 5.6 MB | tree 119.1 MB (8 child procs) |
| idle CPU with 8 idle agents (tree) | 0.00 % |  |

A/B against the commit before lanes (a01b5fb~1), run back-to-back on the same machine
(load average 16–50 from other apps, so single runs are noisy):

| | before lanes | with lanes |
|---|---|---|
| cold start, first frame | 8.15 ms | 8.11 ms |
| relaunch, 40 rooms | 20.55 ms | 15.59 ms |
| key → frame p99, idle | 1.73 ms | 3.15 ms |
| key → frame p99, 3 agents streaming | 3.01 ms | 2.89 ms |
| 50 KB reply, draw first → last fifth | 1892 → 1512 µs | 1447 → 1459 µs |
| idle CPU, 40 rooms / 8 agents | 0.00 % / 0.00 % | 0.00 % / 0.00 % |
