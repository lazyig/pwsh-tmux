# Extensions

pwsh-tmux's default build is a tmux 3.8 reimplementation and nothing more. A few
features that tmux does not have can be compiled in as opt-in modules (cargo features).
They live in `src/ext/` and reach the tmux code only through a handful of hooks that are
empty functions in the default build, so a build without features behaves exactly as
one made before the extensions existed. The release publishes both: `tmux-<version>-<target>`
archives are the default build, `tmux-ext-<version>-<target>` archives (from 0.4.0, Windows
and Linux; `python tools/build_release.py --ext`) have every extension.

| Feature | What it does |
|---|---|
| `ext-defaults` | Option defaults that differ from tmux's: `mouse on`, `base-index 1` |
| `ext-catppuccin` | The [catppuccin/tmux](https://github.com/catppuccin/tmux) v2.3.2 theme (mocha, rounded windows), built in and applied after your configuration |
| `ext-ai-sessions` | Remembers which AI agent sessions (Claude Code, Codex, Antigravity) run in which window and brings only those back after the server has gone (reboot, crash, `kill-server`) |
| `ext` | All of the above |

## Building

```
cargo build --release --features ext                         # everything
cargo build --release --features ext-defaults,ext-catppuccin # a selection
```

The binary is `target/release/pwsh-tmux` (`pwsh-tmux.exe` on Windows), as for the default
build, so build one of the two at a time or give the other its own `--target-dir`. `pwsh-tmux -V` names the extensions compiled in:

```
$ pwsh-tmux -V
pwsh-tmux 0.4.1 (+ext-defaults +ext-catppuccin +ext-ai-sessions)
```

`#{version}` stays `3.8`, so configurations that check the tmux version work unchanged.

To run the tests of an extension build, use its own target directory so it does not
rebuild over the default one:

```
CARGO_TARGET_DIR=target-ext cargo test --features ext
```

## Turning the extensions off: `PWSH_TMUX_NO_EXT`

With `PWSH_TMUX_NO_EXT=1` in the environment of the command that starts the server, the
server does none of the extensions' work: no extra defaults, no theme, no `pwsh-tmux-builtin:/`
files, no AI session snapshot or restore. The `ai-*` commands are compiled into the
command table, so they are still listed by `list-commands`, but they fail when run. (They
never take a prefix of a tmux command: `a` is still `attach-session`, as in tmux.) It is read once, when the server starts. The integration tests set it, so the
whole tmux test suite runs unchanged against an extension build; the `tests/ext_*.rs`
tests turn it off again.

## ext-defaults

Before the configuration file is read the server sets, as if they were tmux's own
defaults:

| Option | tmux | here |
|---|---|---|
| `mouse` | `on` (3.8's default already) | `on` |
| `base-index` | `0` | `1`: the first window of a session is 1 |

`pane-base-index` is unchanged (panes count from 0). Anything your configuration sets wins
(`set -g base-index 0` gives tmux's numbering back). `set -gu base-index` goes back to
tmux's default, 0. The list is `DEFAULTS` in `src/ext/defaults.rs`.

## ext-catppuccin

After the startup configuration has been read (the default files or those given with
`-f`), and before the first command of the client that started the server runs, the
server applies the catppuccin theme the way the TPM plugin would at the end of a
configuration:

1. Sets, only where the configuration has not set them (`set -ogq`):
   `@catppuccin_flavor mocha`, `@catppuccin_window_status_style rounded`; on Windows also
   `@catppuccin_window_text " #W"` and `@catppuccin_window_current_text " #W"` (catppuccin's
   default `#T` is the full path of powershell.exe there; on Linux and macOS `#T` stays and
   shows a program's terminal title, such as what Claude Code is doing).
2. Sources catppuccin's `catppuccin_options_tmux.conf` and `catppuccin_tmux.conf`.
3. Sets each of these only while it still has tmux's default value:
   `status-left ""`, `status-right "#{E:@catppuccin_status_application}#{E:@catppuccin_status_session}"`,
   `status-left-length 100`, `status-right-length 100`.

So every catppuccin option can be set in your configuration as the catppuccin README
describes (`set -g @catppuccin_flavor latte`, `set -g @catppuccin_window_status_style
slanted`, ...), and your own `status-left`/`status-right` are kept. The defaults above are
in `src/ext/catppuccin.rs`.

The theme is **not** applied when

- the configuration sets `@pwsh_tmux_theme` to `none` (or `off`, `no`, `false`, `0`, in any
  case), globally or as a server option: `set -g @pwsh_tmux_theme none`;
- the configuration has a theme of its own: it set any catppuccin palette option
  (`@thm_*`, such as `@thm_bg` when it loads catppuccin itself from a copy on disk or
  through TPM, or `@thm_base` set by hand), or changed `window-status-format` or
  `window-status-current-format` from tmux's default;
- `PWSH_TMUX_NO_EXT=1`.

### Built-in files

The theme's files are compiled into the binary and read by `source-file` under the
reserved path `pwsh-tmux-builtin:/catppuccin/`, on every OS and with nothing written to
disk. Inside them `#{current_file}` is that path, so catppuccin's own
`source -F "#{d:current_file}/status/..."` and `.../../utils/status_module.conf` lines
find the other built-in files (`.` and `..` are resolved; globs are not). You can source
them yourself, for example to apply the theme at a different point of your configuration:

```
set -g @pwsh_tmux_theme none          # no automatic theme
set -g @catppuccin_flavor frappe
source-file pwsh-tmux-builtin:/catppuccin/catppuccin_options_tmux.conf
source-file pwsh-tmux-builtin:/catppuccin/catppuccin_tmux.conf
```

The files are `catppuccin_options_tmux.conf`, `catppuccin_tmux.conf`,
`themes/catppuccin_{latte,frappe,macchiato,mocha}_tmux.conf`, `status/*.conf` and
`utils/status_module.conf`, unchanged from catppuccin/tmux v2.3.2 (commit
`32d0a8d95d562dd064a62a09d41af136561ae659`); the copies are in `ext/catppuccin/`.
The status modules `application`, `session`, `directory`, `host` and `date_time` use
formats only; the others run programs or need other tmux plugins (`cpu`, `battery`,
`gitmux`, `load`, `uptime`, `user`, `weather`, ...), just as they do under tmux.

### Licence

catppuccin/tmux is MIT licensed (`ext/catppuccin/LICENSE`); its notice is in
[`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md). Builds without `ext-catppuccin` do
not contain it.

## ext-ai-sessions

The server notes which panes run an AI agent session and keeps a snapshot of them. When
the server has gone (a reboot, a crash, `kill-server`) the next server brings back those
windows, and only those, with each agent resuming its session: like tmux-resurrect and
tmux-continuum, but for the agents alone.

### What is recognised

Every 5 seconds a helper thread (never the server loop) reads the process table and
looks at what runs under each pane (the pane's process and all its descendants):

| Agent | How its pane is found | How its session id is found |
|---|---|---|
| Claude Code (`claude`) | `<config dir>/sessions/<pid>.json`, which Claude Code writes for each interactive session (`CLAUDE_CONFIG_DIR`, else `~/.claude`; `%USERPROFILE%\.claude` on Windows): that pid is the pane's process or a descendant of it. On Linux the record's `procStart` and `pidDomain` must also be the live process's (not a reused pid, not another container's). Records whose `kind` is not `interactive` are ignored. | `sessionId` of that record |
| Codex (`codex`) | a process named `codex` (the native program, under the npm wrapper or not), except `codex exec`, `codex app-server` and other non-interactive subcommands | the interactive rollout (`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*.jsonl`, `CODEX_HOME` defaults to `~/.codex`; not `codex exec`'s or a subagent's) of the process's directory written since it started; with several codex processes in one directory, each takes the first one made after it started |
| Antigravity (`agy`) | a process named `agy` (not its background updater or `-p` print mode) | its last conversation in that directory (`~/.gemini/antigravity-cli/cache/last_conversations.json`), when that conversation's file changed since the process started |

When a session id cannot be found it is recorded as `null` and the agent is resumed with
its "continue" command instead.

Claude Code writes its session record only once the session is running: a claude still
asking whether to trust its folder is not found yet, and a conversation with no message
sent leaves no transcript, so `claude --resume` answers "No conversation found" for it.
Claude Code also marks the processes it runs as its children (`CLAUDECODE`,
`CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_SESSION_ID` and others), and a claude that
inherits those saves nothing. So that a server started from a Claude Code tool still
finds its agents, it leaves those markers out of its global environment (its other
`CLAUDE_*` settings, such as `CLAUDE_CODE_USE_BEDROCK`, stay).

The Codex and Antigravity ids are a best guess from their files: a Codex alone in its
directory takes the newest interactive rollout of that directory changed since it started,
which can be one written by a codex outside this server in the same directory; a Codex
whose start time cannot be read, or that has run for more than 14 days, gets no id; of
several agy processes in one directory only the newest gets the directory's last
conversation. Claude Code records are checked on every system against the process's start
time (`startedAt`), so a record left by an ended session whose pid was reused does not
count. If one pane has several agents (Claude Code running
`codex exec`, say) the one nearest the pane counts.

On Windows the directory of a Codex or Antigravity process is not read; the pane's
directory is used instead.

### The snapshot

| OS | File |
|---|---|
| Linux, macOS | `$XDG_STATE_HOME/pwsh-tmux/ai-sessions-<label>.json` (`~/.local/state/...` without `XDG_STATE_HOME`) |
| Windows | `%LOCALAPPDATA%\pwsh-tmux\ai-sessions-<label>.json` |

`<label>` is the socket name (`-L`, `default` without it), or `s-` and a hash of the path
given with `-S` (a relative path is resolved first), so each server has its own file.
`ai-list` prints the path. The label does not include the host name: two machines or
containers that share one home directory and use the same socket name share one file,
so give them different `-L` names.

```json
{
  "version": 1,
  "saved_at": 1796111160,
  "entries": [
    {"session": "work", "window_index": 1, "window_name": "api", "automatic_rename": false, "pane_index": 0, "window_layout": "...", "window_panes": 2, "cwd": "/home/me/src/api", "agent": "claude", "session_id": "0f9e8d7c-6b5a-4321-8765-43210fedcba9"}
  ]
}
```

The file holds session ids and working directories, so it is private: on Unix the
directory is made 0700 and the file 0600. It is written atomically (a temporary file in
the same directory, then a rename), and only when its content changes:

- a new agent, a moved or renamed window: at the next look;
- an agent that has ended (or whose pane was closed) while other sessions remain: once two
  looks in a row agree on which agents run, so that panes dying while the machine shuts down
  do not empty it first;
- never while the server is going away (`kill-server`, its last session gone, a signal):
  `kill-server` is how pwsh-tmux is upgraded, and the agents should come back after it.
  This includes an agent that was the server's only pane and exited by itself: its server
  went with it, so it is still in the snapshot and comes back at the next start (close it
  there, or run `ai-save` before the last pane goes, to drop it);
- a server that has not found an agent yet does not replace an older snapshot with an
  empty one.

A window linked into several sessions (a session group) is recorded under the oldest of
them.

### Restoring

When a server starts, after the configuration and the theme, once it owns its socket (a
server that loses the race to start, or cannot listen, leaves the snapshot alone) and
before the command of the client that started it runs, the snapshot is renamed to
`ai-sessions-<label>.json.restored` and restored. (It is renamed first, so a server that
keeps crashing while restoring cannot restore it twice; there is one backup.)

The restore runs when a command starts the server, as tmux's commands with
CMD_STARTSERVER do: `pwsh-tmux` alone, `new-session`, `attach-session` (`attach`, `a`) or
`start-server`. So after a reboot `pwsh-tmux attach` brings the agents back and attaches
to one of their sessions (or `attach -t NAME` to a given one). A first command that makes a session of a name the snapshot restores
fails as `duplicate session`, as it would with any existing session: scripts that make
named sessions at login should use `new-session -A -s NAME` or
`has-session -t NAME || new-session -d -s NAME`. For each recorded window:

1. its session is made (detached, in the entry's directory) if there is none of that
   name;
2. the window goes at its recorded index, or the next free one if that is taken, with its
   recorded name (if the name came from `automatic-rename`, renaming goes on);
3. each agent gets a pane (the first one the window's, the others split from it) that
   starts the default shell in the agent's directory; the saved layout is applied when
   every pane of the window was an agent, `tiled` otherwise;
4. the agent's resume command is typed into the shell, followed by Enter, so the pane
   stays when the agent exits and the command is in the shell's history.

Agent sessions already running in this server, or restored by it before, are skipped, so
running `ai-restore` again adds nothing. Show what happened with `show-messages`
(`ai-sessions: restored 3 of 3 panes from ...`).

Session and window names and directories from the file are only ever passed as arguments
to the commands above, never through a shell; `-s`, `-n` and `-c` expand formats, so
every `#` in them is doubled and they stay literal. Session ids must match
`[A-Za-z0-9][A-Za-z0-9._-]{0,127}` (a letter or digit first, so an id cannot become an
option such as `--dangerously-skip-permissions`), and entries with anything else are
refused. On Unix the snapshot is restored only from a file and directory owned by the
user that no one else can write, it is read up to 1 MiB, and the temporary file is
created new without following links.

### Options

| Option | Default |
|---|---|
| `@ai-restore` | on; `off` (or `no`, `false`, `0`, `none`) turns off the automatic restore (the snapshot is kept for `ai-restore`) |
| `@ai-resume-claude` | `claude --resume #{ai_session_id}` |
| `@ai-resume-codex` | `codex resume #{ai_session_id}` |
| `@ai-resume-agy` | `agy --conversation #{ai_session_id}` |
| `@ai-continue-claude` | `claude --continue` (when the id is not known) |
| `@ai-continue-codex` | `codex resume --last` |
| `@ai-continue-agy` | `agy --continue` |

`#{ai_session_id}` in a resume command is replaced by the id (it is not a format: the
rest of the text is typed as it is). Set them in your configuration, for example
`set -g @ai-resume-claude "claude --resume #{ai_session_id} --model opus"`.

### Commands and formats

| Command | |
|---|---|
| `ai-list` | the snapshot's path, then each pane running an agent: `session:window.pane agent id directory` |
| `ai-save` | looks at the panes now (or, if the helper thread is looking at that moment, takes what it found last) and writes the snapshot (even an empty one) |
| `ai-restore [-n]` | restores the snapshot (or its `.restored` backup) by hand; `-n` prints what would be restored |

`#{pane_ai_agent}` is `claude`, `codex`, `agy` or empty, and `#{pane_ai_session_id}` the
session id, for example `list-panes -a -F "#{session_name}:#{window_index} #{pane_ai_agent}"`.

## For developers: the hook points

`src/ext/mod.rs` lists every hook and where the core calls it: option defaults before the
configuration, items queued after it (theme, restore), built-in files for `source-file`,
extra commands appended to the command table at compile time, a format-variable fallback,
a once-a-second tick, an event from helper threads and a shutdown hook. Without features
each one is an empty function or an empty table.
