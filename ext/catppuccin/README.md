# catppuccin/tmux (vendored)

These files are [catppuccin/tmux](https://github.com/catppuccin/tmux) **v2.3.2**
(commit `32d0a8d95d562dd064a62a09d41af136561ae659`), copied verbatim: `LICENSE`,
`catppuccin_options_tmux.conf`, `catppuccin_tmux.conf`, `themes/`, `status/` and
`utils/`. Nothing else of the release (the TPM `catppuccin.tmux` script, docs, tests,
assets) is included.

They are compiled into pwsh-tmux only with the `ext-catppuccin` cargo feature (see
`EXTENSIONS.md`), which serves them as read-only files under
`pwsh-tmux-builtin:/catppuccin/` and applies the theme after the startup
configuration. The default build does not contain them.

catppuccin/tmux is MIT licensed; see `LICENSE` here and `THIRD_PARTY_NOTICES.md`.
To update, copy the same files from a newer tag and change the version above.
