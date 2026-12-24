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
| `ext-defaults` | Option defaults that differ from tmux's: `mouse on`, `base-index 1`; prefix `.` also makes a session that does not exist yet; on Windows PowerShell's prompts are marked (OSC 133), so copy mode can jump between them |
| `ext-catppuccin` | The [catppuccin/tmux](https://github.com/catppuccin/tmux) v2.3.2 theme (mocha, rounded windows), built in and applied after your configuration; window tabs show a given name, else a running program's title (`#{pane_program_title}`), else the automatic name; with `ext-ai-agents` the status line also shows the AI agents |
| `ext-ai-sessions` | Remembers which AI agent sessions (Claude Code, Codex, Antigravity) run in which window and brings only those back after the server has gone (reboot, crash, `kill-server`) |
| `ext-ai-agents` | Commands for an AI agent working in a pane: run a process in a pane of its own and wait for its output or exit, read only what is new, list the panes; `#{ai_state}`, a bell when an agent waits for you, and `ai-next` (prefix `a`) to go to it (needs `ext-ai-sessions`, which it turns on) |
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
pwsh-tmux 0.5.15 (+ext-defaults +ext-catppuccin +ext-ai-sessions +ext-ai-agents)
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
files, no `#{pane_program_title}`, no AI session snapshot or restore, no `#{ai_state}` or bell for waiting agents, no
`ai-next` key, tmux's binding of `.`, no prompt marks. The `ai-*` commands and
`move-window-or-new-session` are compiled into the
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

### `prefix .`: move the window to a new session

`.` asks for a target with tmux's `(move-window)` prompt, but runs
`move-window-or-new-session` (`[-abcdfk] [-s src-window] [-t dst-window]`):

- A target `move-window` takes (an index, a window, `session:`, `session:index`, a unique
  start of a session's name) does what `move-window` does; it is run as that command.
- `name:` or `name:index`, where no session `name` can be found, or a bare `name` that is
  neither a window of the current session nor a session, makes the session: it
  holds the moved window alone, at that index or `base-index`, starts in the window's
  active pane's directory, and the client switches to it and says
  `created session 'name' and moved window N there`. `=name:` looks for that exact name
  only, so it can make `proj` next to `project`. If the window was the last of its
  session, that session goes, as with `move-window`.
- If there are sessions with names like `name` (the same but for case, one the start of
  the other, or at most two edits apart for names of three characters or more), a menu
  offers them first, closest first (keys `1`-`9`: move there and switch), then
  `Create session 'name'` (`n`). `q` or Escape cancels.
- A bare word that is a window of the current session, or an existing session, is what it
  is in tmux (a window's index in use is `move-window`'s error); an index, a token (`!`,
  `^`, `$`, `+`, `-`, `{last}`...), an id or a pane is never a name. Every other error is
  `move-window`'s, among them patterns (`*`, `?`) and `$` ids that match nothing.
- As with `move-window` at this prompt, a name with `'` cannot be typed there (from a
  command line or a script it can).

From a command line or a script, `-c` makes the session without asking, `-f` switches the
client to an existing target session too, and `-d` leaves the client where it is. Where a
menu cannot be shown (no attached client, a control client, a window too small for it), a
name that is like another one fails with `can't find session`.

To get tmux's binding back:

```
bind -N 'Move the current window' . { command-prompt { move-window -t '%%' } }
```

### PowerShell's prompts (Windows)

On Windows pwsh-tmux wraps PowerShell's `prompt` function to report the directory (OSC 7,
see the README; `PWSH_TMUX_NO_HOOK=1` turns it off). With ext-defaults the wrapper also
writes OSC 133 A, which marks the line where each prompt starts, as shells with shell
integration do. Then, as in tmux:

- copy mode's `previous-prompt` and `next-prompt` (`C-M-Up` and `C-M-Down`) go to the
  prompts before and after, so to the start of each command's output;
- `#{pane_last_prompt_time}` is set and the `pane-shell-prompt` hook runs.

The mark is written after your own prompt function has run, so it still sees `$?`, and
before its text. Only the prompt is marked: PowerShell has no hook before a command runs
(OSC 133 C) and the wrapper does not read the command's status (D), so `next-prompt -o`,
`#{pane_command_status}` and the pane-command-started and -finished hooks still need a
prompt that writes those marks itself (oh-my-posh's `shell_integration`, for one; the
line is then marked twice, which changes nothing).

## ext-catppuccin

After the startup configuration has been read (the default files or those given with
`-f`), and before the first command of the client that started the server runs, the
server applies the catppuccin theme the way the TPM plugin would at the end of a
configuration:

1. Sets, only where the configuration has not set them (`set -ogq`):
   `@catppuccin_flavor mocha`, `@catppuccin_window_status_style rounded`, and
   `@catppuccin_window_text` and `@catppuccin_window_current_text` as below.
2. Sources catppuccin's `catppuccin_options_tmux.conf` and `catppuccin_tmux.conf`.
3. Sets each of these only while it still has tmux's default value:
   `status-left ""`, `status-right "#{E:@catppuccin_status_application}#{E:@catppuccin_status_session}"`,
   `status-left-length 100`, `status-right-length 100`.

So every catppuccin option can be set in your configuration as the catppuccin README
describes (`set -g @catppuccin_flavor latte`, `set -g @catppuccin_window_status_style
slanted`, ...), and your own `status-left`/`status-right` are kept. The defaults above are
in `src/ext/catppuccin.rs`.

A window's tab shows, on every platform:

1. the name the window was given (`rename-window`, `new-window -n`, or any window while
   `automatic-rename` is off);
2. else the title a program in its active pane set, such as what Claude Code is doing,
   while that program runs: `#{pane_program_title}`;
3. else the window's automatic name (`zsh`, `vim`, ...).

```
set -g @catppuccin_window_text " #{?automatic-rename,#{?pane_program_title,#{pane_program_title},#W},#W}"
```

`#{pane_program_title}` is the pane's title, and empty:

- while the pane's shell is at its prompt (it runs nothing; what a shell sets, such as
  `user@host:~/dir`, says less than the window's name). On Linux and macOS that is when
  the shell is the terminal's foreground process group; on Windows when no program runs
  under it (looked up about once a second, so also a `powershell` run from PowerShell
  counts as a program);
- while no title was set since the pane's shell was last at its prompt: the title is
  the prompt's, or one a program that ended left, and the program running now has not
  set one (a title set again, also the same, counts as set). On Linux and macOS the
  shell is seen at its prompt at each read of the pane's output (a title the shell sets
  for the command it runs next, as zsh's `preexec` can, is the command's); on Windows at
  each prompt mark (OSC 133 A, which ext-defaults has PowerShell send), or any shell's
  that sends them. On Windows ConPTY does not pass on a title that is the same as the
  console's: a program that sets the title the shell set at its prompt is not seen
  setting it;
- while the title is still the host name (a pane's first title), or the console's own on
  Windows (the shell's path, `C:\...\powershell.exe`).

A pane started with a command (`new-window claude`) has no shell: its title counts while
it runs. This is pwsh-tmux's, not tmux's: tmux has no such variable.

catppuccin's own default is `#T`, the pane title, also with the plugin in tmux: a window
renamed by `automatic-rename`, `rename-window` or `new-window -n` looks the same, the tab
shows the host name or the shell's title when nothing else set one (on Windows the full
path of powershell.exe), and a program that sends an APC string (a kitty graphics query,
`Gi=31,...`) puts it in the tab, as that is a title in tmux (`#{pane_program_title}` is
empty for such a title). For catppuccin's own, or just the names:

```
set -g @catppuccin_window_text " #T"
set -g @catppuccin_window_current_text " #T"
```

(or `" #W"` for both).

With ext-ai-agents a window tab also marks a window with an agent
([`#{window_ai_state}`](#ai_state-and-the-bell)), before its name: `󰋗` in peach while one
waits for you, `󰔟` in blue while one works, nothing while they are idle. The mark is the
format `@pwsh_tmux_ai_window_mark`; a window text of your own shows it with
`#{E:@pwsh_tmux_ai_window_mark}`, for example
`set -g @catppuccin_window_text " #{E:@pwsh_tmux_ai_window_mark}#W"`, and
`set -g @pwsh_tmux_ai_window_mark ""` leaves it out (it is a format, so a word such as `off` would be shown, unlike `@pwsh_tmux_theme`).

The theme also has a status module of pwsh-tmux's own, `ai`, built from catppuccin's
module template (`pwsh-tmux-builtin:/catppuccin/status/ai.conf`): an icon and the windows
where agents wait for you, as `session:window` (`󰚩 bg:1 shared:2`,
`#{ai_waiting_where}`), in peach. `status-right` (while it is tmux's default, as above)
begins with it while an agent waits: `#{?ai_waiting,#{E:@catppuccin_status_ai},}`. Marks
and module change at once when a hook sets `@ai_state` or when a screen or a session
record changes what an agent does. A configuration that loads catppuccin itself can add
the module, and define the mark, after it with
`source-file pwsh-tmux-builtin:/catppuccin/status/ai.conf`.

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
| Claude Code Remote Control (`claude-rc`) | Claude Code (a process named `claude`, or whose command line starts with `claude` or `.../claude/versions/<version>`) whose first word that is not an option is `rc` or `remote-control`. The session processes it starts below itself are part of it, not `claude` agents. | `sessionId` (`session_...`) of the `<config dir>/projects/*/bridge-pointer.json` that names the process's `pid` (on Linux also its `procStart`; on every system written since the process started) |
| Claude Code (`claude`) | `<config dir>/sessions/<pid>.json`, which Claude Code writes for each interactive session (`CLAUDE_CONFIG_DIR`, else `~/.claude`; `%USERPROFILE%\.claude` on Windows): that pid is the pane's process or a descendant of it. On Linux the record's `procStart` and `pidDomain` must also be the live process's (not a reused pid, not another container's). Records whose `kind` is not `interactive` are ignored. With no record (see below): an interactive `claude` whose command line names the session (`--resume`, `-r` or `--session-id`, not `-p` or a subcommand; not on Windows). | `sessionId` of that record, else the id on the command line |
| Codex (`codex`) | a process named `codex` (the native program, under the npm wrapper or not), except `codex exec`, `codex app-server` and other non-interactive subcommands | the interactive rollout (`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*.jsonl`, `CODEX_HOME` defaults to `~/.codex`; not `codex exec`'s or a subagent's) of the process's directory written since it started; with several codex processes in one directory, each takes the first one made after it started. When there is no such rollout: the id of `codex resume <id>` on its command line (not on Windows). |
| Antigravity (`agy`) | a process named `agy` (not its background updater or `-p` print mode) | its last conversation in that directory (`~/.gemini/antigravity-cli/cache/last_conversations.json`), when that conversation's file changed since the process started |

When a session id cannot be found it is recorded as `null` and the agent is resumed with
its "continue" command instead.

Claude Code writes its session record only once the session is running. A claude still
asking whether to trust its folder has none, so it is found only by the id on its command
line: one a restore typed `claude --resume <id>` into stays in the snapshot, while one
started as plain `claude` or `claude --continue` is not found until the question is
answered. A record, once there, wins over every command line. A conversation with no
message sent leaves no transcript, so `claude --resume` answers "No conversation found"
for it.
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
directory is used instead. Nor are command lines read there: a `claude.exe` is taken for
a Remote Control server when a `standalone` bridge pointer names its pid, so one that has
written no pointer yet is not found (and a session it runs may be taken for a `claude`
agent meanwhile).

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
    {"session": "work", "window_index": 1, "window_name": "api", "automatic_rename": false, "pane_index": 0, "window_layout": "...", "window_panes": 2, "cwd": "/home/me/src/api", "agent": "claude", "session_id": "0f9e8d7c-6b5a-4321-8765-43210fedcba9", "args": ["--permission-mode", "auto"]}
  ]
}
```

`args` is there only for an agent started with options that are kept (below); a file
without it, as older versions wrote, is read as before, and older versions ignore it.

The file holds session ids, working directories and those options, so it is private: on Unix the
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
keeps crashing while restoring cannot restore it twice; there is one backup.) Then the
snapshot is written again with what was restored, and an agent restored stays in it
until it is found running or two minutes have passed. So a server that goes before its
agents start (one started by a login script while the machine shuts down) leaves them to
the next server, and an agent whose resume fails is not tried at every start. A server
that finds no snapshot but the backup restores nothing and says so in the message log
(`show-messages`); `ai-restore` restores the backup.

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
4. the agent's resume command, with the options it was started with, is typed into the shell, followed by Enter, so the pane
   stays when the agent exits and the command is in the shell's history;
5. in a `claude-rc` pane, a yes/no question the command asks, and its question whether
   to trust its folder, are answered (below).

Agent sessions already running in this server, or restored by it before, are skipped, so
running `ai-restore` again adds nothing. Show what happened with `show-messages`
(`ai-sessions: typed resume commands into 3 of 3 panes from ...`: the commands were
typed, and whether each agent then resumed is not known).

A resumed Claude Code in a folder it does not trust stops at its "Trust this folder?"
dialog until you answer it, and in your home folder it asks every time (its trust lasts
for one session). ext-ai-agents shows such a pane as `waiting`.

Session and window names and directories from the file are only ever passed as arguments
to the commands above, never through a shell; `-s`, `-n` and `-c` expand formats, so
every `#` in them is doubled and they stay literal. Session ids must match
`[A-Za-z0-9][A-Za-z0-9._-]{0,127}` (a letter or digit first, so an id cannot become an
option such as `--dangerously-skip-permissions`), and entries with anything else are
refused. On Unix the snapshot is restored only from a file and directory owned by the
user that no one else can write, it is read up to 1 MiB, and the temporary file is
created new without following links.

### The options an agent was started with

An agent comes back with the options it was started with, so `claude remote-control
--permission-mode auto` is restored as `claude remote-control --session-id <id>
--permission-mode auto`. They are read from its command line at each look (so what was
changed while it ran, such as the permission mode with Shift+Tab, is not seen), kept in
the snapshot, shown at the end of the agent's line in `ai-list` and in `#{pane_ai_args}`,
and put where the resume or continue command has `#{ai_session_args}`. Only these are
kept, with their values (`--opt value`, `--opt=value`, and for Codex `-mvalue`):

| Agent | Kept |
|---|---|
| `claude-rc` | `--permission-mode`, `--settings`, `--name`, `--remote-control-session-name-prefix`, `--spawn`, `--capacity`, `--[no-]create-session-in-dir`, `--[no-]chrome`, `--verbose`, `-v` |
| `claude` | `--permission-mode`, `--model`, `--effort`, `--fallback-model`, `--agent`, `--add-dir`, `--allowedTools`/`--allowed-tools`, `--disallowedTools`/`--disallowed-tools`, `--tools`, `--settings`, `--setting-sources`, `--mcp-config`, `--strict-mcp-config`, `--plugin-dir`, `--remote-control`, `--remote-control-session-name-prefix`, `--autocompact`, `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions`, `--restricted`, `--safe-mode`, `--bare`, `--disable-slash-commands`, `--[no-]chrome`, `--ide`, `--brief`, `--ax-screen-reader`, `--verbose` |
| `codex` | `-m`/`--model`, `-s`/`--sandbox`, `-a`/`--ask-for-approval`, `-c`/`--config`, `-p`/`--profile`, `--enable`, `--disable`, `--add-dir`, `--search`, `--oss`, `--local-provider`, `--full-auto`, `--approve-for-me`, `--yolo`, `--dangerously-bypass-approvals-and-sandbox`, `--dangerously-bypass-hook-trust`, `--strict-config`, `--no-alt-screen`, `--no-daemon` |
| `agy` | `--model`, `--effort`, `--mode`, `--agent`, `--add-dir`, `--project`, `--settings`, `--sandbox`, `--dangerously-skip-permissions`, `--disable-slash-commands`, `--remote-agent`, `--remote-control` |

Everything else is left out: what picks or starts a session (`--resume`, `--continue`,
`--session-id`, `--fork-session`, `resume <id>`, `--last`, `--conversation`,
`--new-project`, `--worktree`), print mode, `-C` (the directory is restored by itself),
options not listed, prompts and other words.

The words are typed into a shell, so a word is kept only if it is 1 to 256 bytes of
`A-Z a-z 0-9 . _ : / = , @ + % -` with at most one `%`, and a value may not start with
`-`, `=` or `@`; at most 32 words are kept. An option whose value fails this is left out
with it (of several values, as `--add-dir a b`, the others stay). So a path or name with
a space, a tool such as `Bash(git *)`, inline JSON and `-c model="o3"` are not kept. When
what is left out restricts the agent (`--disallowedTools`, `--tools`, `--settings`,
`--setting-sources`, `--permission-mode`; codex `-s`, `-a`, `-p` and a `-c` about the
sandbox, approvals or permissions; agy `--settings`, `--mode`, `--sandbox`), the options
that let it do more without asking (`--dangerously-*`, `--allowedTools`, a permission
mode such as `auto`, `--full-auto`, `-a never`, `-s danger-full-access` and the like) are
left out too, so that it does not come back freer than it was. What the snapshot holds is
checked in the same way when it is read.

`claude remote-control` refuses `--spawn`, `--capacity` and `--[no-]create-session-in-dir`
with `--session-id` or `--continue`, so a command with either gets the other options only.

On Windows command lines are not read, so no options are kept; put fixed ones in the
commands, for example `set -g @ai-resume-claude "claude --resume #{ai_session_id}
--permission-mode auto"`. A command of your own without `#{ai_session_args}` gets none.

### Options

| Option | Default |
|---|---|
| `@ai-restore` | on; `off` (or `no`, `false`, `0`, `none`) turns off the automatic restore (the snapshot is kept for `ai-restore`) |
| `@ai-restore-claude-rc` | on; `off` (or `no`, `false`, `0`, `none`) leaves `claude-rc` entries out of the automatic restore and `ai-restore` |
| `@ai-claude-rc-answer` | on; `off` (or `no`, `false`, `0`, `none`) answers no question |
| `@ai-claude-rc-answer-keys` | `y Enter` (`send-keys` key names separated by spaces) |
| `@ai-claude-rc-trust` | on; `off` (or `no`, `false`, `0`, `none`) leaves Claude Code's trust question in a restored `claude-rc` pane to you |
| `@ai-resume-claude-rc` | `claude remote-control --session-id #{ai_session_id} #{ai_session_args}` |
| `@ai-continue-claude-rc` | `claude remote-control --continue #{ai_session_args}` (when the id is not known) |
| `@ai-resume-claude` | `claude --resume #{ai_session_id} #{ai_session_args}` |
| `@ai-resume-codex` | `codex resume #{ai_session_id} #{ai_session_args}` |
| `@ai-resume-agy` | `agy --conversation #{ai_session_id} #{ai_session_args}` |
| `@ai-continue-claude` | `claude --continue #{ai_session_args}` (when the id is not known) |
| `@ai-continue-codex` | `codex resume --last #{ai_session_args}` |
| `@ai-continue-agy` | `agy --continue #{ai_session_args}` |

In these commands `#{ai_session_id}` is replaced by the id and `#{ai_session_args}` by the
kept options (they are not formats: the rest of the text is typed as it is). Set them in
your configuration, for example
`set -g @ai-resume-claude "claude --resume #{ai_session_id} #{ai_session_args} --verbose"`.

### Claude Code Remote Control

A `claude-rc` entry left out because `@ai-restore-claude-rc` is off is named in the
message log and stays in the snapshot (also across restarts), so turning the option on
and running `ai-restore`, or the next start, brings it back; it is dropped once a Remote
Control server runs in its directory.

The command a restore types may ask a yes/no question before it starts. For 60 seconds
after typing it (less if the server is found running with its session id), the server
reads that pane's screen when the pane has output. For a yes/no question in the lines
around the cursor that it has not answered it sends `@ai-claude-rc-answer-keys`. Keys are
sent at most 3 times a pane (the trust question's included, below), each in the message
log. A question is recognised only by its text, in any case:
`(y/n)`, `[y/n]`, `y/n?`, `(yes/no)` or `[yes/no]` (so also `(Y/n)`, `[y/N]`). A menu to
choose from with the arrow keys is not one. Any such text near the cursor in that time is
answered, also a question from the shell's start-up files (but no `[y/n]` question about
trust); `set -g @ai-claude-rc-answer off` turns answering off, or change the keys if
`y Enter` is not what your question takes.
Panes not restored by ai-sessions as `claude-rc` are never typed into, and neither is a
pane in a mode or a window with `synchronize-panes` on.

#### The folder trust question

**Security:** trusting a folder lets the files in it (settings, hooks and the like) run
code without asking. `@ai-claude-rc-trust` is on by default and says yes for you, only in
a pane restored as `claude-rc`, only within the 60 seconds above, and only when the
question names the directory the Remote Control server was recorded in. Whatever was put
in that directory since is trusted with it. In your home directory Claude Code asks at
every start, so there it is answered at every restore. `set -g @ai-claude-rc-trust off`
leaves the question to you (ext-ai-agents shows the pane as `waiting`). Plain `claude`,
`codex` and `agy` panes are never answered.

It is recognised in two forms, each only as the last thing on the screen:

- the line `claude remote-control` asks before it starts, `Trust <directory>? [y/N]`
  (`~` for your home directory and a trailing `/` are understood): answered with `y` and
  `Enter`;
- Claude Code's dialog, with the title "Trust this folder?", the directory below it, the
  option "Yes, I trust this folder" and the footer "enter to confirm": `Down` is sent
  while the cursor (`❯`) is on another option (twice at most), and `Enter` only once the
  screen shows the cursor on "Yes, I trust this folder". A directory too long for the
  pane's width, which the dialog breaks into several lines, is not answered.

### Commands and formats

| Command | |
|---|---|
| `ai-list` | the snapshot's path, then each pane running an agent: `session:window.pane agent id directory`, then the options kept of its command line |
| `ai-save` | looks at the panes now (or, if the helper thread is looking at that moment, takes what it found last) and writes the snapshot (even an empty one) |
| `ai-restore [-n]` | restores the snapshot (or its `.restored` backup) by hand; `-n` prints what would be restored |

`#{pane_ai_agent}` is `claude`, `claude-rc`, `codex`, `agy` or empty, and `#{pane_ai_session_id}` the
session id; `#{pane_ai_args}` is the options kept of its command line. For example `list-panes -a -F "#{session_name}:#{window_index} #{pane_ai_agent}"`.

## ext-ai-agents

Commands for an AI agent (Claude Code, Codex, ...) that works in a pane and needs other
panes: to run a dev server, a watcher or a long build next to itself, wait for what it
prints instead of polling with `sleep` and `capture-pane`, read only what is new, and see
what runs where. `pwsh-tmux ai-help` prints the reference below; the agent instructions in
[`ext/ai-agents/`](ext/ai-agents) point to it, so they do not go out of date.

Run the commands from inside a pane: the client sends the pane it runs in
(`$PWSH_TMUX_PANE`), and that pane is the *caller*. (The release archives install the
program as `tmux`; the examples say `pwsh-tmux`, use the name it has on your PATH.)

### Commands

| Command | |
|---|---|
| `ai-run [-kWw] [-c dir] [-n name] [-T secs] command [arg ...]` | runs the command in a new pane and prints its id (`%N`). The pane is split from the caller's window (from the newest pane the caller made there with `ai-run`, else from the caller's own pane; side by side when that pane is at least 120 columns and wide for its height, else one above the other) without selecting it; with `-W`, or when the window has no room, it gets a window of its own. Its title (and with `-W` the window's name) is `🤖 name` (`-n`, else the command), its program cannot change the title (`allow-set-title off`), and `@ai_owner` is set to the caller (`outside` for a caller in no pane). `-c` is the directory (default: the directory `ai-run` was run in; a relative `-c` is taken from there). |
| `ai-run -w ...` | also waits for the command to exit (the pane gets `remain-on-exit on` so nothing is lost). It prints the pane id first, as without `-w`, then the pane's text (history and screen, see *Text* below) and a last line `[exit N]`, or `[exit signal S]`, and exits with N (128 + S) when it is not 0. An N outside 0 to 255 (a Windows status such as `0xC000013A`, printed as `-1073741510`) exits with its low byte, or 1 when that is 0, as `new-pane -W` does. Such a status shows only when the program is the pane's command itself (`ai-run -w 'C:\Windows\System32\timeout.exe' '/t' '30'`); a command line run by the shell reports the shell's status (PowerShell exits with 1). The pane is closed after it, unless `-k`. `-T secs`: after that long the command fails with `timeout` (the pane is left running; its id was printed first). |
| `ai-wait -t pane [-p regex] [-i secs] [-T secs]` | returns when one of these happens and prints which: `match: <line>` when a line matches the regular expression (Rust [fancy-regex](https://docs.rs/fancy-regex) syntax, unanchored), `idle` after `-i` seconds without output, `exited N` (or `exited signal S`) when the pane's command exits. With neither `-p` nor `-i` it waits for the exit. `-T`: fails with `timeout`. A wait ended by SIGTERM or SIGHUP (below) exits with 143 or 129. |
| `ai-read -t pane [-s] [-S lines]` | prints the pane's text. `-S N`: only the last N lines. `-s`: only what is new since this caller last read the pane with `-s` |
| `ai-ls [-j]` | every pane in a window: id, `session:window.pane`, alive or dead (and how it ended), owner, agent, `#{ai_state}`, command and directory, tab separated with a header line. `-j`: a JSON array of objects with always the same keys: `pane`, `target`, `session`, `window`, `index`, `command`, `cwd`, `title`, `alive`, `exit_status`, `exit_signal`, `owner`, `allow`, `agent`, `state` |
| `ai-send -t pane [-l] key ...` | `send-keys` to the pane, only if the caller may control it (below) |
| `ai-kill -t pane` | closes the pane, with the same rule |
| `ai-next [-p]` | goes to an agent that waits for you (`#{ai_state}` is `waiting`), the next one after the current pane in session, window and pane order, round to the first; when none waits, to the next idle one. `-p` prints the pane's id instead. Bound to prefix `a` (set before your configuration, which can bind the key to something else) |
| `ai-help` | the command reference |

Without `-t` a command takes the caller's pane. Times are seconds and may have decimals.

**Text.** The commands read a pane's text without colours or other escape sequences, the
rows of a line that wraps joined into one line (as `capture-pane -J`; the blanks at the
end of a wrapped row are kept, they are part of the line), and without the empty lines
at the end of the screen.

**What `ai-wait -p` looks at.** Every line on the screen when the wait starts and each
time output arrives after, and every line that scrolls off the screen into the history
while it waits. Lines that were in the history already when it started are not looked
at. The screen is included so that output that came just before the wait (between
`ai-run` and `ai-wait`, say) is not missed; the other side of that is that an old line
still on the screen matches at once, so match something specific to what you wait for.
The first matching line, oldest first, is printed. `-i` counts from the last output, but
not from before the wait began. The lines are looked at each time a read of the pane's
output has been processed: a line that scrolls through the whole history within one
read (more lines than `history-limit` in one go, rare with the default 2000) is gone by
then and not seen.

**`ai-read -s`.** The server keeps, for each caller (the pane the reader runs in; all
readers outside panes share one) and pane read, the number of the next line to read. The
history's lines are numbered from the start of the pane, wrapped rows joined, so
resizing the pane (which rewraps the lines) does not move it. It also keeps the lines it
printed that were on the screen (only those can still change): when one of them is
different at the next `-s` (the line the cursor was on grew, a progress display went
back up and redrew its lines, the screen was cleared and written again), it is printed
again, whole, with the lines after it; lines that stayed as they were are not printed
twice. When lines that were not read have been dropped from the top of the history
(`history-limit`, `clear-history`) the first line printed says so:
`[... N lines dropped]`. A full-screen program on the alternate screen has no lines to
follow: `-s` prints its screen whole (not the history under it) and keeps the position.

Waits never hold up the server: the client's command waits, and the server checks it
when the pane has output, when its command exits, and when `-i` or `-T` is up (the
server wakes for that time, not once a second). A pane closed while something waits for
it counts as ended by SIGHUP (`exited signal 1`, `[exit signal 1]`), as `new-pane -W`
has it. When the waiting client goes (Ctrl-C), the wait goes with it; an `ai-run -w`
pane then stays, dead once its command exits (`ai-kill` it). When the server exits
(`kill-server`) the waits fail with `server exited`. While a command of an attached
client's key binding or command prompt waits, the client's later keys wait behind it,
as they do behind `run-shell`.

**Exit status of a wait a signal ends.** tmux's command client exits with 0 when SIGTERM
or SIGHUP ends it (`wait-for` still does). A client running `ai-wait` or `ai-run -w`
(anywhere in its command list) exits with 128 + the signal instead: 143 for SIGTERM, 129
for SIGHUP (Unix). A program that kills the wait on a timeout of its own (a tool call's
time limit) thus does not take it for success with nothing printed. The pane and its
command are left as they are.

### Whose panes an agent may type into

`ai-send` and `ai-kill` act only on a pane whose `@ai_owner` is the caller (made by its
`ai-run`), or on a pane the user handed over with the pane option `@ai_allow`. A pane
`ai-run` made for a caller outside any pane (a script, or an agent in a terminal of its
own) has `@ai_owner outside`, and any caller outside a pane may control it:

```
set -p -t %3 @ai_allow on        # or bind a key to it:
bind A set -p @ai_allow on
```

There is no default key binding for it. `ai-read`, `ai-wait` and `ai-ls` only look, and
work on any pane. Agents run as the same user as the server, and can run any tmux
command (`send-keys` included): this rule keeps an agent from typing into your shell
by mistake, it is **not a security boundary**.

### `#{ai_state}` and the bell

`#{ai_agent}` is the agent found in the pane (`claude`, `claude-rc`, `codex`, `agy`, as
`#{pane_ai_agent}`; found by ext-ai-sessions every 5 seconds). `#{ai_state}` needs no
hooks. It is the first of:

1. `waiting` when the agent in a live pane waits for you (its screen or its session
   record says so), also over an `@ai_state` of `working` or `idle`;
2. `working` when its record or screen says it works, also over an `@ai_state` of
   `working` or `idle`: a hook comes late or not at all;
3. the pane option `@ai_state` when it is set and not empty (hooks, below), so `done` or
   a word of your own stands over 2, and `waiting` over everything;
4. `done` when the pane is dead;
5. `idle`. Output alone does not mean working.

| Agent | `working` | `waiting` |
| --- | --- | --- |
| `claude`, `claude-rc` | the session record's `status` is `busy`; only without a record, `esc to interrupt` in the footer or the spinner's line | the record's `status` is `waiting` (not for a dialog you opened), or a dialog on the screen: permission prompts (Bash, edit, create, fetch, MCP tools and the rest), AskUserQuestion and its page that submits the answers, plan approval, an MCP server's request for input, the folder trust dialog, `claude remote-control`'s `Trust <directory>? [y/N]` |
| `codex` | its status line at the left edge, `• Working (5s • esc to interrupt)` | approval of a command, edits, permissions, network access or a tool, its questions, folder trust |
| `agy` | `… (12s · esc to cancel)`, or an `esc to cancel` footer under the input box's border or with the spinner above | permission prompts, questions, project trust |

**Records.** Claude Code writes `<config dir>/sessions/<pid>.json`; its `status` is
`busy`, `waiting`, `idle` or `shell` (idle with a background command; shown as `idle`).
When the pane's Claude Code has no record of its own (`claude remote-control`), those of
the nearest processes below it count (at most 4 levels, 64 processes, 16 records): one
that waits, else one that is busy, else idle. A record is looked at every second and read
when it changed; a new one is found within 5 seconds.

**Screens.** The visible screen (not the history, and not what copy mode shows) of a pane
with an agent is read after it had output, at most every 300 ms, and only its bottom. A
prompt needs two parts of the UI together (the question or the footer's key hints, and the
chosen option), with nothing but a footer below them, so one that a reply or a transcript
only quotes is not taken. Menus you open yourself (`/model` and the like) are not waiting,
and neither is a question in the plain text of a reply. **The texts are the agents' own
(Claude Code 2.1.357, codex 0.169.0, agy 1.5.20) and can change with any version**: what
is worded anew is not seen until pwsh-tmux follows. An agent not found (a claude at its
trust dialog started without `--resume` or `--session-id`) is not looked at.

`#{ai_agents}` is how many live panes have an agent (found, or with `@ai_state` set), and
`#{ai_working}`, `#{ai_waiting}`, `#{ai_idle}` how many of them have that `#{ai_state}`.

`#{window_ai_state}` is the most urgent state of the agents in a window, for window
formats (`window-status-format`, `choose-tree`, `list-windows -F`): `waiting` when one
waits, else `working` when one works, else `idle` (also for `done` and other words a hook
set, which ask nothing of you); empty without an agent.

`#{ai_waiting_where}` is the windows where an agent waits, as `session:window-index`,
space separated, by session name and index. A window of several sessions (grouped or
linked) is named once, under the oldest of them: a group's first session, not the ones
attached to it later. ext-catppuccin shows both on the status line.

When a pane starts waiting, by its screen, record or `@ai_state` (seen right after the command
that sets it), its window gets a bell, once, through
tmux's alerts: `monitor-bell`, `bell-action`, `visual-bell`, the `alert-bell` hook and
`#{window_bell_flag}` apply, and `#{window_flags}` shows `!`. catppuccin's window tabs
(ext-catppuccin) give every part its own colours, so `window-status-bell-style` does not
show through, in tmux as here; `set -g @catppuccin_window_flags icon` makes them show a
bell icon after the window's name. It rings again only after the state was something
else. For example, in a status line:
`#{?#{==:#{ai_state},waiting},⏳,}`.

### Hooks (optional)

None are needed. Agents' hooks, commands they run on events of their own, can set
`@ai_state` as well, for an agent or a UI the rules above do not know.

Claude Code (`~/.claude/settings.json`, or a project's `.claude/settings.json`):

```json
{
  "hooks": {
    "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "[ -z \"$PWSH_TMUX\" ] || pwsh-tmux set -p -t \"$PWSH_TMUX_PANE\" @ai_state working", "timeout": 5}]}],
    "PostToolUse": [{"hooks": [{"type": "command", "command": "[ -z \"$PWSH_TMUX\" ] || pwsh-tmux set -p -t \"$PWSH_TMUX_PANE\" @ai_state working", "timeout": 5}]}],
    "Notification": [{"matcher": "permission_prompt|elicitation_dialog", "hooks": [{"type": "command", "command": "[ -z \"$PWSH_TMUX\" ] || pwsh-tmux set -p -t \"$PWSH_TMUX_PANE\" @ai_state waiting", "timeout": 5}]}],
    "Stop": [{"hooks": [{"type": "command", "command": "[ -z \"$PWSH_TMUX\" ] || pwsh-tmux set -p -t \"$PWSH_TMUX_PANE\" @ai_state idle", "timeout": 5}]}],
    "SessionEnd": [{"hooks": [{"type": "command", "command": "[ -z \"$PWSH_TMUX\" ] || pwsh-tmux set -p -t \"$PWSH_TMUX_PANE\" @ai_state ''", "timeout": 5}]}]
  }
}
```

On Windows without Git Bash, give each handler `"shell": "powershell"` and write
`if ($env:PWSH_TMUX) { pwsh-tmux set -p -t $env:PWSH_TMUX_PANE '@ai_state' waiting }`
(the quotes keep PowerShell from taking `@ai_state` as splatting).

Codex has the same kind of hooks in `~/.codex/hooks.json` (`UserPromptSubmit`,
`PermissionRequest`, `Stop`, `SessionEnd`; trust them with `/hooks`), and Antigravity has
`PreInvocation` and `Stop` in `~/.gemini/config/hooks.json`. Neither has been tested here.

### Instructions for the agents

[`ext/ai-agents/SKILL.md`](ext/ai-agents/SKILL.md) is a Claude Code skill and
[`ext/ai-agents/AGENTS.md`](ext/ai-agents/AGENTS.md) the same text for Codex's
`AGENTS.md`. They tell an agent to use these commands when `PWSH_TMUX` is set: long
processes in a pane of their own, `ai-wait` instead of sleeping and polling, `ai-read -s`,
hands off the user's panes, `ai-kill` when done, and `pwsh-tmux ai-help` for the rest.
Nothing is installed for you: copy `SKILL.md` to `~/.claude/skills/pwsh-tmux/SKILL.md`,
and append `AGENTS.md` to `~/.codex/AGENTS.md`. The `tmux-ext-*` archives include both.

## For developers: the hook points

`src/ext/mod.rs` lists every hook and where the core calls it: option defaults before the
configuration, items queued after it (theme, restore), built-in files for `source-file`,
extra commands appended to the command table at compile time, a format-variable fallback,
a once-a-second tick, an event from helper threads and a shutdown hook, and for
ext-ai-agents a queue that waits (a command's `ext-wait` result hands it to the
extension, which continues it later), and a look at a pane when it has output or its
command exits. Without features each one is an empty function or an empty table.
