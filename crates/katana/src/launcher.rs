//! Resident palette: type → route → execute. Owns todo + clip + index.

use katana_clip::ClipStore;
use katana_core::{
    find_keyword, is_recent_hit, keyword_complete_stem, keyword_completions, parse_shot_rest,
    resolve_keyword, Hit, HitKind, RecAction, ResolvedAction, Route, ShotMode,
};
use katana_index::NameIndex;
use katana_shot::{dib_from_bgra, png_from_bgra, PhysRect};
use katana_todo::{parse_todo_rest, Priority, Status, Store as TodoStore};

use crate::exec::perform;
use crate::search::Engine;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum Outcome {
    Ran(String),
    Copied(String),
    Todo(String),
    Shot { width: u32, height: u32, png_len: usize, dib_len: usize },
    Listed(Vec<Hit>),
    NeedCapture(ShotMode),
    NeedRecord(RecAction),
    OpenStudio(&'static str),
    /// Clipboard already set; UI restores the previous window and sends Ctrl+V.
    Paste,
    /// Hide overlay and bring the target HWND to foreground.
    FocusWindow(isize),
    /// Hide overlay and show a tray toast notification.
    Toast { title: String, text: String },
    /// `>` / Run command. The UI spawns it off the message loop.
    PendingShell { cmdline: String, admin: bool },
    /// The command could not be started. The overlay stays up and shows `message`.
    CmdFailed { message: String },
    /// Pomodoro or countdown timer state changed; UI syncs 1s timer & HUD pill.
    ClockChanged {
        toast: Option<(String, String)>,
        keep_open: bool,
    },
    /// UI hides overlay first, then executes zoom / loupe / color picker.
    ZoomAction(crate::zoom::ZoomCmd),
}

#[derive(Debug, Clone)]
pub enum TodoInput {
    Add { buf: String },
    Edit { id: i64, buf: String },
    Progress { id: i64, buf: String },
}

pub struct Launcher {
    pub engine: Engine,
    pub todos: TodoStore,
    pub clips: ClipStore,
    pub last_region: Option<PhysRect>,
    pub query: String,
    pub hits: Vec<Hit>,
    pub selected: usize,
    pub dry_run: bool,
    pub clip_history_limit: usize,
    pub todo_input: Option<TodoInput>,
    pub file_sort: crate::search::FileSort,
    pub file_sort_desc: bool,
    pub file_scroll: usize,
    /// Char index in the editable prompt (query, or todo compose buffer).
    pub caret: usize,
    /// Last keyword name executed from the prompt.
    pub last_keyword: Option<String>,
    tab_active: bool,
    tab_stem: String,
    tab_index: usize,
    clip_preview: Option<(i64, u32, u32, Vec<u8>)>,
    /// `recents.json`; `None` keeps history in memory only (tests).
    pub recents_path: Option<std::path::PathBuf>,
    /// Nested `execute_current` calls (keyword → query) record only once.
    exec_depth: u32,
}

impl Launcher {
    pub fn open(
        todo_db: &std::path::Path,
        clip_db: &std::path::Path,
        files: NameIndex,
        dry_run: bool,
    ) -> Result<Self, String> {
        let engine = Engine::new(Vec::new(), files);
        let todos = TodoStore::open(todo_db).map_err(|e| e.to_string())?;
        let clips = ClipStore::open(clip_db).map_err(|e| e.to_string())?;
        Ok(Self {
            engine,
            todos,
            clips,
            last_region: None,
            query: String::new(),
            hits: Vec::new(),
            selected: 0,
            dry_run,
            clip_history_limit: 100,
            todo_input: None,
            file_sort: crate::search::FileSort::Score,
            file_sort_desc: false,
            file_scroll: 0,
            caret: 0,
            last_keyword: None,
            tab_active: false,
            tab_stem: String::new(),
            tab_index: 0,
            clip_preview: None,
            recents_path: None,
            exec_depth: 0,
        })
    }

    pub fn open_default(dry_run: bool) -> Result<Self, String> {
        let (todos, todo_path) = TodoStore::open_default().map_err(|e| e.to_string())?;
        let clip_path = todo_path
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join("clipboard.db");
        // Fast path: tray first. File/app index fills on a background thread.
        let clips = ClipStore::open(&clip_path).map_err(|e| e.to_string())?;
        let mut engine = Engine::new(Vec::new(), NameIndex::new());
        engine.keywords = crate::persist::ensure_keyword_file();
        let settings = crate::persist::Settings::load(&crate::persist::settings_path());
        let clip_history_limit =
            crate::persist::clamp_clip_history_limit(settings.clip_history_limit);
        let last_keyword = {
            let s = settings.last_keyword.trim();
            if !s.is_empty() && find_keyword(&engine.keywords, s).is_some() {
                Some(s.to_string())
            } else {
                None
            }
        };
        let _ = clips.trim_to(clip_history_limit);
        let recents_path = crate::persist::recents_path();
        engine.recents = crate::persist::load_recents(&recents_path);
        refresh_clip_recents(&mut engine.recents, &clips);
        Ok(Self {
            engine,
            todos,
            clips,
            last_region: None,
            query: String::new(),
            hits: Vec::new(),
            selected: 0,
            dry_run,
            clip_history_limit,
            todo_input: None,
            file_sort: crate::search::FileSort::Score,
            file_sort_desc: false,
            file_scroll: 0,
            caret: 0,
            last_keyword,
            tab_active: false,
            tab_stem: String::new(),
            tab_index: 0,
            clip_preview: None,
            recents_path: Some(recents_path),
            exec_depth: 0,
        })
    }

    fn search_limit(&self, raw: &str) -> usize {
        if crate::search::parse_browse_query(raw).is_some() {
            512
        } else if crate::search::is_file_blade(raw) {
            crate::search::FILE_SEARCH_LIMIT
        } else if crate::search::is_clip_blade(raw) {
            // Include every stored clip so wheel/scrollbar can reach the oldest.
            self.clip_history_limit.max(24)
        } else if crate::search::todo_list_mode(raw) {
            512
        } else if crate::search::is_win_blade(raw) {
            64
        } else {
            24
        }
    }

    pub fn set_query(&mut self, raw: &str) -> Vec<Hit> {
        self.update_query(raw);
        self.hits.clone()
    }

    pub fn update_query(&mut self, raw: &str) {
        self.update_query_keep_caret(raw, raw.chars().count());
    }

    #[allow(dead_code)]
    pub fn set_query_keep_caret(&mut self, raw: &str, caret: usize) -> Vec<Hit> {
        self.update_query_keep_caret(raw, caret);
        self.hits.clone()
    }

    pub fn update_query_keep_caret(&mut self, raw: &str, caret: usize) {
        self.todo_input = None;
        self.tab_active = false;
        self.query = raw.to_string();
        self.caret = crate::search::clamp_caret(self.query.chars().count(), caret);
        if crate::search::is_win_blade(raw) {
            if self.engine.win_snapshot.is_none() {
                self.engine.refresh_windows();
            }
        } else if self.engine.win_snapshot.is_some() {
            self.engine.clear_window_snapshot();
        }
        if let Some((dir, _)) = crate::search::parse_browse_query(raw) {
            self.engine.ensure_browse_dir(&dir);
        } else if self.engine.browse_cache.is_some() {
            self.engine.clear_browse_cache();
        }
        let limit = self.search_limit(raw);
        let hits = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.engine
                .search(raw, Some(&self.todos), Some(&self.clips), limit)
                .1
        }))
        .unwrap_or_default();
        self.hits = hits;
        self.selected = 0;
        self.file_scroll = 0;
        self.apply_file_sort();
        self.ensure_file_scroll();
    }

    /// Release transient UI buffers & SQLite page caches when hidden to tray.
    pub fn on_hide(&mut self) {
        self.clip_preview = None;
        self.engine.clear_window_snapshot();
        self.engine.clear_browse_cache();
        self.engine.files.clear_search_cache();
        if self.hits.capacity() > 32 {
            self.hits.clear();
            self.hits.shrink_to_fit();
        }
        self.clips.release_memory();
        self.todos.release_memory();
    }

    fn apply_file_sort(&mut self) {
        if !crate::search::is_file_blade(&self.query) {
            return;
        }
        if self.file_sort == crate::search::FileSort::Score && !self.file_sort_desc {
            return;
        }
        crate::search::sort_file_hits(&mut self.hits, self.file_sort, self.file_sort_desc);
    }

    pub fn cycle_file_sort(&mut self, col: crate::search::FileSort) {
        if self.file_sort == col {
            self.file_sort_desc = !self.file_sort_desc;
        } else {
            self.file_sort = col;
            self.file_sort_desc = matches!(
                col,
                crate::search::FileSort::Modified | crate::search::FileSort::Size
            );
        }
        self.apply_file_sort();
        self.selected = 0;
        self.file_scroll = 0;
        self.ensure_file_scroll();
    }

    pub fn ensure_file_scroll(&mut self) {
        if !crate::search::list_scroll_mode(&self.query) {
            self.file_scroll = 0;
            return;
        }
        let vis = crate::search::list_page(&self.query);
        self.file_scroll = crate::search::file_scroll_keep_visible(
            self.hits.len(),
            vis,
            self.selected,
            self.file_scroll,
        );
    }

    pub fn scroll_files_by(&mut self, delta: i32) {
        if !crate::search::list_scroll_mode(&self.query) {
            return;
        }
        let vis = crate::search::list_page(&self.query);
        let max_scroll = self.hits.len().saturating_sub(vis);
        if delta < 0 {
            self.file_scroll = self.file_scroll.saturating_sub((-delta) as usize);
        } else {
            self.file_scroll = (self.file_scroll + delta as usize).min(max_scroll);
        }
        if self.selected < self.file_scroll {
            self.selected = self.file_scroll;
        }
        let last_vis = self.file_scroll + vis.saturating_sub(1);
        if self.selected > last_vis && last_vis < self.hits.len() {
            self.selected = last_vis.min(self.hits.len().saturating_sub(1));
        }
    }

    pub fn page_files(&mut self, down: bool) {
        if !crate::search::list_scroll_mode(&self.query) {
            return;
        }
        let vis = crate::search::list_page(&self.query);
        if down {
            self.selected = (self.selected + vis).min(self.hits.len().saturating_sub(1));
        } else {
            self.selected = self.selected.saturating_sub(vis);
        }
        self.ensure_file_scroll();
    }

    fn edit_buf(&self) -> String {
        match &self.todo_input {
            Some(TodoInput::Add { buf } | TodoInput::Edit { buf, .. } | TodoInput::Progress { buf, .. }) => {
                buf.clone()
            }
            None => self.query.clone(),
        }
    }

    fn write_edit_buf(&mut self, s: String, caret: usize) {
        let n = s.chars().count();
        self.caret = crate::search::clamp_caret(n, caret);
        match &mut self.todo_input {
            Some(TodoInput::Add { buf } | TodoInput::Edit { buf, .. } | TodoInput::Progress { buf, .. }) => {
                *buf = s;
            }
            None => {
                self.update_query_keep_caret(&s, self.caret);
            }
        }
    }

    pub fn insert_at_caret(&mut self, ch: char) {
        let (s, c) = crate::search::insert_at(&self.edit_buf(), self.caret, ch);
        self.write_edit_buf(s, c);
    }

    fn insert_str_at_caret(&mut self, extra: &str) {
        let (s, c) = crate::search::insert_str_at(&self.edit_buf(), self.caret, extra);
        self.write_edit_buf(s, c);
    }

    /// Paste clipboard text after a URL keyword, or into a todo compose field.
    /// Does not run the text. Returns false when paste is refused.
    pub fn paste_keyword_arg(&mut self, raw: &str) -> bool {
        if self.composing() {
            return self.paste_into_compose(raw);
        }
        let Some(q) = katana_core::paste_url_arg(&self.query, &self.engine.keywords, raw) else {
            return false;
        };
        self.update_query(&q);
        true
    }

    fn paste_into_compose(&mut self, raw: &str) -> bool {
        let clean = katana_core::sanitize_url_arg(raw);
        if clean.is_empty() || self.todo_input.is_none() {
            return false;
        }
        if matches!(self.todo_input, Some(TodoInput::Progress { .. })) {
            let compact: String = clean
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == '%')
                .collect();
            if compact.is_empty()
                || compact.chars().filter(|c| *c == '%').count() > 1
                || katana_todo::parse_percent(&compact).is_none()
            {
                return false;
            }
            self.insert_str_at_caret(&compact);
            return true;
        }
        self.insert_str_at_caret(&clean);
        true
    }

    pub fn backspace_at_caret(&mut self) {
        let (s, c) = crate::search::backspace_at(&self.edit_buf(), self.caret);
        self.write_edit_buf(s, c);
    }

    pub fn delete_at_caret(&mut self) {
        let (s, c) = crate::search::delete_at(&self.edit_buf(), self.caret);
        self.write_edit_buf(s, c);
    }

    pub fn move_caret(&mut self, delta: i32) {
        let n = self.edit_buf().chars().count();
        self.caret = crate::search::move_caret(n, self.caret, delta);
    }

    pub fn caret_home(&mut self) {
        self.caret = 0;
    }

    pub fn caret_end(&mut self) {
        self.caret = self.edit_buf().chars().count();
    }

    /// Tab-complete the first token to a keyword. Empty prompt restores the last keyword.
    /// Shift+Tab (`reverse`) walks the match list backward.
    pub fn tab_complete(&mut self, reverse: bool) -> bool {
        if self.composing() {
            return false;
        }
        let Some(typed_stem) = keyword_complete_stem(&self.query) else {
            self.tab_active = false;
            return false;
        };
        let stem = if self.tab_active {
            self.tab_stem.clone()
        } else {
            typed_stem
        };
        let names = keyword_completions(&stem, &self.engine.keywords, self.last_keyword.as_deref());
        if names.is_empty() {
            return false;
        }
        let n = names.len();
        let idx = if self.tab_active {
            if reverse {
                (self.tab_index + n - 1) % n
            } else {
                (self.tab_index + 1) % n
            }
        } else if reverse {
            n - 1
        } else {
            0
        };
        let name = names[idx].clone();
        self.update_query(&format!("{name} "));
        self.tab_active = true;
        self.tab_stem = stem;
        self.tab_index = idx;
        true
    }

    /// Tab from the prompt, keeping both keyword completion and recent history.
    ///
    /// A keyword prefix still completes (`you` → `youtube`; Tab again cycles,
    /// Shift+Tab goes back). An empty prompt that already lists recents steps
    /// through those rows — both features want Tab there, and the list is what
    /// is on screen. With no history, empty Tab still restores the last keyword.
    /// Otherwise Tab takes the ghost completion; Shift+Tab, or no ghost, steps
    /// through the rows.
    pub fn handle_tab(&mut self, reverse: bool) {
        if self.keyword_tab_applies() && self.tab_complete(reverse) {
            return;
        }
        if !self.composing() && (reverse || !self.accept_completion()) {
            self.cycle_selection(reverse);
            self.ensure_file_scroll();
        }
    }

    /// Keyword completion owns Tab, except on an empty home list that has history.
    fn keyword_tab_applies(&self) -> bool {
        if self.composing() {
            return false;
        }
        if crate::search::is_home_query(&self.query) && self.hits.iter().any(is_recent_hit) {
            return false;
        }
        let Some(typed) = keyword_complete_stem(&self.query) else {
            return false;
        };
        let stem = if self.tab_active {
            self.tab_stem.as_str()
        } else {
            typed.as_str()
        };
        !keyword_completions(stem, &self.engine.keywords, self.last_keyword.as_deref()).is_empty()
    }

    fn remember_keyword(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() || find_keyword(&self.engine.keywords, name).is_none() {
            return;
        }
        self.last_keyword = Some(name.to_string());
        if self.dry_run {
            return;
        }
        let path = crate::persist::settings_path();
        let mut s = crate::persist::Settings::load(&path);
        if s.last_keyword == name {
            return;
        }
        s.last_keyword = name.to_string();
        let _ = s.save(&path);
    }

    /// Char index in `prompt_text()` where the caret is drawn.
    pub fn prompt_caret_index(&self) -> usize {
        let prefix = match &self.todo_input {
            Some(TodoInput::Add { .. }) => 2,
            Some(TodoInput::Edit { .. }) => 6,
            Some(TodoInput::Progress { .. }) => 2,
            None => 0,
        };
        prefix + self.caret
    }

    pub fn set_prompt_caret(&mut self, prompt_index: usize) {
        let prefix = match &self.todo_input {
            Some(TodoInput::Add { .. }) => 2,
            Some(TodoInput::Edit { .. }) => 6,
            Some(TodoInput::Progress { .. }) => 2,
            None => 0,
        };
        let n = self.edit_buf().chars().count();
        self.caret = prompt_index.saturating_sub(prefix).min(n);
    }

    pub fn execute_query(&mut self, raw: &str) -> Result<Outcome, String> {
        self.update_query(raw);
        self.execute_current()
    }

    /// Run what Enter means right now, and remember it when it launched something.
    pub fn execute_current(&mut self) -> Result<Outcome, String> {
        let candidate = if self.exec_depth == 0 {
            self.recent_candidate()
        } else {
            None
        };
        self.exec_depth += 1;
        let out = self.execute_current_inner();
        self.exec_depth -= 1;
        if let (Some(h), Ok(Outcome::Ran(_) | Outcome::Paste | Outcome::Copied(_))) =
            (candidate, &out)
        {
            self.remember(&h);
        }
        out
    }

    /// What Enter would add to recents: typed keywords, URLs, and `>` lines are
    /// kept as the text you typed; apps, files, folders, bookmarks, and clips by id.
    fn recent_candidate(&self) -> Option<Hit> {
        if self.composing() {
            return None;
        }
        let typed = self.query.trim();
        let run = |kind: HitKind, sub: &str| {
            Some(Hit::new(format!("run:{typed}"), typed.to_string(), sub.to_string(), 1.0, kind))
        };
        match self.engine.route_str(&self.query) {
            Route::Keyword { .. } if self.selected > 0 => self.selected_candidate(),
            Route::Keyword { name, .. } => {
                find_keyword(&self.engine.keywords, &name)?;
                run(HitKind::Keyword, "")
            }
            Route::Url { .. } => run(HitKind::Keyword, "Open URL"),
            Route::Shell { .. } => run(HitKind::Shell, "Run command"),
            Route::Shortcuts { .. }
            | Route::Launch { .. }
            | Route::Clip { .. }
            | Route::Files { .. }
            | Route::Apps { .. }
            | Route::Unified { .. }
            | Route::Recents => self.selected_candidate(),
            _ => None,
        }
    }

    fn selected_candidate(&self) -> Option<Hit> {
        let h = self.hits.get(self.selected)?;
        if h.id.starts_with("cmd:")
            || h.id.starts_with("rec:")
            || h.id.starts_with("reco:")
            || h.id == "studio"
            || h.id == "clip:clear"
        {
            return None;
        }
        match h.kind {
            HitKind::Todo | HitKind::Calc | HitKind::Shot => None,
            HitKind::Keyword if !h.id.starts_with("bm:") && !h.id.starts_with("run:") => {
                let mut r = h.clone();
                r.id = format!("run:{}", h.title.trim());
                Some(r)
            }
            _ => Some(h.clone()),
        }
    }

    /// Move `h` to the front of recents and write `recents.json`.
    pub fn remember(&mut self, h: &Hit) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.engine.recents.touch(h, now);
        self.save_recents();
    }

    fn save_recents(&self) {
        if let Some(p) = &self.recents_path {
            let _ = crate::persist::save_recents(p, &self.engine.recents);
        }
    }

    /// Delete on a recent row: forget it (the app/file/clip itself is untouched).
    pub fn forget_selected_recent(&mut self) -> bool {
        let Some(h) = self.hits.get(self.selected).cloned() else {
            return false;
        };
        if !is_recent_hit(&h) || !self.engine.recents.remove(&h.id) {
            return false;
        }
        self.save_recents();
        let sel = self.selected;
        let q = self.query.clone();
        let caret = self.caret;
        self.set_query_keep_caret(&q, caret);
        self.selected = sel.min(self.hits.len().saturating_sub(1));
        true
    }

    /// Ghost text after the prompt, from history. Only with the caret at the end.
    pub fn inline_completion(&self) -> Option<String> {
        if self.composing() || self.caret != self.query.chars().count() {
            return None;
        }
        self.engine.completion(&self.query)
    }

    /// Tab / → at the end: take the ghost text into the prompt.
    pub fn accept_completion(&mut self) -> bool {
        let Some(rest) = self.inline_completion() else {
            return false;
        };
        let q = format!("{}{rest}", self.query);
        self.set_query(&q);
        true
    }

    /// Tab / Shift+Tab: step through rows and wrap (home = recent history).
    pub fn cycle_selection(&mut self, back: bool) {
        let n = self.hits.len();
        if n == 0 {
            return;
        }
        self.selected = if back {
            (self.selected + n - 1) % n
        } else {
            (self.selected + 1) % n
        };
    }

    /// Footer hint under the rows; home gets one once there is history.
    pub fn footer(&self) -> Option<String> {
        if self.hits.first().is_some_and(|h| h.id.starts_with("reco:")) {
            return Some("↵ open    ↑↓ select    esc hide".to_string());
        }
        if !self.composing() && crate::search::is_home_query(&self.query) {
            return self
                .hits
                .iter()
                .any(is_recent_hit)
                .then(|| "↵ open    tab next    ↑↓ select    del forget    esc hide".to_string());
        }
        if self.inline_completion().is_some() && !self.keyword_tab_applies() {
            return Some("↵ open    tab complete    ↑↓ select    esc hide".to_string());
        }
        crate::search::blade_footer(&self.query, self.composing()).map(str::to_string)
    }

    fn execute_current_inner(&mut self) -> Result<Outcome, String> {
        let route = self.engine.route_str(&self.query);
        match route {
            Route::Calc { expr } => {
                let v = katana_core::eval_calc(&expr).map_err(|e| e.to_string())?;
                let s = format!("{v}");
                if !self.dry_run {
                    let _ = crate::capture::set_clipboard_text(&s);
                }
                Ok(Outcome::Copied(s))
            }
            Route::Shell { cmdline, elevate } => {
                if self.dry_run {
                    self.run_action(&ResolvedAction::Shell {
                        cmdline,
                        admin: elevate,
                    })
                } else {
                    // Spawn after the UI lock is dropped, on `katana-spawn`.
                    Ok(Outcome::PendingShell {
                        cmdline,
                        admin: elevate,
                    })
                }
            }
            Route::Url { url } => self.run_action(&ResolvedAction::OpenUrl(url)),
            Route::Keyword { .. } if self.selected > 0 => self.execute_selected_hit(),
            Route::Keyword { name, arg } => {
                self.remember_keyword(&name);
                let kw = find_keyword(&self.engine.keywords, &name)
                    .ok_or_else(|| format!("unknown keyword {name}"))?;
                // Local folder keywords (e.g. `downloads`, `documents`) drill in inside Katana.
                if arg.is_none() && kw.args.is_none() {
                    if let Some(p) = &kw.path {
                        let pb = std::path::Path::new(p);
                        if pb.is_dir() {
                            let q = crate::search::browse_query_for_dir(pb);
                            self.update_query(&q);
                            return Ok(Outcome::Listed(self.hits.clone()));
                        }
                    }
                }
                let clip = self
                    .clips
                    .list(1)
                    .ok()
                    .and_then(|v| v.into_iter().next())
                    .and_then(|c| c.text)
                    .unwrap_or_default();
                let acts = resolve_keyword(kw, arg.as_deref(), &clip);
                if acts.is_empty() {
                    return Err("won't open that".into());
                }
                let mut msgs = Vec::new();
                for a in &acts {
                    match self.run_action(a)? {
                        Outcome::Ran(s) => msgs.push(s),
                        other => return Ok(other),
                    }
                }
                Ok(Outcome::Ran(msgs.join(" || ")))
            }
            Route::Todo { rest } => self.execute_todo(&rest),
            Route::Shot { mode } => Ok(Outcome::NeedCapture(mode)),
            Route::Rec { action } => match action {
                RecAction::Menu => self.execute_selected_hit(),
                other => Ok(Outcome::NeedRecord(other)),
            },
            Route::Settings => Ok(Outcome::OpenStudio("settings")),
            Route::EditKeywords => Ok(Outcome::OpenStudio("shortcuts")),
            Route::EditTodos => Ok(Outcome::OpenStudio("todos")),
            Route::KeepAwake => self.toggle_awake(),
            Route::Pin | Route::Opacity { .. } | Route::Windows { .. } => {
                self.execute_selected_hit()
            }
            Route::Pomo { .. } | Route::Timer { .. } | Route::Zoom { .. } => {
                self.execute_selected_hit()
            }
            Route::Clip { query } if crate::search::is_clip_clear_cmd(&query) => {
                self.clear_clips()
            }
            Route::Shortcuts { .. }
            | Route::Launch { .. }
            | Route::Clip { .. }
            | Route::Files { .. }
            | Route::Apps { .. }
            | Route::Unified { .. }
            | Route::Recents => self.execute_selected_hit(),
        }
    }

    fn execute_selected_hit(&mut self) -> Result<Outcome, String> {
        let hit = self
            .hits
            .get(self.selected)
            .cloned()
            .ok_or_else(|| "nothing selected".to_string())?;
        if let Some(which) = hit.id.strip_prefix("rec:") {
            let action = match which {
                "screen" => RecAction::Screen,
                "region" => RecAction::Region,
                "stop" => RecAction::Stop,
                _ => return Err("unknown recording action".into()),
            };
            return Ok(Outcome::NeedRecord(action));
        }
        if hit.id.starts_with("pomo:") {
            return self.execute_pomo_hit(&hit);
        }
        if hit.id.starts_with("timer:") {
            return self.execute_timer_hit(&hit);
        }
        if hit.id.starts_with("zoom:") {
            return self.execute_zoom_hit(&hit);
        }
        if let Some(path) = hit.id.strip_prefix("reco:") {
            if !self.dry_run {
                crate::exec::open_in_shell(std::path::Path::new(path))?;
            }
            return Ok(Outcome::Ran(format!("open {path}")));
        }
        if let Some(cmd) = hit.id.strip_prefix("cmd:") {
            if hit.kind == katana_core::HitKind::Shot {
                return Ok(Outcome::NeedCapture(ShotMode::Region));
            }
            if cmd == "/shortcuts-edit" {
                return Ok(Outcome::OpenStudio("shortcuts"));
            }
            if cmd == "/settings" {
                return Ok(Outcome::OpenStudio("settings"));
            }
            if cmd == "/awake" {
                return self.toggle_awake();
            }
            let q = if cmd == "/f" {
                "/f ".to_string()
            } else if matches!(cmd, "/k" | "/cmd" | "/apps" | "/a" | "/go") {
                "/k ".to_string()
            } else {
                cmd.to_string()
            };
            self.update_query(&q);
            return Ok(Outcome::Listed(self.hits.clone()));
        }
        if let Some(typed) = hit.id.strip_prefix("run:") {
            return self.execute_query(typed);
        }
        if let Some(url) = hit.id.strip_prefix("bm:") {
            return self.run_action(&ResolvedAction::OpenUrl(url.to_string()));
        }
        match hit.kind {
            katana_core::HitKind::Keyword => self.execute_query(&hit.title),
            katana_core::HitKind::App | katana_core::HitKind::File => {
                if hit.id == "dir:.." {
                    let up = crate::search::parse_browse_query(&self.query)
                        .map(|(dir, _)| crate::search::browse_parent_query(&dir))
                        .unwrap_or_else(|| "/f".into());
                    self.update_query(&up);
                    return Ok(Outcome::Listed(self.hits.clone()));
                }
                let path = crate::search::launch_path(&hit)
                    .or_else(|| {
                        if hit.subtitle.contains('\\') {
                            Some(hit.subtitle.clone())
                        } else {
                            None
                        }
                    })
                    .ok_or_else(|| "no path for that item".to_string())?;
                if hit.kind == katana_core::HitKind::File && hit.is_dir {
                    let q = crate::search::browse_query_for_dir(std::path::Path::new(&path));
                    self.update_query(&q);
                    return Ok(Outcome::Listed(self.hits.clone()));
                }
                self.run_action(&ResolvedAction::Launch {
                    path,
                    args: Vec::new(),
                    admin: false,
                })
            }
            katana_core::HitKind::Clip => self.execute_clip(&hit),
            katana_core::HitKind::Todo => {
                self.begin_todo_edit();
                Ok(Outcome::Listed(self.hits.clone()))
            }
            katana_core::HitKind::Calc => Ok(Outcome::Copied(hit.title)),
            katana_core::HitKind::Shell => {
                if self.dry_run {
                    self.run_action(&ResolvedAction::Shell {
                        cmdline: hit.title,
                        admin: false,
                    })
                } else {
                    Ok(Outcome::PendingShell {
                        cmdline: hit.title,
                        admin: false,
                    })
                }
            }
            katana_core::HitKind::Shot => Ok(Outcome::NeedCapture(ShotMode::Region)),
            katana_core::HitKind::Window => self.execute_window_hit(&hit),
        }
    }

    /// `Shift+Enter`: open selected folder in Explorer, or select file/app in Explorer.
    pub fn execute_in_explorer(&mut self) -> Result<Outcome, String> {
        let route = self.engine.route_str(&self.query);
        let path: Option<String> = match route {
            Route::Keyword { name, .. } => find_keyword(&self.engine.keywords, &name)
                .and_then(|kw| kw.path.clone()),
            _ => match self.hits.get(self.selected) {
                Some(hit) if hit.id == "dir:.." => crate::search::parse_browse_query(&self.query)
                    .map(|(dir, _)| dir.to_string_lossy().into_owned()),
                Some(hit) => crate::search::launch_path(hit),
                None => crate::search::parse_browse_query(&self.query)
                    .map(|(dir, _)| dir.to_string_lossy().into_owned()),
            },
        };
        let path = path.ok_or_else(|| "no file or folder to open in Explorer".to_string())?;
        if self.dry_run {
            return Ok(Outcome::Ran(format!("explorer:{path}")));
        }
        crate::exec::open_in_explorer(std::path::Path::new(&path))?;
        Ok(Outcome::Ran(format!("explorer:{path}")))
    }

    fn execute_window_hit(&self, hit: &katana_core::Hit) -> Result<Outcome, String> {
        if hit.id == "win:err" {
            return Err(hit.subtitle.clone());
        }
        if let Some(raw) = hit.id.strip_prefix("winpin:") {
            let hwnd = raw.parse::<isize>().map_err(|_| "invalid window handle".to_string())?;
            if self.dry_run {
                return Ok(Outcome::Ran(format!("toggle_topmost:{hwnd}")));
            }
            let res = crate::window_ops::toggle_topmost(hwnd).map_err(|e| e.user_message())?;
            return Ok(Outcome::Toast {
                title: if res.is_topmost {
                    "Pinned on top".into()
                } else {
                    "Unpinned".into()
                },
                text: res.title,
            });
        }
        if let Some(rest) = hit.id.strip_prefix("winalpha:") {
            let mut parts = rest.splitn(2, ':');
            let hwnd = parts
                .next()
                .and_then(|s| s.parse::<isize>().ok())
                .ok_or_else(|| "invalid window handle".to_string())?;
            let pct = parts
                .next()
                .and_then(|s| s.parse::<u8>().ok())
                .ok_or_else(|| "invalid opacity value".to_string())?;
            if self.dry_run {
                return Ok(Outcome::Ran(format!("set_opacity:{hwnd}:{pct}")));
            }
            let res = crate::window_ops::set_opacity_pct(hwnd, pct).map_err(|e| e.user_message())?;
            return Ok(Outcome::Toast {
                title: format!("Opacity {}%", res.opacity_pct),
                text: res.title,
            });
        }
        if let Some(raw) = hit.id.strip_prefix("win:") {
            let hwnd = raw.parse::<isize>().map_err(|_| "invalid window handle".to_string())?;
            return Ok(Outcome::FocusWindow(hwnd));
        }
        Err("unknown window action".into())
    }

    fn execute_pomo_hit(&mut self, hit: &Hit) -> Result<Outcome, String> {
        if hit.id == "pomo:err" {
            return Err(hit.subtitle.clone());
        }
        if let Some(spec) = hit.id.strip_prefix("pomo:start:") {
            let (w, b) = crate::timer::parse_pomo_custom(spec).ok_or("invalid Pomodoro duration")?;
            let snap = crate::timer::pomo_start_custom(w, b);
            return Ok(Outcome::ClockChanged {
                toast: Some((
                    format!("Pomodoro started ({w}/{b}m)"),
                    format!("{} remaining", crate::timer::format_mmss(snap.remaining_secs)),
                )),
                keep_open: false,
            });
        }
        let keep_blade = if self.query.trim_start().starts_with("/t") {
            "/timer"
        } else {
            "/pomo"
        };
        match hit.id.as_str() {
            "pomo:toggle" => {
                let snap = crate::timer::pomo_toggle_pause();
                self.update_query(keep_blade);
                let title = if snap.paused {
                    "Pomodoro paused"
                } else {
                    "Pomodoro running"
                };
                Ok(Outcome::ClockChanged {
                    toast: Some((
                        title.into(),
                        format!(
                            "{} {} (#{})",
                            snap.phase.label(),
                            crate::timer::format_mmss(snap.remaining_secs),
                            snap.completed
                        ),
                    )),
                    keep_open: true,
                })
            }
            "pomo:skip" => {
                let ev = crate::timer::pomo_skip().ok_or("no active Pomodoro")?;
                self.update_query(keep_blade);
                Ok(Outcome::ClockChanged {
                    toast: Some((ev.title, ev.body)),
                    keep_open: true,
                })
            }
            "pomo:reset" => {
                let snap = crate::timer::pomo_reset().ok_or("no active Pomodoro")?;
                self.update_query(keep_blade);
                Ok(Outcome::ClockChanged {
                    toast: Some((
                        "Pomodoro reset".into(),
                        format!("{} paused (#0)", crate::timer::format_mmss(snap.remaining_secs)),
                    )),
                    keep_open: true,
                })
            }
            "pomo:stop" => {
                crate::timer::pomo_stop();
                self.update_query(keep_blade);
                Ok(Outcome::ClockChanged {
                    toast: Some(("Pomodoro stopped".into(), "Counter cleared".into())),
                    keep_open: false,
                })
            }
            _ => Err("unknown Pomodoro action".into()),
        }
    }

    fn execute_timer_hit(&mut self, hit: &Hit) -> Result<Outcome, String> {
        if hit.id == "timer:err" {
            return Err(hit.subtitle.clone());
        }
        if let Some(spec) = hit.id.strip_prefix("timer:start:") {
            let (secs_s, label) = spec.split_once(':').ok_or("invalid timer spec")?;
            let secs: u64 = secs_s.parse().map_err(|_| "invalid timer seconds")?;
            let snap = crate::timer::timer_start(secs, label.to_string());
            let title = if snap.label.is_empty() {
                format!("Timer started ({})", crate::timer::format_mmss(snap.remaining_secs))
            } else {
                format!("{} ({})", snap.label, crate::timer::format_mmss(snap.remaining_secs))
            };
            return Ok(Outcome::ClockChanged {
                toast: Some((title, "Countdown running".into())),
                keep_open: false,
            });
        }
        if let Some(add_s) = hit.id.strip_prefix("timer:add:") {
            let add: u64 = add_s.parse().map_err(|_| "invalid add seconds")?;
            let snap = crate::timer::timer_add(add).ok_or("no active timer")?;
            self.update_query("/timer");
            return Ok(Outcome::ClockChanged {
                toast: Some((
                    format!("Timer +{}s", add),
                    format!("{} remaining", crate::timer::format_mmss(snap.remaining_secs)),
                )),
                keep_open: true,
            });
        }
        match hit.id.as_str() {
            "timer:toggle" => {
                let snap = crate::timer::timer_toggle_pause().ok_or("no active timer")?;
                self.update_query("/timer");
                Ok(Outcome::ClockChanged {
                    toast: Some((
                        if snap.paused { "Timer paused" } else { "Timer resumed" }.into(),
                        crate::timer::format_mmss(snap.remaining_secs),
                    )),
                    keep_open: true,
                })
            }
            "timer:stop" => {
                crate::timer::timer_stop();
                self.update_query("/timer");
                Ok(Outcome::ClockChanged {
                    toast: Some(("Timer stopped".into(), "Countdown cleared".into())),
                    keep_open: false,
                })
            }
            _ => Err("unknown timer action".into()),
        }
    }

    fn execute_zoom_hit(&mut self, hit: &Hit) -> Result<Outcome, String> {
        if hit.id == "zoom:err" {
            return Err(hit.subtitle.clone());
        }
        if let Some(f) = hit.id.strip_prefix("zoom:screen:") {
            let factor = f.parse::<f32>().unwrap_or(crate::zoom::DEFAULT_SCREEN_ZOOM);
            return Ok(Outcome::ZoomAction(crate::zoom::ZoomCmd::Screen {
                factor: crate::zoom::clamp_zoom(factor),
                live: false,
            }));
        }
        if let Some(f) = hit.id.strip_prefix("zoom:live:") {
            let factor = f.parse::<f32>().unwrap_or(crate::zoom::DEFAULT_SCREEN_ZOOM);
            return Ok(Outcome::ZoomAction(crate::zoom::ZoomCmd::Screen {
                factor: crate::zoom::clamp_zoom(factor),
                live: true,
            }));
        }
        if let Some(f) = hit.id.strip_prefix("zoom:loupe:") {
            let factor = f.parse::<f32>().unwrap_or(crate::zoom::DEFAULT_LOUPE_ZOOM);
            return Ok(Outcome::ZoomAction(crate::zoom::ZoomCmd::Loupe {
                factor: crate::zoom::clamp_loupe_zoom(factor),
            }));
        }
        match hit.id.as_str() {
            "zoom:pick" => Ok(Outcome::ZoomAction(crate::zoom::ZoomCmd::PickColor)),
            "zoom:stop" => Ok(Outcome::ZoomAction(crate::zoom::ZoomCmd::Stop)),
            _ => Err("unknown zoom action".into()),
        }
    }

    pub fn selected_window_hwnd(&self) -> Option<isize> {
        self.hits
            .get(self.selected)
            .and_then(|h| h.id.strip_prefix("win:"))
            .and_then(|s| s.parse::<isize>().ok())
    }

    pub fn refresh_windows_keeping(&mut self, keep_hwnd: isize, fallback_idx: usize) {
        let q = self.query.clone();
        let caret = self.caret;
        self.engine.refresh_windows();
        self.update_query_keep_caret(&q, caret);
        let want_id = format!("win:{keep_hwnd}");
        if let Some(idx) = self.hits.iter().position(|h| h.id == want_id) {
            self.selected = idx;
        } else if !self.hits.is_empty() {
            self.selected = fallback_idx.min(self.hits.len() - 1);
        }
        self.ensure_file_scroll();
    }

    fn execute_todo(&mut self, rest: &str) -> Result<Outcome, String> {
        if rest.trim_start().starts_with('/') {
            self.set_query(&format!("/todo {}", rest.trim()));
            return Ok(Outcome::Listed(self.hits.clone()));
        }
        let (verb, arg) = parse_todo_rest(rest);
        match verb {
            "add" | "a" => {
                if arg.is_empty() {
                    return Err("todo add TITLE".into());
                }
                let t = self
                    .todos
                    .add(arg, "", Priority::Medium, Status::Pending, 0, "[]", None)
                    .map_err(|e| e.to_string())?;
                self.set_query("/todo");
                Ok(Outcome::Todo(format!("Added task #{}: {}", t.id, t.title)))
            }
            "list" | "l" | "" => {
                self.set_query("/todo");
                Ok(Outcome::Listed(self.hits.clone()))
            }
            "showall" | "all" | "show-all" => {
                self.set_query("/todo showall");
                Ok(Outcome::Listed(self.hits.clone()))
            }
            "done" | "d" => {
                let id: i64 = arg.parse().map_err(|_| "todo done ID")?;
                let t = self
                    .todos
                    .set_status(id, Status::Completed, Some(100))
                    .map_err(|e| e.to_string())?;
                Ok(Outcome::Todo(format!("Completed #{}: {}", t.id, t.title)))
            }
            "undone" | "u" => {
                let id: i64 = arg.parse().map_err(|_| "todo undone ID")?;
                let t = self
                    .todos
                    .set_status(id, Status::Pending, Some(0))
                    .map_err(|e| e.to_string())?;
                Ok(Outcome::Todo(format!("Reopened #{}: {}", t.id, t.title)))
            }
            "start" | "b" | "begin" => {
                let id: i64 = arg.parse().map_err(|_| "todo start ID")?;
                let t = self
                    .todos
                    .set_status(id, Status::InProgress, Some(1))
                    .map_err(|e| e.to_string())?;
                Ok(Outcome::Todo(format!("Started #{}: {}", t.id, t.title)))
            }
            "progress" | "p" | "%" => {
                let mut parts = arg.split_whitespace();
                let id: i64 = parts
                    .next()
                    .ok_or("todo progress ID N")?
                    .parse()
                    .map_err(|_| "todo progress ID N")?;
                let n = katana_todo::parse_percent(parts.next().unwrap_or(""))
                    .ok_or("todo progress ID N")?;
                let t = self
                    .todos
                    .set_progress(id, n)
                    .map_err(|e| e.to_string())?;
                self.set_query("/todo");
                Ok(Outcome::Todo(format!(
                    "#{} → {} ({})",
                    t.id,
                    katana_todo::format_progress(t.progress),
                    t.title
                )))
            }
            "rm" | "r" => {
                let id: i64 = arg.parse().map_err(|_| "todo rm ID")?;
                self.todos.delete(id, true).map_err(|e| e.to_string())?;
                Ok(Outcome::Todo(format!("Deleted #{id}")))
            }
            "search" | "find" | "f" => {
                self.set_query(&format!("/todo {arg}"));
                Ok(Outcome::Listed(self.hits.clone()))
            }
            other => {
                self.set_query(&format!("/todo {other} {arg}"));
                Ok(Outcome::Listed(self.hits.clone()))
            }
        }
    }

    fn execute_clip(&mut self, hit: &katana_core::Hit) -> Result<Outcome, String> {
        if hit.id == "clip:clear" {
            return self.clear_clips();
        }
        if self.dry_run {
            return Ok(Outcome::Copied(hit.title.clone()));
        }
        let id = hit
            .id
            .strip_prefix("clip:")
            .and_then(|s| s.parse::<i64>().ok());
        if crate::search::clip_hit_is_image(hit) {
            if let Some(id) = id {
                if let Ok(Some(png)) = self.clips.get_image(id) {
                    if let Ok((w, h, bgra)) = katana_shot::png_to_bgra(&png) {
                        if let Ok(dib) = katana_shot::dib_from_bgra(w, h, &bgra) {
                            let _ = crate::capture::set_clipboard_png_dib(&png, &dib);
                        }
                    }
                    return Ok(Outcome::Paste);
                }
            }
        }
        let _ = crate::capture::set_clipboard_text(&hit.title);
        Ok(Outcome::Paste)
    }

    pub fn clear_clips(&mut self) -> Result<Outcome, String> {
        let _n = self.clips.clear_all().map_err(|e| e.to_string())?;
        self.clip_preview = None;
        self.engine.recents.retain(|x| x.kind != HitKind::Clip);
        self.save_recents();
        self.set_query("/clip");
        Ok(Outcome::Listed(self.hits.clone()))
    }

    pub fn delete_selected_clip(&mut self) -> Result<Outcome, String> {
        let hit = self
            .hits
            .get(self.selected)
            .cloned()
            .ok_or_else(|| "nothing selected".to_string())?;
        if hit.id == "clip:clear" {
            return self.clear_clips();
        }
        let Some(id) = hit.id.strip_prefix("clip:").and_then(|s| s.parse::<i64>().ok()) else {
            return Err("not a clip item".into());
        };
        let ok = self.clips.delete(id).map_err(|e| e.to_string())?;
        if !ok {
            return Err("clip already gone".into());
        }
        self.clip_preview = None;
        if self.engine.recents.remove(&hit.id) {
            self.save_recents();
        }
        let q = if self.query.trim().is_empty() {
            "/clip".into()
        } else {
            self.query.clone()
        };
        self.set_query(&q);
        if self.selected >= self.hits.len() && !self.hits.is_empty() {
            self.selected = self.hits.len() - 1;
        }
        Ok(Outcome::Listed(self.hits.clone()))
    }

    fn toggle_awake(&mut self) -> Result<Outcome, String> {
        crate::keepawake::toggle();
        self.set_query("");
        Ok(Outcome::Listed(self.hits.clone()))
    }

    pub fn go_home(&mut self) {
        self.set_query("");
    }

    /// After a recording is saved: two rows, Open file and Open folder.
    pub fn offer_recording(&mut self, file: &std::path::Path, dir: &std::path::Path) {
        self.todo_input = None;
        self.tab_active = false;
        self.query.clear();
        self.caret = 0;
        self.file_scroll = 0;
        self.hits = vec![
            Hit::new(
                format!("reco:{}", file.display()),
                "Open file",
                file.display().to_string(),
                1.0,
                HitKind::File,
            ),
            Hit::new(
                format!("reco:{}", dir.display()),
                "Open folder",
                dir.display().to_string(),
                1.0,
                HitKind::File,
            ),
        ];
        self.selected = 0;
    }

    /// Step toward home. `true` = caller should hide the overlay.
    pub fn go_back(&mut self) -> bool {
        if self.composing() {
            self.cancel_todo_input();
            return false;
        }
        match crate::search::parent_query(&self.query) {
            None => true,
            Some(q) => {
                self.update_query(&q);
                false
            }
        }
    }

    pub fn prompt_text(&self) -> String {
        match &self.todo_input {
            Some(TodoInput::Add { buf }) => format!("+ {buf}"),
            Some(TodoInput::Edit { buf, .. }) => format!("edit  {buf}"),
            Some(TodoInput::Progress { buf, .. }) => format!("% {buf}"),
            None if self.query.is_empty() => String::new(),
            None => self.query.clone(),
        }
    }

    pub fn composing(&self) -> bool {
        self.todo_input.is_some()
    }

    fn todo_list_query(&self) -> String {
        let rest = self
            .query
            .trim()
            .split_once(char::is_whitespace)
            .map(|(_, r)| r.trim())
            .unwrap_or("");
        if matches!(rest, "showall" | "all" | "show-all") {
            "/todo showall".into()
        } else if rest.starts_with('/') {
            format!("/todo {rest}")
        } else {
            "/todo".into()
        }
    }

    fn selected_todo_id(&self) -> Option<i64> {
        self.hits
            .get(self.selected)
            .and_then(|h| h.id.strip_prefix("todo:"))
            .and_then(|s| s.parse().ok())
            .filter(|&id| id > 0)
    }

    pub fn begin_todo_add(&mut self) {
        self.todo_input = Some(TodoInput::Add { buf: String::new() });
        self.caret = 0;
    }

    /// Start a progress filter. `/` stays the search key; `%` still edits one task.
    pub fn begin_todo_filter(&mut self) {
        let rest = self
            .query
            .trim()
            .split_once(char::is_whitespace)
            .map(|(_, r)| r.trim())
            .unwrap_or("");
        if rest.starts_with('/') {
            return;
        }
        self.set_query("/todo /");
    }

    pub fn begin_todo_edit(&mut self) {
        let Some(id) = self.selected_todo_id() else {
            return;
        };
        let title = self
            .hits
            .get(self.selected)
            .map(|h| h.title.clone())
            .unwrap_or_default();
        self.caret = title.chars().count();
        self.todo_input = Some(TodoInput::Edit { id, buf: title });
    }

    pub fn begin_todo_progress(&mut self) {
        let Some(id) = self.selected_todo_id() else {
            return;
        };
        self.todo_input = Some(TodoInput::Progress {
            id,
            buf: String::new(),
        });
        self.caret = 0;
    }

    pub fn cancel_todo_input(&mut self) {
        self.todo_input = None;
    }

    pub fn push_todo_char(&mut self, c: char) {
        if let Some(buf) = self.todo_input.as_mut().map(|t| match t {
            TodoInput::Add { buf } | TodoInput::Edit { buf, .. } | TodoInput::Progress { buf, .. } => {
                buf
            }
        }) {
            buf.push(c);
        }
    }

    pub fn pop_todo_char(&mut self) {
        if let Some(buf) = self.todo_input.as_mut().map(|t| match t {
            TodoInput::Add { buf } | TodoInput::Edit { buf, .. } | TodoInput::Progress { buf, .. } => {
                buf
            }
        }) {
            buf.pop();
        }
    }

    pub fn commit_todo_input(&mut self) -> Result<Outcome, String> {
        let input = self.todo_input.take();
        let q = self.todo_list_query();
        match input {
            Some(TodoInput::Add { buf }) => {
                let title = buf.trim();
                if title.is_empty() {
                    self.set_query(&q);
                    return Ok(Outcome::Listed(self.hits.clone()));
                }
                let t = self
                    .todos
                    .add(title, "", Priority::Medium, Status::Pending, 0, "[]", None)
                    .map_err(|e| e.to_string())?;
                self.set_query(&q);
                Ok(Outcome::Todo(format!("Added task #{}: {}", t.id, t.title)))
            }
            Some(TodoInput::Edit { id, buf }) => {
                let title = buf.trim();
                if !title.is_empty() {
                    let _ = self
                        .todos
                        .update_fields(id, Some(title), None, None, None)
                        .map_err(|e| e.to_string())?;
                }
                self.set_query(&q);
                Ok(Outcome::Listed(self.hits.clone()))
            }
            Some(TodoInput::Progress { id, buf }) => {
                let n = katana_todo::parse_percent(buf.trim()).ok_or("progress 0–100")?;
                let t = self.todos.set_progress(id, n).map_err(|e| e.to_string())?;
                self.set_query(&q);
                Ok(Outcome::Todo(format!(
                    "#{} → {} ({})",
                    t.id,
                    katana_todo::format_progress(t.progress),
                    t.title
                )))
            }
            None => Ok(Outcome::Listed(self.hits.clone())),
        }
    }

    /// Copy the selected file, folder, or program path. No-op clipboard when `dry_run`.
    pub fn copy_selected_path(&self) -> Result<String, String> {
        let hit = self
            .hits
            .get(self.selected)
            .ok_or_else(|| "nothing selected".to_string())?;
        let path = crate::search::launch_path(hit).ok_or_else(|| "no path".to_string())?;
        if !self.dry_run {
            crate::capture::set_clipboard_text(&path)?;
        }
        Ok(path)
    }

    pub fn mark_selected_todo_done(&mut self) -> Result<Outcome, String> {
        let id = self.selected_todo_id().ok_or("no todo selected")?;
        let t = self
            .todos
            .set_status(id, Status::Completed, Some(100))
            .map_err(|e| e.to_string())?;
        let q = self.todo_list_query();
        self.set_query(&q);
        Ok(Outcome::Todo(format!("done #{} {}", t.id, t.title)))
    }

    pub fn apply_clip_history_limit(&mut self, n: usize) -> usize {
        let n = crate::persist::clamp_clip_history_limit(n);
        self.clip_history_limit = n;
        let _ = self.clips.trim_to(n);
        n
    }

    fn after_clip_write(&mut self) {
        let _ = self.clips.trim_to(self.clip_history_limit);
    }

    /// Thumbnail for the overlay (max 280×120), cached per clip id.
    pub fn clip_preview(&mut self, id: i64) -> Option<(u32, u32, Vec<u8>)> {
        if let Some((cid, w, h, ref px)) = self.clip_preview {
            if cid == id {
                return Some((w, h, px.clone()));
            }
        }
        let png = self.clips.get_image(id).ok().flatten()?;
        let (w, h, bgra) = katana_shot::png_to_bgra(&png).ok()?;
        let (tw, th) = fit_thumb(w, h, 280, 120);
        let scaled = if tw == w && th == h {
            bgra
        } else {
            katana_shot::scale_bgra(w, h, &bgra, tw, th).ok()?
        };
        self.clip_preview = Some((id, tw, th, scaled.clone()));
        Some((tw, th, scaled))
    }

    fn run_action(&mut self, action: &ResolvedAction) -> Result<Outcome, String> {
        if self.dry_run {
            return Ok(Outcome::Ran(format!("{action:?}")));
        }
        match action {
            ResolvedAction::Shell { cmdline, admin } => {
                let result = crate::exec::spawn_shell(cmdline, *admin);
                Ok(self.settle_shell(cmdline, result, false))
            }
            other => Ok(Outcome::Ran(perform(other)?)),
        }
    }

    /// Apply a detached spawn. `from_async` is the `>` path, which returns here
    /// after the message loop has already continued.
    pub(crate) fn settle_shell(
        &mut self,
        cmdline: &str,
        result: Result<(), String>,
        from_async: bool,
    ) -> Outcome {
        let still_here = !from_async || self.prompt_still_runs(cmdline);
        match result {
            Ok(()) => {
                if matches!(
                    self.engine.route_str(&self.query),
                    Route::Shell { cmdline: current, .. } if current == cmdline
                ) {
                    if let Some(h) = self.recent_candidate() {
                        self.remember(&h);
                    }
                }
                if still_here {
                    Outcome::Ran(format!("shell {cmdline}"))
                } else {
                    Outcome::Listed(self.hits.clone())
                }
            }
            Err(message) => {
                if still_here {
                    self.note_shell_error(&message);
                }
                Outcome::CmdFailed { message }
            }
        }
    }

    fn prompt_still_runs(&self, cmdline: &str) -> bool {
        match self.engine.route_str(&self.query) {
            Route::Shell { cmdline: current, .. } => current == cmdline,
            _ => self.hits.get(self.selected).is_some_and(|h| {
                h.kind == HitKind::Shell && h.title == cmdline
            }),
        }
    }

    fn note_shell_error(&mut self, message: &str) {
        self.hits = vec![Hit::new(
            "err:shell",
            "Couldn't run command",
            message.to_string(),
            1.0,
            HitKind::Shell,
        )];
        self.selected = 0;
    }

    pub fn ingest_clipboard_text(&mut self, text: &str) -> Result<Option<i64>, String> {
        let id = self.clips.record_text(text).map_err(|e| e.to_string())?;
        if id.is_some() {
            self.after_clip_write();
        }
        Ok(id)
    }

    #[allow(dead_code)]
    pub fn ingest_clipboard_image(&mut self, bytes: &[u8]) -> Result<Option<i64>, String> {
        let id = self.clips.record_image(bytes).map_err(|e| e.to_string())?;
        if id.is_some() {
            self.after_clip_write();
        }
        Ok(id)
    }

    /// Finish a capture with already-grabbed physical pixels (tests + UI).
    pub fn complete_capture(
        &mut self,
        mode: ShotMode,
        rect: PhysRect,
        bgra: &[u8],
    ) -> Result<Outcome, String> {
        if matches!(
            mode,
            ShotMode::Region | ShotMode::Window | ShotMode::Screen | ShotMode::Browser
        ) {
            self.last_region = Some(rect);
        }
        let w = rect.w.max(0) as u32;
        let h = rect.h.max(0) as u32;
        let png = png_from_bgra(w, h, bgra)?;
        let dib = dib_from_bgra(w, h, bgra)?;
        let _ = self.clips.record_image(&png);
        self.after_clip_write();
        Ok(Outcome::Shot {
            width: w,
            height: h,
            png_len: png.len(),
            dib_len: dib.len(),
        })
    }

    #[allow(dead_code)]
    pub fn shot_mode_from_query(&self) -> ShotMode {
        match self.engine.route_str(&self.query) {
            Route::Shot { mode } => mode,
            _ => parse_shot_rest(""),
        }
    }
}

/// `recents.json` keeps no clip text; fill titles from `clipboard.db` and drop
/// clips that were deleted or trimmed while Katana was closed.
fn refresh_clip_recents(recents: &mut katana_core::Recents, clips: &ClipStore) {
    let mut fresh = Vec::new();
    for x in recents.items() {
        if x.kind != HitKind::Clip {
            continue;
        }
        let item = x
            .id
            .strip_prefix("clip:")
            .and_then(|s| s.parse::<i64>().ok())
            .and_then(|id| clips.get(id).ok().flatten());
        fresh.push((x.id.clone(), item.map(crate::search::clip_hit)));
    }
    for (id, hit) in fresh {
        match hit {
            Some(h) => {
                if let Some(x) = recents.get_mut(&id) {
                    x.title = h.title;
                    x.subtitle = h.subtitle;
                }
            }
            None => {
                recents.remove(&id);
            }
        }
    }
}

fn fit_thumb(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (1, 1);
    }
    if w <= max_w && h <= max_h {
        return (w, h);
    }
    if w * max_h > h * max_w {
        (max_w, (h * max_w / w).max(1))
    } else {
        ((w * max_h / h).max(1), max_h)
    }
}

pub fn default_user_roots() -> Vec<std::path::PathBuf> {
    well_known_user_folders()
        .into_iter()
        .map(|(_, p)| p)
        .collect()
}

/// Known profile folders so `/f` can open Documents, Downloads, etc.
pub fn well_known_user_folders() -> Vec<(String, std::path::PathBuf)> {
    let mut out = Vec::new();
    let Ok(u) = std::env::var("USERPROFILE") else {
        return out;
    };
    let home = std::path::PathBuf::from(&u);
    let names = [
        ("Documents", "Documents"),
        ("Downloads", "Downloads"),
        ("Desktop", "Desktop"),
        ("Pictures", "Pictures"),
        ("Videos", "Videos"),
        ("Music", "Music"),
        ("src", "src"),
    ];
    out.push(("Home".into(), home.clone()));
    for (label, sub) in names {
        out.push((label.into(), home.join(sub)));
    }
    out.retain(|(_, p)| p.is_dir());
    out
}

pub fn well_known_folder_hits() -> Vec<Hit> {
    well_known_user_folders()
        .into_iter()
        .map(|(name, path)| folder_hit(&name, &path, 1.0))
        .collect()
}

#[allow(dead_code)]
pub fn matching_folder_hits(query: &str) -> Vec<Hit> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return well_known_folder_hits();
    }
    well_known_user_folders()
        .into_iter()
        .filter_map(|(name, path)| {
            let nl = name.to_ascii_lowercase();
            let score = if nl == q {
                1.0
            } else if nl.starts_with(&q) {
                0.97
            } else if nl.contains(&q) {
                0.8
            } else {
                return None;
            };
            Some(folder_hit(&name, &path, score))
        })
        .collect()
}

fn folder_hit(name: &str, path: &std::path::Path, score: f32) -> Hit {
    let mut h = Hit::new(
        format!("file:{}", path.display()),
        name.to_string(),
        path.display().to_string(),
        score,
        katana_core::HitKind::File,
    );
    h.type_name = Some("File folder".into());
    h.is_dir = true;
    if let Ok(meta) = std::fs::metadata(path) {
        h.modified = katana_index::mtime_unix(&meta);
    }
    h
}

pub fn crawl_roots() -> Vec<std::path::PathBuf> {
    let s = crate::persist::Settings::load(&crate::persist::settings_path());
    crawl_roots_from(&s)
}

fn crawl_roots_from(s: &crate::persist::Settings) -> Vec<std::path::PathBuf> {
    let mut roots = default_user_roots();
    for p in &s.crawl_folders {
        let pb = std::path::PathBuf::from(p.trim());
        if pb.as_os_str().is_empty() {
            continue;
        }
        if !roots.iter().any(|r| r == &pb) {
            roots.push(pb);
        }
    }
    roots
}

fn index_options_from(s: &crate::persist::Settings) -> katana_index::IndexOptions {
    katana_index::IndexOptions {
        skip_dirs: s.index_skip_dirs.clone(),
        index_dotfiles: s.index_dotfiles,
        max_depth: s.index_max_depth,
    }
}

fn user_file_index() -> katana_index::NameIndex {
    let settings = crate::persist::Settings::load(&crate::persist::settings_path());
    let roots = crawl_roots();
    let mut idx = katana_index::build_live_index_with(&roots, &index_options_from(&settings));
    for (name, path) in well_known_user_folders() {
        let modified = std::fs::metadata(&path)
            .ok()
            .as_ref()
            .and_then(katana_index::mtime_unix);
        idx.insert_meta(&name, &path.to_string_lossy(), None, true, modified);
    }
    idx
}

fn index_program_exes(idx: &mut katana_index::NameIndex, apps: &[crate::apps::AppEntry]) {
    for a in apps {
        let ext = a
            .path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        if !ext.eq_ignore_ascii_case("exe") {
            continue;
        }
        let name = a
            .path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| a.name.clone());
        let meta = std::fs::metadata(&a.path).ok();
        let size = meta.as_ref().and_then(|m| {
            if m.is_file() {
                Some(m.len())
            } else {
                None
            }
        });
        let modified = meta.as_ref().and_then(katana_index::mtime_unix);
        idx.insert_meta(&name, &a.path.to_string_lossy(), size, false, modified);
    }
}

pub fn rebuild_file_index() -> katana_index::NameIndex {
    let mut idx = user_file_index();
    index_program_exes(&mut idx, &crate::apps::collect_programs());
    idx
}

/// Heavy work: crawl folders + programs. Call off the UI thread.
pub fn build_indexes() -> (
    NameIndex,
    Vec<crate::apps::AppEntry>,
    Vec<crate::bookmarks::Bookmark>,
) {
    let apps = crate::apps::collect_programs();
    let mut files = user_file_index();
    index_program_exes(&mut files, &apps);
    let bookmarks = crate::bookmarks::load_browser_bookmarks();
    (files, apps, bookmarks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use katana_index::rebuild_paths;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "katana-ln-{name}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn launch() -> Launcher {
        let dir = tmp("app");
        std::fs::create_dir_all(&dir).unwrap();
        let files = rebuild_paths(
            'C',
            &[
                katana_index::MftRow {
                    fid: 1,
                    parent_fid: 1,
                    name: ".".into(),
                    is_dir: true,
                },
                katana_index::MftRow {
                    fid: 2,
                    parent_fid: 1,
                    name: "docs".into(),
                    is_dir: true,
                },
                katana_index::MftRow {
                    fid: 3,
                    parent_fid: 2,
                    name: "invoice.pdf".into(),
                    is_dir: false,
                },
            ],
        );
        Launcher::open(&dir.join("t.db"), &dir.join("c.db"), files, true).unwrap()
    }

    #[test]
    fn type_g_rust_executes_google_url() {
        let mut l = launch();
        let hits = l.set_query("g rust crates");
        assert!(!hits.is_empty());
        match l.execute_query("g rust crates").unwrap() {
            Outcome::Ran(s) => {
                assert!(
                    s.contains("google.com/search?q=rust%20crates") || s.contains("OpenUrl"),
                    "{s}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn recents_cycle_on_home_and_complete_while_typing() {
        let mut l = launch();
        assert!(l.footer().is_none(), "no history yet: plain home");
        l.execute_query("g rust lifetimes").unwrap();
        l.execute_query("g rust").unwrap();
        l.execute_query("=2+2").unwrap(); // calc is not history
        l.set_query("");
        let ids: Vec<_> = l.hits.iter().take(2).map(|h| h.id.as_str()).collect();
        assert_eq!(ids, ["run:g rust", "run:g rust lifetimes"], "newest first on home");
        assert!(l.hits.iter().any(|h| h.id == "cmd:/todo"), "commands stay under recents");
        assert!(l.footer().unwrap().contains("tab next"));
        l.cycle_selection(false);
        assert_eq!(l.selected, 1);
        l.cycle_selection(true);
        l.cycle_selection(true);
        assert_eq!(l.selected, l.hits.len() - 1, "Shift+Tab wraps to the end");

        l.set_query("g r");
        assert_eq!(l.inline_completion().as_deref(), Some("ust"));
        assert!(l.accept_completion());
        assert_eq!(l.query, "g rust");
        assert_eq!(l.caret, 6);
        // The keyword row stays first; the longer earlier run sits under it.
        assert_eq!(l.hits[0].id, "kw:g");
        assert_eq!(l.hits[1].id, "run:g rust lifetimes");
        l.selected = 1;
        match l.execute_current().unwrap() {
            Outcome::Ran(s) => assert!(s.contains("rust%20lifetimes"), "{s}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(l.engine.recents.items()[0].id, "run:g rust lifetimes");
        assert_eq!(l.engine.recents.len(), 2, "replay does not duplicate");
        l.set_query("/k g");
        assert!(l.inline_completion().is_none(), "no ghost inside / blades");
    }

    #[test]
    fn recent_app_ranks_first_and_completes() {
        let mut l = launch();
        let code = Hit::new(
            "app:C:\\Apps\\Code.exe",
            "Visual Studio Code",
            "Application",
            0.4,
            HitKind::App,
        );
        l.hits = vec![code];
        l.selected = 0;
        assert!(matches!(l.execute_current(), Ok(Outcome::Ran(_))), "launch records it");
        l.set_query("vi");
        assert_eq!(l.hits[0].id, "app:C:\\Apps\\Code.exe", "{:?}", l.hits);
        assert!(is_recent_hit(&l.hits[0]));
        assert_eq!(l.inline_completion().as_deref(), Some("sual Studio Code"));
        l.set_query("code");
        assert_eq!(l.hits[0].title, "Visual Studio Code", "word prefix also ranks it first");
        assert!(l.inline_completion().is_none(), "ghost only for a true prefix");
        l.caret = 1;
        assert!(l.inline_completion().is_none(), "caret not at end");
    }

    #[test]
    fn pasted_clips_join_recents_and_follow_deletes() {
        let mut l = launch();
        l.ingest_clipboard_text("ssh rajiv@build-box").unwrap();
        l.ingest_clipboard_text("other").unwrap();
        l.set_query("/clip");
        l.selected = l.hits.iter().position(|h| h.title.starts_with("ssh ")).unwrap();
        l.execute_current().unwrap();
        l.set_query("");
        assert_eq!(l.hits[0].title, "ssh rajiv@build-box");
        assert_eq!(l.hits[0].kind, HitKind::Clip);
        l.set_query("ssh");
        assert_eq!(l.hits[0].kind, HitKind::Clip, "clip type-ahead: {:?}", l.hits);
        assert!(l.inline_completion().is_none(), "clip text is never ghosted into the prompt");
        // Deleting the clip in /clip drops it from recents too.
        l.set_query("/clip ssh");
        l.selected = 0;
        l.delete_selected_clip().unwrap();
        assert!(l.engine.recents.is_empty());
        l.set_query("");
        assert!(l.hits.iter().all(|h| !is_recent_hit(h)), "{:?}", l.hits);
    }

    #[test]
    fn delete_forgets_a_recent_and_history_survives_restart() {
        let dir = tmp("recents-disk");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recents.json");
        {
            let mut l = launch();
            l.recents_path = Some(path.clone());
            l.execute_query("g one").unwrap();
            l.execute_query("g two").unwrap();
            l.set_query("");
            l.selected = 0;
            assert!(l.forget_selected_recent());
            assert_eq!(l.hits[0].id, "run:g one");
            l.selected = l.hits.iter().position(|h| h.id == "cmd:/todo").unwrap();
            assert!(!l.forget_selected_recent(), "commands are not history");
        }
        let back = crate::persist::load_recents(&path);
        let ids: Vec<_> = back.items().iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["run:g one"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn todo_add_hits_same_store_as_list() {
        let mut l = launch();
        match l.execute_query("/todo add Buy milk").unwrap() {
            Outcome::Todo(s) => {
                assert!(s.contains("Buy milk"), "{s}");
                assert!(s.contains("#1"), "{s}");
            }
            other => panic!("{other:?}"),
        }
        let listed = l.todos.list_active().unwrap();
        assert_eq!(listed[0].title, "Buy milk");
        l.execute_query("/todo done 1").unwrap();
        assert_eq!(l.todos.get(1).unwrap().unwrap().status, "completed");
    }

    #[test]
    fn todo_progress_updates_percent_and_status() {
        let mut l = launch();
        l.execute_query("/todo add Draft docs").unwrap();
        match l.execute_query("/todo progress 1 40").unwrap() {
            Outcome::Todo(s) => assert!(s.contains("40%"), "{s}"),
            other => panic!("{other:?}"),
        }
        let t = l.todos.get(1).unwrap().unwrap();
        assert_eq!(t.progress, 40);
        assert_eq!(t.status, "in_progress");
        l.execute_query("/todo progress 1 100").unwrap();
        let t = l.todos.get(1).unwrap().unwrap();
        assert_eq!((t.progress, t.status.as_str()), (100, "completed"));
    }

    #[test]
    fn todo_overlay_add_edit_done_and_showall() {
        let mut l = launch();
        l.set_query("/todo");
        l.begin_todo_add();
        for c in "Write docs".chars() {
            l.push_todo_char(c);
        }
        l.commit_todo_input().unwrap();
        assert_eq!(l.todos.list_active().unwrap()[0].title, "Write docs");
        assert!(!l.composing());

        l.set_query("/todo");
        l.begin_todo_edit();
        l.pop_todo_char();
        l.pop_todo_char();
        l.pop_todo_char();
        l.pop_todo_char();
        for c in "note".chars() {
            l.push_todo_char(c);
        }
        l.commit_todo_input().unwrap();
        assert_eq!(l.todos.get(1).unwrap().unwrap().title, "Write note");
        assert_eq!(l.todos.get(1).unwrap().unwrap().status, "pending");

        l.set_query("/todo");
        l.mark_selected_todo_done().unwrap();
        l.set_query("/todo");
        assert!(
            !l.hits.iter().any(|h| h.title.contains("Write note")),
            "done items leave the default list: {:?}",
            l.hits
        );
        l.set_query("/todo showall");
        assert!(
            l.hits.iter().any(|h| h.title.contains("Write note")),
            "showall includes completed: {:?}",
            l.hits
        );
        l.set_query("/clip");
        l.go_home();
        assert!(l.query.is_empty());
        assert!(l.hits.iter().any(|h| h.id == "cmd:/todo"));
    }

    #[test]
    fn paste_after_keyword_and_todo_progress_filter() {
        let mut l = launch();
        l.set_query("g");
        assert!(l.paste_keyword_arg("rust crates\r\n& calc"));
        assert_eq!(l.query, "g rust crates & calc");
        let ran = l.execute_current().unwrap();
        match ran {
            Outcome::Ran(s) => {
                assert!(s.contains("OpenUrl"), "{s}");
                assert!(s.contains("%26"), "{s}");
                assert!(!s.contains("Shell"), "{s}");
            }
            other => panic!("{other:?}"),
        }
        l.set_query("ps");
        assert!(!l.paste_keyword_arg("Get-Process"));
        assert_eq!(l.query, "ps");
        l.set_query("> notepad");
        assert!(!l.paste_keyword_arg("calc"));
        assert_eq!(l.query, "> notepad");

        l.set_query("/todo");
        l.begin_todo_add();
        l.paste_keyword_arg("Ship it");
        l.commit_todo_input().unwrap();
        l.set_query("/todo");
        l.mark_selected_todo_done().unwrap();
        l.set_query("/todo");
        assert!(
            !l.hits.iter().any(|h| h.title == "Ship it"),
            "completed leaves the default list"
        );
        l.begin_todo_filter();
        assert_eq!(l.query, "/todo /");
        l.insert_at_caret('1');
        l.insert_at_caret('0');
        l.insert_at_caret('0');
        assert_eq!(l.query, "/todo /100");
        assert!(
            l.hits.iter().any(|h| h.title == "Ship it"),
            "filter /100 shows completed: {:?}",
            l.hits
        );
        l.set_query("/todo /0..10");
        assert!(l.hits.iter().all(|h| h.title != "Ship it"));
        l.begin_todo_filter();
        assert_eq!(l.query, "/todo /0..10", "a second slash does not reset the filter");
    }

    #[test]
    fn go_back_steps_through_blade_then_home() {
        let mut l = launch();
        l.set_query("/clip secret");
        assert!(!l.go_back());
        assert_eq!(l.query, "/clip");
        assert!(!l.go_back());
        assert!(l.query.is_empty());
        assert!(l.go_back(), "home Esc hides");
        l.set_query("/todo showall");
        assert!(!l.go_back());
        assert_eq!(l.query, "/todo");
        l.begin_todo_add();
        assert!(l.composing());
        assert!(!l.go_back());
        assert!(!l.composing());
        assert_eq!(l.query, "/todo");
    }

    #[test]
    fn clip_clear_wipes_history() {
        let mut l = launch();
        assert!(l.ingest_clipboard_text("alpha").unwrap().is_some());
        assert!(l.ingest_clipboard_text("beta").unwrap().is_some());
        l.set_query("/clip");
        assert!(l.hits.iter().any(|h| h.title.contains("alpha")), "{:?}", l.hits);
        l.execute_query("/clip clear").unwrap();
        l.set_query("/clip");
        assert!(
            !l.hits.iter().any(|h| h.title.contains("alpha") || h.title.contains("beta")),
            "{:?}",
            l.hits
        );
        assert!(l.hits.iter().any(|h| h.id == "clip:clear"));
    }

    #[test]
    fn clip_enter_dry_run_copies_payload() {
        let mut l = launch();
        l.ingest_clipboard_text("paste-me").unwrap();
        l.set_query("/clip");
        l.selected = l
            .hits
            .iter()
            .position(|h| h.title.contains("paste-me"))
            .unwrap();
        match l.execute_current().unwrap() {
            Outcome::Copied(s) => assert!(s.contains("paste-me"), "{s}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rec_menu_starts_and_stops() {
        let mut l = launch();
        l.set_query("/rec");
        let titles: Vec<_> = l.hits.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Record full screen", "Record region", "Stop recording"]
        );
        assert_eq!(
            crate::search::row_detail(&l.hits[0]),
            "H.264 MP4 · monitor under the cursor"
        );
        match l.execute_current().unwrap() {
            Outcome::NeedRecord(RecAction::Screen) => {}
            other => panic!("{other:?}"),
        }
        l.set_query("/rec");
        l.selected = 1;
        match l.execute_current().unwrap() {
            Outcome::NeedRecord(RecAction::Region) => {}
            other => panic!("{other:?}"),
        }
        match l.execute_query("/rec stop").unwrap() {
            Outcome::NeedRecord(RecAction::Stop) => {}
            other => panic!("{other:?}"),
        }
        match l.execute_query("/record region").unwrap() {
            Outcome::NeedRecord(RecAction::Region) => {}
            other => panic!("{other:?}"),
        }
        l.offer_recording(
            std::path::Path::new(r"C:\Users\A\Videos\Katana\Katana-20261126-014507.mp4"),
            std::path::Path::new(r"C:\Users\A\Videos\Katana"),
        );
        assert_eq!(l.hits[0].title, "Open file");
        assert_eq!(l.hits[1].title, "Open folder");
        assert!(l.footer().unwrap().contains("open"));
        match l.execute_current().unwrap() {
            Outcome::Ran(s) => assert!(s.contains("Katana-20261126-014507.mp4"), "{s}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn shot_short_commands_need_capture() {
        let mut l = launch();
        match l.execute_query("/sr").unwrap() {
            Outcome::NeedCapture(ShotMode::Region) => {}
            other => panic!("{other:?}"),
        }
        match l.execute_query("/sw").unwrap() {
            Outcome::NeedCapture(ShotMode::Window) => {}
            other => panic!("{other:?}"),
        }
        match l.execute_query("/sf").unwrap() {
            Outcome::NeedCapture(ShotMode::Browser) => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn clip_ingest_dedups_and_is_searchable() {
        let mut l = launch();
        assert!(l.ingest_clipboard_text("secret-token").unwrap().is_some());
        assert!(l.ingest_clipboard_text("secret-token").unwrap().is_none());
        l.set_query("/clip secret");
        assert!(
            l.hits.iter().any(|h| h.title.contains("secret-token")),
            "{:?}",
            l.hits
        );
    }

    #[test]
    fn capture_writes_png_dib_and_remembers_region() {
        let mut l = launch();
        let rect = PhysRect {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
            dpi: 96,
        };
        let bgra = [0u8, 0, 255, 255, 0, 255, 0, 255];
        let out = l
            .complete_capture(ShotMode::Region, rect, &bgra)
            .unwrap();
        match out {
            Outcome::Shot {
                width,
                height,
                png_len,
                dib_len,
            } => {
                assert_eq!((width, height), (2, 1));
                assert!(png_len > 8);
                assert_eq!(dib_len, 40 + 8);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(l.last_region.unwrap().w, 2);
        let clips = l.clips.list(5).unwrap();
        let img = clips.iter().find(|c| c.kind == "image").expect("image clip");
        assert_eq!((img.width, img.height), (Some(2), Some(1)));
        l.set_query("/clip");
        assert!(
            l.hits
                .iter()
                .any(|h| h.kind == katana_core::HitKind::Clip && h.title.contains("2×1")),
            "{:?}",
            l.hits
        );
    }

    #[test]
    fn file_search_uses_reconstructed_mft_path() {
        let mut l = launch();
        l.set_query("/f invoice");
        assert!(
            l.hits
                .iter()
                .any(|h| crate::search::launch_path(h).as_deref() == Some(r"C:\docs\invoice.pdf")),
            "{:?}",
            l.hits
        );
        match l.execute_current().unwrap() {
            Outcome::Ran(s) => assert!(s.contains("invoice.pdf"), "{s}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn awake_command_toggles_session_flag() {
        let mut l = launch();
        let start = crate::keepawake::is_on();
        match l.execute_query("/awake").unwrap() {
            Outcome::Listed(_) => {
                let hits = l.set_query("/");
                assert!(
                    hits.iter().any(|h| h.id == "cmd:/awake"),
                    "{:?}",
                    hits.iter().map(|h| &h.id).collect::<Vec<_>>()
                );
            }
            other => panic!("{other:?}"),
        }
        assert_ne!(crate::keepawake::is_on(), start);
        crate::keepawake::set(start);
    }

    #[test]
    fn copy_selected_file_path() {
        let mut l = launch();
        l.set_query("/f invoice");
        let path = l.copy_selected_path().unwrap();
        assert!(path.ends_with("invoice.pdf"), "{path}");
        l.selected = 99;
        assert!(l.copy_selected_path().is_err());
    }

    #[test]
    fn file_hotkey_query_has_trailing_space_and_sorts() {
        let mut l = launch();
        l.engine.files.insert_full("zeta.bin", r"C:\docs\zeta.bin", Some(9000), false);
        l.engine.files.insert_full("alpha.bin", r"C:\docs\alpha.bin", Some(50), false);
        l.set_query("/f ");
        assert_eq!(l.query, "/f ");
        l.set_query("/f *.bin");
        l.cycle_file_sort(crate::search::FileSort::Name);
        assert_eq!(l.hits[0].title, "alpha.bin");
        l.cycle_file_sort(crate::search::FileSort::Name);
        assert_eq!(l.hits[0].title, "zeta.bin");
        l.cycle_file_sort(crate::search::FileSort::Size);
        assert_eq!(l.hits[0].title, "zeta.bin", "size defaults to largest first");
    }

    #[test]
    fn caret_edits_middle_of_file_query_and_scrolls() {
        let mut l = launch();
        l.set_query("/f hello");
        assert_eq!(l.caret, 8);
        l.move_caret(-5);
        assert_eq!(l.caret, 3);
        l.insert_at_caret('X');
        assert_eq!(l.query, "/f Xhello");
        l.backspace_at_caret();
        assert_eq!(l.query, "/f hello");
        l.caret_home();
        l.delete_at_caret();
        assert_eq!(l.query, "f hello");
        for i in 0..30 {
            l.engine.files.insert_full(
                &format!("item{i:02}.txt"),
                &format!(r"C:\docs\item{i:02}.txt"),
                Some(i as u64),
                false,
            );
        }
        l.set_query("/f item");
        assert!(l.hits.len() > crate::search::FILE_PAGE);
        l.selected = 12;
        l.ensure_file_scroll();
        assert_eq!(l.file_scroll, 12 + 1 - crate::search::FILE_PAGE);
        l.scroll_files_by(-2);
        assert!(l.file_scroll < 5);
    }

    #[test]
    fn clip_and_todo_lists_scroll_like_files() {
        let mut l = launch();
        l.clip_history_limit = 40;
        for i in 0..30 {
            assert!(l.ingest_clipboard_text(&format!("clip-item-{i}")).unwrap().is_some());
        }
        l.set_query("/clip");
        assert!(l.hits.len() > crate::search::FILE_PAGE, "hits={}", l.hits.len());
        l.selected = 12;
        l.ensure_file_scroll();
        assert_eq!(l.file_scroll, 12 + 1 - crate::search::FILE_PAGE);
        l.scroll_files_by(3);
        assert!(l.file_scroll >= 3);

        for i in 0..20 {
            l.todos
                .add(
                    &format!("task-{i}"),
                    "",
                    katana_todo::Priority::Medium,
                    katana_todo::Status::Pending,
                    0,
                    "[]",
                    None,
                )
                .unwrap();
        }
        l.set_query("/todo");
        assert!(l.hits.len() > crate::search::FILE_PAGE, "todo hits={}", l.hits.len());
        l.selected = 15;
        l.ensure_file_scroll();
        assert_eq!(l.file_scroll, 15 + 1 - crate::search::FILE_PAGE);
        l.page_files(true);
        assert!(l.selected > 15);
        assert!(l.file_scroll > 0);
    }

    #[test]
    fn window_hits_dispatch_and_go_back_cleanly() {
        let mut l = launch();
        l.set_query("/win chrome");
        assert!(!l.go_back());
        assert_eq!(l.query, "/win");
        assert!(!l.go_back());
        assert!(l.query.is_empty());

        l.set_query("/alpha 70");
        assert!(!l.go_back());
        assert_eq!(l.query, "/alpha");
        assert!(!l.go_back());
        assert!(l.query.is_empty());

        l.set_query("/pin");
        assert!(!l.go_back());
        assert!(l.query.is_empty());

        // Direct hit execution in dry-run mode
        l.query = "/win".into();
        l.hits = vec![Hit::new("win:1234", "Editor", "100% · Code.exe", 1.0, katana_core::HitKind::Window)];
        l.selected = 0;
        assert_eq!(l.selected_window_hwnd(), Some(1234));
        match l.execute_current().unwrap() {
            Outcome::FocusWindow(1234) => {}
            other => panic!("{other:?}"),
        }

        l.query = "/pin".into();
        l.hits = vec![Hit::new("winpin:1234", "Pin on top", "↵ keep window always on top", 1.0, katana_core::HitKind::Window)];
        l.selected = 0;
        match l.execute_current().unwrap() {
            Outcome::Ran(s) => assert_eq!(s, "toggle_topmost:1234"),
            other => panic!("{other:?}"),
        }

        l.query = "/alpha 70".into();
        l.hits = vec![Hit::new("winalpha:1234:70", "Set opacity 70%", "↵ apply", 1.0, katana_core::HitKind::Window)];
        l.selected = 0;
        match l.execute_current().unwrap() {
            Outcome::Ran(s) => assert_eq!(s, "set_opacity:1234:70"),
            other => panic!("{other:?}"),
        }

        // /win snapshot populates on entry, clears on leave & on_hide
        l.update_query("/win");
        assert!(l.engine.win_snapshot.is_some());
        l.update_query("/win zzz");
        assert!(l.engine.win_snapshot.is_some());
        l.on_hide();
        assert!(l.engine.win_snapshot.is_none());
        assert!(l.clip_preview.is_none());
    }

    #[test]
    fn folder_enter_drills_in_and_shift_enter_opens_explorer() {
        let root = tmp("browse-ln");
        let sub = root.join("SubFolder");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("notes.txt");
        std::fs::write(&file, b"hello").unwrap();

        let mut l = launch();
        l.engine.files.insert_full("SubFolder", &sub.to_string_lossy(), None, true);
        l.set_query("/f SubFolder");
        // Enter on folder drills in inside Katana instead of opening Explorer
        match l.execute_current().unwrap() {
            Outcome::Listed(hits) => {
                assert!(l.query.starts_with("/f "), "{}", l.query);
                assert!(l.query.ends_with('\\'), "{}", l.query);
                assert_eq!(hits[0].id, "dir:..");
                assert!(hits.iter().any(|h| h.title == "notes.txt"), "{hits:?}");
            }
            other => panic!("expected inline folder browse, got {other:?}"),
        }

        // Shift+Enter on file targets Explorer with exact file path
        l.selected = l.hits.iter().position(|h| h.title == "notes.txt").unwrap();
        match l.execute_in_explorer().unwrap() {
            Outcome::Ran(s) => assert!(s.starts_with("explorer:") && s.ends_with("notes.txt"), "{s}"),
            other => panic!("{other:?}"),
        }

        // Shift+Enter on `dir:..` opens the currently browsed folder in Explorer
        l.selected = 0;
        match l.execute_in_explorer().unwrap() {
            Outcome::Ran(s) => assert!(s.starts_with("explorer:") && s.contains("SubFolder"), "{s}"),
            other => panic!("{other:?}"),
        }

        // Enter on `dir:..` steps up to parent folder inside Katana
        match l.execute_current().unwrap() {
            Outcome::Listed(_) => {
                assert!(l.query.contains(&root.file_name().unwrap().to_string_lossy().to_string()), "{}", l.query);
                assert!(!l.query.contains("SubFolder"), "{}", l.query);
            }
            other => panic!("expected parent browse, got {other:?}"),
        }

        l.on_hide();
        assert!(l.engine.browse_cache.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dry_run_shell_does_not_fail() {
        let mut l = launch();
        match l.execute_query("> exit 1").unwrap() {
            Outcome::Ran(s) => assert!(s.contains("exit 1") || s.contains("Shell"), "{s}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn shell_elevate_only_on_bang() {
        let mut l = launch();
        match l.execute_query("> echo hi").unwrap() {
            Outcome::Ran(s) => assert!(s.contains("elevate: false") || s.contains("echo hi"), "{s}"),
            other => panic!("{other:?}"),
        }
        match l.execute_query(">! diskpart").unwrap() {
            Outcome::Ran(s) => assert!(s.contains("elevate: true") || s.contains("admin: true"), "{s}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn clip_history_limit_drops_oldest_unpinned() {
        let mut l = launch();
        l.clip_history_limit = 3;
        for t in ["one", "two", "three", "four"] {
            assert!(l.ingest_clipboard_text(t).unwrap().is_some());
        }
        let titles: Vec<String> = l
            .clips
            .list(10)
            .unwrap()
            .into_iter()
            .filter_map(|c| c.text)
            .collect();
        assert_eq!(l.clips.count().unwrap(), 3);
        assert!(titles.contains(&"four".into()));
        assert!(!titles.contains(&"one".into()), "{titles:?}");
    }

    #[test]
    fn apply_clip_history_limit_trims_existing() {
        let mut l = launch();
        l.clip_history_limit = 50;
        for i in 0..15 {
            l.ingest_clipboard_text(&format!("item-{i}")).unwrap();
        }
        assert_eq!(l.clips.count().unwrap(), 15);
        assert_eq!(l.apply_clip_history_limit(10), 10);
        assert_eq!(l.clips.count().unwrap(), 10);
        let titles: Vec<String> = l
            .clips
            .list(20)
            .unwrap()
            .into_iter()
            .filter_map(|c| c.text)
            .collect();
        assert!(titles.contains(&"item-14".into()), "{titles:?}");
        assert!(!titles.contains(&"item-0".into()), "{titles:?}");
    }

    #[test]
    fn clip_preview_returns_scaled_thumbnail() {
        let mut l = launch();
        let small = png_from_bgra(40, 10, &vec![80u8; 40 * 10 * 4]).unwrap();
        let sid = l.ingest_clipboard_image(&small).unwrap().unwrap();
        let (tw, th, px) = l.clip_preview(sid).expect("small thumb");
        assert_eq!((tw, th), (40, 10), "do not upscale");
        assert_eq!(px.len(), 40 * 10 * 4);

        let big = png_from_bgra(400, 200, &vec![40u8; 400 * 200 * 4]).unwrap();
        let bid = l.ingest_clipboard_image(&big).unwrap().unwrap();
        let (tw, th, px) = l.clip_preview(bid).expect("big thumb");
        assert!(tw <= 280 && th <= 120, "{tw}x{th}");
        assert_eq!(px.len(), (tw * th * 4) as usize);
        let again = l.clip_preview(bid).unwrap();
        assert_eq!((again.0, again.1), (tw, th));
    }

    #[test]
    fn tab_completes_keywords_and_restores_last() {
        let mut l = launch();
        l.set_query("you");
        assert!(l.tab_complete(false));
        assert_eq!(l.query, "youtube ");
        l.execute_current().unwrap();
        assert_eq!(l.last_keyword.as_deref(), Some("youtube"));

        l.set_query("");
        assert!(l.tab_complete(false));
        assert_eq!(l.query, "youtube ");

        l.set_query("g");
        assert!(l.tab_complete(false));
        assert_eq!(l.query, "g ");
        assert!(l.tab_complete(false));
        assert_eq!(l.query, "gh ");
        assert!(l.tab_complete(true));
        assert_eq!(l.query, "g ");

        l.set_query("/f invoice");
        assert!(!l.tab_complete(false));
        assert_eq!(l.query, "/f invoice");
        l.set_query("g rust");
        assert!(!l.tab_complete(false));
        assert_eq!(l.query, "g rust");
    }

    #[test]
    fn tab_key_cycles_recents_and_still_completes_keywords() {
        let mut l = launch();
        l.execute_query("g rust lifetimes").unwrap();
        l.execute_query("youtube").unwrap();
        l.set_query("");
        assert!(l.hits.iter().any(is_recent_hit));
        // History is on screen, so Tab walks it instead of inserting the last keyword.
        l.handle_tab(false);
        assert_eq!(l.query, "");
        assert_eq!(l.selected, 1);
        l.handle_tab(true);
        assert_eq!(l.selected, 0);

        l.set_query("g r");
        assert_eq!(l.inline_completion().as_deref(), Some("ust lifetimes"));
        l.handle_tab(false);
        assert_eq!(l.query, "g rust lifetimes");

        l.set_query("you");
        l.handle_tab(false);
        assert_eq!(l.query, "youtube ");
        l.set_query("g");
        l.handle_tab(false);
        assert_eq!(l.query, "g ");
        l.handle_tab(false);
        assert_eq!(l.query, "gh ", "a second Tab cycles keyword matches");

        // No history: empty Tab still restores the last keyword.
        l.set_query("");
        while l.forget_selected_recent() {}
        l.set_query("");
        assert!(l.hits.iter().all(|h| !is_recent_hit(h)));
        l.handle_tab(false);
        assert_eq!(l.query, "youtube ");
    }

    #[test]
    fn file_index_options_follow_settings() {
        let mut s = crate::persist::Settings::default();
        assert!(
            !s.index_skip_dirs
                .iter()
                .any(|d| d.eq_ignore_ascii_case("target")),
            "default settings must not hide target/"
        );
        s.index_skip_dirs = vec!["Keep-Out".into()];
        s.index_dotfiles = false;
        s.index_max_depth = 7;
        let opts = super::index_options_from(&s);
        assert_eq!(opts.skip_dirs, vec!["Keep-Out".to_string()]);
        assert!(!opts.index_dotfiles);
        assert_eq!(opts.max_depth, 7);
    }

    fn launch_live() -> Launcher {
        let dir = tmp("live");
        std::fs::create_dir_all(&dir).unwrap();
        Launcher::open(
            &dir.join("t.db"),
            &dir.join("c.db"),
            katana_index::NameIndex::new(),
            false,
        )
        .unwrap()
    }

    #[test]
    fn greater_than_powershell_does_not_run_on_enter() {
        let mut l = launch_live();
        l.set_query(">powershell");
        assert_eq!(l.hits[0].subtitle, "Run command");
        let started = std::time::Instant::now();
        match l.execute_current().unwrap() {
            Outcome::PendingShell { cmdline, admin } => {
                assert_eq!(cmdline, "powershell");
                assert!(!admin);
            }
            other => panic!("{other:?}"),
        }
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "Enter blocked: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn run_command_miss_shows_an_error_row_quickly() {
        let mut l = launch_live();
        let started = std::time::Instant::now();
        match l.execute_query("> katana-missing-cmd-zzzy").unwrap() {
            Outcome::PendingShell { cmdline, admin } => {
                assert!(!admin);
                let result = crate::exec::spawn_shell(&cmdline, admin);
                assert!(
                    started.elapsed() < std::time::Duration::from_secs(2),
                    "{:?}",
                    started.elapsed()
                );
                match l.settle_shell(&cmdline, result, true) {
                    Outcome::CmdFailed { message } => {
                        assert!(message.contains("not found"), "{message}");
                        assert!(message.contains("katana-missing-cmd-zzzy"), "{message}");
                    }
                    other => panic!("{other:?}"),
                }
                assert_eq!(l.hits[0].title, "Couldn't run command");
                assert!(
                    l.hits[0].subtitle.contains("not found"),
                    "{}",
                    l.hits[0].subtitle
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    #[cfg_attr(windows, ignore = "spawns a #!/bin/sh script; Unix-only")]
    fn run_command_spawn_returns_before_the_child_exits() {
        let dir = tmp("sleep");
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("katana-launch-sleep");
        std::fs::write(&script, "#!/bin/sh\nsleep 8\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut l = launch_live();
        let q = format!(">{}", script.display());
        let started = std::time::Instant::now();
        match l.execute_query(&q).unwrap() {
            Outcome::PendingShell { cmdline, admin } => {
                let result = crate::exec::spawn_shell(&cmdline, admin);
                assert!(
                    started.elapsed() < std::time::Duration::from_secs(2),
                    "spawn blocked: {:?}",
                    started.elapsed()
                );
                assert!(result.is_ok(), "{result:?}");
                assert!(matches!(
                    l.settle_shell(&cmdline, result, true),
                    Outcome::Ran(_)
                ));
            }
            other => panic!("{other:?}"),
        }
        let _ = std::process::Command::new("pkill")
            .args(["-f", "katana-launch-sleep"])
            .status();
    }
}
