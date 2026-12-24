//! Win32 window operations: Always-on-Top pinning, layered opacity, enumeration, and cleanup.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

pub const MIN_OPACITY_PCT: u8 = 20;
pub const MAX_OPACITY_PCT: u8 = 100;
pub const DEFAULT_OPACITY_STEP: u8 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub process_name: String,
    pub exe_path: String,
    pub is_topmost: bool,
    pub opacity_pct: u8,
    pub layered_supported: bool,
    pub is_minimized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WinOpError {
    InvalidWindow,
    ProtectedWindow,
    AccessDenied,
    LayeredUnsupported,
    Rejected,
    Os(u32),
}

impl WinOpError {
    pub fn user_message(&self) -> String {
        match self {
            WinOpError::InvalidWindow => "Target window is no longer open".into(),
            WinOpError::ProtectedWindow => "Cannot modify Katana or Windows shell windows".into(),
            WinOpError::AccessDenied => {
                "Elevated window cannot be modified (requires running Katana as administrator)"
                    .into()
            }
            WinOpError::LayeredUnsupported => {
                "Window uses custom per-pixel transparency and cannot be faded".into()
            }
            WinOpError::Rejected => "Window refused the always-on-top change".into(),
            WinOpError::Os(code) => format!("Windows rejected the operation (error {code})"),
        }
    }
}

impl fmt::Display for WinOpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.user_message())
    }
}

impl std::error::Error for WinOpError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinResult {
    pub title: String,
    pub is_topmost: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpacityResult {
    pub title: String,
    pub opacity_pct: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpacityArg {
    Presets,
    Percent(u8),
    Delta(i16),
    Reset,
}

pub fn clamp_opacity_pct(pct: i32) -> u8 {
    pct.clamp(MIN_OPACITY_PCT as i32, MAX_OPACITY_PCT as i32) as u8
}

pub fn step_opacity_pct(current: u8, delta: i16) -> u8 {
    clamp_opacity_pct(current as i32 + delta as i32)
}

pub fn pct_to_alpha(pct: u8) -> u8 {
    let clamped = clamp_opacity_pct(pct as i32) as u16;
    ((clamped * 255 + 50) / 100) as u8
}

pub fn alpha_to_pct(alpha: u8) -> u8 {
    ((alpha as u16 * 100 + 127) / 255) as u8
}

pub fn parse_opacity_arg(arg: &str) -> Option<OpacityArg> {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return Some(OpacityArg::Presets);
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "reset" | "off" | "clear" | "full") {
        return Some(OpacityArg::Reset);
    }
    let body = trimmed.strip_suffix('%').map(str::trim).unwrap_or(trimmed);
    if body.is_empty() {
        return None;
    }
    if let Some(rest) = body.strip_prefix('+').or_else(|| body.strip_prefix('-')) {
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let val = body.parse::<i16>().ok()?;
        return Some(OpacityArg::Delta(val));
    }
    if !body.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val = body.parse::<i32>().ok()?;
    Some(OpacityArg::Percent(clamp_opacity_pct(val)))
}

const EXCLUDED_CLASSES: &[&str] = &[
    "progman",
    "workerw",
    "shell_traywnd",
    "shell_secondarytraywnd",
    "notifyiconoverflowwindow",
    "toplevelwindowforoverflowxamlisland",
    "shell_inputswitchtoplevelwindow",
    "foregroundstaging",
    "multitaskingviewframe",
    "tasklistthumbnailwnd",
    "xamlexplorerhostislandwindow",
    "windows.ui.core.corewindow",
    "ime",
    "msctfime ui",
];

pub fn is_excluded_class(class_name: &str) -> bool {
    let trimmed = class_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    EXCLUDED_CLASSES.contains(&lower.as_str())
}

fn map_win32_code(code: u32) -> WinOpError {
    const ERROR_ACCESS_DENIED_CODE: u32 = 5;
    const ERROR_INVALID_WINDOW_HANDLE_CODE: u32 = 1400;
    match code {
        ERROR_ACCESS_DENIED_CODE => WinOpError::AccessDenied,
        ERROR_INVALID_WINDOW_HANDLE_CODE => WinOpError::InvalidWindow,
        other => WinOpError::Os(other),
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn map_hresult_code(hr: u32) -> WinOpError {
    const E_ACCESSDENIED: u32 = 0x8007_0005;
    if hr == E_ACCESSDENIED {
        return WinOpError::AccessDenied;
    }
    if (hr & 0xFFFF_0000) == 0x8007_0000 {
        return map_win32_code(hr & 0xFFFF);
    }
    WinOpError::Os(hr)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn display_title(title: &str, process_name: &str, class_name: &str) -> String {
    let t = title.trim();
    if !t.is_empty() {
        return t.to_string();
    }
    let p = process_name.trim();
    if !p.is_empty() {
        return p.to_string();
    }
    let c = class_name.trim();
    if !c.is_empty() {
        return c.to_string();
    }
    "(Untitled)".into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OriginalLayered {
    AddedByUs,
    PreExisting { cr_key: u32, alpha: u8, flags: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackedWindow {
    hwnd: isize,
    pid: u32,
    pinned_by_us: bool,
    was_topmost: bool,
    opacity_pct: Option<u8>,
    orig_layered: Option<OriginalLayered>,
}

impl TrackedWindow {
    fn is_modified(&self) -> bool {
        self.pinned_by_us || self.opacity_pct.is_some()
    }
}

#[derive(Debug, Default)]
struct Tracker {
    entries: HashMap<isize, TrackedWindow>,
}

impl Tracker {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    fn get_matching(&self, hwnd: isize, pid: u32) -> Option<&TrackedWindow> {
        self.entries.get(&hwnd).filter(|e| e.pid == pid)
    }

    fn record_pin(&mut self, hwnd: isize, pid: u32, new_topmost: bool, prev_topmost: bool) {
        if let Some(existing) = self.entries.get(&hwnd) {
            if existing.pid != pid {
                self.entries.remove(&hwnd);
            }
        }
        if new_topmost {
            let entry = self.entries.entry(hwnd).or_insert(TrackedWindow {
                hwnd,
                pid,
                pinned_by_us: false,
                was_topmost: prev_topmost,
                opacity_pct: None,
                orig_layered: None,
            });
            entry.pinned_by_us = !entry.was_topmost;
            if !entry.is_modified() {
                self.entries.remove(&hwnd);
            }
        } else if let Some(entry) = self.entries.get_mut(&hwnd) {
            entry.pinned_by_us = false;
            if !entry.is_modified() {
                self.entries.remove(&hwnd);
            }
        }
    }

    fn record_opacity(
        &mut self,
        hwnd: isize,
        pid: u32,
        pct: u8,
        orig_layered: Option<OriginalLayered>,
        was_topmost: bool,
    ) {
        if let Some(existing) = self.entries.get(&hwnd) {
            if existing.pid != pid {
                self.entries.remove(&hwnd);
            }
        }
        if pct >= MAX_OPACITY_PCT {
            if let Some(entry) = self.entries.get_mut(&hwnd) {
                entry.opacity_pct = None;
                entry.orig_layered = None;
                if !entry.is_modified() {
                    self.entries.remove(&hwnd);
                }
            }
            return;
        }
        let entry = self.entries.entry(hwnd).or_insert(TrackedWindow {
            hwnd,
            pid,
            pinned_by_us: false,
            was_topmost,
            opacity_pct: None,
            orig_layered: None,
        });
        if entry.orig_layered.is_none() {
            entry.orig_layered = orig_layered;
        }
        entry.opacity_pct = Some(pct);
    }

    fn remove_matching(&mut self, hwnd: isize, pid: u32) -> Option<TrackedWindow> {
        if self.entries.get(&hwnd).is_some_and(|e| e.pid == pid) {
            self.entries.remove(&hwnd)
        } else {
            None
        }
    }

    fn prune_with<F>(&mut self, mut is_alive: F)
    where
        F: FnMut(isize, u32) -> bool,
    {
        self.entries
            .retain(|_, e| e.is_modified() && is_alive(e.hwnd, e.pid));
    }

    fn drain_all(&mut self) -> Vec<TrackedWindow> {
        self.entries.drain().map(|(_, v)| v).collect()
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

static TRACKER: Mutex<Option<Tracker>> = Mutex::new(None);

fn with_tracker<R>(f: impl FnOnce(&mut Tracker) -> R) -> R {
    let mut guard = TRACKER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let tracker = guard.get_or_insert_with(Tracker::new);
    f(tracker)
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, SetLastError, BOOL, COLORREF, HWND, LPARAM, NO_ERROR,
    };
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::Graphics::Gdi::{
        RedrawWindow, HRGN, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetAncestor, GetClassNameW, GetDesktopWindow, GetForegroundWindow,
        GetLayeredWindowAttributes, GetShellWindow, GetWindow, GetWindowLongPtrW, GetWindowLongW,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
        IsWindowVisible, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW,
        SetWindowPos, ShowWindow, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GW_OWNER, HWND_NOTOPMOST,
        HWND_TOPMOST, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SW_RESTORE, WS_CHILD, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };

    struct ValidTarget {
        root: HWND,
        pid: u32,
        class_name: String,
    }

    fn map_err(e: &windows::core::Error) -> WinOpError {
        map_hresult_code(e.code().0 as u32)
    }

    unsafe fn window_pid(hwnd: HWND) -> Option<u32> {
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if tid == 0 || pid == 0 {
            None
        } else {
            Some(pid)
        }
    }

    unsafe fn is_alive_same_pid(raw: isize, pid: u32) -> bool {
        if raw == 0 {
            return false;
        }
        let hwnd = HWND(raw as *mut _);
        IsWindow(hwnd).as_bool() && window_pid(hwnd) == Some(pid)
    }

    fn prune_tracker() {
        with_tracker(|t| {
            t.prune_with(|hwnd, pid| unsafe { is_alive_same_pid(hwnd, pid) });
        });
    }

    unsafe fn get_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let n = GetClassNameW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }

    unsafe fn get_window_title(hwnd: HWND) -> String {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }

    unsafe fn get_process_exe_and_name(pid: u32) -> (String, String) {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (String::new(), String::new());
        };
        let mut buf = vec![0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || size == 0 {
            return (String::new(), String::new());
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        let name = std::path::Path::new(&full)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        (full, name)
    }

    unsafe fn is_cloaked(hwnd: HWND) -> bool {
        let mut cloaked: u32 = 0;
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        hr.is_ok() && cloaked != 0
    }

    unsafe fn validate_target(raw: isize) -> Result<ValidTarget, WinOpError> {
        if raw == 0 {
            return Err(WinOpError::InvalidWindow);
        }
        let initial = HWND(raw as *mut _);
        if !IsWindow(initial).as_bool() {
            return Err(WinOpError::InvalidWindow);
        }
        let root = GetAncestor(initial, GA_ROOT);
        if root.0.is_null() || !IsWindow(root).as_bool() {
            return Err(WinOpError::InvalidWindow);
        }
        let style = GetWindowLongW(root, GWL_STYLE) as u32;
        if (style & WS_CHILD.0) != 0 {
            return Err(WinOpError::InvalidWindow);
        }
        let Some(pid) = window_pid(root) else {
            return Err(WinOpError::InvalidWindow);
        };
        if pid == GetCurrentProcessId() {
            return Err(WinOpError::ProtectedWindow);
        }
        if root == GetShellWindow() || root == GetDesktopWindow() {
            return Err(WinOpError::ProtectedWindow);
        }
        let class_name = get_class_name(root);
        if is_excluded_class(&class_name) {
            return Err(WinOpError::ProtectedWindow);
        }
        if is_cloaked(root) {
            return Err(WinOpError::ProtectedWindow);
        }
        Ok(ValidTarget {
            root,
            pid,
            class_name,
        })
    }

    unsafe fn read_ex_style(hwnd: HWND) -> Result<u32, WinOpError> {
        SetLastError(NO_ERROR);
        let raw = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if raw == 0 {
            let err = GetLastError();
            if err != NO_ERROR {
                return Err(map_win32_code(err.0));
            }
        }
        Ok(raw as u32)
    }

    unsafe fn write_ex_style(hwnd: HWND, new_ex: u32) -> Result<(), WinOpError> {
        SetLastError(NO_ERROR);
        let prev = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex as isize);
        if prev == 0 {
            let err = GetLastError();
            if err != NO_ERROR {
                return Err(map_win32_code(err.0));
            }
        }
        Ok(())
    }

    unsafe fn query_opacity_and_support(hwnd: HWND, ex: u32) -> (u8, bool) {
        if (ex & WS_EX_LAYERED.0) == 0 {
            return (MAX_OPACITY_PCT, true);
        }
        let mut alpha = 255u8;
        let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
        if GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_err() {
            // UpdateLayeredWindow-managed surface: do not attempt SetLayeredWindowAttributes.
            return (MAX_OPACITY_PCT, false);
        }
        if (flags.0 & LWA_ALPHA.0) != 0 {
            (alpha_to_pct(alpha), true)
        } else {
            (MAX_OPACITY_PCT, true)
        }
    }

    unsafe fn strip_layered_and_redraw(hwnd: HWND) -> Result<(), WinOpError> {
        let cur_ex = read_ex_style(hwnd)?;
        if (cur_ex & WS_EX_LAYERED.0) != 0 {
            write_ex_style(hwnd, cur_ex & !WS_EX_LAYERED.0)?;
            let _ = RedrawWindow(
                hwnd,
                None,
                HRGN::default(),
                RDW_ERASE | RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN,
            );
        }
        Ok(())
    }

    unsafe fn build_window_info(target: &ValidTarget) -> Result<WindowInfo, WinOpError> {
        let ex = read_ex_style(target.root)?;
        let title = get_window_title(target.root);
        let (exe_path, process_name) = get_process_exe_and_name(target.pid);
        let is_topmost = (ex & WS_EX_TOPMOST.0) != 0;
        let (opacity_pct, layered_supported) = query_opacity_and_support(target.root, ex);
        let is_minimized = IsIconic(target.root).as_bool();
        Ok(WindowInfo {
            hwnd: target.root.0 as isize,
            pid: target.pid,
            title,
            process_name,
            exe_path,
            is_topmost,
            opacity_pct,
            layered_supported,
            is_minimized,
        })
    }

    unsafe fn target_display_title(target: &ValidTarget) -> String {
        let title = get_window_title(target.root);
        if !title.trim().is_empty() {
            return title.trim().to_string();
        }
        let (_, proc_name) = get_process_exe_and_name(target.pid);
        display_title(&title, &proc_name, &target.class_name)
    }

    pub fn foreground_target() -> Option<isize> {
        unsafe {
            let fg = GetForegroundWindow();
            validate_target(fg.0 as isize)
                .ok()
                .map(|t| t.root.0 as isize)
        }
    }

    pub fn window_info(hwnd: isize) -> Result<WindowInfo, WinOpError> {
        prune_tracker();
        unsafe {
            let target = validate_target(hwnd)?;
            build_window_info(&target)
        }
    }

    pub fn list_windows() -> Vec<WindowInfo> {
        prune_tracker();
        struct EnumCtx {
            our_pid: u32,
            shell: HWND,
            desktop: HWND,
            out: Vec<WindowInfo>,
        }

        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut EnumCtx);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            if hwnd == ctx.shell || hwnd == ctx.desktop {
                return BOOL(1);
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if (style & WS_CHILD.0) != 0 {
                return BOOL(1);
            }
            let Some(pid) = window_pid(hwnd) else {
                return BOOL(1);
            };
            if pid == ctx.our_pid {
                return BOOL(1);
            }
            if is_cloaked(hwnd) {
                return BOOL(1);
            }
            if GetWindowTextLengthW(hwnd) <= 0 {
                return BOOL(1);
            }
            let Ok(ex) = read_ex_style(hwnd) else {
                return BOOL(1);
            };
            let is_app = (ex & WS_EX_APPWINDOW.0) != 0;
            if !is_app {
                if (ex & WS_EX_TOOLWINDOW.0) != 0 || (ex & WS_EX_NOACTIVATE.0) != 0 {
                    return BOOL(1);
                }
                if GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.0.is_null()) {
                    return BOOL(1);
                }
            }
            let class_name = get_class_name(hwnd);
            if is_excluded_class(&class_name) {
                return BOOL(1);
            }
            let title = get_window_title(hwnd);
            if title.trim().is_empty() {
                return BOOL(1);
            }
            let (exe_path, process_name) = get_process_exe_and_name(pid);
            let is_topmost = (ex & WS_EX_TOPMOST.0) != 0;
            let (opacity_pct, layered_supported) = query_opacity_and_support(hwnd, ex);
            let is_minimized = IsIconic(hwnd).as_bool();
            ctx.out.push(WindowInfo {
                hwnd: hwnd.0 as isize,
                pid,
                title,
                process_name,
                exe_path,
                is_topmost,
                opacity_pct,
                layered_supported,
                is_minimized,
            });
            BOOL(1)
        }

        unsafe {
            let mut ctx = EnumCtx {
                our_pid: GetCurrentProcessId(),
                shell: GetShellWindow(),
                desktop: GetDesktopWindow(),
                out: Vec::new(),
            };
            let _ = EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut EnumCtx) as isize));
            ctx.out
        }
    }

    pub fn set_topmost(hwnd: isize, on: bool) -> Result<PinResult, WinOpError> {
        prune_tracker();
        unsafe {
            let target = validate_target(hwnd)?;
            let ex_before = read_ex_style(target.root)?;
            let prev_topmost = (ex_before & WS_EX_TOPMOST.0) != 0;
            let insert_after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
            SetWindowPos(
                target.root,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .map_err(|e| map_err(&e))?;

            let ex_after = read_ex_style(target.root)?;
            let actual = (ex_after & WS_EX_TOPMOST.0) != 0;
            if actual != on {
                return Err(WinOpError::Rejected);
            }

            with_tracker(|t| {
                t.record_pin(target.root.0 as isize, target.pid, actual, prev_topmost);
            });
            Ok(PinResult {
                title: target_display_title(&target),
                is_topmost: actual,
            })
        }
    }

    pub fn toggle_topmost(hwnd: isize) -> Result<PinResult, WinOpError> {
        prune_tracker();
        unsafe {
            let target = validate_target(hwnd)?;
            let ex = read_ex_style(target.root)?;
            let cur = (ex & WS_EX_TOPMOST.0) != 0;
            set_topmost(target.root.0 as isize, !cur)
        }
    }

    pub fn set_opacity_pct(hwnd: isize, pct: u8) -> Result<OpacityResult, WinOpError> {
        prune_tracker();
        let target_pct = clamp_opacity_pct(pct as i32);
        unsafe {
            let target = validate_target(hwnd)?;
            let root_raw = target.root.0 as isize;
            let ex = read_ex_style(target.root)?;
            let is_topmost = (ex & WS_EX_TOPMOST.0) != 0;
            let had_layered = (ex & WS_EX_LAYERED.0) != 0;
            let tracked_orig = with_tracker(|t| {
                t.get_matching(root_raw, target.pid)
                    .and_then(|e| e.orig_layered)
            });

            if target_pct >= MAX_OPACITY_PCT {
                let final_pct = match tracked_orig {
                    Some(OriginalLayered::AddedByUs) => {
                        strip_layered_and_redraw(target.root)?;
                        MAX_OPACITY_PCT
                    }
                    Some(OriginalLayered::PreExisting {
                        cr_key,
                        alpha,
                        flags,
                    }) => {
                        if had_layered {
                            SetLayeredWindowAttributes(
                                target.root,
                                COLORREF(cr_key),
                                alpha,
                                LAYERED_WINDOW_ATTRIBUTES_FLAGS(flags),
                            )
                            .map_err(|e| map_err(&e))?;
                        }
                        if (flags & LWA_ALPHA.0) != 0 {
                            alpha_to_pct(alpha)
                        } else {
                            MAX_OPACITY_PCT
                        }
                    }
                    None => {
                        if had_layered {
                            let mut cr_key = COLORREF(0);
                            let mut alpha = 255u8;
                            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
                            if GetLayeredWindowAttributes(
                                target.root,
                                Some(&mut cr_key),
                                Some(&mut alpha),
                                Some(&mut flags),
                            )
                            .is_err()
                            {
                                return Err(WinOpError::LayeredUnsupported);
                            }
                            if (flags.0 & LWA_ALPHA.0) != 0 && alpha < 255 {
                                SetLayeredWindowAttributes(
                                    target.root,
                                    cr_key,
                                    255,
                                    flags | LWA_ALPHA,
                                )
                                .map_err(|e| map_err(&e))?;
                            }
                        }
                        MAX_OPACITY_PCT
                    }
                };
                with_tracker(|t| {
                    t.record_opacity(root_raw, target.pid, MAX_OPACITY_PCT, None, is_topmost);
                });
                return Ok(OpacityResult {
                    title: target_display_title(&target),
                    opacity_pct: final_pct,
                });
            }

            let new_alpha = pct_to_alpha(target_pct);
            let orig_to_record = if let (Some(orig), true) = (tracked_orig, had_layered) {
                match orig {
                    OriginalLayered::AddedByUs => {
                        SetLayeredWindowAttributes(target.root, COLORREF(0), new_alpha, LWA_ALPHA)
                            .map_err(|e| map_err(&e))?;
                    }
                    OriginalLayered::PreExisting { cr_key, flags, .. } => {
                        SetLayeredWindowAttributes(
                            target.root,
                            COLORREF(cr_key),
                            new_alpha,
                            LAYERED_WINDOW_ATTRIBUTES_FLAGS(flags) | LWA_ALPHA,
                        )
                        .map_err(|e| map_err(&e))?;
                    }
                }
                Some(orig)
            } else if had_layered {
                let mut cr_key = COLORREF(0);
                let mut alpha = 255u8;
                let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
                if GetLayeredWindowAttributes(
                    target.root,
                    Some(&mut cr_key),
                    Some(&mut alpha),
                    Some(&mut flags),
                )
                .is_err()
                {
                    return Err(WinOpError::LayeredUnsupported);
                }
                let orig = OriginalLayered::PreExisting {
                    cr_key: cr_key.0,
                    alpha,
                    flags: flags.0,
                };
                SetLayeredWindowAttributes(target.root, cr_key, new_alpha, flags | LWA_ALPHA)
                    .map_err(|e| map_err(&e))?;
                Some(orig)
            } else {
                write_ex_style(target.root, ex | WS_EX_LAYERED.0)?;
                if let Err(e) =
                    SetLayeredWindowAttributes(target.root, COLORREF(0), new_alpha, LWA_ALPHA)
                {
                    // Roll back WS_EX_LAYERED if attribute application failed.
                    let _ = strip_layered_and_redraw(target.root);
                    return Err(map_err(&e));
                }
                Some(OriginalLayered::AddedByUs)
            };

            with_tracker(|t| {
                t.record_opacity(
                    root_raw,
                    target.pid,
                    target_pct,
                    orig_to_record,
                    is_topmost,
                );
            });
            Ok(OpacityResult {
                title: target_display_title(&target),
                opacity_pct: target_pct,
            })
        }
    }

    pub fn step_opacity(hwnd: isize, delta: i16) -> Result<OpacityResult, WinOpError> {
        let info = window_info(hwnd)?;
        if !info.layered_supported {
            return Err(WinOpError::LayeredUnsupported);
        }
        let next = step_opacity_pct(info.opacity_pct, delta);
        set_opacity_pct(info.hwnd, next)
    }

    unsafe fn restore_tracked_entry(entry: &TrackedWindow) -> Result<(), WinOpError> {
        if !is_alive_same_pid(entry.hwnd, entry.pid) {
            return Err(WinOpError::InvalidWindow);
        }
        let hwnd = HWND(entry.hwnd as *mut _);
        let mut first_err: Option<WinOpError> = None;

        if let Some(orig) = entry.orig_layered {
            let res = match orig {
                OriginalLayered::AddedByUs => strip_layered_and_redraw(hwnd),
                OriginalLayered::PreExisting {
                    cr_key,
                    alpha,
                    flags,
                } => {
                    let ex = read_ex_style(hwnd)?;
                    if (ex & WS_EX_LAYERED.0) != 0 {
                        SetLayeredWindowAttributes(
                            hwnd,
                            COLORREF(cr_key),
                            alpha,
                            LAYERED_WINDOW_ATTRIBUTES_FLAGS(flags),
                        )
                        .map_err(|e| map_err(&e))
                    } else {
                        Ok(())
                    }
                }
            };
            if let Err(e) = res {
                first_err = Some(e);
            }
        }

        if entry.pinned_by_us && !entry.was_topmost {
            if let Err(e) = SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            ) {
                if first_err.is_none() {
                    first_err = Some(map_err(&e));
                }
            }
        }

        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub fn reset_window(hwnd: isize) -> Result<String, WinOpError> {
        prune_tracker();
        unsafe {
            let target = validate_target(hwnd)?;
            let root_raw = target.root.0 as isize;
            let title = target_display_title(&target);
            let tracked = with_tracker(|t| t.get_matching(root_raw, target.pid).cloned());

            if let Some(entry) = tracked {
                restore_tracked_entry(&entry)?;
                // On explicit user reset, unpin even if the window was originally topmost or pinned externally.
                let ex_after = read_ex_style(target.root)?;
                if (ex_after & WS_EX_TOPMOST.0) != 0 {
                    SetWindowPos(
                        target.root,
                        HWND_NOTOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    )
                    .map_err(|e| map_err(&e))?;
                }
                with_tracker(|t| {
                    t.remove_matching(root_raw, target.pid);
                });
                return Ok(title);
            }

            // Untracked window: best-effort unpin and restore alpha to 255 without stripping unknown WS_EX_LAYERED.
            let ex = read_ex_style(target.root)?;
            if (ex & WS_EX_LAYERED.0) != 0 {
                let mut cr_key = COLORREF(0);
                let mut alpha = 255u8;
                let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
                if GetLayeredWindowAttributes(
                    target.root,
                    Some(&mut cr_key),
                    Some(&mut alpha),
                    Some(&mut flags),
                )
                .is_ok()
                    && (flags.0 & LWA_ALPHA.0) != 0
                    && alpha < 255
                {
                    SetLayeredWindowAttributes(target.root, cr_key, 255, flags | LWA_ALPHA)
                        .map_err(|e| map_err(&e))?;
                }
            }
            if (ex & WS_EX_TOPMOST.0) != 0 {
                SetWindowPos(
                    target.root,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
                .map_err(|e| map_err(&e))?;
            }
            Ok(title)
        }
    }

    pub fn focus_window(hwnd: isize) -> Result<String, WinOpError> {
        unsafe {
            let target = validate_target(hwnd)?;
            let title = target_display_title(&target);
            if IsIconic(target.root).as_bool() {
                let _ = ShowWindow(target.root, SW_RESTORE);
            }
            let _ = SetForegroundWindow(target.root);
            Ok(title)
        }
    }

    pub fn reset_all() -> usize {
        let entries = with_tracker(|t| t.drain_all());
        let mut restored = 0usize;
        for entry in entries {
            unsafe {
                if is_alive_same_pid(entry.hwnd, entry.pid)
                    && restore_tracked_entry(&entry).is_ok()
                {
                    restored += 1;
                }
            }
        }
        restored
    }

    pub fn modified_count() -> usize {
        prune_tracker();
        with_tracker(|t| t.len())
    }
}

#[cfg(windows)]
pub fn foreground_target() -> Option<isize> {
    win::foreground_target()
}

#[cfg(windows)]
pub fn window_info(hwnd: isize) -> Result<WindowInfo, WinOpError> {
    win::window_info(hwnd)
}

#[cfg(windows)]
pub fn list_windows() -> Vec<WindowInfo> {
    win::list_windows()
}

#[cfg(windows)]
pub fn toggle_topmost(hwnd: isize) -> Result<PinResult, WinOpError> {
    win::toggle_topmost(hwnd)
}

#[cfg(windows)]
#[allow(dead_code)]
pub fn set_topmost(hwnd: isize, on: bool) -> Result<PinResult, WinOpError> {
    win::set_topmost(hwnd, on)
}

#[cfg(windows)]
pub fn set_opacity_pct(hwnd: isize, pct: u8) -> Result<OpacityResult, WinOpError> {
    win::set_opacity_pct(hwnd, pct)
}

#[cfg(windows)]
pub fn step_opacity(hwnd: isize, delta: i16) -> Result<OpacityResult, WinOpError> {
    win::step_opacity(hwnd, delta)
}

#[cfg(windows)]
pub fn reset_window(hwnd: isize) -> Result<String, WinOpError> {
    win::reset_window(hwnd)
}

#[cfg(windows)]
pub fn focus_window(hwnd: isize) -> Result<String, WinOpError> {
    win::focus_window(hwnd)
}

#[cfg(windows)]
pub fn reset_all() -> usize {
    win::reset_all()
}

#[cfg(windows)]
pub fn modified_count() -> usize {
    win::modified_count()
}

#[cfg(not(windows))]
pub fn foreground_target() -> Option<isize> {
    None
}

#[cfg(not(windows))]
pub fn window_info(_hwnd: isize) -> Result<WindowInfo, WinOpError> {
    Err(WinOpError::Os(0))
}

#[cfg(not(windows))]
pub fn list_windows() -> Vec<WindowInfo> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn toggle_topmost(_hwnd: isize) -> Result<PinResult, WinOpError> {
    Err(WinOpError::Os(0))
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn set_topmost(_hwnd: isize, _on: bool) -> Result<PinResult, WinOpError> {
    Err(WinOpError::Os(0))
}

#[cfg(not(windows))]
pub fn set_opacity_pct(_hwnd: isize, _pct: u8) -> Result<OpacityResult, WinOpError> {
    Err(WinOpError::Os(0))
}

#[cfg(not(windows))]
pub fn step_opacity(_hwnd: isize, _delta: i16) -> Result<OpacityResult, WinOpError> {
    Err(WinOpError::Os(0))
}

#[cfg(not(windows))]
pub fn reset_window(_hwnd: isize) -> Result<String, WinOpError> {
    Err(WinOpError::Os(0))
}

#[cfg(not(windows))]
pub fn focus_window(_hwnd: isize) -> Result<String, WinOpError> {
    Err(WinOpError::Os(0))
}

#[cfg(not(windows))]
pub fn reset_all() -> usize {
    0
}

#[cfg(not(windows))]
pub fn modified_count() -> usize {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_and_step_respect_bounds() {
        assert_eq!(clamp_opacity_pct(-50), MIN_OPACITY_PCT);
        assert_eq!(clamp_opacity_pct(0), MIN_OPACITY_PCT);
        assert_eq!(clamp_opacity_pct(19), MIN_OPACITY_PCT);
        assert_eq!(clamp_opacity_pct(20), 20);
        assert_eq!(clamp_opacity_pct(75), 75);
        assert_eq!(clamp_opacity_pct(100), MAX_OPACITY_PCT);
        assert_eq!(clamp_opacity_pct(250), MAX_OPACITY_PCT);

        assert_eq!(step_opacity_pct(100, -10), 90);
        assert_eq!(step_opacity_pct(25, -10), 20);
        assert_eq!(step_opacity_pct(95, 10), 100);
        assert_eq!(step_opacity_pct(50, 0), 50);
    }

    #[test]
    fn pct_alpha_round_trip_across_valid_range() {
        assert_eq!(pct_to_alpha(100), 255);
        assert_eq!(pct_to_alpha(50), 128);
        assert_eq!(pct_to_alpha(20), 51);
        assert_eq!(pct_to_alpha(0), 51);
        assert_eq!(alpha_to_pct(255), 100);
        assert_eq!(alpha_to_pct(0), 0);
        for pct in MIN_OPACITY_PCT..=MAX_OPACITY_PCT {
            assert_eq!(alpha_to_pct(pct_to_alpha(pct)), pct, "roundtrip failed for {pct}%");
        }
    }

    #[test]
    fn parse_opacity_arg_variants() {
        assert_eq!(parse_opacity_arg(""), Some(OpacityArg::Presets));
        assert_eq!(parse_opacity_arg("   "), Some(OpacityArg::Presets));

        assert_eq!(parse_opacity_arg("reset"), Some(OpacityArg::Reset));
        assert_eq!(parse_opacity_arg("OFF"), Some(OpacityArg::Reset));
        assert_eq!(parse_opacity_arg("Clear"), Some(OpacityArg::Reset));
        assert_eq!(parse_opacity_arg(" full "), Some(OpacityArg::Reset));

        assert_eq!(parse_opacity_arg("70"), Some(OpacityArg::Percent(70)));
        assert_eq!(parse_opacity_arg("70%"), Some(OpacityArg::Percent(70)));
        assert_eq!(parse_opacity_arg("100%"), Some(OpacityArg::Percent(100)));
        assert_eq!(parse_opacity_arg("5"), Some(OpacityArg::Percent(20)));
        assert_eq!(parse_opacity_arg("150%"), Some(OpacityArg::Percent(100)));

        assert_eq!(parse_opacity_arg("+10"), Some(OpacityArg::Delta(10)));
        assert_eq!(parse_opacity_arg("-15%"), Some(OpacityArg::Delta(-15)));
        assert_eq!(parse_opacity_arg(" +5 % "), Some(OpacityArg::Delta(5)));

        assert_eq!(parse_opacity_arg("abc"), None);
        assert_eq!(parse_opacity_arg("%"), None);
        assert_eq!(parse_opacity_arg("+"), None);
        assert_eq!(parse_opacity_arg("-"), None);
        assert_eq!(parse_opacity_arg("++10"), None);
        assert_eq!(parse_opacity_arg("+-5"), None);
        assert_eq!(parse_opacity_arg("70px"), None);
    }

    #[test]
    fn excluded_shell_classes_are_case_insensitive() {
        assert!(is_excluded_class("Progman"));
        assert!(is_excluded_class("progman"));
        assert!(is_excluded_class("WorkerW"));
        assert!(is_excluded_class("Shell_TrayWnd"));
        assert!(is_excluded_class("Shell_SecondaryTrayWnd"));
        assert!(is_excluded_class("Windows.UI.Core.CoreWindow"));
        assert!(!is_excluded_class("Notepad"));
        assert!(!is_excluded_class("Chrome_WidgetWin_1"));
        assert!(!is_excluded_class("ApplicationFrameWindow"));
        assert!(!is_excluded_class(""));
    }

    #[test]
    fn win32_and_hresult_error_mapping() {
        assert_eq!(map_win32_code(5), WinOpError::AccessDenied);
        assert_eq!(map_win32_code(1400), WinOpError::InvalidWindow);
        assert_eq!(map_win32_code(87), WinOpError::Os(87));

        assert_eq!(map_hresult_code(0x8007_0005), WinOpError::AccessDenied);
        assert_eq!(map_hresult_code(0x8007_0578), WinOpError::InvalidWindow);
        assert_eq!(map_hresult_code(0x8000_4005), WinOpError::Os(0x8000_4005));
    }

    #[test]
    fn tracker_pin_opacity_eviction_and_pid_reuse_guard() {
        let mut t = Tracker::new();

        // Pin a non-topmost window -> tracked.
        t.record_pin(100, 42, true, false);
        assert_eq!(t.len(), 1);
        assert!(t.get_matching(100, 42).unwrap().pinned_by_us);
        assert!(!t.get_matching(100, 42).unwrap().was_topmost);

        // Unpin -> evicted since no opacity change.
        t.record_pin(100, 42, false, true);
        assert_eq!(t.len(), 0);

        // Pin an already-topmost window -> not modified by us, not retained.
        t.record_pin(101, 43, true, true);
        assert_eq!(t.len(), 0);

        // Add opacity + pin -> kept until both cleared.
        t.record_opacity(200, 50, 70, Some(OriginalLayered::AddedByUs), false);
        t.record_pin(200, 50, true, false);
        assert_eq!(t.len(), 1);
        // Subsequent opacity change preserves OriginalLayered::AddedByUs.
        t.record_opacity(
            200,
            50,
            50,
            Some(OriginalLayered::PreExisting {
                cr_key: 1,
                alpha: 200,
                flags: 2,
            }),
            true,
        );
        let e = t.get_matching(200, 50).unwrap();
        assert_eq!(e.opacity_pct, Some(50));
        assert_eq!(e.orig_layered, Some(OriginalLayered::AddedByUs));
        assert!(!e.was_topmost);

        // Returning opacity to 100 keeps entry while still pinned.
        t.record_opacity(200, 50, 100, None, true);
        assert_eq!(t.len(), 1);
        assert_eq!(t.get_matching(200, 50).unwrap().opacity_pct, None);
        assert_eq!(t.get_matching(200, 50).unwrap().orig_layered, None);

        // Unpinning now evicts it completely.
        t.record_pin(200, 50, false, true);
        assert_eq!(t.len(), 0);

        // Fading an already-topmost window preserves was_topmost == true so a subsequent pin
        // does not falsely mark pinned_by_us == true.
        t.record_opacity(250, 55, 70, Some(OriginalLayered::AddedByUs), true);
        let e = t.get_matching(250, 55).unwrap();
        assert!(e.was_topmost);
        assert!(!e.pinned_by_us);
        t.record_pin(250, 55, true, true);
        let e = t.get_matching(250, 55).unwrap();
        assert!(e.was_topmost);
        assert!(!e.pinned_by_us);
        t.record_opacity(250, 55, 100, None, true);
        assert_eq!(t.len(), 0);

        // HWND reuse guard: different PID does not match and is pruned.
        t.record_pin(300, 60, true, false);
        assert!(t.get_matching(300, 61).is_none());
        t.prune_with(|hwnd, pid| !(hwnd == 300 && pid == 60));
        assert_eq!(t.len(), 0);
    }

    #[test]
    fn user_messages_are_non_empty() {
        for err in [
            WinOpError::InvalidWindow,
            WinOpError::ProtectedWindow,
            WinOpError::AccessDenied,
            WinOpError::LayeredUnsupported,
            WinOpError::Rejected,
            WinOpError::Os(87),
        ] {
            assert!(!err.user_message().is_empty());
            assert_eq!(err.to_string(), err.user_message());
        }
    }
}
