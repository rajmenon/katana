use crate::split_verb;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub raw: String,
    pub verb: Option<String>,
    pub rest: String,
}

impl Query {
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        let (verb, rest) = split_verb(trimmed);
        Self {
            raw: trimmed.to_string(),
            verb: verb.map(str::to_string),
            rest: rest.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotMode {
    Region,
    Window,
    Screen,
    Browser,
    Last,
    Delay { secs: u32 },
}

/// What `/rec` should do. `Menu` lists the three actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecAction {
    Menu,
    Screen,
    Region,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Recents,
    Calc { expr: String },
    Shell { cmdline: String, elevate: bool },
    Url { url: String },
    Keyword { name: String, arg: Option<String> },
    Files { query: String },
    Apps { query: String },
    /// Apps + shortcuts/bookmarks + optional "run command".
    Launch { query: String },
    Clip { query: String },
    Todo { rest: String },
    Shot { mode: ShotMode },
    Rec { action: RecAction },
    Shortcuts { query: String },
    Settings,
    EditKeywords,
    EditTodos,
    KeepAwake,
    Pin,
    Opacity { arg: String },
    Windows { query: String },
    Pomo { rest: String },
    Timer { rest: String },
    Zoom { rest: String },
    Unified { query: String },
}

/// Parse `shot` / `ss` remainder into a capture mode.
pub fn parse_shot_rest(rest: &str) -> ShotMode {
    let r = rest.trim();
    if r.is_empty() || r.eq_ignore_ascii_case("region") || r.eq_ignore_ascii_case("r") {
        return ShotMode::Region;
    }
    if r.eq_ignore_ascii_case("win")
        || r.eq_ignore_ascii_case("window")
        || r.eq_ignore_ascii_case("w")
    {
        return ShotMode::Window;
    }
    if r.eq_ignore_ascii_case("screen")
        || r.eq_ignore_ascii_case("full")
        || r.eq_ignore_ascii_case("fullscreen")
        || r.eq_ignore_ascii_case("s")
    {
        return ShotMode::Screen;
    }
    if r.eq_ignore_ascii_case("browser")
        || r.eq_ignore_ascii_case("page")
        || r.eq_ignore_ascii_case("sf")
        || r.eq_ignore_ascii_case("f")
    {
        return ShotMode::Browser;
    }
    if r.eq_ignore_ascii_case("last") || r.eq_ignore_ascii_case("l") {
        return ShotMode::Last;
    }
    let lower = r.to_ascii_lowercase();
    if lower == "delay" {
        return ShotMode::Delay { secs: 3 };
    }
    if let Some(n) = lower.strip_prefix("delay ") {
        if let Ok(secs) = n.trim().parse::<u32>() {
            return ShotMode::Delay { secs };
        }
    }
    ShotMode::Region
}

/// Parse `/rec` remainder. Empty or unknown text opens the menu.
pub fn parse_rec_rest(rest: &str) -> RecAction {
    let r = rest.trim();
    if r.is_empty() {
        return RecAction::Menu;
    }
    if r.eq_ignore_ascii_case("screen")
        || r.eq_ignore_ascii_case("full")
        || r.eq_ignore_ascii_case("fullscreen")
        || r.eq_ignore_ascii_case("s")
    {
        return RecAction::Screen;
    }
    if r.eq_ignore_ascii_case("region")
        || r.eq_ignore_ascii_case("r")
        || r.eq_ignore_ascii_case("area")
    {
        return RecAction::Region;
    }
    if r.eq_ignore_ascii_case("stop")
        || r.eq_ignore_ascii_case("end")
        || r.eq_ignore_ascii_case("off")
    {
        return RecAction::Stop;
    }
    RecAction::Menu
}

fn looks_like_url(s: &str) -> bool {
    let t = s.trim();
    if t.starts_with("http://") || t.starts_with("https://") {
        return true;
    }
    if t.contains(char::is_whitespace) || t.contains('\\') {
        return false;
    }
    // bare host: example.com or example.com/path
    let host = t.split('/').next().unwrap_or(t);
    if !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
}

/// Route a parsed query. `known_keyword` is true when the first token is a defined keyword.
pub fn route(q: &Query, known_keyword: bool) -> Route {
    let raw = q.raw.as_str();
    if raw.is_empty() {
        return Route::Recents;
    }

    if let Some(expr) = raw.strip_prefix('=').or_else(|| raw.strip_prefix('#')) {
        return Route::Calc {
            expr: expr.trim().to_string(),
        };
    }

    if let Some(rest) = raw.strip_prefix(">!") {
        return Route::Shell {
            cmdline: rest.trim().to_string(),
            elevate: true,
        };
    }
    if let Some(rest) = raw.strip_prefix('>') {
        return Route::Shell {
            cmdline: rest.trim().to_string(),
            elevate: false,
        };
    }

    if looks_like_url(raw) {
        let url = if raw.starts_with("http://") || raw.starts_with("https://") {
            raw.to_string()
        } else {
            format!("https://{raw}")
        };
        return Route::Url { url };
    }

    let verb = q.verb.as_deref().unwrap_or("");
    let verb_l = verb.to_ascii_lowercase();

    // Special commands require a leading `/` so bare text stays search.
    if let Some(name) = verb_l.strip_prefix('/') {
        match name {
            "clip" | "c" => {
                return Route::Clip {
                    query: q.rest.clone(),
                };
            }
            "todo" | "t" => {
                return Route::Todo {
                    rest: q.rest.clone(),
                };
            }
            "shot" | "ss" | "s" => {
                return Route::Shot {
                    mode: parse_shot_rest(&q.rest),
                };
            }
            "sr" => {
                return Route::Shot {
                    mode: ShotMode::Region,
                };
            }
            "sw" => {
                return Route::Shot {
                    mode: ShotMode::Window,
                };
            }
            "sf" => {
                return Route::Shot {
                    mode: ShotMode::Browser,
                };
            }
            "rec" | "record" => {
                return Route::Rec {
                    action: parse_rec_rest(&q.rest),
                };
            }
            "f" | "file" | "files" => {
                return Route::Files {
                    query: q.rest.clone(),
                };
            }
            "apps" | "app" | "a" | "cmd" | "bm" | "b" | "bookmark" | "bookmarks"
            | "shortcuts" | "sc" | "go" | "launch" => {
                return Route::Launch {
                    query: q.rest.clone(),
                };
            }
            "settings" | "prefs" => {
                return Route::Settings;
            }
            "awake" | "keepawake" | "ka" => {
                return Route::KeepAwake;
            }
            "pin" | "top" | "aot" => {
                return Route::Pin;
            }
            "alpha" | "opacity" | "op" => {
                return Route::Opacity {
                    arg: q.rest.clone(),
                };
            }
            "win" | "windows" | "w" => {
                return Route::Windows {
                    query: q.rest.clone(),
                };
            }
            "pomo" | "pomodoro" | "p" => {
                return Route::Pomo {
                    rest: q.rest.clone(),
                };
            }
            "timer" | "tm" | "countdown" => {
                return Route::Timer {
                    rest: q.rest.clone(),
                };
            }
            "zoom" | "z" | "mag" => {
                return Route::Zoom {
                    rest: q.rest.clone(),
                };
            }
            "loupe" => {
                let r = q.rest.trim();
                return Route::Zoom {
                    rest: if r.is_empty() {
                        "loupe".into()
                    } else {
                        format!("loupe {r}")
                    },
                };
            }
            "keywords" | "kw" | "k" | "editkw" => {
                if q.rest.eq_ignore_ascii_case("edit") {
                    return Route::EditKeywords;
                }
                return Route::Launch {
                    query: q.rest.clone(),
                };
            }
            "todos" | "edittodo" => {
                return Route::EditTodos;
            }
            _ => {}
        }
    }

    if known_keyword && !verb.is_empty() {
        let arg = if q.rest.is_empty() {
            None
        } else {
            Some(q.rest.clone())
        };
        return Route::Keyword {
            name: verb.to_string(),
            arg,
        };
    }

    Route::Unified {
        query: raw.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str, known: bool) -> Route {
        route(&Query::parse(s), known)
    }

    #[test]
    fn routes_empty_to_recents() {
        assert_eq!(r("", false), Route::Recents);
        assert_eq!(r("   ", false), Route::Recents);
    }

    #[test]
    fn routes_calculator() {
        assert_eq!(
            r("=2^9", false),
            Route::Calc {
                expr: "2^9".into()
            }
        );
        assert_eq!(
            r("#123*456", false),
            Route::Calc {
                expr: "123*456".into()
            }
        );
    }

    #[test]
    fn routes_shell_and_elevate() {
        assert_eq!(
            r("> cargo test", false),
            Route::Shell {
                cmdline: "cargo test".into(),
                elevate: false
            }
        );
        assert_eq!(
            r(">! diskpart", false),
            Route::Shell {
                cmdline: "diskpart".into(),
                elevate: true
            }
        );
    }

    #[test]
    fn routes_bare_and_full_urls() {
        assert_eq!(
            r("https://example.com/x", false),
            Route::Url {
                url: "https://example.com/x".into()
            }
        );
        assert_eq!(
            r("github.com/x", false),
            Route::Url {
                url: "https://github.com/x".into()
            }
        );
    }

    #[test]
    fn routes_known_keyword_with_args() {
        assert_eq!(
            r("g rust crates", true),
            Route::Keyword {
                name: "g".into(),
                arg: Some("rust crates".into())
            }
        );
    }

    #[test]
    fn routes_slash_commands_only() {
        assert_eq!(
            r("/clip password", false),
            Route::Clip {
                query: "password".into()
            }
        );
        assert_eq!(
            r("/todo add milk", false),
            Route::Todo {
                rest: "add milk".into()
            }
        );
        assert_eq!(
            r("/t a milk", false),
            Route::Todo {
                rest: "a milk".into()
            }
        );
        assert_eq!(
            r("/shot win", false),
            Route::Shot {
                mode: ShotMode::Window
            }
        );
        assert_eq!(
            r("/ss delay 5", false),
            Route::Shot {
                mode: ShotMode::Delay { secs: 5 }
            }
        );
        assert_eq!(
            r("/f invoice.pdf", false),
            Route::Files {
                query: "invoice.pdf".into()
            }
        );
        assert_eq!(
            r("/apps chrome", false),
            Route::Launch {
                query: "chrome".into()
            }
        );
        assert_eq!(
            r("/bm rust", false),
            Route::Launch {
                query: "rust".into()
            }
        );
        assert_eq!(
            r("/cmd ipconfig", false),
            Route::Launch {
                query: "ipconfig".into()
            }
        );
        assert_eq!(
            r("/k notepad", false),
            Route::Launch {
                query: "notepad".into()
            }
        );
        assert!(
            matches!(r("todo add milk", false), Route::Unified { .. }),
            "bare todo is search, not a command"
        );
        assert_eq!(r("/settings", false), Route::Settings);
        assert_eq!(r("/awake", false), Route::KeepAwake);
        assert_eq!(r("/keepawake", false), Route::KeepAwake);
        assert!(matches!(r("/keywords", false), Route::Launch { .. }));
        assert_eq!(r("/keywords edit", false), Route::EditKeywords);
        assert_eq!(r("/todos", false), Route::EditTodos);
        assert!(matches!(r("/c", false), Route::Clip { .. }));
        assert!(matches!(r("/s", false), Route::Shot { .. }));
        assert_eq!(
            r("/sr", false),
            Route::Shot {
                mode: ShotMode::Region
            }
        );
        assert_eq!(
            r("/sw", false),
            Route::Shot {
                mode: ShotMode::Window
            }
        );
        assert_eq!(
            r("/sf", false),
            Route::Shot {
                mode: ShotMode::Browser
            }
        );
        assert!(matches!(r("/file invoice", false), Route::Files { .. }));
        assert!(matches!(r("/b", false), Route::Launch { .. }));
        assert!(matches!(r("/k", false), Route::Launch { .. }));
        assert!(matches!(r("/shortcuts", false), Route::Launch { .. }));
        assert!(matches!(r("/a", false), Route::Launch { .. }));
        assert!(matches!(r("/cmd", false), Route::Launch { .. }));
        assert_eq!(r("/ka", false), Route::KeepAwake);
        assert_eq!(r("/pin", false), Route::Pin);
        assert_eq!(r("/top", false), Route::Pin);
        assert_eq!(r("/aot", false), Route::Pin);
        assert_eq!(
            r("/alpha", false),
            Route::Opacity { arg: String::new() }
        );
        assert_eq!(
            r("/alpha 70", false),
            Route::Opacity { arg: "70".into() }
        );
        assert_eq!(
            r("/opacity reset", false),
            Route::Opacity {
                arg: "reset".into()
            }
        );
        assert_eq!(
            r("/op -10", false),
            Route::Opacity { arg: "-10".into() }
        );
        assert_eq!(
            r("/win", false),
            Route::Windows {
                query: String::new()
            }
        );
        assert_eq!(
            r("/win chrome", false),
            Route::Windows {
                query: "chrome".into()
            }
        );
        assert_eq!(
            r("/windows term", false),
            Route::Windows {
                query: "term".into()
            }
        );
        assert_eq!(
            r("/w code", false),
            Route::Windows {
                query: "code".into()
            }
        );
        assert!(matches!(r("pin", false), Route::Unified { .. }));
        assert!(matches!(r("win", false), Route::Unified { .. }));
        assert!(matches!(r("alpha", false), Route::Unified { .. }));
        assert_eq!(r("/pomo", false), Route::Pomo { rest: String::new() });
        assert_eq!(r("/pomodoro 50/10", false), Route::Pomo { rest: "50/10".into() });
        assert_eq!(r("/p skip", false), Route::Pomo { rest: "skip".into() });
        assert_eq!(r("/timer", false), Route::Timer { rest: String::new() });
        assert_eq!(r("/tm 5m tea", false), Route::Timer { rest: "5m tea".into() });
        assert_eq!(r("/countdown 90s", false), Route::Timer { rest: "90s".into() });
        assert_eq!(r("/zoom", false), Route::Zoom { rest: String::new() });
        assert_eq!(r("/z live", false), Route::Zoom { rest: "live".into() });
        assert_eq!(r("/mag 3", false), Route::Zoom { rest: "3".into() });
        assert_eq!(r("/loupe", false), Route::Zoom { rest: "loupe".into() });
        assert_eq!(r("/loupe 6", false), Route::Zoom { rest: "loupe 6".into() });
        assert!(matches!(r("pomo", false), Route::Unified { .. }));
        assert!(matches!(r("timer", false), Route::Unified { .. }));
        assert!(matches!(r("zoom", false), Route::Unified { .. }));
        assert!(matches!(r("loupe", false), Route::Unified { .. }));
    }

    #[test]
    fn unknown_goes_unified() {
        assert_eq!(
            r("notepad", false),
            Route::Unified {
                query: "notepad".into()
            }
        );
    }

    #[test]
    fn parse_shot_modes() {
        assert_eq!(parse_shot_rest(""), ShotMode::Region);
        assert_eq!(parse_shot_rest("window"), ShotMode::Window);
        assert_eq!(parse_shot_rest("screen"), ShotMode::Screen);
        assert_eq!(parse_shot_rest("browser"), ShotMode::Browser);
        assert_eq!(parse_shot_rest("last"), ShotMode::Last);
        assert_eq!(parse_shot_rest("delay"), ShotMode::Delay { secs: 3 });
    }

    #[test]
    fn parse_rec_actions() {
        assert_eq!(parse_rec_rest(""), RecAction::Menu);
        assert_eq!(parse_rec_rest("nope"), RecAction::Menu);
        assert_eq!(parse_rec_rest("screen"), RecAction::Screen);
        assert_eq!(parse_rec_rest("FULL"), RecAction::Screen);
        assert_eq!(parse_rec_rest("s"), RecAction::Screen);
        assert_eq!(parse_rec_rest("region"), RecAction::Region);
        assert_eq!(parse_rec_rest("r"), RecAction::Region);
        assert_eq!(parse_rec_rest("stop"), RecAction::Stop);
        assert_eq!(parse_rec_rest("end"), RecAction::Stop);
        assert_eq!(
            r("/rec", false),
            Route::Rec {
                action: RecAction::Menu
            }
        );
        assert_eq!(
            r("/rec screen", false),
            Route::Rec {
                action: RecAction::Screen
            }
        );
        assert_eq!(
            r("/record region", false),
            Route::Rec {
                action: RecAction::Region
            }
        );
        assert_eq!(
            r("/rec stop", false),
            Route::Rec {
                action: RecAction::Stop
            }
        );
        assert!(matches!(r("rec screen", false), Route::Unified { .. }));
    }
}
