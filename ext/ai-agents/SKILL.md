---
name: pwsh-tmux
description: Use when the environment variable PWSH_TMUX is set (you run inside a pwsh-tmux pane) and you need to start a long-running or interactive process (dev server, watcher, REPL, long build or test run), wait for its output, or look at other terminal panes. Covers pwsh-tmux's ai-* commands.
---

# Working in pwsh-tmux panes

Only when `PWSH_TMUX` is set (`echo "$PWSH_TMUX"`, in PowerShell `$env:PWSH_TMUX`):
you then run in a pane of a pwsh-tmux server built with its extensions. Otherwise
ignore this skill.

The program is `pwsh-tmux`; if that is not found it may be installed as `tmux`
(`tmux -V` then prints `pwsh-tmux ...`). Run `pwsh-tmux ai-help` for the full
reference before first use: it is always up to date for the installed version.

- **Long-running or interactive processes** (servers, watchers, REPLs, builds or tests
  that take minutes): start them in a pane of their own with
  `pwsh-tmux ai-run -n <short name> '<command>'`. It prints the pane id (`%N`): keep
  it. Do not background them in your own shell (`&`, `nohup`, `Start-Job`).
- **Run to completion and get the result**: `pwsh-tmux ai-run -w -T <secs> '<command>'`
  prints the output and `[exit N]`, and exits with N.
- **Wait, do not poll**: `pwsh-tmux ai-wait -t %N -p '<regex>' -T <secs>` returns when a
  line matches (`match: ...`), `-i <secs>` when the pane has been quiet that long
  (`idle`), and always when its command exits (`exited N`). Never loop on
  `sleep` + `capture-pane`. The regex is also checked against what is on the screen
  already, so make it specific to the output you wait for.
- **Read only what is new**: `pwsh-tmux ai-read -t %N -s` (`-S 50` for the last 50
  lines).
- **Type into a pane you made**: `pwsh-tmux ai-send -t %N 'text' Enter`
  (`-l` sends the text literally).
- **See what runs where**: `pwsh-tmux ai-ls` (`-j` for JSON).
- **Never type into or close the user's panes.** `ai-send` and `ai-kill` refuse panes you
  did not make with `ai-run`, unless the user handed one over (`@ai_allow on`). Reading
  (`ai-read`, `ai-wait`, `ai-ls`) is fine on any pane.
- **Clean up**: `pwsh-tmux ai-kill -t %N` when you no longer need a pane you started.
  Before you finish, close the panes you started unless the user wants them running
  (say which ones you left).
