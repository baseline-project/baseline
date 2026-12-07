//! Light or dark (Bauhaus DARK.md). The admin follows the system setting unless the person chose
//! Light or Dark in My account; that choice is drawn as `data-theme` on `<html>` by the server, so
//! it works without script. The stylesheet does the rest (tokens-dark.css).
//!
//! The server wraps each request in [`scope`]; whatever loads the signed-in person calls [`set`]
//! with their choice, and the kit's layouts read it back with [`theme_attr`].

use std::cell::Cell;
use std::future::Future;

/// A person's Theme choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    /// Match system: no `data-theme`, so `prefers-color-scheme` decides.
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    /// `light`, `dark`; anything else is Match system.
    pub fn parse(s: &str) -> Self {
        match s {
            "light" => Theme::Light,
            "dark" => Theme::Dark,
            _ => Theme::System,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }
}

tokio::task_local! {
    static THEME: Cell<Theme>;
}

/// Run a request with room for its person's theme (Match system until [`set`]).
pub async fn scope<F: Future>(f: F) -> F::Output {
    THEME.scope(Cell::new(Theme::System), f).await
}

/// The signed-in person's choice, for the rest of this request. Outside [`scope`] it does nothing.
pub fn set(theme: Theme) {
    let _ = THEME.try_with(|c| c.set(theme));
}

/// This request's theme.
pub fn current() -> Theme {
    THEME.try_with(Cell::get).unwrap_or_default()
}

/// ` data-theme="light"` or ` data-theme="dark"` for `<html>`, or nothing for Match system.
pub fn theme_attr() -> &'static str {
    match current() {
        Theme::System => "",
        Theme::Light => r#" data-theme="light""#,
        Theme::Dark => r#" data-theme="dark""#,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_choice_lasts_the_request_only() {
        assert_eq!(theme_attr(), "", "outside a request");
        set(Theme::Dark);
        assert_eq!(current(), Theme::System);
        let inside = scope(async {
            assert_eq!(theme_attr(), "");
            set(Theme::Dark);
            theme_attr()
        })
        .await;
        assert_eq!(inside, r#" data-theme="dark""#);
        assert_eq!(scope(async { theme_attr() }).await, "");
        assert_eq!(Theme::parse("light"), Theme::Light);
        assert_eq!(Theme::parse("system"), Theme::System);
        assert_eq!(Theme::parse("nonsense"), Theme::System);
    }
}
