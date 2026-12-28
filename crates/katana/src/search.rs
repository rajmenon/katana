//! Unified search over shipped providers.

use katana_clip::ClipStore;
use katana_core::{
    default_keywords, eval_calc, find_keyword, merge_hits, prepend_recents, route,
    with_fuzzy_engine, FuzzyEngine, Hit, HitKind, Query, RecentItem, Recents, Route, TYPEAHEAD_MAX,
};
use katana_index::NameIndex;
use katana_todo::Store as TodoStore;

use crate::apps::{search_apps, AppEntry};
use crate::bookmarks::Bookmark;

pub struct Engine {
    pub keywords: Vec<katana_core::Keyword>,
    pub apps: Vec<AppEntry>,
    pub files: NameIndex,
    pub bookmarks: Vec<Bookmark>,
    /// Recently used apps, files, keywords, commands, and pasted clips.
    pub recents: Recents,
    pub folder_hits: Vec<Hit>,
    pub win_snapshot: Option<Vec<crate::window_ops::WindowInfo>>,
    pub browse_cache: Option<(std::path::PathBuf, Vec<Hit>)>,
}

impl Engine {
    pub fn new(apps: Vec<AppEntry>, files: NameIndex) -> Self {
        Self {
            keywords: default_keywords(),
            apps,
            files,
            bookmarks: Vec::new(),
            recents: Recents::default(),
            folder_hits: crate::launcher::well_known_folder_hits(),
            win_snapshot: None,
            browse_cache: None,
        }
    }

    pub fn refresh_folders(&mut self) {
        self.folder_hits = crate::launcher::well_known_folder_hits();
    }

    pub fn refresh_windows(&mut self) {
        self.win_snapshot = Some(crate::window_ops::list_windows());
    }

    pub fn clear_window_snapshot(&mut self) {
        self.win_snapshot = None;
    }

    pub fn window_exe_path(&self, hwnd: isize) -> Option<&str> {
        self.win_snapshot
            .as_deref()?
            .iter()
            .find(|w| w.hwnd == hwnd)
            .map(|w| w.exe_path.as_str())
            .filter(|s| !s.is_empty())
    }

    pub fn ensure_browse_dir(&mut self, dir: &std::path::Path) {
        if self
            .browse_cache
            .as_ref()
            .is_some_and(|(cached, _)| cached == dir)
        {
            return;
        }
        let entries = read_dir_hits(dir);
        self.browse_cache = Some((dir.to_path_buf(), entries));
    }

    pub fn clear_browse_cache(&mut self) {
        self.browse_cache = None;
    }

    fn matching_cached_folders(&self, query: &str, unified: bool) -> Vec<Hit> {
        let q = query.trim();
        if q.is_empty() {
            return self.folder_hits.clone();
        }
        let ql = q.to_ascii_lowercase();
        let needle = ql.as_bytes();
        let (s_exact, s_prefix, s_sub) = if unified {
            (0.97, 0.90, 0.78)
        } else {
            (1.0, 0.97, 0.80)
        };
        self.folder_hits
            .iter()
            .filter_map(|h| {
                let score = if h.title.eq_ignore_ascii_case(&ql) {
                    s_exact
                } else if starts_ignore_ascii(&h.title, needle) {
                    s_prefix
                } else if contains_ignore_ascii(&h.title, needle) {
                    s_sub
                } else {
                    return None;
                };
                let mut cloned = h.clone();
                cloned.score = score;
                Some(cloned)
            })
            .collect()
    }

    pub fn is_keyword(&self, verb: &str) -> bool {
        find_keyword(&self.keywords, verb).is_some()
    }

    pub fn route_str(&self, raw: &str) -> Route {
        let q = Query::parse(raw);
        let known = q
            .verb
            .as_deref()
            .map(|v| self.is_keyword(v))
            .unwrap_or(false);
        route(&q, known)
    }

    pub fn search(
        &self,
        raw: &str,
        todos: Option<&TodoStore>,
        clips: Option<&ClipStore>,
        limit: usize,
    ) -> (Route, Vec<Hit>) {
        let route = self.route_str(raw);
        let hits = self.hits_for(&route, todos, clips, limit);
        (route, hits)
    }

    fn hits_for(
        &self,
        route: &Route,
        todos: Option<&TodoStore>,
        clips: Option<&ClipStore>,
        limit: usize,
    ) -> Vec<Hit> {
        match route {
            Route::Recents => {
                let mut hits = self
                    .recents
                    .hits(HOME_RECENTS, |x| recent_still_there(x, clips));
                hits.extend(command_hits());
                hits
            }
            Route::Shortcuts { query } | Route::Launch { query } | Route::Apps { query } => {
                let hits = launch_hits(self, query, limit);
                let rec = self.recents.matches(query, TYPEAHEAD_MAX, |x| {
                    matches!(x.kind, HitKind::Keyword | HitKind::App | HitKind::Shell)
                        && recent_still_there(x, clips)
                });
                prepend_recents(rec, hits, limit)
            }
            Route::Calc { expr } => {
                let title = match eval_calc(expr) {
                    Ok(v) => format!("{v}"),
                    Err(e) => format!("? {e}"),
                };
                vec![Hit::new(format!("calc:{expr}"), title, expr.clone(), 1.0, HitKind::Calc)]
            }
            Route::Shell { cmdline, elevate } => vec![Hit::new(
                format!("sh:{cmdline}"),
                cmdline.clone(),
                if *elevate { "Run elevated" } else { "Run command" },
                1.0,
                HitKind::Shell,
            )],
            Route::Url { url } => {
                vec![Hit::new(format!("url:{url}"), url.clone(), "Open URL", 1.0, HitKind::Keyword)]
            }
            Route::Keyword { name, arg } => {
                if let Some(kw) = find_keyword(&self.keywords, name) {
                    let hint = match arg {
                        Some(a) if !a.is_empty() => a.clone(),
                        _ if kw.url.is_some() => "ctrl+v pastes the search".into(),
                        _ => String::new(),
                    };
                    let mut hits = vec![Hit::new(
                        format!("kw:{name}"),
                        kw.names[0].clone(),
                        hint,
                        1.0,
                        HitKind::Keyword,
                    )];
                    // Earlier runs of this keyword (`g rust`, `g rust lifetimes`) under the typed one.
                    let typed = match arg {
                        Some(a) if !a.is_empty() => format!("{name} {a}"),
                        _ => name.clone(),
                    };
                    let rec = self.recents.matches(&typed, TYPEAHEAD_MAX, |x| {
                        x.id.strip_prefix("run:").is_some_and(|t| {
                            t != typed && t.to_lowercase().starts_with(&typed.to_lowercase())
                        })
                    });
                    hits.extend(rec);
                    hits
                } else {
                    Vec::new()
                }
            }
            Route::Files { query } => {
                if let Some((dir, filter)) = parse_browse_rest(query) {
                    let cached = self
                        .browse_cache
                        .as_ref()
                        .filter(|(d, _)| d == &dir)
                        .map(|(_, v)| v.as_slice());
                    return match cached {
                        Some(entries) => filter_browse_hits(&dir, entries, filter, limit),
                        None => {
                            let entries = read_dir_hits(&dir);
                            filter_browse_hits(&dir, &entries, filter, limit)
                        }
                    };
                }
                let q = query.trim();
                if q.is_empty() {
                    return self.folder_hits.clone();
                }
                let now = now_unix_secs();
                let mut hits = self.matching_cached_folders(q, false);
                hits.extend(search_apps(&self.apps, q, limit.min(8)));
                for f in self.files.search(q, limit) {
                    let score = refine_file_score(q, &f.name, &f.path, f.is_dir, f.modified, now);
                    hits.push(file_hit_with_score(f, score));
                }
                let rec = self.recents.matches(q, TYPEAHEAD_MAX, |x| {
                    matches!(x.kind, HitKind::File | HitKind::App)
                });
                prepend_recents(rec, merge_hits(dedupe_by_path(hits, true), limit), limit)
            }
            Route::Clip { query } => {
                let Some(store) = clips else {
                    return Vec::new();
                };
                let q = query.trim();
                if is_clip_clear_cmd(q) {
                    return vec![clear_clips_hit()];
                }
                let items = if q.is_empty() {
                    store.list(limit).unwrap_or_default()
                } else {
                    store.search(q, limit).unwrap_or_default()
                };
                let mut hits = if q.is_empty() {
                    vec![clear_clips_hit()]
                } else {
                    Vec::new()
                };
                hits.extend(items.into_iter().map(clip_hit));
                hits
            }
            Route::Todo { rest } => {
                let Some(store) = todos else {
                    return Vec::new();
                };
                if rest.trim_start().starts_with('/') {
                    let tasks = match katana_todo::parse_progress_filter(rest) {
                        Some(katana_todo::ProgressFilter::All) => store.list_all().unwrap_or_default(),
                        Some(katana_todo::ProgressFilter::Range { lo, hi }) => {
                            store.list_progress(lo, hi).unwrap_or_default()
                        }
                        Some(katana_todo::ProgressFilter::Rejected) | None => Vec::new(),
                    };
                    return tasks.into_iter().map(todo_hit).collect();
                }
                let (verb, arg) = katana_todo::parse_todo_rest(rest);
                let tasks = match verb {
                    "list" | "l" | "" => store.list_active().unwrap_or_default(),
                    "showall" | "all" | "show-all" => store.list_all().unwrap_or_default(),
                    "add" | "a" => {
                        // preview only — execute_query writes via Store::add
                        store
                            .search(arg)
                            .unwrap_or_default()
                            .into_iter()
                            .chain(std::iter::once(katana_todo::Task {
                                id: 0,
                                title: if arg.is_empty() {
                                    "add …".into()
                                } else {
                                    format!("+ {arg}")
                                },
                                description: String::new(),
                                status: "pending".into(),
                                priority: "medium".into(),
                                progress: 0,
                                tags: "[]".into(),
                                due_date: None,
                                position: 0,
                            }))
                            .collect()
                    }
                    "search" | "find" | "f" => store.search(arg).unwrap_or_default(),
                    _ => {
                        if arg.is_empty() {
                            store.search(verb).unwrap_or_default()
                        } else {
                            store.search(arg).unwrap_or_default()
                        }
                    }
                };
                tasks.into_iter().map(todo_hit).collect()
            }
            Route::KeepAwake => {
                let on = crate::keepawake::is_on();
                vec![Hit::new(
                    "cmd:/awake",
                    if on { "/awake  ● ON" } else { "/awake" },
                    if on {
                        "screen stays awake  ·  ↵ toggle off"
                    } else {
                        "keep screen awake  ·  ↵ toggle on"
                    },
                    1.0,
                    HitKind::Keyword,
                )]
            }
            Route::Pin => {
                let target = crate::ui::last_target_hwnd();
                let info = if target == 0 {
                    None
                } else {
                    Some(crate::window_ops::window_info(target))
                };
                pin_hits_for(info)
            }
            Route::Opacity { arg } => {
                let target = crate::ui::last_target_hwnd();
                let info = if target == 0 {
                    None
                } else {
                    Some(crate::window_ops::window_info(target))
                };
                opacity_hits_for(info, arg)
            }
            Route::Windows { query } => match &self.win_snapshot {
                Some(snap) => window_hits_from(snap, query, limit),
                None => {
                    let windows = crate::window_ops::list_windows();
                    window_hits_from(&windows, query, limit)
                }
            },
            Route::Settings | Route::EditKeywords | Route::EditTodos => vec![Hit::new(
                "studio",
                "Open editor",
                "Keywords · Todos · Settings",
                1.0,
                HitKind::Keyword,
            )],
            Route::Rec { action } => rec_hits(*action),
            Route::Pomo { rest } => pomo_hits_for(crate::timer::pomo_snapshot(), rest),
            Route::Timer { rest } => timer_hits_for(
                crate::timer::pomo_snapshot(),
                crate::timer::timer_snapshot(),
                rest,
            ),
            Route::Zoom { rest } => zoom_hits_for(crate::zoom::is_active(), rest),
            Route::Shot { mode } => {
                let title = match mode {
                    katana_core::ShotMode::Region => "Region  /sr",
                    katana_core::ShotMode::Window => "Window  /sw",
                    katana_core::ShotMode::Screen => "Screen",
                    katana_core::ShotMode::Browser => "Browser page  /sf",
                    katana_core::ShotMode::Last => "Last region",
                    katana_core::ShotMode::Delay { secs } => {
                        return vec![Hit::new(
                            format!("shot:{mode:?}"),
                            format!("Screenshot delay {secs}s"),
                            "Capture",
                            1.0,
                            HitKind::Shot,
                        )];
                    }
                };
                vec![Hit::new(
                    format!("shot:{mode:?}"),
                    title,
                    "clipboard + Pictures\\Katana",
                    1.0,
                    HitKind::Shot,
                )]
            }
            Route::Unified { query } => {
                let q_trim = query.trim();
                if q_trim.starts_with('/') {
                    return slash_command_hits(q_trim);
                }
                let now = now_unix_secs();
                let mut hits = Vec::new();
                let folder_paths: std::collections::HashSet<String> = self
                    .folder_hits
                    .iter()
                    .filter_map(launch_path)
                    .map(|p| normalize_path_key(&p))
                    .collect();
                let ql = q_trim.to_ascii_lowercase();
                let ql_b = ql.as_bytes();
                let pat = FuzzyEngine::prepare(q_trim);
                with_fuzzy_engine(|eng| {
                    for kw in &self.keywords {
                        // Skip folder keywords already surfaced as browsable HitKind::File folders.
                        if let Some(p) = &kw.path {
                            if folder_paths.contains(&normalize_path_key(p)) {
                                continue;
                            }
                        }
                        let name = &kw.names[0];
                        if let Some(nucleo) = eng.score_prepared(&pat, name) {
                            let score = if starts_ignore_ascii(name, ql_b) {
                                0.86
                            } else {
                                (0.40 + 0.30 * nucleo).clamp(0.40, 0.70)
                            };
                            hits.push(Hit::new(
                                format!("kw:{name}"),
                                name.clone(),
                                "shortcut",
                                score,
                                HitKind::Keyword,
                            ));
                        }
                    }
                });
                hits.extend(self.matching_cached_folders(q_trim, true));
                hits.extend(bookmark_hits(&self.bookmarks, q_trim, limit));
                hits.extend(search_apps(&self.apps, q_trim, limit));
                for f in self.files.search(q_trim, limit) {
                    let score = refine_file_score(q_trim, &f.name, &f.path, f.is_dir, f.modified, now);
                    hits.push(file_hit_with_score(f, score));
                }
                // Type-ahead: things you used before jump to the top as you type.
                let merged =
                    merge_hits(dedupe_unified_hits(dedupe_by_path(hits, false)), limit);
                let rec = self
                    .recents
                    .matches(q_trim, TYPEAHEAD_MAX, |x| recent_still_there(x, clips));
                prepend_recents(rec, merged, limit)
            }
        }
    }

    /// Ghost text after the prompt: the rest of the newest recent that starts with `raw`.
    /// Only for plain search and keywords, not inside `/` blades.
    pub fn completion(&self, raw: &str) -> Option<String> {
        if raw.trim_start().starts_with('/') {
            return None;
        }
        self.recents.completion(raw)
    }
}

/// Recent rows shown on the home screen, above the command list.
pub const HOME_RECENTS: usize = 12;

/// A pasted clip that was deleted or trimmed from history is not offered again.
fn recent_still_there(x: &RecentItem, clips: Option<&ClipStore>) -> bool {
    if x.kind != HitKind::Clip {
        return true;
    }
    let Some(id) = x.id.strip_prefix("clip:").and_then(|s| s.parse::<i64>().ok()) else {
        return false;
    };
    match clips {
        Some(store) => matches!(store.get(id), Ok(Some(_))),
        None => false,
    }
}

/// One clipboard history row.
pub fn clip_hit(c: katana_clip::ClipItem) -> Hit {
    let image = c.kind == "image";
    let title = if image {
        match (c.width, c.height) {
            (Some(w), Some(h)) => format!("Image  {w}×{h}"),
            _ => "Image".into(),
        }
    } else {
        c.text.unwrap_or_else(|| format!("[{}]", c.kind))
    };
    Hit::new(
        format!("clip:{}", c.id),
        title,
        if c.pinned {
            if image {
                "pinned image".into()
            } else {
                "pinned".into()
            }
        } else if image {
            "image".into()
        } else {
            c.kind
        },
        1.0,
        HitKind::Clip,
    )
}

/// Mark the alias letter: `/todo` + `t` → `/[t]odo`.
pub fn mark_shortcut(cmd: &str, letter: char) -> String {
    let want = letter.to_ascii_lowercase();
    let mut out = String::with_capacity(cmd.len() + 2);
    let mut marked = false;
    for c in cmd.chars() {
        if !marked && c != '/' && c.to_ascii_lowercase() == want {
            out.push('[');
            out.push(c);
            out.push(']');
            marked = true;
        } else {
            out.push(c);
        }
    }
    if !marked {
        format!("[{letter}]{cmd}")
    } else {
        out
    }
}

fn launch_hits(engine: &Engine, query: &str, limit: usize) -> Vec<Hit> {
    let q = query.trim();
    let mut hits = shortcut_hits(engine, query, limit);
    if q.is_empty() {
        hits.extend(engine.apps.iter().take(limit).map(app_hit));
    } else {
        hits.extend(search_apps(&engine.apps, q, limit));
        hits.push(Hit::new(
            format!("sh:{q}"),
            q.to_string(),
            "Run command",
            0.35,
            HitKind::Shell,
        ));
    }
    merge_hits(hits, limit)
}

fn shortcut_hits(engine: &Engine, query: &str, limit: usize) -> Vec<Hit> {
    let q = query.trim();
    let mut hits = Vec::new();
    if q.is_empty() || q.eq_ignore_ascii_case("edit") {
        hits.push(Hit::new(
            "cmd:/shortcuts-edit",
            "Edit shortcuts…",
            "your keywords",
            1.1,
            HitKind::Keyword,
        ));
    }
    let ql = q.to_ascii_lowercase();
    let ql_b = ql.as_bytes();
    for kw in &engine.keywords {
        if q.is_empty()
            || kw
                .names
                .iter()
                .any(|n| contains_ignore_ascii(n, ql_b))
        {
            hits.push(Hit::new(
                format!("kw:{}", kw.names[0]),
                kw.names[0].clone(),
                kw.url
                    .as_deref()
                    .or(kw.path.as_deref())
                    .or(kw.command.as_deref())
                    .unwrap_or("shortcut")
                    .replace("$DEF$", " ")
                    .split_whitespace()
                    .next()
                    .unwrap_or("shortcut")
                    .to_string(),
                1.0,
                HitKind::Keyword,
            ));
        }
    }
    hits.extend(bookmark_hits(&engine.bookmarks, q, limit));
    merge_hits(hits, limit)
}

fn bookmark_hits(bookmarks: &[Bookmark], query: &str, limit: usize) -> Vec<Hit> {
    let q = query.trim();
    let mut hits = Vec::new();
    if q.is_empty() {
        for b in bookmarks.iter().take(limit) {
            hits.push(bookmark_hit(b, 0.85));
        }
        return hits;
    }
    let pat = FuzzyEngine::prepare(q);
    let ql = q.to_ascii_lowercase();
    let ql_b = ql.as_bytes();
    with_fuzzy_engine(|eng| {
        for b in bookmarks {
            let score = if b.title.eq_ignore_ascii_case(&ql) {
                Some(0.88)
            } else if starts_ignore_ascii(&b.title, ql_b) {
                Some(0.80)
            } else if let Some(nucleo) = eng.score_prepared(&pat, &b.title) {
                Some((0.35 + 0.30 * nucleo).clamp(0.35, 0.65))
            } else if contains_ignore_ascii(&b.url, ql_b) {
                Some(0.48)
            } else {
                None
            };
            if let Some(score) = score {
                hits.push(bookmark_hit(b, score));
            }
        }
    });
    merge_hits(hits, limit)
}

fn starts_ignore_ascii(hay: &str, needle_lower: &[u8]) -> bool {
    let h = hay.as_bytes();
    h.len() >= needle_lower.len()
        && h.iter()
            .zip(needle_lower)
            .all(|(hb, nb)| hb.to_ascii_lowercase() == *nb)
}

fn contains_ignore_ascii(hay: &str, needle_lower: &[u8]) -> bool {
    let h = hay.as_bytes();
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if nlen > h.len() {
        return false;
    }
    let first = needle_lower[0];
    let last_idx = nlen - 1;
    let last = needle_lower[last_idx];
    let end = h.len() - last_idx;
    let mut i = 0;
    while i < end {
        if h[i].to_ascii_lowercase() == first && h[i + last_idx].to_ascii_lowercase() == last {
            let mut ok = true;
            let mut j = 1;
            while j < last_idx {
                if h[i + j].to_ascii_lowercase() != needle_lower[j] {
                    ok = false;
                    break;
                }
                j += 1;
            }
            if ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn bookmark_hit(b: &Bookmark, score: f32) -> Hit {
    Hit::new(
        format!("bm:{}", b.url),
        b.title.clone(),
        format!("{}  ·  {}", b.source, b.url),
        score,
        HitKind::Keyword,
    )
}

fn rec_hits(action: katana_core::RecAction) -> Vec<Hit> {
    let screen = Hit::new(
        "rec:screen",
        "Record full screen",
        "H.264 MP4 · monitor under the cursor",
        1.0,
        HitKind::Keyword,
    );
    let region = Hit::new(
        "rec:region",
        "Record region",
        "drag to select",
        1.0,
        HitKind::Keyword,
    );
    let stop_title = if crate::record::is_recording() {
        "Stop recording  ●"
    } else {
        "Stop recording"
    };
    let stop = Hit::new("rec:stop", stop_title, "save the MP4", 1.0, HitKind::Keyword);
    match action {
        katana_core::RecAction::Menu => vec![screen, region, stop],
        katana_core::RecAction::Screen => vec![screen],
        katana_core::RecAction::Region => vec![region],
        katana_core::RecAction::Stop => vec![stop],
    }
}

fn pomo_hits_for(snap: Option<crate::timer::PomoSnapshot>, rest: &str) -> Vec<Hit> {
    let r = rest.trim();
    if let Some((w, b)) = crate::timer::parse_pomo_custom(r) {
        return vec![Hit::new(
            format!("pomo:start:{w}/{b}"),
            format!("Start Pomodoro  {w} / {b} min"),
            "focus / break · Enter starts",
            1.0,
            HitKind::Keyword,
        )];
    }
    let rl = r.to_ascii_lowercase();
    let mut hits = Vec::new();
    if let Some(p) = snap {
        let state = if p.paused { "PAUSED" } else { "RUNNING" };
        let toggle_label = if p.paused {
            format!(
                "Resume {}  {}  (#{})",
                p.phase.label(),
                crate::timer::format_mmss(p.remaining_secs),
                p.completed
            )
        } else {
            format!(
                "Pause {}  {}  (#{})",
                p.phase.label(),
                crate::timer::format_mmss(p.remaining_secs),
                p.completed
            )
        };
        hits.push(Hit::new(
            "pomo:toggle",
            toggle_label,
            format!("{state}  ·  cycle {}/{}  ·  {} completed", p.completed % p.cycles, p.cycles, p.completed),
            1.0,
            HitKind::Keyword,
        ));
        hits.push(Hit::new("pomo:skip", "Skip phase", "jump to next focus or break", 0.96, HitKind::Keyword));
        hits.push(Hit::new("pomo:reset", "Reset counter & session", "sets completed #0", 0.94, HitKind::Keyword));
        hits.push(Hit::new("pomo:stop", "Stop Pomodoro", "hide floating counter", 0.92, HitKind::Keyword));
    } else {
        let cfg = crate::timer::default_pomo_config();
        hits.push(Hit::new(
            format!("pomo:start:{}/{}", cfg.work_mins, cfg.short_mins),
            format!("Start Pomodoro  {} / {} min", cfg.work_mins, cfg.short_mins),
            format!("{} cycles before {}m long break  ·  Win+Alt+P", cfg.cycles, cfg.long_mins),
            1.0,
            HitKind::Keyword,
        ));
    }
    if rl.is_empty() || rl == "start" {
        for (w, b, desc) in [(25, 5, "classic Pomodoro"), (50, 10, "deep work"), (15, 3, "quick sprint")] {
            let id = format!("pomo:start:{w}/{b}");
            if hits.iter().any(|h| h.id == id) {
                continue;
            }
            hits.push(Hit::new(id, format!("Start {w} / {b} min"), desc, 0.85, HitKind::Keyword));
        }
    } else if rl == "skip" {
        hits.retain(|h| h.id == "pomo:skip");
        if hits.is_empty() {
            hits.push(Hit::new("pomo:err", "No active Pomodoro", "run /pomo to start one", 1.0, HitKind::Keyword));
        }
    } else if rl == "pause" || rl == "resume" || rl == "toggle" {
        hits.retain(|h| h.id == "pomo:toggle");
        if hits.is_empty() {
            hits.push(Hit::new("pomo:toggle", "Start Pomodoro", "Win+Alt+P", 1.0, HitKind::Keyword));
        }
    } else if rl == "reset" {
        hits.retain(|h| h.id == "pomo:reset");
        if hits.is_empty() {
            hits.push(Hit::new("pomo:err", "No active Pomodoro", "run /pomo to start one", 1.0, HitKind::Keyword));
        }
    } else if rl == "stop" || rl == "off" {
        hits.retain(|h| h.id == "pomo:stop");
        if hits.is_empty() {
            hits.push(Hit::new("pomo:err", "No active Pomodoro", "nothing to stop", 1.0, HitKind::Keyword));
        }
    }
    hits
}

fn timer_hits_for(
    pomo: Option<crate::timer::PomoSnapshot>,
    snap: Option<crate::timer::TimerSnapshot>,
    rest: &str,
) -> Vec<Hit> {
    let r = rest.trim();
    let rl = r.to_ascii_lowercase();
    if matches!(rl.as_str(), "pomo" | "pomodoro" | "p") {
        return pomo_hits_for(pomo, "");
    }
    if r.contains('/') && crate::timer::parse_pomo_custom(r).is_some() {
        return pomo_hits_for(pomo, r);
    }
    if let Some((secs, label)) = crate::timer::parse_timer_args(r) {
        let dur = crate::timer::format_mmss(secs);
        let title = if label.is_empty() {
            format!("Start timer  {dur}")
        } else {
            format!("Start timer  {dur}  —  {label}")
        };
        return vec![Hit::new(
            format!("timer:start:{secs}:{label}"),
            title,
            "Enter starts countdown",
            1.0,
            HitKind::Keyword,
        )];
    }
    if matches!(rl.as_str(), "skip" | "reset") {
        return pomo_hits_for(pomo, &rl);
    }
    let mut hits = Vec::new();
    if let Some(p) = &pomo {
        let state = if p.paused { "PAUSED" } else { "RUNNING" };
        let verb = if p.paused { "Resume" } else { "Pause" };
        hits.push(Hit::new(
            "pomo:toggle",
            format!(
                "{verb} {}  {}  (#{})",
                p.phase.label(),
                crate::timer::format_mmss(p.remaining_secs),
                p.completed
            ),
            format!(
                "{state}  ·  cycle {}/{}  ·  {} completed",
                p.completed % p.cycles,
                p.cycles,
                p.completed
            ),
            1.0,
            HitKind::Keyword,
        ));
        hits.push(Hit::new(
            "pomo:skip",
            "Skip Pomodoro phase",
            "jump to next focus or break",
            0.97,
            HitKind::Keyword,
        ));
        hits.push(Hit::new(
            "pomo:reset",
            "Reset Pomodoro counter",
            "sets completed #0",
            0.95,
            HitKind::Keyword,
        ));
        hits.push(Hit::new(
            "pomo:stop",
            "Stop Pomodoro",
            "hide floating counter",
            0.93,
            HitKind::Keyword,
        ));
    }
    if let Some(t) = &snap {
        let verb = if t.paused { "Resume" } else { "Pause" };
        let name = if t.label.is_empty() {
            "Timer".into()
        } else {
            t.label.clone()
        };
        hits.push(Hit::new(
            "timer:toggle",
            format!(
                "{verb} {name}  {}",
                crate::timer::format_mmss(t.remaining_secs)
            ),
            if t.paused { "PAUSED" } else { "RUNNING" },
            1.0,
            HitKind::Keyword,
        ));
        hits.push(Hit::new(
            "timer:add:60",
            "+1 minute",
            "extend countdown",
            0.96,
            HitKind::Keyword,
        ));
        hits.push(Hit::new(
            "timer:add:300",
            "+5 minutes",
            "extend countdown",
            0.95,
            HitKind::Keyword,
        ));
        hits.push(Hit::new(
            "timer:stop",
            "Stop timer",
            "cancel countdown",
            0.94,
            HitKind::Keyword,
        ));
    }
    if rl == "stop" || rl == "off" || rl == "cancel" {
        hits.retain(|h| h.id == "timer:stop" || h.id == "pomo:stop");
        if hits.is_empty() {
            hits.push(Hit::new(
                "timer:err",
                "No active timer or Pomodoro",
                "example: /timer 5m tea or /timer 25/5",
                1.0,
                HitKind::Keyword,
            ));
        }
        return hits;
    }
    if rl == "pause" || rl == "resume" || rl == "toggle" {
        hits.retain(|h| h.id == "timer:toggle" || h.id == "pomo:toggle");
        if hits.is_empty() {
            hits.push(Hit::new(
                "timer:err",
                "No active timer or Pomodoro",
                "example: /timer 5m tea or /timer 25/5",
                1.0,
                HitKind::Keyword,
            ));
        }
        return hits;
    }
    if !r.is_empty() {
        return vec![Hit::new(
            "timer:err",
            "Usage: /timer 5m [label] | 25/5",
            "Examples: /timer 90s  ·  /timer 1h30m deploy  ·  /timer 50/10",
            1.0,
            HitKind::Keyword,
        )];
    }
    let cfg = crate::timer::default_pomo_config();
    hits.push(Hit::new(
        format!("pomo:start:{}/{}", cfg.work_mins, cfg.short_mins),
        format!("Pomodoro  {} / {} min", cfg.work_mins, cfg.short_mins),
        format!(
            "{} cycles before {}m long break  ·  Win+Alt+P",
            cfg.cycles, cfg.long_mins
        ),
        0.90,
        HitKind::Keyword,
    ));
    let deep_id = "pomo:start:50/10";
    if !hits.iter().any(|h| h.id == deep_id) {
        hits.push(Hit::new(
            deep_id,
            "Pomodoro  50 / 10 min",
            "deep work focus cycle",
            0.88,
            HitKind::Keyword,
        ));
    }
    for (secs, label) in [
        (300u64, "5 min"),
        (600, "10 min"),
        (900, "15 min"),
        (1800, "30 min"),
    ] {
        hits.push(Hit::new(
            format!("timer:start:{secs}:"),
            format!("Timer  {label}"),
            "or type /timer 5m tea",
            0.85,
            HitKind::Keyword,
        ));
    }
    hits
}

fn zoom_hits_for(active: bool, rest: &str) -> Vec<Hit> {
    if let Some(cmd) = crate::zoom::parse_zoom_rest(rest) {
        let (id, title, sub) = match cmd {
            crate::zoom::ZoomCmd::Screen { factor, live: false } => (
                format!("zoom:screen:{factor}"),
                format!("Zoom screen  ({factor:.2}×)"),
                "wheel zoom · L live · D draw · C copy · Esc exit".to_string(),
            ),
            crate::zoom::ZoomCmd::Screen { factor, live: true } => (
                format!("zoom:live:{factor}"),
                format!("Live zoom  ({factor:.2}×)"),
                "real-time refresh · D draw · Esc exit".to_string(),
            ),
            crate::zoom::ZoomCmd::Loupe { factor } => (
                format!("zoom:loupe:{factor}"),
                format!("Cursor loupe  ({factor:.0}×)"),
                "click-through lens + #RRGGBB picker · Ctrl+Alt+2".to_string(),
            ),
            crate::zoom::ZoomCmd::PickColor => (
                "zoom:pick".into(),
                "Copy color under cursor (#HEX)".into(),
                "samples pixel and copies to clipboard".into(),
            ),
            crate::zoom::ZoomCmd::Stop => (
                "zoom:stop".into(),
                "Stop zoom / loupe".into(),
                "close overlay and free memory".into(),
            ),
        };
        return vec![Hit::new(id, title, sub, 1.0, HitKind::Keyword)];
    }
    if !rest.trim().is_empty() {
        return vec![Hit::new(
            "zoom:err",
            "Usage: /zoom [2x | live | loupe [4] | pick | stop]",
            "Ctrl+Alt+1 zoom  ·  Ctrl+Alt+2 loupe",
            1.0,
            HitKind::Keyword,
        )];
    }
    let mut hits = Vec::new();
    if active {
        hits.push(Hit::new(
            "zoom:stop",
            "Stop zoom / loupe",
            "close active magnifier",
            1.0,
            HitKind::Keyword,
        ));
    }
    hits.push(Hit::new(
        "zoom:screen:2",
        "Zoom screen  (2×)",
        "Ctrl+Alt+1  ·  wheel zoom · D draw · L live · C copy",
        0.96,
        HitKind::Keyword,
    ));
    hits.push(Hit::new(
        "zoom:live:2",
        "Live zoom  (2×)",
        "real-time screen magnifier · Esc exit",
        0.94,
        HitKind::Keyword,
    ));
    hits.push(Hit::new(
        "zoom:loupe:4",
        "Cursor loupe + color picker  (4×)",
        "Ctrl+Alt+2  ·  click-through pixel lens · Esc exits",
        0.92,
        HitKind::Keyword,
    ));
    hits.push(Hit::new(
        "zoom:pick",
        "Copy color under cursor (#HEX)",
        "samples pixel to clipboard",
        0.90,
        HitKind::Keyword,
    ));
    hits
}

fn slash_command_hits(raw: &str) -> Vec<Hit> {
    let mut all = command_hits();
    let awake_on = crate::keepawake::is_on();
    all.push(Hit {
        id: "cmd:/awake".into(),
        title: if awake_on {
            "/awake  ● ON".to_string()
        } else {
            "/awake".to_string()
        },
        subtitle: if awake_on {
            "ON  ·  screen stays awake".into()
        } else {
            "Keep screen awake".into()
        },
        score: 1.0,
        kind: HitKind::Keyword,
        size: None,
        type_name: None,
        is_dir: false,
        modified: None,
    });
    for (cmd, sub, kind) in [
        ("/f", "Files & folder browser", HitKind::File),
        ("/k", "Launch apps, shortcuts & commands", HitKind::Keyword),
    ] {
        all.push(Hit {
            id: format!("cmd:{cmd}"),
            title: cmd.to_string(),
            subtitle: sub.into(),
            score: 1.0,
            kind,
            size: None,
            type_name: None,
            is_dir: false,
            modified: None,
        });
    }
    let filter = raw.trim().trim_start_matches('/').trim().to_ascii_lowercase();
    if filter.is_empty() {
        return all;
    }
    let fb = filter.as_bytes();
    let mut matched = Vec::new();
    for mut h in all {
        let name = h
            .id
            .strip_prefix("cmd:/")
            .unwrap_or(&h.title)
            .to_ascii_lowercase();
        let score = if name == filter {
            Some(1.0)
        } else if starts_ignore_ascii(&name, fb) {
            Some(0.95)
        } else if contains_ignore_ascii(&name, fb) {
            Some(0.85)
        } else if contains_ignore_ascii(&h.subtitle, fb) {
            Some(0.70)
        } else {
            None
        };
        if let Some(s) = score {
            h.score = s;
            matched.push(h);
        }
    }
    matched.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    matched
}

pub fn is_slash_menu(q: &str) -> bool {
    let t = q.trim_start();
    t.starts_with('/') && matches!(katana_core::route(&Query::parse(t), false), Route::Unified { .. })
}

fn command_hits() -> Vec<Hit> {
    [
        ("/todo", Some('t'), "Tasks", HitKind::Todo),
        ("/clip", Some('c'), "Clipboard history", HitKind::Clip),
        ("/shot", Some('s'), "Region, window, or page", HitKind::Shot),
        ("/rec", Some('r'), "Screen or region video", HitKind::Keyword),
        ("/win", Some('w'), "Pin on top & opacity", HitKind::Window),
        ("/timer", None, "Countdown timer & Pomodoro", HitKind::Keyword),
        ("/zoom", Some('z'), "Screen zoom, draw & loupe", HitKind::Keyword),
        ("/settings", None, "Shortcuts, todos, settings", HitKind::Keyword),
    ]
    .into_iter()
    .map(|(cmd, letter, subtitle, kind)| {
        let title = match letter {
            Some(l) => mark_shortcut(cmd, l),
            None => cmd.to_string(),
        };
        Hit {
            id: format!("cmd:{cmd}"),
            title,
            subtitle: subtitle.into(),
            score: 1.0,
            kind,
            size: None,
            type_name: None,
            is_dir: false,
            modified: None,
        }
    })
    .collect()
}

/// Second line under a palette row. Home commands already show their name,
/// so the kind (`todo`, `keyword`, …) is not repeated in front of the description.
pub fn row_detail(h: &Hit) -> String {
    let sub = h.subtitle.trim();
    if h.id.starts_with("cmd:")
        || h.id.starts_with("rec:")
        || h.id.starts_with("reco:")
        || h.id.starts_with("pomo:")
        || h.id.starts_with("timer:")
        || h.id.starts_with("zoom:")
        || h.kind == HitKind::Window
    {
        return sub.to_string();
    }
    let kind = format!("{:?}", h.kind).to_ascii_lowercase();
    if sub.is_empty() {
        return kind;
    }
    let title = h.title.to_ascii_lowercase();
    let sub_l = sub.to_ascii_lowercase();
    if title.contains(&kind) || sub_l.starts_with(&kind) {
        return sub.to_string();
    }
    format!("{kind}   {sub}")
}

pub fn is_home_query(q: &str) -> bool {
    q.trim().is_empty()
}

pub fn is_todo_blade(q: &str) -> bool {
    matches!(katana_core::slash_verb(q), Some("t" | "todo"))
}

pub fn is_clip_blade(q: &str) -> bool {
    matches!(katana_core::slash_verb(q), Some("c" | "clip"))
}

pub fn is_file_blade(q: &str) -> bool {
    matches!(katana_core::slash_verb(q), Some("f" | "file" | "files"))
}

pub fn is_win_blade(q: &str) -> bool {
    matches!(katana_core::slash_verb(q), Some("win" | "windows" | "w"))
}

pub fn is_timer_blade(q: &str) -> bool {
    matches!(
        katana_core::slash_verb(q),
        Some("timer" | "tm" | "countdown" | "pomo" | "pomodoro" | "p")
    )
}

pub fn is_pinned_window_hit(h: &Hit) -> bool {
    h.kind == HitKind::Window && h.subtitle.contains("● PINNED")
}

/// Extract opacity percent from a window row subtitle (e.g. `"● PINNED  ·  70%  ·  Code.exe"`).
pub fn window_opacity_from_subtitle(sub: &str) -> Option<u8> {
    for part in sub.split('·') {
        let t = part.trim();
        if let Some(num) = t.strip_suffix('%') {
            if let Ok(v) = num.trim().parse::<u8>() {
                return Some(v);
            }
        }
    }
    None
}

fn window_display_name(w: &crate::window_ops::WindowInfo) -> String {
    let t = w.title.trim();
    if !t.is_empty() {
        return t.to_string();
    }
    let p = w.process_name.trim();
    if !p.is_empty() {
        return p.to_string();
    }
    "(Untitled)".into()
}

pub fn pin_hits_for(
    info: Option<Result<crate::window_ops::WindowInfo, crate::window_ops::WinOpError>>,
) -> Vec<Hit> {
    match info {
        None => vec![Hit::new(
            "win:err",
            "No target window",
            "Focus a window before opening Katana",
            1.0,
            HitKind::Window,
        )],
        Some(Err(err)) => vec![Hit::new(
            "win:err",
            "Cannot pin window",
            err.user_message(),
            1.0,
            HitKind::Window,
        )],
        Some(Ok(w)) => {
            let name = window_display_name(&w);
            let (title, sub) = if w.is_topmost {
                (
                    format!("Unpin  ·  {name}"),
                    "● PINNED (always on top)  ·  ↵ unpin".to_string(),
                )
            } else {
                (
                    format!("Pin on top  ·  {name}"),
                    "↵ keep window always on top".to_string(),
                )
            };
            vec![Hit::new(
                format!("winpin:{}", w.hwnd),
                title,
                sub,
                1.0,
                HitKind::Window,
            )]
        }
    }
}

const OPACITY_PRESETS: &[u8] = &[100, 85, 70, 50, 30];

pub fn opacity_hits_for(
    info: Option<Result<crate::window_ops::WindowInfo, crate::window_ops::WinOpError>>,
    arg: &str,
) -> Vec<Hit> {
    let w = match info {
        None => {
            return vec![Hit::new(
                "win:err",
                "No target window",
                "Focus a window before opening Katana",
                1.0,
                HitKind::Window,
            )];
        }
        Some(Err(err)) => {
            return vec![Hit::new(
                "win:err",
                "Cannot change opacity",
                err.user_message(),
                1.0,
                HitKind::Window,
            )];
        }
        Some(Ok(w)) => w,
    };
    let name = window_display_name(&w);
    if !w.layered_supported {
        return vec![Hit::new(
            "win:err",
            format!("Opacity unsupported  ·  {name}"),
            crate::window_ops::WinOpError::LayeredUnsupported.user_message(),
            1.0,
            HitKind::Window,
        )];
    }
    match crate::window_ops::parse_opacity_arg(arg) {
        Some(crate::window_ops::OpacityArg::Presets) => OPACITY_PRESETS
            .iter()
            .map(|&p| {
                let mut title = if p == 100 {
                    "100% (Opaque)".to_string()
                } else {
                    format!("{p}%")
                };
                if w.opacity_pct == p {
                    title.push_str("  ● current");
                }
                Hit::new(
                    format!("winalpha:{}:{p}", w.hwnd),
                    title,
                    format!("{name}  ·  ↵ set opacity to {p}%"),
                    1.0,
                    HitKind::Window,
                )
            })
            .collect(),
        Some(crate::window_ops::OpacityArg::Percent(p)) => vec![Hit::new(
            format!("winalpha:{}:{p}", w.hwnd),
            format!("Set opacity {p}%  ·  {name}"),
            format!("currently {}%  ·  ↵ apply", w.opacity_pct),
            1.0,
            HitKind::Window,
        )],
        Some(crate::window_ops::OpacityArg::Delta(d)) => {
            let next = crate::window_ops::step_opacity_pct(w.opacity_pct, d);
            vec![Hit::new(
                format!("winalpha:{}:{next}", w.hwnd),
                format!("Set opacity {next}% ({d:+}%)  ·  {name}"),
                format!("currently {}%  ·  ↵ apply", w.opacity_pct),
                1.0,
                HitKind::Window,
            )]
        }
        Some(crate::window_ops::OpacityArg::Reset) => vec![Hit::new(
            format!("winalpha:{}:100", w.hwnd),
            format!("Reset opacity 100%  ·  {name}"),
            format!("currently {}%  ·  ↵ restore opaque", w.opacity_pct),
            1.0,
            HitKind::Window,
        )],
        None => vec![Hit::new(
            "win:err",
            "Usage: /alpha 20..100 | +10 | -10 | reset",
            "Examples: /alpha 70, /alpha -15, /alpha reset",
            1.0,
            HitKind::Window,
        )],
    }
}

fn window_row_hit(w: &crate::window_ops::WindowInfo, score: f32) -> Hit {
    let mut parts: Vec<String> = Vec::new();
    if w.is_topmost {
        parts.push("● PINNED".into());
    }
    if !w.layered_supported {
        parts.push("no-alpha".into());
    } else {
        parts.push(format!("{}%", w.opacity_pct));
    }
    if !w.process_name.trim().is_empty() {
        parts.push(w.process_name.trim().to_string());
    }
    if w.is_minimized {
        parts.push("minimized".into());
    }
    Hit::new(
        format!("win:{}", w.hwnd),
        window_display_name(w),
        parts.join("  ·  "),
        score,
        HitKind::Window,
    )
}

pub fn window_hits_from(
    windows: &[crate::window_ops::WindowInfo],
    query: &str,
    limit: usize,
) -> Vec<Hit> {
    let q = query.trim();
    if q.is_empty() {
        return windows
            .iter()
            .take(limit)
            .map(|w| window_row_hit(w, 1.0))
            .collect();
    }
    let pat = FuzzyEngine::prepare(q);
    let mut hits = Vec::new();
    with_fuzzy_engine(|eng| {
        for w in windows {
            let title_score = eng.score_prepared(&pat, &w.title);
            let proc_score = eng.score_prepared(&pat, &w.process_name);
            let best = match (title_score, proc_score) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b * 0.9),
                (None, None) => None,
            };
            if let Some(score) = best {
                hits.push(window_row_hit(w, score));
            }
        }
    });
    merge_hits(hits, limit)
}

/// File browser, clipboard history, todo list, window list, slash menu, and home
/// share wheel + scrollbar.
pub fn list_scroll_mode(q: &str) -> bool {
    is_home_query(q)
        || is_slash_menu(q)
        || is_file_blade(q)
        || is_clip_blade(q)
        || todo_list_mode(q)
        || is_win_blade(q)
        || is_timer_blade(q)
}

/// Visible page size for scrollable lists (matches overlay MAX_ROWS / FILE_PAGE).
pub fn list_page(_q: &str) -> usize {
    FILE_PAGE
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSort {
    Score,
    Name,
    Modified,
    Type,
    Size,
}

/// Column x hits in the file details header (must match overlay paint).
pub fn file_column_at(x: i32) -> FileSort {
    if x < 330 {
        FileSort::Name
    } else if x < 490 {
        FileSort::Modified
    } else if x < 640 {
        FileSort::Type
    } else {
        FileSort::Size
    }
}

pub fn sort_file_hits(hits: &mut [Hit], sort: FileSort, desc: bool) {
    let slice = if hits.first().is_some_and(|h| h.id == "dir:..") {
        &mut hits[1..]
    } else {
        hits
    };
    slice.sort_by(|a, b| {
        let ord = match sort {
            FileSort::Score => b
                .score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase())),
            FileSort::Name => a
                .title
                .to_ascii_lowercase()
                .cmp(&b.title.to_ascii_lowercase()),
            FileSort::Modified => a.modified.unwrap_or(0).cmp(&b.modified.unwrap_or(0)),
            FileSort::Type => a
                .type_name
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .cmp(&b.type_name.as_deref().unwrap_or("").to_ascii_lowercase()),
            FileSort::Size => a.size.unwrap_or(0).cmp(&b.size.unwrap_or(0)),
        };
        if desc {
            ord.reverse()
        } else {
            ord
        }
    });
}

pub const FILE_PAGE: usize = 8;
pub const FILE_SEARCH_LIMIT: usize = 64;

pub fn clamp_caret(len: usize, caret: usize) -> usize {
    caret.min(len)
}

pub fn insert_str_at(s: &str, caret: usize, extra: &str) -> (String, usize) {
    let n = s.chars().count();
    let caret = caret.min(n);
    let mut out = String::with_capacity(s.len() + extra.len());
    for (i, c) in s.chars().enumerate() {
        if i == caret {
            out.push_str(extra);
        }
        out.push(c);
    }
    if caret == n {
        out.push_str(extra);
    }
    (out, caret + extra.chars().count())
}

pub fn insert_at(s: &str, caret: usize, ch: char) -> (String, usize) {
    let n = s.chars().count();
    let caret = caret.min(n);
    let mut out = String::with_capacity(s.len() + ch.len_utf8());
    for (i, c) in s.chars().enumerate() {
        if i == caret {
            out.push(ch);
        }
        out.push(c);
    }
    if caret == n {
        out.push(ch);
    }
    (out, caret + 1)
}

pub fn backspace_at(s: &str, caret: usize) -> (String, usize) {
    if caret == 0 {
        return (s.to_string(), 0);
    }
    let mut out = String::with_capacity(s.len());
    for (i, c) in s.chars().enumerate() {
        if i + 1 != caret {
            out.push(c);
        }
    }
    (out, caret - 1)
}

pub fn delete_at(s: &str, caret: usize) -> (String, usize) {
    let n = s.chars().count();
    let caret = caret.min(n);
    let mut out = String::with_capacity(s.len());
    for (i, c) in s.chars().enumerate() {
        if i != caret {
            out.push(c);
        }
    }
    let n = out.chars().count();
    (out, caret.min(n))
}

pub fn move_caret(len: usize, caret: usize, delta: i32) -> usize {
    let caret = caret.min(len);
    if delta < 0 {
        caret.saturating_sub((-delta) as usize)
    } else {
        (caret + delta as usize).min(len)
    }
}

/// Keep `selected` inside the visible page of `vis` rows.
pub fn file_scroll_keep_visible(len: usize, vis: usize, selected: usize, scroll: usize) -> usize {
    if len <= vis {
        return 0;
    }
    let vis = vis.max(1);
    let max_scroll = len - vis;
    let sel = selected.min(len.saturating_sub(1));
    let mut s = scroll.min(max_scroll);
    if sel < s {
        s = sel;
    } else if sel >= s + vis {
        s = sel + 1 - vis;
    }
    s.min(max_scroll)
}

/// Thumb offset and height inside a track of `track_h` pixels. `None` if everything fits.
pub fn scrollbar_thumb(len: usize, vis: usize, scroll: usize, track_h: i32) -> Option<(i32, i32)> {
    if len <= vis || track_h < 12 {
        return None;
    }
    let thumb_h = ((track_h as usize * vis) / len).clamp(12, track_h as usize);
    let max_scroll = len - vis;
    let travel = (track_h as usize).saturating_sub(thumb_h);
    let y = if max_scroll == 0 {
        0
    } else {
        travel * scroll.min(max_scroll) / max_scroll
    };
    Some((y as i32, thumb_h as i32))
}

/// Horizontal shift so the caret stays inside a prompt of `avail` pixels.
pub fn prompt_scroll_px(caret_px: i32, avail: i32) -> i32 {
    let avail = avail.max(8);
    (caret_px + 6 - avail).max(0)
}

pub fn scroll_from_track_click(len: usize, vis: usize, track_h: i32, click_y: i32) -> usize {
    if len <= vis || track_h <= 0 {
        return 0;
    }
    let max_scroll = len - vis;
    let y = click_y.clamp(0, track_h) as usize;
    max_scroll * y / track_h as usize
}

pub fn clip_hit_is_image(h: &Hit) -> bool {
    h.kind == HitKind::Clip
        && h.id != "clip:clear"
        && (h.subtitle.eq_ignore_ascii_case("image")
            || h.subtitle.to_ascii_lowercase().contains("image"))
}

pub fn is_blade_query(q: &str) -> bool {
    q.trim_start().starts_with('/')
}

/// Parse inline folder browse query `/f C:\dir\sub\[filter]` into `(dir, filter)`.
pub fn parse_browse_query(raw: &str) -> Option<(std::path::PathBuf, &str)> {
    if !is_file_blade(raw) {
        return None;
    }
    let trimmed = raw.trim_start();
    let (_, rest) = trimmed.split_once(char::is_whitespace)?;
    parse_browse_rest(rest)
}

fn parse_browse_rest(rest: &str) -> Option<(std::path::PathBuf, &str)> {
    let s = rest.trim_start();
    let b = s.as_bytes();
    let is_drive = b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/');
    let is_unc = b.len() >= 5 && b[0] == b'\\' && b[1] == b'\\';
    if !is_drive && !is_unc {
        return None;
    }
    let sep = s.rfind(['\\', '/'])?;
    if is_unc {
        // Require at least `\\server\share\` so we don't stall on `\\server\`.
        let seps = s[..=sep].bytes().filter(|&c| c == b'\\' || c == b'/').count();
        if seps < 4 {
            return None;
        }
    }
    let dir_part = &s[..=sep];
    let filter = &s[sep + 1..];
    Some((std::path::PathBuf::from(dir_part), filter))
}

/// Format a directory path as a `/f <dir>\` browse prompt.
pub fn browse_query_for_dir(dir: &std::path::Path) -> String {
    let s = dir.to_string_lossy();
    let normalized = s.replace('/', "\\");
    if normalized.ends_with('\\') {
        format!("/f {normalized}")
    } else {
        format!("/f {normalized}\\")
    }
}

/// Step up one directory from `dir` while browsing, or back to `/f` from a drive root.
pub fn browse_parent_query(dir: &std::path::Path) -> String {
    let s = dir.to_string_lossy().replace('/', "\\");
    let trimmed = s.trim_end_matches('\\');
    // Drive root like "C:" has no parent dir.
    if trimmed.len() <= 2 && trimmed.ends_with(':') {
        return "/f".to_string();
    }
    match std::path::Path::new(trimmed).parent() {
        Some(p) if !p.as_os_str().is_empty() => browse_query_for_dir(p),
        _ => "/f".to_string(),
    }
}

fn read_dir_hits(dir: &std::path::Path) -> Vec<Hit> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let parent_disp = compact_dir_display(dir);
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        let path = ent.path();
        let meta = ent.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = meta.as_ref().and_then(|m| if is_dir { None } else { Some(m.len()) });
        let modified = meta.as_ref().and_then(katana_index::mtime_unix);
        let mut h = Hit::new(
            format!("file:{}", path.display()),
            name.clone(),
            parent_disp.clone(),
            if is_dir { 1.0 } else { 0.9 },
            HitKind::File,
        );
        h.is_dir = is_dir;
        h.size = size;
        h.modified = modified;
        h.type_name = Some(katana_index::type_name_of(&name, is_dir));
        if is_dir {
            dirs.push(h);
        } else {
            files.push(h);
        }
    }
    let cmp_name = |a: &Hit, b: &Hit| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase());
    dirs.sort_by(cmp_name);
    files.sort_by(cmp_name);
    dirs.extend(files);
    dirs
}

fn parent_dir_row(dir: &std::path::Path) -> Hit {
    let up = browse_parent_query(dir);
    let sub = up.strip_prefix("/f ").unwrap_or("/f").to_string();
    let mut h = Hit::new("dir:..", "..", sub, 1.1, HitKind::File);
    h.is_dir = true;
    h.type_name = Some("Parent folder".into());
    h
}

fn filter_browse_hits(dir: &std::path::Path, entries: &[Hit], filter: &str, limit: usize) -> Vec<Hit> {
    let q = filter.trim();
    if q.is_empty() {
        let mut out = Vec::with_capacity(entries.len().min(limit) + 1);
        out.push(parent_dir_row(dir));
        out.extend(entries.iter().take(limit.saturating_sub(1)).cloned());
        return out;
    }
    let ql = q.to_ascii_lowercase();
    let ql_b = ql.as_bytes();
    let pat = FuzzyEngine::prepare(q);
    let mut matched = Vec::new();
    with_fuzzy_engine(|eng| {
        for h in entries {
            let base = if h.title.eq_ignore_ascii_case(&ql) {
                Some(1.0)
            } else if starts_ignore_ascii(&h.title, ql_b) {
                Some(0.92)
            } else if has_word_boundary_match(&h.title, ql_b) {
                Some(0.84)
            } else if contains_ignore_ascii(&h.title, ql_b) {
                Some(0.76)
            } else {
                eng.score_prepared(&pat, &h.title)
                    .map(|s| (0.35 + 0.35 * s).clamp(0.35, 0.70))
            };
            if let Some(score) = base {
                let mut cloned = h.clone();
                cloned.score = if h.is_dir { (score + 0.02).min(1.0) } else { score };
                matched.push(cloned);
            }
        }
    });
    merge_hits(matched, limit)
}

/// One Esc step: clears browse filter, steps up one folder, returns to blade root, home, or `None` to hide.
pub fn parent_query(raw: &str) -> Option<String> {
    let q = raw.trim();
    if q.is_empty() {
        return None;
    }
    if let Some((dir, filter)) = parse_browse_query(raw) {
        if !filter.trim().is_empty() {
            return Some(browse_query_for_dir(&dir));
        }
        return Some(browse_parent_query(&dir));
    }
    if let Some(verb) = katana_core::slash_verb(q) {
        let rest = q
            .split_once(char::is_whitespace)
            .map(|(_, r)| r.trim())
            .unwrap_or("");
        if rest.is_empty() {
            return Some(String::new());
        }
        return Some(format!("/{verb}"));
    }
    None
}

pub fn todo_list_mode(q: &str) -> bool {
    if !is_todo_blade(q) {
        return false;
    }
    let rest = q.trim().split_once(char::is_whitespace).map(|(_, r)| r.trim()).unwrap_or("");
    rest.is_empty()
        || rest.starts_with('/')
        || matches!(rest, "showall" | "all" | "show-all")
}

/// Blade footer, or `None` on home (no leftover tool hints).
pub fn blade_footer(q: &str, composing: bool) -> Option<&'static str> {
    if is_home_query(q) {
        return None;
    }
    if is_slash_menu(q) {
        return Some("↵ open command    ↑↓ select    esc back");
    }
    if is_todo_blade(q) {
        return Some(if composing {
            "↵ save    esc cancel"
        } else {
            "+ add    ↵ edit    % progress    / 0..100    alt+v done    esc back"
        });
    }
    if is_clip_blade(q) {
        return Some("↵ paste    del remove    esc back");
    }
    match katana_core::slash_verb(q) {
        Some("shot" | "ss" | "s" | "sr" | "sw" | "sf") => {
            Some("↵ capture    /sr region    /sw window    /sf browser    esc back")
        }
        Some("rec" | "record") => Some("↵ record or stop    esc back"),
        Some("f" | "file" | "files") => {
            if parse_browse_query(q).is_some() {
                Some("↵ open/browse    shift+↵ explorer    ctrl+c copy path    esc up")
            } else {
                Some("↵ open/browse    shift+↵ explorer    ctrl+c copy path    click headers    esc back")
            }
        }
        Some(
            "apps" | "app" | "a" | "cmd" | "go" | "launch" | "bm" | "b" | "bookmark" | "bookmarks"
                | "shortcuts" | "sc" | "k" | "kw" | "keywords",
        ) => Some("↵ open / run    shift+↵ explorer    esc back"),
        Some("awake" | "keepawake" | "ka") => Some("↵ toggle keep-awake    esc back"),
        Some("win" | "windows" | "w") => {
            Some("↵ focus    alt+t pin    alt+←/→ opacity    alt+0 reset    esc back")
        }
        Some("pin" | "top" | "aot") => Some("↵ toggle always on top    esc back"),
        Some("alpha" | "opacity" | "op") => {
            Some("↵ apply opacity    /alpha 20..100 | ±N | reset    esc back")
        }
        Some("pomo" | "pomodoro" | "p") => {
            Some("↵ start/action    /pomo 50/10    win+alt+p toggle    esc back")
        }
        Some("timer" | "tm" | "countdown") => {
            Some("↵ start/action    /timer 5m tea | 25/5    win+alt+p pomo    esc back")
        }
        Some("zoom" | "z" | "mag" | "loupe") => {
            Some("↵ launch    ctrl+alt+1 zoom    ctrl+alt+2 loupe    esc back")
        }
        Some(_) => Some("esc back"),
        None => Some("↵ open/browse    shift+↵ explorer    esc hide    ↑↓ select"),
    }
}

fn todo_hit(t: katana_todo::Task) -> Hit {
    Hit::new(
        format!("todo:{}", t.id),
        t.title,
        format!(
            "#{} · {} · {}",
            t.id,
            katana_todo::format_progress(t.progress),
            t.status.replace('_', " ")
        ),
        1.0,
        HitKind::Todo,
    )
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn compact_dir_display(dir: &std::path::Path) -> String {
    let raw = dir.to_string_lossy();
    let s = raw.trim_end_matches(['\\', '/']);
    if let Ok(home) = std::env::var("USERPROFILE") {
        let h = home.trim_end_matches(['\\', '/']);
        if !h.is_empty() && s.len() >= h.len() && s[..h.len()].eq_ignore_ascii_case(h) {
            let tail = &s[h.len()..];
            if tail.is_empty() {
                return "~".to_string();
            }
            if tail.starts_with('\\') || tail.starts_with('/') {
                return format!("~{}", tail.replace('/', "\\"));
            }
        }
    }
    if s.is_empty() {
        raw.into_owned()
    } else {
        s.replace('/', "\\")
    }
}

/// Compact parent directory path (`%USERPROFILE%\Documents\Work` → `~\Documents\Work`).
pub fn compact_parent_path(path: &str) -> String {
    match std::path::Path::new(path).parent() {
        Some(p) if !p.as_os_str().is_empty() => compact_dir_display(p),
        _ => path.to_string(),
    }
}

fn has_word_boundary_match(name: &str, needle_lower: &[u8]) -> bool {
    let h = name.as_bytes();
    let nlen = needle_lower.len();
    if nlen == 0 || nlen > h.len() {
        return false;
    }
    let end = h.len() - nlen + 1;
    for i in 0..end {
        let boundary = if i == 0 {
            true
        } else {
            let prev = h[i - 1];
            let cur = h[i];
            matches!(prev, b'_' | b'-' | b' ' | b'.' | b'\\' | b'/')
                || (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
        };
        if boundary
            && h[i..i + nlen]
                .iter()
                .zip(needle_lower)
                .all(|(hb, nb)| hb.to_ascii_lowercase() == *nb)
        {
            return true;
        }
    }
    false
}

/// True when a file/dir looks like a compiler/bundler build artifact.
pub fn is_build_artifact(name: &str, path: &str, is_dir: bool) -> bool {
    if !is_dir {
        if let Some((_, ext)) = name.rsplit_once('.') {
            if ext.eq_ignore_ascii_case("d")
                || ext.eq_ignore_ascii_case("rlib")
                || ext.eq_ignore_ascii_case("rmeta")
                || ext.eq_ignore_ascii_case("pdb")
                || ext.eq_ignore_ascii_case("obj")
                || ext.eq_ignore_ascii_case("ilk")
                || ext.eq_ignore_ascii_case("exp")
                || ext.eq_ignore_ascii_case("o")
                || ext.eq_ignore_ascii_case("pyc")
                || ext.eq_ignore_ascii_case("class")
            {
                return true;
            }
        }
    }
    let stem = if is_dir {
        name
    } else {
        name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name)
    };
    if let Some((_, tail)) = stem.rsplit_once('-') {
        if tail.len() >= 12
            && tail.bytes().all(|b| b.is_ascii_alphanumeric())
            && tail.bytes().any(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    if let Some((parent, _)) = path.rsplit_once(['\\', '/']) {
        for seg in parent.split(['\\', '/']) {
            if seg.eq_ignore_ascii_case("target")
                || seg.eq_ignore_ascii_case("deps")
                || seg.eq_ignore_ascii_case("incremental")
                || seg.eq_ignore_ascii_case(".fingerprint")
                || seg.eq_ignore_ascii_case("obj")
                || seg.eq_ignore_ascii_case("node_modules")
            {
                return true;
            }
        }
    }
    false
}

/// Calibrated file score: exact name/stem > prefix > word-boundary > mid-word, with depth & recency.
pub fn refine_file_score(
    query: &str,
    name: &str,
    path: &str,
    is_dir: bool,
    modified: Option<u64>,
    now_unix: u64,
) -> f32 {
    let q = query.trim();
    if q.is_empty() {
        return 0.5;
    }
    let ql = q.to_ascii_lowercase();
    let ql_b = ql.as_bytes();
    let stem = if is_dir {
        name
    } else {
        name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name)
    };
    let depth = path.bytes().filter(|&b| b == b'\\' || b == b'/').count();
    let depth_pen = ((depth.saturating_sub(3)) as f32 * 0.008).min(0.08);
    let extra = name.len().saturating_sub(q.len());
    let len_pen = (extra as f32 * 0.001).min(0.04);

    let base = if name.eq_ignore_ascii_case(&ql) || stem.eq_ignore_ascii_case(&ql) {
        if is_dir { 0.96 } else { 0.95 }
    } else if starts_ignore_ascii(name, ql_b) {
        (0.85 - depth_pen - len_pen).max(0.70)
    } else if has_word_boundary_match(name, ql_b) {
        (0.76 - depth_pen - len_pen).max(0.60)
    } else if contains_ignore_ascii(name, ql_b) {
        (0.66 - depth_pen - len_pen).max(0.50)
    } else {
        // Wildcard / regex / stem match from NameIndex
        (0.72 - depth_pen).max(0.55)
    };

    let recency = match modified {
        Some(m) if now_unix >= m => {
            let age = now_unix - m;
            if age <= 7 * 86_400 {
                0.03
            } else if age <= 30 * 86_400 {
                0.015
            } else {
                0.0
            }
        }
        _ => 0.0,
    };
    let penalty = if is_build_artifact(name, path, is_dir) {
        0.25
    } else {
        0.0
    };
    (base + recency - penalty).clamp(0.05, 0.99)
}

fn file_hit_with_score(f: katana_index::FileHit, score: f32) -> Hit {
    let mut h = Hit::new(
        format!("file:{}", f.path),
        f.name,
        compact_parent_path(&f.path),
        score,
        HitKind::File,
    );
    h.size = f.size;
    h.type_name = Some(f.type_name);
    h.is_dir = f.is_dir;
    h.modified = f.modified;
    h
}

fn normalize_path_key(path: &str) -> String {
    let p = path.trim();
    let p = p.strip_prefix(r"\\?\").unwrap_or(p);
    let p = p.strip_prefix(r"\??\").unwrap_or(p);
    p.replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Same path can arrive as a program and as a file. Keep one.
/// `prefer_file` keeps the file row so `/f` can show date and size.
fn dedupe_by_path(hits: Vec<Hit>, prefer_file: bool) -> Vec<Hit> {
    let mut order = Vec::new();
    let mut map: std::collections::HashMap<String, Hit> = std::collections::HashMap::new();
    for h in hits {
        let key = launch_path(&h)
            .map(|p| normalize_path_key(&p))
            .unwrap_or_else(|| h.id.clone());
        match map.get(&key) {
            None => {
                order.push(key.clone());
                map.insert(key, h);
            }
            Some(prev) => {
                let replace = if h.kind == prev.kind {
                    h.score > prev.score
                } else if prefer_file {
                    h.kind == HitKind::File
                } else {
                    h.kind == HitKind::App
                };
                if replace {
                    map.insert(key, h);
                }
            }
        }
    }
    order.into_iter().filter_map(|k| map.remove(&k)).collect()
}

fn app_identity_stem(h: &Hit) -> Option<String> {
    let p = launch_path(h)?;
    let path = std::path::Path::new(&p);
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("exe") && !ext.eq_ignore_ascii_case("lnk") {
        return None;
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
}

/// In Unified search, collapse duplicate `.lnk` + `.exe` app/file hits for the same program.
fn dedupe_unified_hits(hits: Vec<Hit>) -> Vec<Hit> {
    let mut app_names: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut app_stems: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out: Vec<Hit> = Vec::with_capacity(hits.len());

    // First pass: keep best App per normalized display name (preferring .lnk / higher score).
    for h in &hits {
        if h.kind != HitKind::App {
            continue;
        }
        let name_key = h.title.trim().to_ascii_lowercase();
        if let Some(stem) = app_identity_stem(h) {
            app_stems.insert(stem);
        }
        app_stems.insert(name_key.clone());
        if let Some(&idx) = app_names.get(&name_key) {
            let prev = &out[idx];
            let cur_lnk = launch_path(h)
                .map(|p| p.to_ascii_lowercase().ends_with(".lnk"))
                .unwrap_or(false);
            let prev_lnk = launch_path(prev)
                .map(|p| p.to_ascii_lowercase().ends_with(".lnk"))
                .unwrap_or(false);
            if (cur_lnk && !prev_lnk && h.score + 0.05 >= prev.score)
                || (cur_lnk == prev_lnk && h.score > prev.score)
            {
                out[idx] = h.clone();
            }
        } else {
            app_names.insert(name_key, out.len());
            out.push(h.clone());
        }
    }

    // Second pass: add non-App hits, dropping File .exe/.lnk duplicates already covered by an App.
    for h in hits {
        if h.kind == HitKind::App {
            continue;
        }
        if h.kind == HitKind::File && !h.is_dir {
            if let Some(stem) = app_identity_stem(&h) {
                if app_stems.contains(&stem) {
                    continue;
                }
            }
        }
        out.push(h);
    }
    out
}

fn app_hit(a: &AppEntry) -> Hit {
    Hit::new(
        format!("app:{}", a.path.display()),
        a.name.clone(),
        "Application",
        1.0,
        HitKind::App,
    )
}

pub fn is_clip_clear_cmd(q: &str) -> bool {
    matches!(
        q.trim().to_ascii_lowercase().as_str(),
        "clear" | "clearall" | "wipe" | "empty"
    )
}

fn clear_clips_hit() -> Hit {
    Hit::new(
        "clip:clear",
        "Clear all clipboard history",
        "removes every saved clip",
        1.0,
        HitKind::Clip,
    )
}

/// Date modified for the file table. Local time on Windows, UTC elsewhere.
pub fn format_modified(unix_secs: u64) -> String {
    #[cfg(windows)]
    {
        if let Some(s) = format_modified_local(unix_secs) {
            return s;
        }
    }
    katana_index::format_mtime(unix_secs)
}

#[cfg(windows)]
fn format_modified_local(unix_secs: u64) -> Option<String> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = (unix_secs as u64)
        .checked_add(11_644_473_600)?
        .checked_mul(10_000_000)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    ))
}

pub fn launch_path(h: &Hit) -> Option<String> {
    for prefix in ["file:", "app:"] {
        if let Some(p) = h.id.strip_prefix(prefix) {
            if !p.is_empty() {
                return Some(p.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use katana_index::NameIndex;

    fn eng() -> Engine {
        let mut files = NameIndex::new();
        files.insert("invoice.pdf", r"C:\docs\invoice.pdf");
        Engine::new(Vec::new(), files)
    }

    #[test]
    fn router_verbs_g_todo_clip_shot_f_shell() {
        let e = eng();
        assert!(matches!(e.route_str("g rust"), Route::Keyword { name, .. } if name == "g"));
        assert!(matches!(e.route_str("/todo add x"), Route::Todo { .. }));
        assert!(matches!(e.route_str("/t a x"), Route::Todo { .. }));
        assert!(matches!(e.route_str("/clip foo"), Route::Clip { .. }));
        assert!(matches!(e.route_str("/shot last"), Route::Shot { .. }));
        assert!(matches!(e.route_str("/ss"), Route::Shot { .. }));
        assert!(matches!(e.route_str("/sr"), Route::Shot { mode: katana_core::ShotMode::Region }));
        assert!(matches!(e.route_str("/sw"), Route::Shot { mode: katana_core::ShotMode::Window }));
        assert!(matches!(e.route_str("/sf"), Route::Shot { mode: katana_core::ShotMode::Browser }));
        assert!(matches!(e.route_str("/f invoice.pdf"), Route::Files { .. }));
        assert!(matches!(e.route_str("/apps"), Route::Launch { .. }));
        assert!(matches!(e.route_str("/cmd dir"), Route::Launch { .. }));
        assert!(matches!(e.route_str("/k foo"), Route::Launch { .. }));
        assert!(matches!(e.route_str("todo add x"), Route::Unified { .. }));
        assert!(matches!(e.route_str("> cargo test"), Route::Shell { elevate: false, .. }));
        assert!(matches!(e.route_str(">! diskpart"), Route::Shell { elevate: true, .. }));
        assert!(matches!(e.route_str("=2^9"), Route::Calc { .. }));
    }

    #[test]
    fn file_empty_query_lists_user_folders() {
        let e = eng();
        let (r, hits) = e.search("/f", None, None, 16);
        assert!(matches!(r, Route::Files { .. }));
        if std::env::var("USERPROFILE").is_ok() {
            let names: Vec<_> = hits.iter().map(|h| h.title.as_str()).collect();
            assert!(
                names.iter().any(|n| ["Documents", "Downloads", "Desktop", "Home"].contains(n)),
                "{names:?}"
            );
            assert!(hits.iter().all(|h| h.is_dir));
            assert!(
                hits.iter().any(|h| h.modified.is_some()),
                "folder rows need a modified time"
            );
        }
        let (_, dl) = e.search("/f download", None, None, 16);
        assert!(
            dl.iter().any(|h| h.title.eq_ignore_ascii_case("Downloads") && h.is_dir)
                || dl.is_empty() && well_known_missing("Downloads"),
            "{:?}",
            dl.iter().map(|h| &h.title).collect::<Vec<_>>()
        );
    }

    fn well_known_missing(name: &str) -> bool {
        crate::launcher::well_known_user_folders()
            .iter()
            .all(|(n, _)| n != name)
    }

    #[test]
    fn file_route_uses_index() {
        let mut e = eng();
        let (r, hits) = e.search("/f invoice", None, None, 8);
        assert!(matches!(r, Route::Files { .. }));
        assert!(
            hits.iter().any(|h| h.title == "invoice.pdf"),
            "{hits:?}"
        );
        let inv = hits.iter().find(|h| h.title == "invoice.pdf").unwrap();
        assert_eq!(launch_path(inv).as_deref(), Some(r"C:\docs\invoice.pdf"));
        assert_ne!(inv.subtitle, r"C:\docs\invoice.pdf");
        e.files
            .insert_meta("dated.pdf", r"C:\docs\dated.pdf", Some(12), false, Some(1_700_000_000));
        let (_, dated) = e.search("/f dated.pdf", None, None, 8);
        let dated = dated.iter().find(|h| h.title == "dated.pdf").unwrap();
        assert_eq!(dated.modified, Some(1_700_000_000));
        e.files.insert_full("report.pdf", r"C:\a\report.pdf", Some(4096), false);
        let (_, wild) = e.search("/f *.pdf", None, None, 8);
        assert!(
            wild.iter().any(|h| h.title.ends_with(".pdf") && h.type_name.as_deref() == Some("PDF File")),
            "{wild:?}"
        );
    }

    #[test]
    fn calc_hit_uses_shipped_eval() {
        let e = eng();
        let (_, hits) = e.search("=2^9", None, None, 1);
        assert_eq!(hits[0].title, "512");
    }

    #[test]
    fn empty_query_shows_command_palette() {
        let e = eng();
        let (r, hits) = e.search("", None, None, 16);
        assert!(matches!(r, Route::Recents));
        assert!(hits.iter().any(|h| h.title == "/[t]odo"), "{:?}", hits.iter().map(|h| &h.title).collect::<Vec<_>>());
        let todo = hits.iter().find(|h| h.id == "cmd:/todo").unwrap();
        assert_eq!(row_detail(todo), "Tasks");
        let clip = hits.iter().find(|h| h.id == "cmd:/clip").unwrap();
        assert_eq!(row_detail(clip), "Clipboard history");
        let shot = hits.iter().find(|h| h.id == "cmd:/shot").unwrap();
        assert_eq!(row_detail(shot), "Region, window, or page");
        assert_eq!(hits.len(), 8, "home stays compact at 8 rows: {hits:?}");
        assert!(hits.iter().any(|h| h.id == "cmd:/timer"));
        assert!(hits.iter().any(|h| h.id == "cmd:/zoom"));
        let settings = hits.iter().find(|h| h.id == "cmd:/settings").unwrap();
        assert_eq!(row_detail(settings), "Shortcuts, todos, settings");
        let kw = Hit::new("kw:g", "g", "rust crates", 1.0, HitKind::Keyword);
        assert_eq!(row_detail(&kw), "keyword   rust crates");
        assert!(hits.iter().any(|h| h.title == "/[s]hot"));
        assert!(hits.iter().any(|h| h.title == "/[w]in" && h.id == "cmd:/win"));
        assert!(
            !hits.iter().any(|h| h.id == "cmd:/k" || h.id == "cmd:/f"),
            "home hides /k and /f; type them"
        );
        assert!(!hits.iter().any(|h| h.id == "cmd:/apps" || h.id == "cmd:/cmd"));
        assert!(!hits.iter().any(|h| h.id == "cmd:/bm" || h.id == "cmd:/keywords"));
        assert!(hits.iter().any(|h| h.id == "cmd:/todo"));
        assert!(
            !hits.iter().any(|h| h.id == "cmd:g" || h.title == "g"),
            "g is a keyword, not a home-page row"
        );
        assert!(blade_footer("", false).is_none());
        assert!(blade_footer("/f", false).unwrap().contains("copy path"));
        assert!(blade_footer("/todo", false).unwrap().contains("alt+v"));
        assert!(blade_footer("/clip", false).unwrap().contains("paste"));
        assert!(blade_footer("/win", false).unwrap().contains("alt+t"));
        assert!(blade_footer("/pin", false).unwrap().contains("always on top"));
        assert!(blade_footer("/alpha", false).unwrap().contains("opacity"));
        assert_eq!(parent_query(""), None);
        assert_eq!(parent_query("/clip").as_deref(), Some(""));
        assert_eq!(parent_query("/clip secret").as_deref(), Some("/clip"));
        assert_eq!(parent_query("/win chrome").as_deref(), Some("/win"));
        assert_eq!(parent_query("/win").as_deref(), Some(""));
        assert_eq!(parent_query("/alpha 70").as_deref(), Some("/alpha"));
        assert_eq!(parent_query("/alpha").as_deref(), Some(""));
        assert_eq!(parent_query("/pin").as_deref(), Some(""));
        assert_eq!(parent_query("/todo showall").as_deref(), Some("/todo"));
        assert_eq!(parent_query("/f invoice.pdf").as_deref(), Some("/f"));
        assert_eq!(parent_query("/sw").as_deref(), Some(""));
        assert_eq!(parent_query("notepad"), None);
        assert!(is_blade_query("/clip") && !is_blade_query("clip"));
        assert_eq!(file_column_at(40), FileSort::Name);
        assert_eq!(file_column_at(340), FileSort::Modified);
        assert_eq!(file_column_at(500), FileSort::Type);
        assert_eq!(file_column_at(650), FileSort::Size);
        let mut hits = vec![
            {
                let mut h = Hit::new("file:a", "zeta.pdf", "", 0.2, HitKind::File);
                h.size = Some(100);
                h.type_name = Some("PDF File".into());
                h.modified = Some(50);
                h
            },
            {
                let mut h = Hit::new("file:b", "alpha.txt", "", 0.9, HitKind::File);
                h.size = Some(9);
                h.type_name = Some("Text Document".into());
                h.modified = Some(80);
                h
            },
        ];
        sort_file_hits(&mut hits, FileSort::Name, false);
        assert_eq!(hits[0].title, "alpha.txt");
        sort_file_hits(&mut hits, FileSort::Size, true);
        assert_eq!(hits[0].title, "zeta.pdf");
        sort_file_hits(&mut hits, FileSort::Modified, true);
        assert_eq!(hits[0].title, "alpha.txt");
        let (s, c) = insert_at("/f ", 3, 'a');
        assert_eq!((s.as_str(), c), ("/f a", 4));
        let (s, c) = insert_at("/f hello", 4, 'X');
        assert_eq!((s.as_str(), c), ("/f hXello", 5));
        let (s, c) = backspace_at("/f ab", 4);
        assert_eq!((s.as_str(), c), ("/f b", 3));
        let (s, c) = delete_at("/f ab", 3);
        assert_eq!((s.as_str(), c), ("/f b", 3));
        assert_eq!(move_caret(5, 5, -1), 4);
        assert_eq!(move_caret(5, 0, -1), 0);
        assert_eq!(move_caret(5, 2, 9), 5);
        assert_eq!(file_scroll_keep_visible(20, 8, 0, 0), 0);
        assert_eq!(file_scroll_keep_visible(20, 8, 10, 0), 3);
        assert_eq!(file_scroll_keep_visible(20, 8, 2, 5), 2);
        assert_eq!(file_scroll_keep_visible(5, 8, 4, 3), 0);
        let (y, h) = scrollbar_thumb(20, 8, 0, 100).unwrap();
        assert_eq!(y, 0);
        assert!(h >= 12 && h < 100);
        assert_eq!(scroll_from_track_click(20, 8, 100, 0), 0);
        assert_eq!(scroll_from_track_click(20, 8, 100, 100), 12);
        assert_eq!(prompt_scroll_px(40, 200), 0);
        assert_eq!(prompt_scroll_px(250, 200), 56);
        let mut s = "/f ".to_string();
        let mut c = 3usize;
        for ch in ['a', 'b', 'c'] {
            let n = insert_at(&s, c, ch);
            s = n.0;
            c = n.1;
        }
        assert_eq!(s, "/f abc");
        assert_eq!(c, 6);
    }

    #[test]
    fn mark_shortcut_brackets_the_letter() {
        assert_eq!(mark_shortcut("/todo", 't'), "/[t]odo");
        assert_eq!(mark_shortcut("/keywords", 'k'), "/[k]eywords");
        assert_eq!(mark_shortcut("/clip", 'c'), "/[c]lip");
        assert_eq!(mark_shortcut("/f", 'f'), "/[f]");
        assert!(clip_hit_is_image(&Hit::new("clip:1", "Image  8×8", "image", 1.0, HitKind::Clip)));
        assert!(!clip_hit_is_image(&Hit::new(
            "clip:clear",
            "Clear all clipboard history",
            "removes every saved clip",
            1.0,
            HitKind::Clip
        )));
    }

    #[test]
    fn short_aliases_route() {
        let e = eng();
        assert!(matches!(e.route_str("/c"), Route::Clip { .. }));
        assert!(matches!(e.route_str("/s"), Route::Shot { .. }));
        assert!(matches!(e.route_str("/b"), Route::Launch { .. }));
        assert!(matches!(e.route_str("/k"), Route::Launch { .. }));
        assert!(matches!(e.route_str("/a"), Route::Launch { .. }));
        assert!(matches!(e.route_str("/cmd"), Route::Launch { .. }));
        assert!(is_todo_blade("/t showall") && todo_list_mode("/todo showall"));
        assert!(todo_list_mode("/todo /0..10") && todo_list_mode("/todo /"));
        assert!(!todo_list_mode("/todo add milk"));
        assert!(list_scroll_mode("/f ") && list_scroll_mode("/clip") && list_scroll_mode("/todo"));
        assert!(list_scroll_mode("/win") && list_scroll_mode("/w code"));
        assert!(list_scroll_mode("/todo showall") && !list_scroll_mode("/todo add milk"));
        assert!(list_scroll_mode(""), "home scrolls once recents push it past a page");
        assert!(!list_scroll_mode("/shot"));
        assert_eq!(list_page("/clip"), FILE_PAGE);
        assert!(blade_footer("/todo", false).unwrap().contains("/ 0..100"));
    }

    #[test]
    fn todo_slash_filters_progress_including_completed() {
        let path = std::env::temp_dir().join(format!(
            "katana-search-todo-{}.db",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = katana_todo::Store::open(&path).unwrap();
        let low = store
            .add("low", "", katana_todo::Priority::Medium, katana_todo::Status::Pending, 0, "[]", None)
            .unwrap();
        let done = store
            .add("done-title-0..10", "", katana_todo::Priority::Medium, katana_todo::Status::Pending, 0, "[]", None)
            .unwrap();
        store.set_progress(low.id, 4).unwrap();
        store.set_progress(done.id, 100).unwrap();
        let e = eng();
        let (_, active) = e.search("/todo", Some(&store), None, 16);
        assert!(active.iter().any(|h| h.title == "low"));
        assert!(!active.iter().any(|h| h.id == format!("todo:{}", done.id)));
        let (_, all) = e.search("/todo /", Some(&store), None, 16);
        assert!(all.iter().any(|h| h.title == "done-title-0..10"));
        let (_, band) = e.search("/todo /0..10", Some(&store), None, 16);
        assert_eq!(band.len(), 1);
        assert_eq!(band[0].title, "low");
        let (_, exact) = e.search("/todo /100", Some(&store), None, 16);
        assert_eq!(exact.len(), 1);
        assert!(exact[0].title.starts_with("done-title"));
        let (_, open) = e.search("/todo /10..", Some(&store), None, 16);
        assert_eq!(open.len(), 1);
        let (_, junk) = e.search("/todo /;drop", Some(&store), None, 16);
        assert!(junk.is_empty(), "junk filter matches nothing, not titles");
        drop(store);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn bookmarks_lists_url_keywords() {
        let e = eng();
        let (r, hits) = e.search("/bm", None, None, 16);
        assert!(matches!(r, Route::Launch { .. }));
        assert!(
            hits.iter().any(|h| h.title == "g"),
            "bookmarks should include google shortcut: {hits:?}"
        );
    }

    #[test]
    fn launch_combines_apps_shortcuts_and_run_command() {
        let mut e = eng();
        e.apps.push(crate::apps::AppEntry {
            name: "Notepad".into(),
            path: r"C:\Windows\notepad.exe".into(),
        });
        let (r, hits) = e.search("/k notepad", None, None, 16);
        assert!(matches!(r, Route::Launch { .. }));
        assert!(
            hits.iter().any(|h| h.kind == HitKind::App && h.title == "Notepad"),
            "apps: {hits:?}"
        );
        assert!(
            hits.iter().any(|h| h.kind == HitKind::Shell && h.title == "notepad"),
            "run command: {hits:?}"
        );
        let (_, empty) = e.search("/a", None, None, 16);
        assert!(empty.iter().any(|h| h.kind == HitKind::App));
        assert!(empty.iter().any(|h| h.id == "cmd:/shortcuts-edit" || h.kind == HitKind::Keyword));
    }

    #[test]
    fn window_pin_opacity_and_list_hits() {
        use crate::window_ops::{WinOpError, WindowInfo};
        let w1 = WindowInfo {
            hwnd: 101,
            pid: 10,
            title: "Visual Studio Code".into(),
            process_name: "Code.exe".into(),
            exe_path: r"C:\Apps\Code.exe".into(),
            is_topmost: true,
            opacity_pct: 75,
            layered_supported: true,
            is_minimized: false,
        };
        let w2 = WindowInfo {
            hwnd: 202,
            pid: 20,
            title: "Windows Terminal".into(),
            process_name: "WindowsTerminal.exe".into(),
            exe_path: r"C:\Apps\wt.exe".into(),
            is_topmost: false,
            opacity_pct: 100,
            layered_supported: false,
            is_minimized: true,
        };

        // /pin hits
        let no_target = pin_hits_for(None);
        assert_eq!(no_target[0].id, "win:err");
        let pin_h = pin_hits_for(Some(Ok(w1.clone())));
        assert_eq!(pin_h[0].id, "winpin:101");
        assert!(is_pinned_window_hit(&pin_h[0]));
        assert!(pin_h[0].title.contains("Unpin"));

        // /alpha presets, percent, delta, reset, invalid, unsupported
        let presets = opacity_hits_for(Some(Ok(w1.clone())), "");
        assert_eq!(presets.len(), 5);
        assert_eq!(presets[0].id, "winalpha:101:100");
        assert_eq!(presets[4].id, "winalpha:101:30");

        let pct = opacity_hits_for(Some(Ok(w1.clone())), "70");
        assert_eq!(pct[0].id, "winalpha:101:70");

        let delta = opacity_hits_for(Some(Ok(w1.clone())), "-10");
        assert_eq!(delta[0].id, "winalpha:101:65");

        let reset = opacity_hits_for(Some(Ok(w1.clone())), "reset");
        assert_eq!(reset[0].id, "winalpha:101:100");

        let bad = opacity_hits_for(Some(Ok(w1.clone())), "wat");
        assert_eq!(bad[0].id, "win:err");

        let unsup = opacity_hits_for(Some(Ok(w2.clone())), "50");
        assert_eq!(unsup[0].id, "win:err");
        assert!(unsup[0].subtitle.contains(&WinOpError::LayeredUnsupported.user_message()));

        // /win list & filter
        let all = window_hits_from(&[w1.clone(), w2.clone()], "", 20);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "win:101");
        assert!(is_pinned_window_hit(&all[0]));
        assert_eq!(window_opacity_from_subtitle(&all[0].subtitle), Some(75));
        assert!(!is_pinned_window_hit(&all[1]));
        assert!(all[1].subtitle.contains("no-alpha"));
        assert!(all[1].subtitle.contains("minimized"));
        assert!(!row_detail(&all[0]).starts_with("window "));

        let filtered = window_hits_from(&[w1, w2], "term", 20);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "win:202");
    }

    #[test]
    fn ranking_calibration_dedup_and_compact_path() {
        let now = 1_700_000_000u64;
        let exact = refine_file_score("invoice", "invoice.pdf", r"C:\Docs\invoice.pdf", false, Some(now), now);
        let prefix = refine_file_score("inv", "invoice.pdf", r"C:\Docs\invoice.pdf", false, None, now);
        let wb = refine_file_score("inv", "2026_invoice.pdf", r"C:\Docs\2026_invoice.pdf", false, None, now);
        let mid = refine_file_score("inv", "reinvest.pdf", r"C:\Docs\reinvest.pdf", false, None, now);
        let deep = refine_file_score("inv", "reinvest.pdf", r"C:\a\b\c\d\e\f\g\reinvest.pdf", false, None, now);
        assert!(exact > prefix && prefix > wb && wb > mid && mid > deep, "{exact} {prefix} {wb} {mid} {deep}");

        // App word-boundary (0.88) outranks deep mid-word file (<= 0.66)
        assert!(0.88 > mid);

        // Dedup collapses duplicate .lnk App + .exe File
        let app_lnk = Hit::new(r"app:C:\Start\Chrome.lnk", "Chrome", "Application", 0.94, HitKind::App);
        let app_exe = Hit::new(r"app:C:\Program Files\Chrome\chrome.exe", "Chrome", "Application", 0.94, HitKind::App);
        let file_exe = Hit::new(r"file:C:\Program Files\Chrome\chrome.exe", "chrome.exe", r"C:\Program Files\Chrome", 0.85, HitKind::File);
        let deduped = dedupe_unified_hits(dedupe_by_path(vec![app_lnk, app_exe, file_exe], false));
        assert_eq!(deduped.len(), 1, "{deduped:?}");
        assert!(deduped[0].id.ends_with(".lnk"));

        assert_eq!(compact_parent_path(r"C:\docs\invoice.pdf"), r"C:\docs");
    }

    #[test]
    fn kestrel_project_files_outrank_cargo_build_artifacts() {
        let mut idx = NameIndex::new();
        idx.insert_meta("kestrel", r"C:\Users\rajiv\dev\kestrel", None, true, None);
        idx.insert_meta("kestrel.css", r"C:\Users\rajiv\dev\kestrel\src\kestrel.css", Some(2048), false, None);
        idx.insert_meta("kestrel.exe", r"C:\Users\rajiv\tools\kestrel.exe", Some(4_000_000), false, None);
        idx.insert_meta(
            "kestrel-2d688a5586186466",
            r"C:\Users\rajiv\dev\kestrel\src-tauri\target\release\.fingerprint\kestrel-2d688a5586186466",
            None,
            true,
            None,
        );
        idx.insert_meta(
            "kestrel-50e0cf66cad81e8a.d",
            r"C:\Users\rajiv\dev\kestrel\src-tauri\target\release\deps\kestrel-50e0cf66cad81e8a.d",
            Some(512),
            false,
            None,
        );
        idx.insert_meta(
            "kestrel-50e0cf66cad81e8a.exe",
            r"C:\Users\rajiv\dev\kestrel\src-tauri\target\release\deps\kestrel-50e0cf66cad81e8a.exe",
            Some(4_000_000),
            false,
            None,
        );
        idx.insert_meta(
            "kestrel-30q9f2pjcyev9.rlib",
            r"C:\Users\rajiv\dev\kestrel\target\debug\deps\kestrel-30q9f2pjcyev9.rlib",
            Some(100_000),
            false,
            None,
        );

        let e = Engine::new(Vec::new(), idx);
        let (_, hits) = e.search("/f kestrel", None, None, 16);
        let top3: Vec<&str> = hits.iter().take(3).map(|h| h.title.as_str()).collect();
        assert_eq!(top3[0], "kestrel", "project folder should be #1: {hits:?}");
        assert!(top3.contains(&"kestrel.css"), "top3={top3:?}");
        assert!(top3.contains(&"kestrel.exe"), "top3={top3:?}");
        for h in &hits[3..] {
            assert!(
                h.title.contains('-'),
                "build artifacts should sink below real files: {hits:?}"
            );
        }
    }

    #[test]
    fn browse_query_parsing_listing_and_parent_steps() {
        let (dir, flt) = parse_browse_query(r"/f C:\Users\rajiv\Downloads\inv").unwrap();
        assert_eq!(dir, std::path::PathBuf::from(r"C:\Users\rajiv\Downloads\"));
        assert_eq!(flt, "inv");
        assert!(parse_browse_query("/f invoice.pdf").is_none());

        assert_eq!(
            parent_query(r"/f C:\a\b\inv").as_deref(),
            Some(r"/f C:\a\b\")
        );
        assert_eq!(
            parent_query(r"/f C:\a\b\").as_deref(),
            Some(r"/f C:\a\")
        );
        assert_eq!(
            parent_query(r"/f C:\a\").as_deref(),
            Some(r"/f C:\")
        );
        assert_eq!(parent_query(r"/f C:\").as_deref(), Some("/f"));
        assert_eq!(parent_query("/f").as_deref(), Some(""));

        let root = std::env::temp_dir().join(format!(
            "katana-browse-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sub = root.join("AlphaDir");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("zebra.txt"), b"hi").unwrap();
        std::fs::write(root.join("beta_report.pdf"), b"pdf").unwrap();

        let mut e = eng();
        e.ensure_browse_dir(&root);
        let q = browse_query_for_dir(&root);
        let (_, all) = e.search(&q, None, None, 64);
        assert_eq!(all[0].id, "dir:..");
        assert!(all[1].is_dir && all[1].title == "AlphaDir", "folders before files: {all:?}");
        assert_eq!(all[2].title, "beta_report.pdf");
        assert_eq!(all[3].title, "zebra.txt");

        let mut sorted = all.clone();
        sort_file_hits(&mut sorted, FileSort::Name, true);
        assert_eq!(sorted[0].id, "dir:..", ".. stays pinned at index 0");

        let (_, flt_hits) = e.search(&format!("{q}rep"), None, None, 64);
        assert_eq!(flt_hits.len(), 1);
        assert_eq!(flt_hits[0].title, "beta_report.pdf");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn file_route_finds_exe_under_indexed_folder() {
        let root = std::env::temp_dir().join(format!(
            "katana-f-exe-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let release = root.join("kestrel").join("target").join("release");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(root.join("kestrel").join("kestrel.css"), b"body{}").unwrap();
        std::fs::write(release.join("kestrel.exe"), b"MZ").unwrap();
        let idx = katana_index::walk_roots(std::slice::from_ref(&root));
        let e = Engine::new(Vec::new(), idx);
        let (route, hits) = e.search("/f kestrel.exe", None, None, 16);
        assert!(matches!(route, Route::Files { .. }));
        let exe = hits.iter().find(|h| h.title == "kestrel.exe");
        assert!(
            exe.is_some(),
            "/f kestrel.exe must list the binary, not only the folder and css: {hits:?}"
        );
        let path = launch_path(exe.unwrap()).unwrap();
        assert!(
            path.replace('\\', "/")
                .to_ascii_lowercase()
                .contains("target/release/kestrel.exe"),
            "{path}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pomo_timer_and_zoom_hits() {
        let ph = pomo_hits_for(None, "");
        assert!(ph[0].id.starts_with("pomo:start:"));
        let custom = pomo_hits_for(None, "50/10");
        assert_eq!(custom[0].id, "pomo:start:50/10");

        let th = timer_hits_for(None, None, "5m tea");
        assert_eq!(th[0].id, "timer:start:300:tea");
        let t_menu = timer_hits_for(None, None, "");
        assert!(t_menu.iter().any(|h| h.id.starts_with("pomo:start:")));
        assert!(t_menu.iter().any(|h| h.id == "timer:start:300:"));
        assert_eq!(timer_hits_for(None, None, "50/10")[0].id, "pomo:start:50/10");
        assert_eq!(timer_hits_for(None, None, "nope")[0].id, "timer:err");

        let zh = zoom_hits_for(false, "");
        assert_eq!(zh[0].id, "zoom:screen:2");
        assert_eq!(zoom_hits_for(true, "")[0].id, "zoom:stop");
        assert_eq!(zoom_hits_for(false, "loupe 6")[0].id, "zoom:loupe:6");
        assert!(!row_detail(&ph[0]).starts_with("keyword "));
        assert!(!row_detail(&th[0]).starts_with("keyword "));
        assert!(!row_detail(&zh[0]).starts_with("keyword "));
    }

    #[test]
    fn slash_prefix_shows_only_commands_not_recents() {
        let mut e = eng();
        e.recents.touch(
            &Hit::new("app:notepad.exe", "Notepad", "Application", 1.0, HitKind::App),
            100,
        );
        e.recents.touch(
            &Hit::new(
                r"file:C:\docs\policy.pdf",
                "policy.pdf",
                r"C:\docs",
                1.0,
                HitKind::File,
            ),
            101,
        );

        let (_, all) = e.search("/", None, None, 20);
        assert!(!all.is_empty());
        assert!(
            all.iter().all(|h| h.id.starts_with("cmd:/")),
            "bare / must show only commands, never history: {all:?}"
        );
        assert_eq!(all.len(), 11, "slash menu shows 11 distinct commands: {all:?}");
        assert!(all.iter().any(|h| h.id == "cmd:/timer"));
        assert!(all.iter().any(|h| h.id == "cmd:/zoom"));
        assert!(all.iter().any(|h| h.id == "cmd:/awake"));
        assert!(all.iter().any(|h| h.id == "cmd:/f"));
        assert!(all.iter().any(|h| h.id == "cmd:/k"));
        assert!(
            !all.iter().any(|h| matches!(h.id.as_str(), "cmd:/pomo" | "cmd:/pin" | "cmd:/alpha" | "cmd:/loupe")),
            "redundant sub-commands stay as typed aliases only: {all:?}"
        );
        assert!(e.completion("/").is_none());
        assert!(e.completion("/po").is_none());

        let (_, po) = e.search("/po", None, None, 20);
        assert!(po.iter().any(|h| h.id == "cmd:/timer"), "{po:?}");
        assert!(
            po.iter().all(|h| h.id.starts_with("cmd:/")),
            "/po must not show policy.pdf recent: {po:?}"
        );

        let (_, lo) = e.search("/lo", None, None, 20);
        assert!(lo.iter().any(|h| h.id == "cmd:/zoom"), "{lo:?}");
        assert!(lo.iter().all(|h| h.id.starts_with("cmd:/")));

        let (_, ti) = e.search("/ti", None, None, 20);
        assert!(ti.iter().any(|h| h.id == "cmd:/timer"), "{ti:?}");
        assert!(ti.iter().all(|h| h.id.starts_with("cmd:/")));
    }
}
