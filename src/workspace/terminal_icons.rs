use std::{env, sync::LazyLock};

pub(super) fn ghostty_icons_available() -> bool {
    static AVAILABLE: LazyLock<bool> = LazyLock::new(|| {
        let program = env::var("TERM_PROGRAM").unwrap_or_default();
        let term = env::var("TERM").unwrap_or_default();
        let inherited_ghostty = env::var_os("GHOSTTY_RESOURCES_DIR").is_some();

        supports_ghostty_icons(&program, &term, inherited_ghostty)
    });

    *AVAILABLE
}

pub(super) fn supports_ghostty_icons(program: &str, term: &str, inherited_ghostty: bool) -> bool {
    let ghostty_term = term == "xterm-ghostty";
    // A multiplexer can report its own identity while Ghostty draws the glyphs.
    match program {
        "ghostty" => true,
        "herdr" | "tmux" => ghostty_term || inherited_ghostty,
        "" => {
            let multiplexer_term = term.starts_with("tmux") || term.starts_with("screen");
            ghostty_term || (multiplexer_term && inherited_ghostty)
        }
        _ => false,
    }
}
