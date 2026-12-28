//! Keywords + settings on disk (`%APPDATA%\Katana`).

use std::fs;
use std::path::{Path, PathBuf};

use katana_core::{default_keywords, HitKind, Keyword, RecentItem, Recents, RECENTS_CAP};
use serde::{Deserialize, Serialize};

pub fn data_dir() -> PathBuf {
    if let Ok(p) = std::env::var("APPDATA") {
        return PathBuf::from(p).join("Katana");
    }
    PathBuf::from(".").join(".katana")
}

pub fn keywords_path() -> PathBuf {
    data_dir().join("shortcuts.toml")
}

pub fn settings_path() -> PathBuf {
    data_dir().join("config.toml")
}

pub fn recents_path() -> PathBuf {
    data_dir().join("recents.json")
}

/// One remembered item on disk. Clip rows keep only the clip id: the text
/// stays in `clipboard.db`, so clearing clipboard history also clears it here.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecentSer {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    subtitle: String,
    kind: String,
    #[serde(default)]
    is_dir: bool,
    #[serde(default)]
    type_name: Option<String>,
    #[serde(default)]
    used_at: u64,
    #[serde(default = "one")]
    uses: u32,
}

fn one() -> u32 {
    1
}

#[derive(Serialize, Deserialize, Default)]
struct RecentFile {
    #[serde(default)]
    recent: Vec<RecentSer>,
}

fn kind_name(k: HitKind) -> &'static str {
    match k {
        HitKind::Keyword => "keyword",
        HitKind::App => "app",
        HitKind::Todo => "todo",
        HitKind::Clip => "clip",
        HitKind::File => "file",
        HitKind::Calc => "calc",
        HitKind::Shell => "shell",
        HitKind::Shot => "shot",
        HitKind::Window => "window",
    }
}

fn kind_from_name(s: &str) -> Option<HitKind> {
    Some(match s {
        "keyword" => HitKind::Keyword,
        "app" => HitKind::App,
        "clip" => HitKind::Clip,
        "file" => HitKind::File,
        "shell" => HitKind::Shell,
        _ => return None,
    })
}

/// Missing or broken file = empty history (never an error on startup).
pub fn load_recents(path: &Path) -> Recents {
    let Ok(raw) = fs::read_to_string(path) else {
        return Recents::default();
    };
    let Ok(file) = serde_json::from_str::<RecentFile>(&raw) else {
        return Recents::default();
    };
    let items = file
        .recent
        .into_iter()
        .filter_map(|r| {
            Some(RecentItem {
                kind: kind_from_name(&r.kind)?,
                id: r.id,
                title: r.title,
                subtitle: r.subtitle,
                is_dir: r.is_dir,
                type_name: r.type_name,
                used_at: r.used_at,
                uses: r.uses.max(1),
            })
        })
        .collect();
    Recents::from_items(items, RECENTS_CAP)
}

pub fn save_recents(path: &Path, recents: &Recents) -> Result<(), String> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let file = RecentFile {
        recent: recents
            .items()
            .iter()
            .map(|x| {
                let clip = x.kind == HitKind::Clip;
                RecentSer {
                    id: x.id.clone(),
                    title: if clip { String::new() } else { x.title.clone() },
                    subtitle: if clip { String::new() } else { x.subtitle.clone() },
                    kind: kind_name(x.kind).into(),
                    is_dir: x.is_dir,
                    type_name: x.type_name.clone(),
                    used_at: x.used_at,
                    uses: x.uses,
                }
            })
            .collect(),
    };
    let raw = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, raw).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    /// Global hotkey that opens `/clip`. Default Win+Alt+C.
    #[serde(default = "default_clip_hotkey")]
    pub clip_hotkey: String,
    /// Global hotkey that opens `/f`. Default Win+Alt+Space.
    #[serde(default = "default_files_hotkey")]
    pub files_hotkey: String,
    /// Global hotkey that toggles Always-on-Top on the active window. Default Win+Alt+T.
    #[serde(default = "default_pin_hotkey")]
    pub pin_hotkey: String,
    /// Global hotkey that steps active window opacity down. Default Win+Alt+Down.
    #[serde(default = "default_opacity_down_hotkey")]
    pub opacity_down_hotkey: String,
    /// Global hotkey that steps active window opacity up. Default Win+Alt+Up.
    #[serde(default = "default_opacity_up_hotkey")]
    pub opacity_up_hotkey: String,
    /// Opacity step percentage for global hotkeys (5..=25). Default 10.
    #[serde(default = "default_opacity_step")]
    pub opacity_step: u8,
    /// Restore modified window topmost/opacity state when Katana exits. Default true.
    #[serde(default = "default_true")]
    pub restore_windows_on_exit: bool,
    /// Global hotkey that toggles screen recording. Default Ctrl+Alt+R.
    #[serde(default = "default_rec_hotkey")]
    pub rec_hotkey: String,
    /// Capture frame rate. Clamped to 1..=60; 0 or a missing key is 30.
    #[serde(default = "default_rec_fps")]
    pub rec_fps: u32,
    /// WASAPI loopback of the default speakers. Off unless set.
    #[serde(default)]
    pub rec_audio_system: bool,
    /// Default microphone. Off unless set.
    #[serde(default)]
    pub rec_audio_mic: bool,
    /// Folder for MP4s. Empty uses `%USERPROFILE%\Videos\Katana`.
    #[serde(default)]
    pub rec_output_dir: String,
    /// Global hotkey that toggles Pomodoro start/pause. Default Win+Alt+P.
    #[serde(default = "default_pomo_hotkey")]
    pub pomo_hotkey: String,
    /// Global hotkey that toggles fullscreen screen zoom. Default Ctrl+Alt+1.
    #[serde(default = "default_zoom_hotkey")]
    pub zoom_hotkey: String,
    /// Global hotkey that toggles floating cursor loupe. Default Ctrl+Alt+2.
    #[serde(default = "default_loupe_hotkey")]
    pub loupe_hotkey: String,
    /// Pomodoro focus duration in minutes (1..=180). Default 25.
    #[serde(default = "default_pomo_work_mins")]
    pub pomo_work_mins: u32,
    /// Pomodoro short break in minutes (1..=60). Default 5.
    #[serde(default = "default_pomo_short_mins")]
    pub pomo_short_mins: u32,
    /// Pomodoro long break in minutes (1..=90). Default 15.
    #[serde(default = "default_pomo_long_mins")]
    pub pomo_long_mins: u32,
    /// Focus sessions per cycle before long break (1..=12). Default 4.
    #[serde(default = "default_pomo_cycles")]
    pub pomo_cycles: u32,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default = "default_true")]
    pub save_shots: bool,
    /// Extra folders to walk for Explorer-style file search (name/size/type).
    #[serde(default)]
    pub crawl_folders: Vec<String>,
    /// Directory names `/f` does not enter. Missing from config uses
    /// [`katana_index::default_index_skip_dirs`]. An explicit empty list walks
    /// every directory. `target` is not a default, so `target/release/*.exe`
    /// under an indexed root is searchable. Extensions are never filtered.
    #[serde(default = "default_index_skip_dirs")]
    pub index_skip_dirs: Vec<String>,
    /// Index file and folder names that start with `.`.
    #[serde(default = "default_true")]
    pub index_dotfiles: bool,
    /// How many directory levels under each index root `/f` walks (clamped 1–64).
    #[serde(default = "default_index_max_depth")]
    pub index_max_depth: u8,
    /// Max clipboard history items. Oldest unpinned clips are dropped.
    #[serde(default = "default_clip_history_limit")]
    pub clip_history_limit: usize,
    /// Last keyword name run from the prompt. Empty Tab restores it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_keyword: String,
}

pub const CLIP_HISTORY_CHOICES: &[usize] = &[25, 50, 100, 200, 500];

fn default_clip_history_limit() -> usize {
    100
}

pub fn clamp_clip_history_limit(n: usize) -> usize {
    n.clamp(10, 1000)
}

pub fn clip_history_choice_index(n: usize) -> i32 {
    CLIP_HISTORY_CHOICES
        .iter()
        .position(|&c| c == n)
        .or_else(|| {
            CLIP_HISTORY_CHOICES
                .iter()
                .enumerate()
                .min_by_key(|(_, &c)| c.abs_diff(n))
                .map(|(i, _)| i)
        })
        .unwrap_or(2) as i32
}

pub fn clip_history_limit_from_index(i: i32) -> usize {
    CLIP_HISTORY_CHOICES
        .get(i as usize)
        .copied()
        .unwrap_or(default_clip_history_limit())
}

fn default_hotkey() -> String {
    "alt+space".into()
}

fn default_clip_hotkey() -> String {
    "win+alt+c".into()
}

fn default_files_hotkey() -> String {
    "win+alt+space".into()
}

fn default_pin_hotkey() -> String {
    "win+alt+t".into()
}

fn default_opacity_down_hotkey() -> String {
    "win+alt+down".into()
}

fn default_opacity_up_hotkey() -> String {
    "win+alt+up".into()
}

fn default_opacity_step() -> u8 {
    10
}

pub fn clamp_opacity_step(n: u8) -> u8 {
    n.clamp(5, 25)
}

fn default_rec_hotkey() -> String {
    "ctrl+alt+r".into()
}

fn default_rec_fps() -> u32 {
    30
}

fn default_pomo_hotkey() -> String {
    "win+alt+p".into()
}

fn default_zoom_hotkey() -> String {
    "ctrl+alt+1".into()
}

fn default_loupe_hotkey() -> String {
    "ctrl+alt+2".into()
}

fn default_pomo_work_mins() -> u32 {
    25
}

fn default_pomo_short_mins() -> u32 {
    5
}

fn default_pomo_long_mins() -> u32 {
    15
}

fn default_pomo_cycles() -> u32 {
    4
}

pub fn clamp_pomo_work_mins(n: u32) -> u32 {
    n.clamp(1, 180)
}

pub fn clamp_pomo_short_mins(n: u32) -> u32 {
    n.clamp(1, 60)
}

pub fn clamp_pomo_long_mins(n: u32) -> u32 {
    n.clamp(1, 90)
}

pub fn clamp_pomo_cycles(n: u32) -> u32 {
    n.clamp(1, 12)
}

/// `0` means "use the default". Anything else is clamped to 1..=60.
pub fn clamp_rec_fps(n: u32) -> u32 {
    if n == 0 {
        default_rec_fps()
    } else {
        n.clamp(1, 60)
    }
}

pub const HK_ALT: u32 = 0x0001;
pub const HK_CTRL: u32 = 0x0002;
pub const HK_SHIFT: u32 = 0x0004;
pub const HK_WIN: u32 = 0x0008;
pub const HK_NOREPEAT: u32 = 0x4000;

/// Parse `win+alt+c` / `alt+space` into (RegisterHotKey modifiers, virtual-key).
pub fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let trimmed = s.trim();
    let (prefix, trailing_plus) = if let Some(p) = trimmed.strip_suffix('+') {
        if p.trim_end().ends_with('+') || p.is_empty() {
            (p, true)
        } else {
            (trimmed, false)
        }
    } else {
        (trimmed, false)
    };
    let mut mods = 0u32;
    let mut key: Option<u32> = None;
    for part in prefix.split('+') {
        let p = part.trim().to_ascii_lowercase();
        if p.is_empty() {
            continue;
        }
        match p.as_str() {
            "alt" | "menu" => mods |= HK_ALT,
            "ctrl" | "control" => mods |= HK_CTRL,
            "shift" => mods |= HK_SHIFT,
            "win" | "super" | "meta" | "windows" => mods |= HK_WIN,
            "space" => key = Some(0x20),
            "printscreen" | "prtsc" | "snapshot" => key = Some(0x2C),
            "up" => key = Some(0x26),
            "down" => key = Some(0x28),
            "left" => key = Some(0x25),
            "right" => key = Some(0x27),
            "plus" | "=" | "equal" => key = Some(0xBB),
            "minus" | "-" => key = Some(0xBD),
            "[" => key = Some(0xDB),
            "]" => key = Some(0xDD),
            one if one.len() == 1 => {
                let c = one.chars().next()?.to_ascii_uppercase();
                if c.is_ascii_alphanumeric() {
                    key = Some(c as u32);
                }
            }
            _ => return None,
        }
    }
    if trailing_plus {
        if key.is_some() {
            return None;
        }
        key = Some(0xBB);
    }
    let vk = key?;
    Some((mods | HK_NOREPEAT, vk))
}

fn default_true() -> bool {
    true
}

fn default_index_skip_dirs() -> Vec<String> {
    katana_index::default_index_skip_dirs()
}

fn default_index_max_depth() -> u8 {
    katana_index::DEFAULT_INDEX_MAX_DEPTH
}

pub fn clamp_index_max_depth(n: u8) -> u8 {
    n.clamp(1, 64)
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: default_hotkey(),
            clip_hotkey: default_clip_hotkey(),
            files_hotkey: default_files_hotkey(),
            pin_hotkey: default_pin_hotkey(),
            opacity_down_hotkey: default_opacity_down_hotkey(),
            opacity_up_hotkey: default_opacity_up_hotkey(),
            opacity_step: default_opacity_step(),
            restore_windows_on_exit: true,
            rec_hotkey: default_rec_hotkey(),
            rec_fps: default_rec_fps(),
            rec_audio_system: false,
            rec_audio_mic: false,
            rec_output_dir: String::new(),
            pomo_hotkey: default_pomo_hotkey(),
            zoom_hotkey: default_zoom_hotkey(),
            loupe_hotkey: default_loupe_hotkey(),
            pomo_work_mins: default_pomo_work_mins(),
            pomo_short_mins: default_pomo_short_mins(),
            pomo_long_mins: default_pomo_long_mins(),
            pomo_cycles: default_pomo_cycles(),
            autostart: false,
            save_shots: true,
            crawl_folders: Vec::new(),
            index_skip_dirs: default_index_skip_dirs(),
            index_dotfiles: true,
            index_max_depth: default_index_max_depth(),
            clip_history_limit: default_clip_history_limit(),
            last_keyword: String::new(),
        }
    }
}

/// `Pictures\Katana` — where screenshots land.
pub fn shot_dir() -> PathBuf {
    if let Ok(user) = std::env::var("USERPROFILE") {
        return PathBuf::from(user).join("Pictures").join("Katana");
    }
    data_dir().join("shots")
}

pub fn next_shot_path() -> PathBuf {
    let dir = shot_dir();
    let _ = fs::create_dir_all(&dir);
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    dir.join(format!("Katana-{secs}.png"))
}

/// Local calendar fields used in `Katana-YYYYMMDD-HHMMSS.mp4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecStamp {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

pub fn rec_filename(stamp: RecStamp) -> String {
    format!(
        "Katana-{:04}{:02}{:02}-{:02}{:02}{:02}.mp4",
        stamp.year, stamp.month, stamp.day, stamp.hour, stamp.minute, stamp.second
    )
}

/// Empty `configured` is `%USERPROFILE%\Videos\Katana`.
pub fn rec_dir_from_setting(configured: &str) -> PathBuf {
    let t = configured.trim();
    if !t.is_empty() {
        return PathBuf::from(t);
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        if !home.is_empty() {
            return PathBuf::from(home).join("Videos").join("Katana");
        }
    }
    data_dir().join("videos")
}

/// `dir/Katana-YYYYMMDD-HHMMSS.mp4`, or `…-2.mp4` when that name is taken.
pub fn rec_output_path(dir: &Path, stamp: RecStamp) -> PathBuf {
    let base = rec_filename(stamp);
    let first = dir.join(&base);
    if !first.exists() {
        return first;
    }
    let stem = base.trim_end_matches(".mp4");
    for n in 2..1000 {
        let path = dir.join(format!("{stem}-{n}.mp4"));
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("{stem}-{}.mp4", std::process::id()))
}

#[cfg(windows)]
pub fn local_rec_stamp() -> RecStamp {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }
    extern "system" {
        fn GetLocalTime(out: *mut SystemTime);
    }
    let mut t = std::mem::MaybeUninit::<SystemTime>::uninit();
    unsafe {
        GetLocalTime(t.as_mut_ptr());
        let t = t.assume_init();
        RecStamp {
            year: t.year as i32,
            month: t.month as u32,
            day: t.day as u32,
            hour: t.hour as u32,
            minute: t.minute as u32,
            second: t.second as u32,
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut s: Self = toml::from_str(&raw).unwrap_or_default();
        s.clip_history_limit = clamp_clip_history_limit(s.clip_history_limit);
        s.opacity_step = clamp_opacity_step(s.opacity_step);
        s.index_max_depth = clamp_index_max_depth(s.index_max_depth);
        s.index_skip_dirs = s
            .index_skip_dirs
            .into_iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .collect();
        s.rec_fps = clamp_rec_fps(s.rec_fps);
        s.pomo_work_mins = clamp_pomo_work_mins(s.pomo_work_mins);
        s.pomo_short_mins = clamp_pomo_short_mins(s.pomo_short_mins);
        s.pomo_long_mins = clamp_pomo_long_mins(s.pomo_long_mins);
        s.pomo_cycles = clamp_pomo_cycles(s.pomo_cycles);
        s
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let raw = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(path, raw).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KeywordSer {
    names: Vec<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    args: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    steps: Option<Vec<String>>,
}

impl From<&Keyword> for KeywordSer {
    fn from(k: &Keyword) -> Self {
        Self {
            names: k.names.clone(),
            url: k.url.clone(),
            path: k.path.clone(),
            args: k.args.clone(),
            command: k.command.clone(),
            steps: k.steps.clone(),
        }
    }
}

impl From<KeywordSer> for Keyword {
    fn from(k: KeywordSer) -> Self {
        Keyword {
            names: k.names,
            url: k.url,
            path: k.path,
            args: k.args,
            command: k.command,
            steps: k.steps,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct KeywordFile {
    #[serde(default)]
    keyword: Vec<KeywordSer>,
}

pub fn load_keywords(path: &Path) -> Vec<Keyword> {
    let Ok(raw) = fs::read_to_string(path) else {
        return default_keywords();
    };
    match toml::from_str::<KeywordFile>(&raw) {
        Ok(f) if !f.keyword.is_empty() => f.keyword.into_iter().map(Keyword::from).collect(),
        _ => default_keywords(),
    }
}

pub fn save_keywords(path: &Path, kws: &[Keyword]) -> Result<(), String> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let file = KeywordFile {
        keyword: kws.iter().map(KeywordSer::from).collect(),
    };
    let raw = toml::to_string_pretty(&file).map_err(|e| e.to_string())?;
    fs::write(path, raw).map_err(|e| e.to_string())
}

pub fn folder_keywords() -> Vec<Keyword> {
    crate::launcher::well_known_user_folders()
        .into_iter()
        .filter_map(|(label, path)| {
            let aliases = match label.as_str() {
                "Documents" => vec!["documents".into(), "mydocs".into()],
                "Downloads" => vec!["downloads".into(), "dl".into()],
                "Desktop" => vec!["desktop".into()],
                "Pictures" => vec!["pictures".into(), "pics".into()],
                "Videos" => vec!["videos".into()],
                "Music" => vec!["music".into()],
                "Home" => vec!["home".into()],
                _ => return None,
            };
            Some(Keyword {
                names: aliases,
                url: None,
                path: Some(path.to_string_lossy().into_owned()),
                args: None,
                steps: None,
                command: None,
            })
        })
        .collect()
}

pub fn merge_folder_keywords(kws: &mut Vec<Keyword>) -> bool {
    let mut added = false;
    for extra in folder_keywords() {
        let clash = extra
            .names
            .iter()
            .any(|n| kws.iter().any(|k| k.matches(n)));
        if !clash {
            kws.push(extra);
            added = true;
        }
    }
    added
}

pub fn ensure_keyword_file() -> Vec<Keyword> {
    let path = keywords_path();
    let legacy = data_dir().join("keywords.toml");
    if !path.exists() && legacy.exists() {
        let _ = fs::rename(&legacy, &path);
    }
    let mut kws = if !path.exists() {
        default_keywords()
    } else {
        load_keywords(&path)
    };
    if merge_folder_keywords(&mut kws) {
        let _ = save_keywords(&path, &kws);
    } else if !path.exists() {
        let _ = save_keywords(&path, &kws);
    }
    kws
}

#[cfg(windows)]
pub fn set_autostart(on: bool) -> Result<(), String> {
    use windows::core::w;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegSetValueExW, HKEY_CURRENT_USER, REG_SZ,
    };
    unsafe {
        let mut key = Default::default();
        let status = RegCreateKeyW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            &mut key,
        );
        if status != ERROR_SUCCESS {
            return Err(format!("reg open {status:?}"));
        }
        let result = if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let val = exe.to_string_lossy();
            let bytes: Vec<u8> = val
                .encode_utf16()
                .chain([0])
                .flat_map(|u| u.to_le_bytes())
                .collect();
            let s = RegSetValueExW(key, w!("Katana"), 0, REG_SZ, Some(&bytes));
            if s != ERROR_SUCCESS {
                Err(format!("reg set {s:?}"))
            } else {
                Ok(())
            }
        } else {
            let _ = RegDeleteValueW(key, w!("Katana"));
            Ok(())
        };
        let _ = RegCloseKey(key);
        result
    }
}

#[cfg(not(windows))]
pub fn set_autostart(_on: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "katana-persist-{name}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn keywords_roundtrip_preserves_url_and_names() {
        let dir = tmp("kw");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("keywords.toml");
        let mut kws = default_keywords();
        kws.push(Keyword {
            names: vec!["jira".into()],
            url: Some("https://jira.example/browse/$P$".into()),
            path: None,
            args: None,
            steps: None,
            command: None,
        });
        save_keywords(&path, &kws).unwrap();
        let loaded = load_keywords(&path);
        let j = loaded.iter().find(|k| k.matches("jira")).unwrap();
        assert_eq!(j.url.as_deref(), Some("https://jira.example/browse/$P$"));
        let g = loaded.iter().find(|k| k.matches("g")).unwrap();
        assert!(g.url.as_deref().unwrap().contains("google"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn recents_roundtrip_keeps_order_and_drops_clip_text() {
        use katana_core::Hit;
        let dir = tmp("recents");
        let path = dir.join("recents.json");
        let mut r = Recents::default();
        r.touch(&Hit::new("app:C:\\Code.exe", "Visual Studio Code", "Application", 1.0, HitKind::App), 10);
        r.touch(&Hit::new("clip:7", "my secret paste", "text", 1.0, HitKind::Clip), 11);
        r.touch(&Hit::new("run:g rust", "g rust", "keyword", 1.0, HitKind::Keyword), 12);
        save_recents(&path, &r).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("my secret paste"), "clip text stays in clipboard.db");
        let back = load_recents(&path);
        let ids: Vec<_> = back.items().iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["run:g rust", "clip:7", "app:C:\\Code.exe"]);
        assert_eq!(back.items()[2].title, "Visual Studio Code");
        assert_eq!(back.items()[1].kind, HitKind::Clip);
        fs::write(&path, "not json").unwrap();
        assert!(load_recents(&path).is_empty());
        assert!(load_recents(&dir.join("missing.json")).is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_roundtrip() {
        let dir = tmp("cfg");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let s = Settings {
            hotkey: "alt+space".into(),
            clip_hotkey: "win+alt+c".into(),
            files_hotkey: "win+alt+space".into(),
            pin_hotkey: "win+alt+t".into(),
            opacity_down_hotkey: "win+alt+down".into(),
            opacity_up_hotkey: "win+alt+up".into(),
            opacity_step: 15,
            restore_windows_on_exit: false,
            rec_hotkey: "ctrl+alt+r".into(),
            rec_fps: 30,
            rec_audio_system: false,
            rec_audio_mic: false,
            rec_output_dir: String::new(),
            pomo_hotkey: "win+alt+p".into(),
            zoom_hotkey: "ctrl+alt+1".into(),
            loupe_hotkey: "ctrl+alt+2".into(),
            pomo_work_mins: 50,
            pomo_short_mins: 10,
            pomo_long_mins: 20,
            pomo_cycles: 3,
            autostart: true,
            save_shots: true,
            crawl_folders: vec![r"C:\src".into()],
            index_skip_dirs: katana_index::default_index_skip_dirs(),
            index_dotfiles: true,
            index_max_depth: katana_index::DEFAULT_INDEX_MAX_DEPTH,
            clip_history_limit: 50,
            last_keyword: "g".into(),
        };
        s.save(&path).unwrap();
        let loaded = Settings::load(&path);
        assert_eq!(loaded, s);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_files_use_defaults() {
        let p = tmp("missing").join("nope.toml");
        assert!(!load_keywords(&p).is_empty());
        assert_eq!(Settings::load(&p).hotkey, "alt+space");
        assert_eq!(Settings::load(&p).clip_hotkey, "win+alt+c");
        assert_eq!(Settings::load(&p).files_hotkey, "win+alt+space");
        assert_eq!(Settings::load(&p).pin_hotkey, "win+alt+t");
        assert_eq!(Settings::load(&p).opacity_down_hotkey, "win+alt+down");
        assert_eq!(Settings::load(&p).opacity_up_hotkey, "win+alt+up");
        assert_eq!(Settings::load(&p).opacity_step, 10);
        assert!(Settings::load(&p).restore_windows_on_exit);
        assert_eq!(Settings::load(&p).rec_hotkey, "ctrl+alt+r");
        assert_eq!(Settings::load(&p).rec_fps, 30);
        assert!(!Settings::load(&p).rec_audio_system);
        assert!(!Settings::load(&p).rec_audio_mic);
        assert!(Settings::load(&p).rec_output_dir.is_empty());
        assert_eq!(Settings::load(&p).pomo_hotkey, "win+alt+p");
        assert_eq!(Settings::load(&p).zoom_hotkey, "ctrl+alt+1");
        assert_eq!(Settings::load(&p).loupe_hotkey, "ctrl+alt+2");
        assert_eq!(Settings::load(&p).pomo_work_mins, 25);
        assert_eq!(Settings::load(&p).pomo_short_mins, 5);
        assert_eq!(Settings::load(&p).pomo_long_mins, 15);
        assert_eq!(Settings::load(&p).pomo_cycles, 4);
        assert!(Settings::default().save_shots);
        assert_eq!(Settings::load(&p).clip_history_limit, 100);
        assert!(Settings::load(&p).last_keyword.is_empty());
        let defaults = Settings::load(&p);
        assert!(defaults.index_dotfiles);
        assert_eq!(defaults.index_max_depth, katana_index::DEFAULT_INDEX_MAX_DEPTH);
        assert!(defaults.index_skip_dirs.iter().any(|d| d == "node_modules"));
        assert!(!defaults
            .index_skip_dirs
            .iter()
            .any(|d| d.eq_ignore_ascii_case("target")));
    }

    #[test]
    fn index_skip_list_can_be_cleared_or_clamped() {
        let dir = tmp("idx-cfg");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(
            &path,
            "index_skip_dirs = []\nindex_dotfiles = false\nindex_max_depth = 0\n",
        )
        .unwrap();
        let s = Settings::load(&path);
        assert!(
            s.index_skip_dirs.is_empty(),
            "explicit empty list is not the defaults"
        );
        assert!(!s.index_dotfiles);
        assert_eq!(s.index_max_depth, 1);
        fs::write(
            &path,
            "index_max_depth = 200\nindex_skip_dirs = [\" keep-out \", \"\"]\n",
        )
        .unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.index_max_depth, 64);
        assert_eq!(s.index_skip_dirs, vec!["keep-out".to_string()]);
        assert!(s.index_dotfiles, "missing index_dotfiles stays on");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_config_loads_window_defaults_and_clamps_step() {
        let dir = tmp("legacy-win");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, "hotkey = \"alt+space\"\n").unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.pin_hotkey, "win+alt+t");
        assert_eq!(s.opacity_down_hotkey, "win+alt+down");
        assert_eq!(s.opacity_up_hotkey, "win+alt+up");
        assert_eq!(s.opacity_step, 10);
        assert!(s.restore_windows_on_exit);

        fs::write(&path, "opacity_step = 1\n").unwrap();
        assert_eq!(Settings::load(&path).opacity_step, 5);
        fs::write(&path, "opacity_step = 90\n").unwrap();
        assert_eq!(Settings::load(&path).opacity_step, 25);
        assert_eq!(clamp_opacity_step(0), 5);
        assert_eq!(clamp_opacity_step(12), 12);
        assert_eq!(clamp_opacity_step(40), 25);
        assert_eq!(s.pomo_hotkey, "win+alt+p");
        assert_eq!(s.zoom_hotkey, "ctrl+alt+1");
        assert_eq!(s.loupe_hotkey, "ctrl+alt+2");
        fs::write(
            &path,
            "pomo_work_mins = 0\npomo_short_mins = 99\npomo_long_mins = 999\npomo_cycles = 0\n",
        )
        .unwrap();
        let p = Settings::load(&path);
        assert_eq!(p.pomo_work_mins, 1);
        assert_eq!(p.pomo_short_mins, 60);
        assert_eq!(p.pomo_long_mins, 90);
        assert_eq!(p.pomo_cycles, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clip_history_limit_clamps_and_maps_combo() {
        assert_eq!(clamp_clip_history_limit(0), 10);
        assert_eq!(clamp_clip_history_limit(5000), 1000);
        assert_eq!(clip_history_limit_from_index(0), 25);
        assert_eq!(clip_history_limit_from_index(2), 100);
        assert_eq!(clip_history_choice_index(100), 2);
        assert_eq!(clip_history_choice_index(50), 1);
        let dir = tmp("clip-lim");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, "hotkey = \"alt+space\"\nclip_history_limit = 3\n").unwrap();
        assert_eq!(Settings::load(&path).clip_history_limit, 10);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn merge_folder_keywords_adds_downloads() {
        let mut kws = default_keywords();
        let n = kws.len();
        let _ = merge_folder_keywords(&mut kws);
        if std::env::var("USERPROFILE").is_ok() {
            assert!(kws.len() >= n);
            assert!(
                kws.iter().any(|k| k.matches("downloads") || k.matches("documents")),
                "{:?}",
                kws.iter().flat_map(|k| k.names.clone()).collect::<Vec<_>>()
            );
        }
        let before = kws.len();
        assert!(!merge_folder_keywords(&mut kws));
        assert_eq!(kws.len(), before);
    }

    #[test]
    fn parse_hotkey_win_alt_defaults() {
        let (m, vk) = parse_hotkey("win+alt+c").unwrap();
        assert_eq!(vk, b'C' as u32);
        assert_eq!(m & HK_WIN, HK_WIN);
        assert_eq!(m & HK_ALT, HK_ALT);
        let (m2, vk2) = parse_hotkey("win+alt+space").unwrap();
        assert_eq!(vk2, 0x20);
        assert_eq!(m2 & HK_WIN, HK_WIN);
        let (m3, vk3) = parse_hotkey("alt+space").unwrap();
        assert_eq!(vk3, 0x20);
        assert_eq!(m3 & HK_ALT, HK_ALT);
        assert_eq!(m3 & HK_WIN, 0);
        let (m4, vk4) = parse_hotkey("ctrl+alt+r").unwrap();
        assert_eq!(vk4, b'R' as u32);
        assert_eq!(m4 & HK_CTRL, HK_CTRL);
        assert_eq!(m4 & HK_ALT, HK_ALT);
        assert_eq!(m4 & HK_SHIFT, 0);
        assert_eq!(m4 & HK_WIN, 0);
        assert!(parse_hotkey("nope").is_none());
    }

    #[test]
    fn parse_hotkey_window_controls() {
        let (mt, vkt) = parse_hotkey("win+alt+t").unwrap();
        assert_eq!(vkt, b'T' as u32);
        assert_eq!(mt & (HK_WIN | HK_ALT | HK_NOREPEAT), HK_WIN | HK_ALT | HK_NOREPEAT);

        let (mu, vku) = parse_hotkey("win+alt+up").unwrap();
        assert_eq!(vku, 0x26);
        assert_eq!(mu & (HK_WIN | HK_ALT), HK_WIN | HK_ALT);

        assert_eq!(parse_hotkey("win+alt+down").unwrap().1, 0x28);
        assert_eq!(parse_hotkey("win+alt+left").unwrap().1, 0x25);
        assert_eq!(parse_hotkey("win+alt+right").unwrap().1, 0x27);
        assert_eq!(parse_hotkey("win+alt+plus").unwrap().1, 0xBB);
        assert_eq!(parse_hotkey("win+alt++").unwrap().1, 0xBB);
        assert_eq!(
            parse_hotkey("win+alt++").unwrap().0 & (HK_WIN | HK_ALT),
            HK_WIN | HK_ALT
        );
        assert_eq!(parse_hotkey("win + alt + +").unwrap().1, 0xBB);
        assert_eq!(parse_hotkey("win+alt+=").unwrap().1, 0xBB);
        assert_eq!(parse_hotkey("win+alt+equal").unwrap().1, 0xBB);
        assert_eq!(parse_hotkey("win+alt+minus").unwrap().1, 0xBD);
        assert_eq!(parse_hotkey("win+alt+-").unwrap().1, 0xBD);
        assert_eq!(parse_hotkey("win+alt+[").unwrap().1, 0xDB);
        assert_eq!(parse_hotkey("win+alt+]").unwrap().1, 0xDD);
        assert!(parse_hotkey("win+alt+").is_none());
    }

    #[test]
    fn rec_settings_parse_and_clamp_fps() {
        let dir = tmp("rec-cfg");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(
            &path,
            r#"
hotkey = "alt+space"
rec_hotkey = "ctrl+shift+r"
rec_fps = 24
rec_audio_system = true
rec_audio_mic = false
rec_output_dir = "D:\\Captures"
"#,
        )
        .unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.rec_hotkey, "ctrl+shift+r");
        assert_eq!(s.rec_fps, 24);
        assert!(s.rec_audio_system);
        assert!(!s.rec_audio_mic);
        assert_eq!(s.rec_output_dir, r"D:\Captures");
        fs::write(&path, "rec_fps = 0\n").unwrap();
        assert_eq!(Settings::load(&path).rec_fps, 30);
        fs::write(&path, "rec_fps = 120\n").unwrap();
        assert_eq!(Settings::load(&path).rec_fps, 60);
        assert_eq!(clamp_rec_fps(1), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rec_filename_and_collision() {
        let stamp = RecStamp {
            year: 2026,
            month: 11,
            day: 26,
            hour: 1,
            minute: 45,
            second: 7,
        };
        assert_eq!(rec_filename(stamp), "Katana-20261126-014507.mp4");
        let dir = tmp("rec-name");
        fs::create_dir_all(&dir).unwrap();
        let first = rec_output_path(&dir, stamp);
        assert_eq!(first.file_name().unwrap(), "Katana-20261126-014507.mp4");
        fs::write(&first, b"x").unwrap();
        let second = rec_output_path(&dir, stamp);
        assert_eq!(
            second.file_name().unwrap(),
            "Katana-20261126-014507-2.mp4"
        );
        assert_eq!(
            rec_dir_from_setting(r"D:\Captures"),
            PathBuf::from(r"D:\Captures")
        );
        let fallback = rec_dir_from_setting("  ");
        let shown = fallback.to_string_lossy();
        assert!(
            shown.contains("Katana") || shown.ends_with("videos"),
            "{shown}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn shot_path_is_under_pictures_katana() {
        let p = next_shot_path();
        assert!(p.extension().and_then(|e| e.to_str()) == Some("png"));
        assert!(
            p.to_string_lossy().contains("Katana"),
            "expected Pictures\\\\Katana, got {}",
            p.display()
        );
    }
}
