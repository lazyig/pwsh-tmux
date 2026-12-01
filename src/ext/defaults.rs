//! ext-defaults: option defaults that differ from tmux's.
//!
//! They are set in the global option tables before the startup configuration is read,
//! as tmux's own defaults are, so any `set` in a configuration file (or later) overrides
//! them. (`set -u` on one of them goes back to tmux's default.)

use crate::options::{self, Scope};
use crate::server::Server;

/// (option, value): add a line here for another default. Only options of tmux's table;
/// user options (@...) belong to the extension that reads them.
pub const DEFAULTS: &[(&str, &str)] = &[
    // the mouse selects panes and windows, resizes and scrolls (tmux 3.8's default
    // already; set anyway so this list states the intent)
    ("mouse", "on"),
    // windows are numbered from 1, like the keys of the number row (pane-base-index stays
    // 0)
    ("base-index", "1"),
];

/// Sets [`DEFAULTS`] in the server's global options.
pub fn apply(srv: &mut Server) {
    for &(name, value) in DEFAULTS {
        let Some(def) = options::def(name) else { continue };
        let Ok(value) = options::validate(name, Some(value), None) else { continue };
        let table = match def.scope {
            Scope::Server => &mut srv.opts_server,
            Scope::Session => &mut srv.opts_session,
            Scope::Window | Scope::Pane => &mut srv.opts_window,
        };
        table.set(name, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_table_options() {
        for &(name, value) in DEFAULTS {
            assert!(options::def(name).is_some(), "{name}");
            assert_eq!(options::validate(name, Some(value), None).as_deref(), Ok(value), "{name}");
        }
        assert!(!DEFAULTS.iter().any(|d| d.0 == "pane-base-index"));
    }
}
