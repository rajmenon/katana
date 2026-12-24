use std::cell::RefCell;
use std::path::{Path, PathBuf};

use katana_core::{FuzzyEngine, Hit, HitKind};

#[derive(Debug, Clone)]
pub struct AppEntry {
    pub name: String,
    pub path: PathBuf,
}

pub fn scan_apps(dirs: &[PathBuf]) -> Vec<AppEntry> {
    let mut out = Vec::new();
    for d in dirs {
        scan_dir(d, &mut out, 0);
    }
    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    out.dedup_by(|a, b| a.path == b.path);
    out.shrink_to_fit();
    out
}

fn scan_dir(dir: &Path, out: &mut Vec<AppEntry>, depth: u8) {
    if depth > 8 {
        return;
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for ent in rd.flatten() {
        let Ok(ft) = ent.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = ent.path();
        if ft.is_dir() {
            scan_dir(&p, out, depth + 1);
            continue;
        }
        let is_launchable = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("lnk")
                    || ext.eq_ignore_ascii_case("exe")
                    || ext.eq_ignore_ascii_case("bat")
                    || ext.eq_ignore_ascii_case("cmd")
                    || ext.eq_ignore_ascii_case("com")
            });
        if is_launchable {
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| ent.file_name().to_string_lossy().into_owned());
            out.push(AppEntry { name: stem, path: p });
        }
    }
}

#[allow(dead_code)]
pub fn default_app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(app) = std::env::var("APPDATA") {
        dirs.push(PathBuf::from(app).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(prog) = std::env::var("PROGRAMDATA") {
        dirs.push(PathBuf::from(prog).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(user) = std::env::var("USERPROFILE") {
        dirs.push(PathBuf::from(&user).join("Desktop"));
        dirs.push(
            PathBuf::from(&user).join(r"AppData\Roaming\Microsoft\Internet Explorer\Quick Launch"),
        );
    }
    if let Ok(public) = std::env::var("PUBLIC") {
        dirs.push(PathBuf::from(public).join("Desktop"));
    } else {
        dirs.push(PathBuf::from(r"C:\Users\Public\Desktop"));
    }
    // Do not walk PATH — that is the main startup stall.
    dirs
}

fn match_tier_score(hay: &str, needle_lower: &[u8]) -> Option<f32> {
    if needle_lower.is_empty() || hay.is_empty() {
        return None;
    }
    let hb = hay.as_bytes();
    if needle_lower.len() > hb.len() {
        return None;
    }
    if hb.len() == needle_lower.len()
        && hb
            .iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
    {
        return Some(1.00);
    }
    if hb[..needle_lower.len()]
        .iter()
        .zip(needle_lower)
        .all(|(a, b)| a.to_ascii_lowercase() == *b)
    {
        return Some(0.94);
    }
    let mut found_sub = false;
    for i in 1..=(hb.len() - needle_lower.len()) {
        if hb[i..i + needle_lower.len()]
            .iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            let prev = hb[i - 1];
            let cur = hb[i];
            let boundary = matches!(prev, b' ' | b'-' | b'_' | b'.' | b'/' | b'\\')
                || (prev.is_ascii_lowercase() && cur.is_ascii_uppercase());
            if boundary {
                return Some(0.88);
            }
            found_sub = true;
        }
    }
    if found_sub {
        Some(0.82)
    } else {
        None
    }
}

pub fn search_apps(apps: &[AppEntry], query: &str, limit: usize) -> Vec<Hit> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    thread_local! {
        static APP_FUZZY: RefCell<FuzzyEngine> = RefCell::new(FuzzyEngine::new());
    }
    let pat = FuzzyEngine::prepare(q);
    let ql = q.to_ascii_lowercase();
    let ql_b = ql.as_bytes();
    let bare_b = strip_launch_ext(&ql).as_bytes();
    let has_bare = bare_b.len() != ql_b.len();
    let mut hits = Vec::new();
    APP_FUZZY.with(|cell| {
        let mut eng = cell.borrow_mut();
        for a in apps {
            let stem = a
                .path
                .file_stem()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let mut best: Option<f32> = None;
            fn bump(best: &mut Option<f32>, s: f32) {
                *best = Some(best.map_or(s, |b| b.max(s)));
            }

            if let Some(s) = match_tier_score(&a.name, ql_b) {
                bump(&mut best, s);
            }
            if !stem.is_empty() && !stem.eq_ignore_ascii_case(&a.name) {
                if let Some(s) = match_tier_score(&stem, ql_b) {
                    bump(&mut best, s);
                }
            }
            if has_bare {
                if let Some(s) = match_tier_score(&a.name, bare_b) {
                    bump(&mut best, s);
                }
                if !stem.is_empty() && !stem.eq_ignore_ascii_case(&a.name) {
                    if let Some(s) = match_tier_score(&stem, bare_b) {
                        bump(&mut best, s);
                    }
                }
            }

            if best.is_none() {
                if let Some(f) = eng.score_prepared(&pat, &a.name) {
                    bump(&mut best, (0.45 + 0.30 * f).clamp(0.45, 0.75));
                }
                if !stem.is_empty() && !stem.eq_ignore_ascii_case(&a.name) {
                    if let Some(f) = eng.score_prepared(&pat, &stem) {
                        bump(&mut best, (0.45 + 0.30 * f).clamp(0.45, 0.75));
                    }
                }
            }

            let Some(score) = best else {
                continue;
            };
            hits.push(Hit::new(
                format!("app:{}", a.path.display()),
                a.name.clone(),
                "Application",
                score,
                HitKind::App,
            ));
        }
    });
    katana_core::merge_hits(hits, limit)
}

fn push_if_file(out: &mut Vec<AppEntry>, path: PathBuf, name: &str) {
    if path.is_file() {
        out.push(AppEntry {
            name: name.to_string(),
            path,
        });
    }
}

/// Shells and terminals that are not Start Menu shortcuts and not under crawled folders.
pub fn builtin_programs() -> Vec<AppEntry> {
    let mut out = Vec::new();
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let win = PathBuf::from(&windir);
    push_if_file(
        &mut out,
        win.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        "PowerShell",
    );
    push_if_file(&mut out, win.join(r"System32\cmd.exe"), "Command Prompt");
    push_if_file(&mut out, win.join(r"System32\notepad.exe"), "Notepad");
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        push_if_file(
            &mut out,
            PathBuf::from(local).join(r"Microsoft\WindowsApps\wt.exe"),
            "Windows Terminal",
        );
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        push_if_file(
            &mut out,
            PathBuf::from(pf).join(r"PowerShell\7\pwsh.exe"),
            "PowerShell 7",
        );
    }
    out
}

fn strip_launch_ext(q: &str) -> &str {
    let b = q.as_bytes();
    if b.len() > 4 && b[b.len() - 4] == b'.' {
        let ext = &q[q.len() - 3..];
        if ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("lnk") {
            return &q[..q.len() - 4];
        }
    }
    q
}

fn skip_program_dir(name: &str) -> bool {
    const SKIP: &[&str] = &[
        "windowsapps",
        "winsxs",
        "jetbrains",
        "windows kits",
        "microsoft visual studio",
        "reference assemblies",
        "dotnet",
        "microsoft sdks",
        "android",
        "nuget",
        "msbuild",
    ];
    SKIP.iter().any(|s| name.eq_ignore_ascii_case(s)) || katana_index::skip_dir(name)
}

fn skip_exe_stem(stem: &str) -> bool {
    const SKIP: &[&str] = &[
        "uninstall",
        "setup",
        "update",
        "updater",
        "crashpad_handler",
        "crashreporter",
        "vc_redist",
    ];
    (stem.len() >= 5 && stem.as_bytes()[..5].eq_ignore_ascii_case(b"unins"))
        || SKIP.iter().any(|s| stem.eq_ignore_ascii_case(s))
}

/// Shallow `.exe` scan. A deep walk of Program Files (JetBrains, SDKs) stalls
/// the index thread and floods `/f` with component binaries.
pub fn scan_installed_exes(cap: usize) -> Vec<AppEntry> {
    let mut dirs = Vec::new();
    if let Ok(pf) = std::env::var("ProgramFiles") {
        dirs.push(PathBuf::from(pf));
    }
    if let Ok(pf) = std::env::var("ProgramFiles(x86)") {
        dirs.push(PathBuf::from(pf));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("Programs"));
    }
    let mut out = Vec::new();
    let mut dirs_left = 800u32;
    for d in dirs {
        scan_exe_dir(&d, &mut out, 0, 2, cap, &mut dirs_left);
        if out.len() >= cap || dirs_left == 0 {
            break;
        }
    }
    out
}

fn scan_exe_dir(
    dir: &Path,
    out: &mut Vec<AppEntry>,
    depth: u8,
    max_depth: u8,
    cap: usize,
    dirs_left: &mut u32,
) {
    if out.len() >= cap || depth > max_depth || *dirs_left == 0 {
        return;
    }
    *dirs_left = dirs_left.saturating_sub(1);
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut subdirs = Vec::new();
    for ent in rd.flatten() {
        if out.len() >= cap {
            break;
        }
        let p = ent.path();
        let name = ent.file_name().to_string_lossy().into_owned();
        let ft = match ent.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if !skip_program_dir(&name) {
                subdirs.push(p);
            }
            continue;
        }
        let is_exe = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if !is_exe {
            continue;
        }
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or(name);
        if skip_exe_stem(&stem) {
            continue;
        }
        out.push(AppEntry { name: stem, path: p });
    }
    for s in subdirs {
        scan_exe_dir(&s, out, depth + 1, max_depth, cap, dirs_left);
        if out.len() >= cap || *dirs_left == 0 {
            break;
        }
    }
}

pub fn dedup_apps(apps: &mut Vec<AppEntry>) {
    let mut seen = std::collections::HashSet::new();
    apps.retain(|a| {
        let key = a.path.to_string_lossy().to_ascii_lowercase();
        seen.insert(key)
    });
}

/// Start Menu shortcuts, known shells, and installed executables.
pub fn collect_programs() -> Vec<AppEntry> {
    let mut apps = scan_apps(&default_app_dirs());
    apps.extend(builtin_programs());
    apps.extend(scan_installed_exes(400));
    dedup_apps(&mut apps);
    apps.shrink_to_fit();
    apps
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn scan_and_rank_exe_in_dir() {
        let dir = std::env::temp_dir().join(format!(
            "katana-apps-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("NotepadClone.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        std::fs::write(dir.join("Paint.lnk"), b"lnk").unwrap();
        let apps = scan_apps(&[dir.clone()]);
        assert!(
            apps.iter().any(|a| a.name == "NotepadClone"),
            "scan must find the exe stem: {apps:?}"
        );
        assert!(
            apps.iter().any(|a| a.name == "Paint"),
            "scan must index .lnk shortcuts: {apps:?}"
        );
        let hits = search_apps(&apps, "note", 5);
        assert!(
            hits.iter().any(|h| h.title == "NotepadClone"),
            "ranking must surface the scanned app: {hits:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scan_exes_skips_uninstallers_and_indexes_programs() {
        let root = std::env::temp_dir().join(format!(
            "katana-exes-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let app = root.join("Tools").join("bin");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("widget.exe"), b"MZ").unwrap();
        std::fs::write(app.join("unins000.exe"), b"MZ").unwrap();
        std::fs::write(root.join("notes.txt"), b"no").unwrap();
        let mut found = Vec::new();
        let mut dirs_left = 50u32;
        scan_exe_dir(&root, &mut found, 0, 5, 20, &mut dirs_left);
        assert!(
            found.iter().any(|a| a.name == "widget"),
            "exe must be indexed: {found:?}"
        );
        assert!(
            found.iter().all(|a| a.name != "unins000"),
            "uninstallers stay out: {found:?}"
        );
        let hits = search_apps(&found, "widget", 5);
        assert!(hits.iter().any(|h| h.title == "widget"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn terminal_matches_by_name_and_powershell_by_stem() {
        let apps = vec![
            AppEntry {
                name: "Windows Terminal".into(),
                path: PathBuf::from(r"C:\Apps\wt.exe"),
            },
            AppEntry {
                name: "PowerShell".into(),
                path: PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
            },
        ];
        let term = search_apps(&apps, "terminal", 5);
        assert!(
            term.iter().any(|h| h.title == "Windows Terminal"),
            "{term:?}"
        );
        let ps = search_apps(&apps, "powershell", 5);
        assert!(ps.iter().any(|h| h.title == "PowerShell"), "{ps:?}");
        let wt = search_apps(&apps, "wt", 5);
        assert!(wt.iter().any(|h| h.title == "Windows Terminal"), "{wt:?}");
        let typed = search_apps(&apps, "terminal.exe", 5);
        assert!(
            typed.iter().any(|h| h.title == "Windows Terminal"),
            "typing terminal.exe must still find Windows Terminal: {typed:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn builtin_programs_include_powershell() {
        let apps = builtin_programs();
        assert!(
            apps.iter().any(|a| a.name == "PowerShell"),
            "powershell.exe should launch without a keyword: {apps:?}"
        );
        assert!(apps.iter().any(|a| a.name == "Command Prompt"));
    }

    #[test]
    fn search_apps_calibrates_exact_prefix_boundary_substring_fuzzy() {
        let apps = vec![
            AppEntry {
                name: "Code".into(),
                path: PathBuf::from(r"C:\Apps\code.exe"),
            },
            AppEntry {
                name: "CodeLite".into(),
                path: PathBuf::from(r"C:\Apps\codelite.exe"),
            },
            AppEntry {
                name: "VS Code".into(),
                path: PathBuf::from(r"C:\Apps\vscode.exe"),
            },
            AppEntry {
                name: "Encoder".into(),
                path: PathBuf::from(r"C:\Apps\encoder.exe"),
            },
            AppEntry {
                name: "Cloud Drive".into(),
                path: PathBuf::from(r"C:\Apps\clouddrive.exe"),
            },
        ];
        let hits = search_apps(&apps, "code", 10);
        let names: Vec<&str> = hits.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(
            names,
            vec!["Code", "CodeLite", "VS Code", "Encoder", "Cloud Drive"],
            "expected exact > prefix > word-boundary > substring > fuzzy: {hits:?}"
        );
        assert_eq!(hits[0].score, 1.00);
        assert_eq!(hits[1].score, 0.94);
        assert_eq!(hits[2].score, 0.88);
        assert_eq!(hits[3].score, 0.82);
        assert!(hits[4].score >= 0.45 && hits[4].score <= 0.75);
    }
}
