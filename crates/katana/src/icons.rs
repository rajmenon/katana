//! Lazy, bounded two-tier Windows Shell icon cache (extension/stock + per-path LRU).
//! Zero startup cost: icons are resolved only when visible rows paint.

use std::collections::HashMap;
use std::sync::Mutex;

const EXT_CACHE_CAP: usize = 64;
const PATH_CACHE_CAP: usize = 128;
const PATH_HIDE_KEEP: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StockKind {
    Folder,
    File,
    App,
    Web,
    Shield,
}

impl StockKind {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn cache_key(self) -> &'static str {
        match self {
            StockKind::Folder => "__stock:folder",
            StockKind::File => "__stock:file",
            StockKind::App => "__stock:app",
            StockKind::Web => "__stock:web",
            StockKind::Shield => "__stock:shield",
        }
    }
}

/// RAII guard for UI-thread STA COM initialization required by `SHGetFileInfoW`.
pub struct ComGuard {
    #[cfg(windows)]
    should_uninit: bool,
}

/// Initialize STA COM on the current thread (needed for `.lnk` & special-folder shell icons).
pub fn init_com() -> ComGuard {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{S_FALSE, S_OK};
        use windows::Win32::System::Com::{
            CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        ComGuard {
            should_uninit: hr == S_OK || hr == S_FALSE,
        }
    }
    #[cfg(not(windows))]
    {
        ComGuard {}
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.should_uninit {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[derive(Debug)]
struct LruCache<V> {
    cap: usize,
    tick: u64,
    entries: HashMap<String, (u64, V)>,
}

impl<V: Copy> LruCache<V> {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            tick: 0,
            entries: HashMap::new(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn get(&mut self, key: &str) -> Option<V> {
        let t = self.next_tick();
        let entry = self.entries.get_mut(key)?;
        entry.0 = t;
        Some(entry.1)
    }

    fn insert(&mut self, key: String, val: V, mut on_evict: impl FnMut(V)) {
        let t = self.next_tick();
        if let Some(old) = self.entries.insert(key, (t, val)) {
            on_evict(old.1);
            return;
        }
        while self.entries.len() > self.cap {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
            {
                if let Some((_, evicted)) = self.entries.remove(&oldest_key) {
                    on_evict(evicted);
                }
            } else {
                break;
            }
        }
    }

    fn trim_to(&mut self, max_len: usize, mut on_evict: impl FnMut(V)) {
        if self.entries.len() <= max_len {
            return;
        }
        let drop_count = self.entries.len() - max_len;
        let mut by_age: Vec<(u64, String)> = self
            .entries
            .iter()
            .map(|(k, (ts, _))| (*ts, k.clone()))
            .collect();
        by_age.sort_unstable_by_key(|(ts, _)| *ts);
        for (_, k) in by_age.into_iter().take(drop_count) {
            if let Some((_, evicted)) = self.entries.remove(&k) {
                on_evict(evicted);
            }
        }
        self.entries.shrink_to_fit();
    }

    fn clear(&mut self, mut on_evict: impl FnMut(V)) {
        for (_, (_, v)) in self.entries.drain() {
            on_evict(v);
        }
        self.entries.shrink_to_fit();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

struct IconStore {
    ext_cache: LruCache<isize>,
    path_cache: LruCache<isize>,
}

impl IconStore {
    fn new() -> Self {
        Self {
            ext_cache: LruCache::new(EXT_CACHE_CAP),
            path_cache: LruCache::new(PATH_CACHE_CAP),
        }
    }
}

static STORE: Mutex<Option<IconStore>> = Mutex::new(None);

fn with_store<R>(f: impl FnOnce(&mut IconStore) -> R) -> R {
    let mut g = STORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let store = g.get_or_insert_with(IconStore::new);
    f(store)
}

fn destroy_raw_icon(raw: isize) {
    if raw == 0 {
        return;
    }
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
        let _ = DestroyIcon(HICON(raw as *mut _));
    }
}

/// Strip extended-length prefix (`\\?\`) while preserving UNC semantics.
fn strip_win_prefix(path: &str) -> &str {
    let p = path.trim();
    if let Some(rest) = p.strip_prefix(r"\\?\") {
        rest
    } else if let Some(rest) = p.strip_prefix(r"\??\") {
        rest
    } else {
        p
    }
}

/// True for network UNC paths (`\\server\share` or `\\?\UNC\server\share`).
pub fn is_unc_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case(r"\\?\UNC\") {
        return true;
    }
    if trimmed.starts_with(r"\\?\") || trimmed.starts_with(r"\??\") {
        return false;
    }
    trimmed.starts_with(r"\\") || trimmed.starts_with("//")
}

fn normalize_path_key(path: &str) -> String {
    let clean = strip_win_prefix(path);
    let mut out = String::with_capacity(clean.len());
    for c in clean.chars() {
        if c == '/' {
            out.push('\\');
        } else {
            out.extend(c.to_lowercase());
        }
    }
    while out.len() > 2 && out.ends_with('\\') {
        out.pop();
    }
    // Normalize bare drive root `c:\` -> `c:` for consistent comparison
    if out.len() == 3 && out.as_bytes()[1] == b':' && out.as_bytes()[2] == b'\\' {
        out.pop();
    }
    out
}

fn is_special_folder_in(path: &str, user_profile: Option<&str>) -> bool {
    let norm = normalize_path_key(path);
    if norm.is_empty() {
        return false;
    }
    // Drive root like `c:`
    if norm.len() == 2 && norm.as_bytes()[0].is_ascii_alphabetic() && norm.as_bytes()[1] == b':' {
        return true;
    }
    let Some(profile) = user_profile else {
        return false;
    };
    let prof = normalize_path_key(profile);
    if prof.is_empty() {
        return false;
    }
    if norm == prof {
        return true;
    }
    let Some(rel) = norm
        .strip_prefix(&prof)
        .and_then(|r| r.strip_prefix('\\'))
    else {
        return false;
    };
    const SPECIAL_SUBS: &[&str] = &[
        "desktop",
        "downloads",
        "documents",
        "pictures",
        "videos",
        "music",
        "onedrive",
        "favorites",
        "links",
        "saved games",
        "contacts",
        "searches",
    ];
    if SPECIAL_SUBS.contains(&rel) || rel.starts_with("onedrive - ") {
        return true;
    }
    // Windows 11 Known Folder Move under OneDrive (`OneDrive\Desktop`, etc.)
    if let Some((first, sub)) = rel.split_once('\\') {
        if (first == "onedrive" || first.starts_with("onedrive - "))
            && matches!(sub, "desktop" | "documents" | "pictures" | "videos" | "music")
        {
            return true;
        }
    }
    false
}

/// True for Windows special user folders (Desktop, Downloads, Documents, etc.) and drive roots.
pub fn is_special_folder(path: &str) -> bool {
    let profile = std::env::var("USERPROFILE").ok();
    is_special_folder_in(path, profile.as_deref())
}

/// True when the icon must be extracted from the actual file/folder on disk (not by extension).
pub fn needs_path_icon(path: &str, is_dir: bool) -> bool {
    if path.trim().is_empty() || is_unc_path(path) {
        return false;
    }
    if is_dir {
        return is_special_folder(path);
    }
    let ext = std::path::Path::new(strip_win_prefix(path))
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    const UNIQUE_EXTS: &[&str] = &[
        "exe",
        "lnk",
        "ico",
        "cur",
        "url",
        "msc",
        "cpl",
        "scr",
        "appref-ms",
    ];
    UNIQUE_EXTS.iter().any(|u| ext.eq_ignore_ascii_case(u))
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
    };
    use windows::Win32::UI::Shell::{
        SHGetFileInfoW, SHGetStockIconInfo, SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON,
        SHGFI_USEFILEATTRIBUTES, SHGSI_ICON, SHGSI_SMALLICON, SHSTOCKICONINFO, SIID_APPLICATION,
        SIID_DOCNOASSOC, SIID_FOLDER, SIID_SHIELD, SIID_WORLD,
    };
    use windows::Win32::UI::WindowsAndMessaging::HICON;

    fn sh_get_file_icon_live(path: &str, is_dir: bool) -> Option<HICON> {
        let mut clean = strip_win_prefix(path).to_string();
        // Drive roots like `C:` need trailing `\` for SHGetFileInfoW
        if is_dir && clean.len() == 2 && clean.as_bytes()[1] == b':' {
            clean.push('\\');
        }
        let wide: Vec<u16> = clean.encode_utf16().chain([0]).collect();
        let mut info = SHFILEINFOW::default();
        let n = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_SMALLICON,
            )
        };
        if n == 0 || info.hIcon.0.is_null() {
            None
        } else {
            Some(info.hIcon)
        }
    }

    fn sh_get_ext_icon(ext_or_dummy: &str, is_dir: bool) -> Option<HICON> {
        let query = if is_dir {
            "folder".to_string()
        } else if ext_or_dummy.is_empty() {
            "file".to_string()
        } else {
            format!("file.{ext_or_dummy}")
        };
        let wide: Vec<u16> = query.encode_utf16().chain([0]).collect();
        let mut info = SHFILEINFOW::default();
        let attr = if is_dir {
            FILE_ATTRIBUTE_DIRECTORY.0
        } else {
            FILE_ATTRIBUTE_NORMAL.0
        };
        let n = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(attr),
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
            )
        };
        if n == 0 || info.hIcon.0.is_null() {
            None
        } else {
            Some(info.hIcon)
        }
    }

    fn sh_get_stock_icon(kind: StockKind) -> Option<HICON> {
        let siid = match kind {
            StockKind::Folder => SIID_FOLDER,
            StockKind::File => SIID_DOCNOASSOC,
            StockKind::App => SIID_APPLICATION,
            StockKind::Web => SIID_WORLD,
            StockKind::Shield => SIID_SHIELD,
        };
        let mut sii = SHSTOCKICONINFO {
            cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            if SHGetStockIconInfo(siid, SHGSI_ICON | SHGSI_SMALLICON, &mut sii).is_ok()
                && !sii.hIcon.0.is_null()
            {
                Some(sii.hIcon)
            } else {
                None
            }
        }
    }

    pub fn icon_for_stock(kind: StockKind) -> Option<HICON> {
        let key = kind.cache_key();
        if let Some(raw) = with_store(|s| s.ext_cache.get(key)) {
            return if raw == 0 {
                None
            } else {
                Some(HICON(raw as *mut _))
            };
        }
        let fetched = sh_get_stock_icon(kind);
        let raw = fetched.map_or(0, |h| h.0 as isize);
        with_store(|s| {
            s.ext_cache.insert(key.to_string(), raw, destroy_raw_icon);
        });
        fetched
    }

    fn ext_icon_or_stock(path: &str, is_dir: bool) -> Option<HICON> {
        let (key, ext) = if is_dir {
            ("__dir__".to_string(), String::new())
        } else {
            let ext = std::path::Path::new(strip_win_prefix(path))
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            (format!("ext:{ext}"), ext)
        };
        if let Some(raw) = with_store(|s| s.ext_cache.get(&key)) {
            if raw != 0 {
                return Some(HICON(raw as *mut _));
            }
            return icon_for_stock(if is_dir {
                StockKind::Folder
            } else {
                StockKind::File
            });
        }
        let fetched = sh_get_ext_icon(&ext, is_dir);
        let raw = fetched.map_or(0, |h| h.0 as isize);
        with_store(|s| {
            s.ext_cache.insert(key, raw, destroy_raw_icon);
        });
        fetched.or_else(|| {
            icon_for_stock(if is_dir {
                StockKind::Folder
            } else {
                StockKind::File
            })
        })
    }

    pub fn icon_for_path(path: &str, is_dir: bool) -> Option<HICON> {
        if path.trim().is_empty() {
            return icon_for_stock(if is_dir {
                StockKind::Folder
            } else {
                StockKind::File
            });
        }
        if needs_path_icon(path, is_dir) {
            let key = normalize_path_key(path);
            if let Some(raw) = with_store(|s| s.path_cache.get(&key)) {
                if raw != 0 {
                    return Some(HICON(raw as *mut _));
                }
                return ext_icon_or_stock(path, is_dir);
            }
            let fetched = sh_get_file_icon_live(path, is_dir);
            let raw = fetched.map_or(0, |h| h.0 as isize);
            with_store(|s| {
                s.path_cache.insert(key, raw, destroy_raw_icon);
            });
            if fetched.is_some() {
                return fetched;
            }
        }
        ext_icon_or_stock(path, is_dir)
    }
}

#[cfg(windows)]
pub fn icon_for_path(
    path: &str,
    is_dir: bool,
) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    win::icon_for_path(path, is_dir)
}

#[cfg(windows)]
pub fn icon_for_stock(kind: StockKind) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    win::icon_for_stock(kind)
}

/// Keep idle GDI handle count lean by trimming per-path icons down to the 48 most recent.
pub fn trim_on_hide() {
    with_store(|s| {
        s.path_cache.trim_to(PATH_HIDE_KEEP, destroy_raw_icon);
    });
}

/// Destroy every cached `HICON` across both caches (call in `WM_DESTROY`).
pub fn clear_all() {
    with_store(|s| {
        s.path_cache.clear(destroy_raw_icon);
        s.ext_cache.clear(destroy_raw_icon);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_evicts_oldest_and_respects_touch_and_trim() {
        let mut cache = LruCache::new(3);
        let mut evicted = Vec::new();
        cache.insert("a".into(), 1, |v| evicted.push(v));
        cache.insert("b".into(), 2, |v| evicted.push(v));
        cache.insert("c".into(), 3, |v| evicted.push(v));
        assert!(evicted.is_empty());

        // Touch `a` so `b` becomes oldest
        assert_eq!(cache.get("a"), Some(1));
        cache.insert("d".into(), 4, |v| evicted.push(v));
        assert_eq!(evicted, vec![2]);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get("b"), None);
        assert_eq!(cache.get("a"), Some(1));

        // Trim down to 1 keeps the most recently touched (`a`)
        evicted.clear();
        cache.trim_to(1, |v| evicted.push(v));
        assert_eq!(cache.len(), 1);
        assert_eq!(evicted.len(), 2);
        assert!(evicted.contains(&3) && evicted.contains(&4));
        assert_eq!(cache.get("a"), Some(1));

        // Clear evicts the remaining entry
        evicted.clear();
        cache.clear(|v| evicted.push(v));
        assert_eq!(cache.len(), 0);
        assert_eq!(evicted, vec![1]);
    }

    #[test]
    fn unc_path_detection_distinguishes_local_extended_prefix() {
        assert!(is_unc_path(r"\\server\share\app.exe"));
        assert!(is_unc_path(r"\\?\UNC\server\share\app.exe"));
        assert!(is_unc_path("//nas/files/doc.pdf"));
        assert!(!is_unc_path(r"\\?\C:\Windows\notepad.exe"));
        assert!(!is_unc_path(r"C:\Users\rajiv\Downloads"));
    }

    #[test]
    fn special_folder_detection_matches_known_user_and_drive_roots() {
        let prof = Some(r"C:\Users\rajiv");
        assert!(is_special_folder_in(r"C:\Users\rajiv", prof));
        assert!(is_special_folder_in(r"C:\Users\rajiv\Downloads\", prof));
        assert!(is_special_folder_in(r"C:\Users\rajiv\Documents", prof));
        assert!(is_special_folder_in(r"C:\Users\rajiv\Desktop", prof));
        assert!(is_special_folder_in(r"C:\Users\rajiv\OneDrive\Desktop", prof));
        assert!(is_special_folder_in(r"C:\", prof));
        assert!(!is_special_folder_in(r"C:\Users\rajiv\dev\Katana", prof));
        assert!(!is_special_folder_in(r"C:\Users\rajiv\Downloads\sub", prof));
    }

    #[test]
    fn needs_path_icon_routes_unique_exts_and_guards_unc() {
        assert!(needs_path_icon(r"C:\Windows\notepad.exe", false));
        assert!(needs_path_icon(r"C:\Users\rajiv\Desktop\Chrome.LNK", false));
        assert!(needs_path_icon(r"C:\app\icon.ico", false));
        assert!(needs_path_icon(r"C:\Users\rajiv\Favorites\Rust.url", false));
        assert!(!needs_path_icon(r"C:\docs\report.pdf", false));
        assert!(!needs_path_icon(r"C:\src\main.rs", false));
        assert!(!needs_path_icon(r"\\server\share\app.exe", false));
        assert!(!needs_path_icon(r"C:\temp\plain_folder", true));
        assert!(needs_path_icon(r"C:\", true));
    }

    #[cfg(windows)]
    #[test]
    fn live_shell_and_stock_icons_resolve_and_cleanup() {
        let _com = init_com();
        assert!(icon_for_stock(StockKind::Folder).is_some());
        assert!(icon_for_stock(StockKind::File).is_some());
        assert!(icon_for_stock(StockKind::App).is_some());
        assert!(icon_for_stock(StockKind::Web).is_some());
        assert!(icon_for_stock(StockKind::Shield).is_some());
        assert!(icon_for_path(r"C:\Windows\System32\notepad.exe", false).is_some());
        assert!(icon_for_path(r"C:\docs\report.pdf", false).is_some());
        assert!(icon_for_path(r"C:\", true).is_some());
        trim_on_hide();
        clear_all();
    }
}
