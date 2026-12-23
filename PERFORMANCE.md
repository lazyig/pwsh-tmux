# Performance comparison with tmux 3.8 (2026-11-23)

This file compares pwsh-tmux with tmux 3.8 on Linux before and after the
performance work merged on this branch. The work was meant to change resource
use and response time only. Every change was checked against the previous
build for identical output (see "Behaviour checks").

## Method

- **Host.** A Kubernetes pod on one node (Intel i3-12100, Linux 6.8). It had a
  cgroup limit of 2 CPUs (`cpu.max 200000 100000`) and 3 GiB of memory. The
  node is shared, so only results from the same run are compared.
- **Implementations.** Five, all run by the same harness in one run:
  - tmux 3.8 (Alpine package, dynamic musl with libevent and ncurses).
  - before: pwsh-tmux 849b998. Its `src/` and `vendor/` match release 0.2.0
    (72e7957).
  - after: this branch with all eight work packages merged.
  - Both pwsh-tmux builds were built twice: static musl, which uses the same
    libc and malloc as tmux, and static glibc, like the released Linux build.
- **Harness.** `tools/perf/bench.py` ran with `REPS=3 IDLE_SECS=30` and all
  groups. Each implementation used a private `-L` socket, `-f /dev/null`,
  busybox `sh` as the shell, `TERM=xterm-256color` and a 120x40 client pty.
  - The order of the implementations alternated between repetitions.
  - The idle group measured all five implementations in the same 30-second
    window.
  - Values are medians of three runs.
  - CPU is utime+stime from `/proc`, with a 10 ms clock tick.
  - Wakeups are voluntary plus involuntary context switches of all threads.
- **Throttling.** CPU throttling of the cgroup was recorded.
  - It was zero for the throughput, 5-client and quiet latency tests.
  - The flood latency test saturates the CPU and was throttled for every
    implementation, 18-142 ms per 20-40 s run. Treat those rows as indicative.
- **Raw data.** The raw samples and the full table are outside the
  repository. `tools/perf/summarize.py` rebuilds the table from a `bench.py`
  result file.

## Results

Lower is better. The last column is the after musl build divided by tmux.

| Measurement | tmux 3.8 | musl before → after | glibc before → after | after musl / tmux |
|---|---:|---:|---:|---:|
| Key echo, quiet: p50 / p99 (ms) | 0.28 / 2.06 | 4.78 / 11.6 → 1.43 / 6.72 | 4.18 / 11.1 → 0.96 / 5.27 | 5.1x / 3.3x |
| Key echo, other pane flooding: p50 / p99 (ms) | 1.16 / 9.07 | 62.4 / 219 → 4.68 / 15.9 | 15.8 / 74.3 → 3.18 / 17.4 | 4.0x / 1.75x |
| Server CPU during that flood (s) | 4.62 | 36.6 → 6.85 | 14.4 → 5.88 | 1.48x |
| 50 MB text, no client: server CPU (s) | 2.49 | 6.47 → 1.90 | 4.33 → 1.86 | 0.76x |
| 50 MB text, one client: server CPU (s) | 2.86 | 9.02 → 2.57 | 5.93 → 2.15 | 0.90x |
| 50 MB colour, no client: server CPU (s) | 4.40 | 4.61 → 2.33 | 3.99 → 1.86 | 0.53x |
| 50 MB colour, one client: server CPU (s) | 6.57 | 6.36 → 2.82 | 4.85 → 2.16 | 0.43x |
| 5 clients + 50 MB: server CPU (s) | 4.11 | 19.8 → 4.42 | 8.80 → 3.30 | 1.08x |
| copy-mode on 50,000 lines of history, until drawn (ms) | 14.7 | 324 → 8.4 | 166 → 4.5 | 0.57x |
| resize-window 200x60 ↔ 80x24 with 50,000 lines (ms per cycle) | 18.8 | 298 → 9.0 | 193 → 7.9 | 0.48x |
| Regex search, 50,000 lines: hit / miss (ms) | 417 / 212 | 491 / 283 → 433 / 230 | 164 / 91 → 75 / 38 | 1.04x / 1.08x |
| Server start, `new -d` p50 (ms) | 23.8 | 54.0 → 12.3 | 54.1 → 11.4 | 0.52x |
| Attached, clock + copy-mode + status-interval 1: server wakeups/s | 2.1 | 211 → 3.7 | 209 → 1.5 | 1.75x |
| Same: server CPU per 30 s (ms) | 20 | 200 → 50 | 160 → 40 | 2.5x |
| Same: client wakeups/s | 0 | 20 → 0.03 | 20 → 0.03 | - |
| Same: server RSS (MiB) | 3.3 | 13.7 → 7.0 | 16.8 → 8.9 | 2.1x |
| 80 idle panes: server CPU per 30 s (ms) | 0 | 150 → 90 | 100 → 70 | - |
| Server CPU for 1000 `display -p` (s) | 0.34 | 0.83 → 0.59 | 0.59 → 0.50 | 1.74x |
| Per-pane memory (KiB) | 7.4 | 30.4 → 31.4 | 98 → 96 | 4.2x |

- **Bytes written to the terminal.** pwsh-tmux merges frames, so it writes
  far fewer bytes than tmux during bulk output: 1.5 MiB against tmux's 35.8
  MiB for the 50 MB text test. The after build writes fewer bytes than the
  before build (4.2 MiB) because it finishes the same input sooner and draws
  fewer intermediate frames.
- **Small increases.** No server CPU measurement rose by more than 5%.
  - Idle RSS of the musl build rose by 0.14-0.23 MiB because the binary is
    larger. Anonymous memory stayed within 1%.
  - Two glibc wall-time command timings, `send-keys` and
    new-window/kill-window, read 8-13% higher, with wide ranges. These timings
    are mostly fork/exec, and their server CPU went down.

## What changed

| Package | Change | Main effect |
|---|---|---|
| WP1 | A client connection waits on `poll` and a wake pipe instead of sleeping 5 ms between reads (Unix). | Quiet key latency, idle wakeups |
| WP2 | Theme colours are worked out only for panes that enabled mode 2031, as tmux does. | Idle CPU with many panes |
| WP3 | The client backs off from 1 ms when connecting to a starting server. It waits for SIGWINCH instead of polling every 100 ms, and falls back to polling when the signal cannot arrive (Unix). | Server start, client wakeups, resize response |
| WP4 | Pane output in flight is limited by credits. A pane's exit is reported only after its last output. | Key latency during floods |
| WP5 | vt100 reuses row storage, compacts rows once and moves fitting lines whole on reflow. | Resize, colour throughput |
| WP6 | The vt100 parser passes runs of plain bytes to `vte` at once and has an ASCII fast path. | Text throughput |
| WP7 | Each client reuses its previous frame, and cells are written in place. | Render CPU with clients attached |
| WP8 | copy-mode reads lines from a frozen screen on demand instead of copying the whole history. | copy-mode enter and exit, memory, search |

## Behaviour checks

- **After each merge:** `cargo test --release --locked`, `tools/test_vt100.py`,
  the clippy set from VALIDATION.md (Linux and `x86_64-pc-windows-gnu`), and
  `cargo check --target x86_64-pc-windows-gnu --all-targets` with no warnings.
- **The vt100 changes** were checked with `tools/vt100-diff` against the
  previous commit. These all matched:
  - 100,000 random cases;
  - 400 resize sequences;
  - 50 MB text, 50 MB colour and wide-character files, with resizes.
- **Copy mode.** `tests/copy_compat.sh`, `tests/copy_search_compat.sh` and
  `tests/grid_metadata.sh` give byte-identical output before and after.
- **capture-pane.** `tools/perf/capcmp.sh` hashes of the history, joined and
  `-N` captures, the cursor and the history size match before and after.
- **Each package's own checks.** These are recorded in the work package
  reports:
  - fault injection for clients;
  - ordering of a pane's last output and its exit;
  - signal-mask inheritance;
  - comparison of render output.

## Remaining gaps against tmux 3.8

- **Key latency.** p50 is still about 1.2 ms higher when quiet and about 3.5 ms
  higher during a flood. Pane output is parsed on the main loop, and the client
  relays output through a socket instead of tmux's direct tty writes.
- **Threads and per-pane memory.** Each pane had three threads (242 for 80
  panes against tmux's 1; on Unix now one, which waits for the pane's process:
  see "One reader thread for all panes") and uses about four times tmux's
  memory.
- **Command cost.** Each command connection starts a thread. Server CPU per
  `display` is 1.7x tmux's, and per new/kill-window it is 2x.
- **Idle work with many panes.** Periodic name and state checks scale with the
  number of panes: 90 ms of CPU per 30 s for 80 panes, where tmux uses none.
- **Base RSS.** The static binary maps about 5 MiB of text. The musl build's
  anonymous memory is lower than tmux's: 0.75 MiB against 0.86 MiB for one
  pane.
- **musl allocator.** The musl build is slower than the glibc build on
  allocation-heavy paths, such as copy-mode search and floods. The glibc
  build, which is what the Linux release uses, is faster than tmux there.

## Render latency to a slow terminal (2026-11-25)

`tools/perf/render_latency.py` measures how long pane output takes to reach the
pty an attached 120x40 client writes to. It ran on a shared 8-CPU Linux host
(load average 15-70 from other work, so only same-run numbers compare) against
tmux 3.4 (`/usr/bin/tmux`; 3.8 was not installed there) and the build before
this change (9e7e433). Medians of 3-5 runs, in ms.

| Terminal reads | Test | before | after | tmux 3.4 |
|---|---|---|---|---|
| as fast as it can | last line of a 50 MB `cat` | 1.1 | 1.7 | 1.1 |
| | server CPU for that `cat` (s) | 2.17 | 2.30 | 4.94 |
| | 100 lines/s, p50 / p90 | 0.88 / 1.6 | 0.91 / 2.1 | 0.14 / 0.26 |
| | flood, age of the lines shown, p50 / p90 | 1.7 / 3.4 | 1.9 / 4.3 | 1.4 / 3.0 |
| | key echo beside a flood, p50 / p90 | 3.8 / 9.8 | 3.5 / 9.6 | 2.0 / 4.1 |
| 100 KB/s | 100 lines/s, p50 / p90 | 297 / 351 | 1.3 / 7.3 | 0.15 / 0.77 |
| | flood, age of the lines shown, p50 / p90 | 282 / 321 | 101 / 197 | 15 / 175 |
| | last line of a flood | 185 | 116 | 41 |
| | last line of `seq 1 2000000` | 219 | 96 | 62 |
| 500 KB/s | flood, age of the lines shown, p50 | 2.1 | 2.3 | 9.5 |

A terminal that keeps up saw no difference. One slower than the frames fell
behind by everything queued on the way to it: the next frame waited only for
the connection to take the last one, while the client and the terminal's pty
still held earlier frames, and a pane that scrolled one line rewrote every row.
Three changes:

- The client acknowledges the output it has written to its terminal (C_ACK), and
  a frame waits until the terminal has taken the ones before, as tmux's redraw
  waits for its tty buffer to empty.
- Rows that moved up are scrolled on the terminal and only the new lines are
  drawn (whole rows only, so not for a pane beside another one, and only on a
  terminal with csr).
- A client is blocked once a frame has waited 20 ms with the start threshold of
  pane output come meanwhile, if the frame before also took 20 ms or more, and
  otherwise once it has waited 100 ms (as before), and, as in tmux, the first check
  marks it for a full redraw and stops counting its panes' output, so it is
  unblocked by the second check with a fresh redraw even while the panes write.

Blocking after 20 ms whatever the frame before took also blocked a terminal
that keeps up when one frame was held up on the busy host: 10 of 32 floods
(190-325 ms without an update), against none of 32 for the build before.
Requiring the frame before to have taken 20 ms too, in 18 floods only one was
blocked. Same run, 9 floods each, fast terminal: age of the lines shown p90
3.4 ms (before 3.7, 20 ms alone 4.2), longest gap between updates 21 ms (22,
33). At 100 KB/s, 5 floods: age p50 / p90 112 / 198 ms (20 ms alone 99 / 193).

## One reader thread for all panes (2026-12-23)

Twenty windows writing at once cost more on macOS than in tmux, almost all of it
system time (M1, v0.5.8: 3.38 s against 1.93 s, 1.81 s system against 0.06 s).
A macOS pty gives at most 1 KiB a read, and each pane's reader thread woke the
main loop for every read. On Unix one thread now polls every pane's terminal, as
tmux's event loop does (`src/server/flow.rs`, `Readers`):

- It reads a terminal until it has nothing more or 16 KiB have come, and queues
  that as one chunk. The per-pane limit on chunks in flight, the pause for
  control clients and the ordering of a pane's exit are as before.
- It stops reading while 64 KiB of all panes wait for the main loop. Commands
  and keys wait behind that queue. Without the limit, larger chunks from 20
  panes made a command three times slower than before (250 ms against 70 ms).
- The terminals are non-blocking, so input is written at once, and a writer
  thread is started only for a program that does not take it. 20 panes have 24
  threads instead of 65.
- Releases are built with fat LTO and one codegen unit: the binary is 7.9 MB
  instead of 10.1 MB and server CPU about 10% lower, for twice the build time.

On macOS the reader queues each read (1 KiB) and stops at 4 KiB queued. With the
Linux values (16 KiB, 64 KiB) a command waited behind the larger batches: on an
Apple Silicon Mac, `keys` p50 was 15.9 ms against 12.8 ms for v0.5.11; with 1 KiB
and 4 KiB it is 6.0 ms, and 20 x `seq` with a client takes as long as v0.5.11
(2.87 s against 2.85 s), for more CPU than the larger values but no more than
v0.5.11. On Linux the small values made 20 x `seq` about 15% slower and commands
no faster, so Linux keeps 16 KiB and 64 KiB.

Windows keeps a reader and a writer thread per pane.

Linux, a shared 8-CPU host, medians of runs that alternated the builds (load
average 8-20 from other work). Before is v0.5.11.

| Test (`tools/perf/many_panes.py`, no client / client) | before | after |
|---|---|---|
| 20 x `seq 200000`: server CPU (s) | 1.67 / 1.83 | 1.20 / 1.30 |
| same: system time (s) | 0.19 / 0.21 | 0.10 / 0.10 |
| same: elapsed (s) | 1.66 / 1.84 | 1.51 / 1.63 |
| same: context switches | 17500 / 17900 | 7700 / 6900 |
| 20 panes of 300-byte writes: server CPU (s) | 0.76 / 0.79 | 0.69 / 0.70 |
| `seq 2000000` in one pane: elapsed (s) | 0.94 / 1.00 | 0.76 / 0.79 |
| command while 20 panes flood: p50 (ms) | 53 / 54 | 9.5 / 9.5 |
| same: p90 (ms) | 76 / 73 | 18 / 16 |

`tools/perf/render_latency.py`, one pane, one client: a 50 MB `cat` took 1.49 s
instead of 1.94 s with 1.59 s instead of 2.01 s of server CPU.

Two things got worse or need care:

- Key echo beside one flooding pane, in three runs: p50 0.2-0.5 ms higher (0.7-1.0
  ms before, 1.2-1.4 ms after) and p90 0.4-1.5 ms higher, while the server, which
  gets through more of the flood, used up to 25% more CPU. Smaller chunks and
  limits (4-16 KiB, 16-64 KiB) measured the same within the noise; only reading
  one read a chunk came close to before, and it lost the gains above with a
  client attached.
- With the host overloaded (load 20-45 on 8 CPUs), 20 x `seq` sometimes took
  longer than before (up to twice): two threads get less of an overloaded CPU
  than twenty, as tmux's one does.

Nothing of this was measured on macOS. There, run

```sh
tools/perf/many_panes.py old=/path/to/pwsh-tmux-0.5.11 new=target/release/pwsh-tmux tmux=$(which tmux)
```

## Windows

None of these numbers were measured on Windows. Only `cargo check` and clippy
for `x86_64-pc-windows-gnu` ran on this branch. The changes behave differently
on Windows in these ways:

- **Connection waits.** WP1 does not change how Windows waits on a named
  pipe. Connection pipes are non-blocking (`PIPE_NOWAIT`) and are still
  checked every 5 ms. That adds about 2.5 ms of key latency and about 200
  wakeups per second per client. Removing it needs overlapped pipe I/O, which
  is deferred until it can be tested on Windows.
- **Client loops.** WP3's signal-driven size and pause waits are Unix only.
  Windows keeps its 100 ms console size poll.
- **Pane output credits.** WP4's credits apply to ConPTY too. Unix decides
  that a pane is finished by polling the terminal. Windows has no such signal
  and uses a 50 ms quiet period with an upper bound.
- **Shared code.** WP2, WP5, WP6, WP7 and WP8 are platform-independent.

### Named pipe output rate

A Windows client received about 55 KB/s from the server. interprocess 2.4.7
creates the local socket pipe with 512-byte buffers. The server writes with
`PIPE_NOWAIT`, so a write took at most 512 bytes (or what a waiting client read
could take) and the next try came after the 5 ms wait: about 200 small writes
per second.

- The bundled `vendor/interprocess` creates the pipe with 64 KiB buffers in
  each direction. `vendor/interprocess/PATCHES.md` gives the reasons for the
  size. Even if every write still ended in the 5 ms wait, a client could
  receive about 13 MB/s.
- The client reads through a 64 KiB buffer instead of reading each frame
  header and body separately. A Windows pipe hands a write straight to a
  waiting read, so a large read also takes more of each write. The client
  flushes the terminal once for a run of output frames that has already
  arrived, not after each frame.
- The 5 ms wait itself and the key latency it adds are unchanged.

None of this was measured on Windows. The checks below (item 7) say how to
measure it.

### Checks still needed on a Windows machine

1. **Connections (WP1):**
   - attach and detach;
   - kill-server;
   - the server survives a client that is killed;
   - the 64-client limit;
   - a user allowed by the pipe ACL can connect;
   - a control-mode client exits cleanly;
   - the full `cargo test` passes on Windows;
   - after a client is removed, its writer thread ends at once.
2. **Server start (WP3):**
   - cold-start time;
   - two clients starting a server at once leave one server;
   - a slow start, for example during a Defender scan, still connects within
     5 s.
3. **Client loops (WP3):** smoke-test console resize, lock-client and
   run-shell (keys are not taken), suspend and detach.
4. **Pane output (WP4):**
   - with remain-on-exit, `1..20000; exit` in pwsh keeps its last line;
   - kill-pane and kill-server during a flood do not hang;
   - ClosePseudoConsole does not block on older conhost (Windows 10, Server
     2022);
   - client bytes, CPU and key latency during a flood compared with the
     previous build.
5. **Screen output (WP6, WP7):**
   - pwsh output, progress bars and output heavy in EL/CUP sequences look the
     same as with the previous build;
   - text with U+00A0, °, ± and cp949 console output looks the same;
   - the Windows ASCII and Unicode sets of UI_COMPARISON show no new
     differences (`tools/ui_report.py`);
   - console client output bytes match the previous build
     (`PWSH_TMUX_OUTPUT_COPY`);
   - the ConPTY accent-composition path renders the same.
6. **copy-mode (WP8):**
   - enter and exit with a large history;
   - page and scroll moves;
   - long `-N` word and space moves;
   - rectangle and wide-character/tab selections;
   - search;
   - a width-changing resize in copy-mode;
   - `capture-pane -M`.
7. **Named pipe output rate (win-pipe):** compare this build with the previous
   one, in Windows Terminal at 120x32 with one pane running pwsh.
   - Client catch-up: in a second console, poll the client counters every
     100 ms with `tmux list-clients -F '#{client_written} #{client_discarded}'`.
     In the pane, run `1..20000`. The catch-up time runs from Enter until
     `client_written` stops growing; the rate is its growth per second. The
     previous build is expected near 55 KB/s.
   - A long flood: `1..300000` must scroll without stalls and the client must
     not be detached; `client_discarded` should stay 0 or close to it.
   - Repeat both with `PWSH_TMUX_OUTPUT_COPY` set for the client (it appends
     every output frame to a file) and without it, and note the difference.
   - Interactive feel: key echo while idle and during a flood is no worse than
     before, and a large paste (`paste-buffer` of a 1 MB buffer) arrives whole.
   - `tests/commands.rs`
     `pane_output_that_widens_a_cell_in_the_last_column_leaves_the_server_running`
     passes: the marker is drawn in ASCII after the fuzzed output.
