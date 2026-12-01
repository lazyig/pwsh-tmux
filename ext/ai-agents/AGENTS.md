<!-- pwsh-tmux: append this section to ~/.codex/AGENTS.md (or a project's AGENTS.md). -->

## Terminal panes (pwsh-tmux)

Only when the environment variable `PWSH_TMUX` is set: you then run in a pane of a
pwsh-tmux server built with its extensions. The program is `pwsh-tmux` (if not found it
may be installed as `tmux`; `tmux -V` then prints `pwsh-tmux ...`). Run
`pwsh-tmux ai-help` for the full reference before first use.

- Start long-running or interactive processes (servers, watchers, REPLs, long builds or
  test runs) in a pane of their own: `pwsh-tmux ai-run -n <short name> '<command>'`. It
  prints the pane id (`%N`); keep it. Do not background them in your own shell.
- To run something to completion and get its output and exit status:
  `pwsh-tmux ai-run -w -T <secs> '<command>'` (prints the output, then `[exit N]`).
- Wait instead of polling: `pwsh-tmux ai-wait -t %N -p '<regex>' -T <secs>` (a line
  matches), `-i <secs>` (quiet that long); it also returns when the command exits.
  Never loop on `sleep` + `capture-pane`. The regex is also checked against what is on
  the screen already, so make it specific.
- Read only what is new: `pwsh-tmux ai-read -t %N -s` (`-S 50`: the last 50 lines).
- Type into a pane you made: `pwsh-tmux ai-send -t %N 'text' Enter`. See what runs
  where: `pwsh-tmux ai-ls` (`-j` for JSON).
- Never type into or close the user's panes: `ai-send` and `ai-kill` refuse panes you
  did not make, unless the user handed one over (`@ai_allow on`). Reading any pane is
  fine.
- Clean up with `pwsh-tmux ai-kill -t %N` when you no longer need a pane you started.
