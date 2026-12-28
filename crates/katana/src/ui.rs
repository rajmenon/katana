//! Tray-resident overlay: thin rounded prompt.

use std::sync::Mutex;

use crate::launcher::Launcher;

pub(crate) static STATE: Mutex<Option<Launcher>> = Mutex::new(None);
static LAST_SHOT: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

/// Tray callback `lParam` (low word). Balloon click opens the last screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayEvent {
    Toggle,
    Menu,
    OpenLastShot,
}

pub(crate) fn classify_tray_event(lparam: u32) -> Option<TrayEvent> {
    const NIN_SELECT: u32 = 0x0400;
    const NIN_KEYSELECT: u32 = 0x0401;
    const NIN_BALLOONUSERCLICK: u32 = 0x0405;
    const WM_CONTEXTMENU: u32 = 0x007B;
    const LBUTTONUP: u32 = 0x0202;
    const RBUTTONUP: u32 = 0x0205;
    match lparam & 0xFFFF {
        x if x == LBUTTONUP || x == NIN_SELECT || x == NIN_KEYSELECT => Some(TrayEvent::Toggle),
        x if x == RBUTTONUP || x == WM_CONTEXTMENU => Some(TrayEvent::Menu),
        x if x == NIN_BALLOONUSERCLICK => Some(TrayEvent::OpenLastShot),
        _ => None,
    }
}

#[cfg(windows)]
mod win {
    use super::STATE;
    use crate::capture::{capture, set_clipboard_png_dib};
    use crate::launcher::{Launcher, Outcome};
    use katana_core::ShotMode;
    use katana_shot::{dib_from_bgra, png_from_bgra};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};

    use windows::core::w;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT,
        POINT, RECT, SIZE, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateRoundRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse,
        EndPaint, FillRect, IntersectClipRect, InvalidateRect, LineTo, MoveToEx, RestoreDC, SaveDC,
        SelectObject, SetBkMode, SetDIBitsToDevice, SetTextColor, SetWindowRgn, TextOutW,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DT_CALCRECT, DT_END_ELLIPSIS,
        DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN,
        PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL,
        MOD_SHIFT, MOD_WIN,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, GetSystemMetrics, LoadCursorW,
        PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
        SetWindowPos, ShowWindow, TrackPopupMenu, TranslateMessage, CS_DROPSHADOW, CS_HREDRAW,
        CS_VREDRAW,
        HWND_TOPMOST, HTTRANSPARENT, IDC_ARROW, IDC_HAND, MF_CHECKED, MF_STRING, MSG, PM_REMOVE,
        SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
        SW_SHOW, SW_SHOWNOACTIVATE,
        TPM_BOTTOMALIGN,
        TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_ACTIVATE, WM_CHAR, WM_CLIPBOARDUPDATE, WM_COMMAND,
        KillTimer, SetTimer, WM_DESTROY, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL,
        WM_NCHITTEST, WM_PAINT, WM_TIMER, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    const HOT_PALETTE: i32 = 1;
    const HOT_SHOT_REGION: i32 = 2;
    const HOT_SHOT_WIN: i32 = 3;
    const HOT_SHOT_SCREEN: i32 = 4;
    const HOT_SHOT_LAST: i32 = 5;
    const HOT_CLIP: i32 = 6;
    const HOT_FILES: i32 = 7;
    const HOT_REC: i32 = 8;
    const HOT_PIN: i32 = 9;
    const HOT_ALPHA_DOWN: i32 = 10;
    const HOT_ALPHA_UP: i32 = 11;
    const HOT_POMO: i32 = 12;
    const HOT_ZOOM: i32 = 13;
    const HOT_LOUPE: i32 = 14;
    const TRAY_CB: u32 = 0x8001;
    const WM_WAKE: u32 = 0x8002;
    const WM_SHELL_DONE: u32 = 0x8003;
    const MENU_SHOW: usize = 1001;
    const MENU_QUIT: usize = 1002;
    const MENU_KW: usize = 1003;
    const MENU_TODO: usize = 1004;
    const MENU_SET: usize = 1005;
    const MENU_SHOTS: usize = 1006;
    const MENU_AWAKE: usize = 1007;
    const MENU_REC_STOP: usize = 1008;
    const MENU_RECS: usize = 1009;
    const MENU_WIN: usize = 1010;
    const MENU_WIN_RESET: usize = 1011;
    const MENU_POMO: usize = 1012;
    const MENU_TIMER: usize = 1013;
    const MENU_ZOOM: usize = 1014;
    const MENU_LOUPE: usize = 1015;
    const MENU_ZOOM_STOP: usize = 1016;
    const MENU_CLOCK_PAUSE: usize = 1017;
    const MENU_CLOCK_STOP: usize = 1018;
    const VK_ESCAPE: u16 = 0x1B;
    const VK_RETURN: u16 = 0x0D;
    const VK_BACK: u16 = 0x08;
    const VK_DOWN: u16 = 0x28;
    const VK_UP: u16 = 0x26;
    const VK_DELETE: u16 = 0x2E;
    const VK_LEFT: u16 = 0x25;
    const VK_RIGHT: u16 = 0x27;
    const VK_TAB: u16 = 0x09;
    const VK_HOME: u16 = 0x24;
    const VK_END: u16 = 0x23;
    const VK_PRIOR: u16 = 0x21;
    const VK_NEXT: u16 = 0x22;
    const SCROLLBAR_W: i32 = 12;
    const VK_MENU: u16 = 0x12;
    const VK_V: u16 = 0x56;
    const VK_T: u16 = 0x54;
    const VK_0: u16 = 0x30;
    const VK_NUMPAD0: u16 = 0x60;
    const VK_INSERT: u16 = 0x2D;
    const WM_SYSKEYDOWN: u32 = 0x0104;
    const WM_SYSCHAR: u32 = 0x0106;

    const PALETTE_W: i32 = 640;
    const FILE_W: i32 = 780;
    const H_BAR: i32 = 56;
    const ROW_H: i32 = 40;
    const FILE_ROW_H: i32 = 28;
    const MAX_ROWS: i32 = 8;
    const RADIUS: i32 = 14;

    // BGR COLORREF — zinc / amber chrome; indigo selection contrasts amber
    const BG: u32 = 0x0014_1416;
    const ROW_SEL: u32 = 0x00A3_3037; // RGB #3730A3 indigo-800
    const TEXT: u32 = 0x00F4_F4F5;
    const MUTED: u32 = 0x00A1_A1AA;
    const ACCENT: u32 = 0x0024_A5F5; // RGB #F5A524 amber
    const BORDER: u32 = 0x002E_2A24;
    const FAIL: u32 = 0x0028_28F0; // BGR red flash
    const PIN_TINT: u32 = 0x001A_2634; // subtle warm amber tint for unselected pinned windows
    const DIR_COLOR: u32 = 0x0038_B8E8;
    const FILE_COLOR: u32 = 0x00D0_D0D4;
    const TIMER_FAIL: usize = 1;
    const TIMER_CLOCK: usize = 2;
    static CLOCK_HUD: AtomicIsize = AtomicIsize::new(0);
    static CLOCK_TIMER_ON: AtomicBool = AtomicBool::new(false);
    static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
    static HUD_DRAG: AtomicBool = AtomicBool::new(false);
    static HUD_MOVED: AtomicBool = AtomicBool::new(false);
    static HUD_DRAG_DX: AtomicI32 = AtomicI32::new(0);
    static HUD_DRAG_DY: AtomicI32 = AtomicI32::new(0);
    static HUD_DOWN_X: AtomicI32 = AtomicI32::new(0);
    static HUD_DOWN_Y: AtomicI32 = AtomicI32::new(0);
    static HUD_POS_SET: AtomicBool = AtomicBool::new(false);
    static HUD_X: AtomicI32 = AtomicI32::new(0);
    static HUD_Y: AtomicI32 = AtomicI32::new(0);
    static HUD_CLASS: AtomicBool = AtomicBool::new(false);

    static VISIBLE: AtomicBool = AtomicBool::new(false);
    static LAST_H: AtomicI32 = AtomicI32::new(0);
    static LAST_W: AtomicI32 = AtomicI32::new(0);
    static LAST_TARGET: AtomicIsize = AtomicIsize::new(0);
    static LAST_FOCUS: AtomicIsize = AtomicIsize::new(0);
    static OPACITY_STEP: AtomicI32 =
        AtomicI32::new(crate::window_ops::DEFAULT_OPACITY_STEP as i32);
    static RESTORE_WINDOWS_ON_EXIT: AtomicBool = AtomicBool::new(true);

    pub(super) fn last_target_hwnd() -> isize {
        LAST_TARGET.load(Ordering::SeqCst)
    }
    static ANCHOR_X: AtomicI32 = AtomicI32::new(0);
    static ANCHOR_Y: AtomicI32 = AtomicI32::new(0);
    static PROMPT_SCROLL: AtomicI32 = AtomicI32::new(0);
    static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);
    static WND_ICON: AtomicIsize = AtomicIsize::new(0);
    static SINGLETON: AtomicIsize = AtomicIsize::new(0);
    static LAST_CLIP_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static FAIL_FLASH: AtomicI32 = AtomicI32::new(0);

    #[derive(Clone, Copy)]
    struct PaintTools {
        br_bg: HBRUSH,
        br_row_sel: HBRUSH,
        br_accent: HBRUSH,
        br_border: HBRUSH,
        br_fail: HBRUSH,
        br_pin_tint: HBRUSH,
        br_text: HBRUSH,
        br_muted: HBRUSH,
        br_dir: HBRUSH,
        br_file: HBRUSH,
        pen_border: HPEN,
        font: HFONT,
        small: HFONT,
    }

    struct GdiCache {
        tools: PaintTools,
        back_dc: HDC,
        back_bmp: HBITMAP,
        back_old: HGDIOBJ,
        back_w: i32,
        back_h: i32,
    }

    impl GdiCache {
        unsafe fn new() -> Self {
            Self {
                tools: PaintTools {
                    br_bg: CreateSolidBrush(COLORREF(BG)),
                    br_row_sel: CreateSolidBrush(COLORREF(ROW_SEL)),
                    br_accent: CreateSolidBrush(COLORREF(ACCENT)),
                    br_border: CreateSolidBrush(COLORREF(BORDER)),
                    br_fail: CreateSolidBrush(COLORREF(FAIL)),
                    br_pin_tint: CreateSolidBrush(COLORREF(PIN_TINT)),
                    br_text: CreateSolidBrush(COLORREF(TEXT)),
                    br_muted: CreateSolidBrush(COLORREF(MUTED)),
                    br_dir: CreateSolidBrush(COLORREF(DIR_COLOR)),
                    br_file: CreateSolidBrush(COLORREF(FILE_COLOR)),
                    pen_border: CreatePen(PS_SOLID, 1, COLORREF(BORDER)),
                    font: CreateFontW(
                        -16, 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI"),
                    ),
                    small: CreateFontW(
                        -12, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI"),
                    ),
                },
                back_dc: HDC::default(),
                back_bmp: HBITMAP::default(),
                back_old: HGDIOBJ::default(),
                back_w: 0,
                back_h: 0,
            }
        }

        unsafe fn ensure_backbuffer(&mut self, screen_hdc: HDC, w: i32, h: i32) -> Option<HDC> {
            if w <= 0 || h <= 0 {
                return None;
            }
            if !self.back_dc.0.is_null() && self.back_w == w && self.back_h == h {
                return Some(self.back_dc);
            }
            self.release_backbuffer();
            let dc = CreateCompatibleDC(screen_hdc);
            if dc.0.is_null() {
                return None;
            }
            let bmp = CreateCompatibleBitmap(screen_hdc, w, h);
            if bmp.0.is_null() {
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp);
            self.back_dc = dc;
            self.back_bmp = bmp;
            self.back_old = old;
            self.back_w = w;
            self.back_h = h;
            Some(dc)
        }

        unsafe fn release_backbuffer(&mut self) {
            if !self.back_dc.0.is_null() {
                if !self.back_old.0.is_null() {
                    SelectObject(self.back_dc, self.back_old);
                }
                if !self.back_bmp.0.is_null() {
                    let _ = DeleteObject(self.back_bmp);
                }
                let _ = DeleteDC(self.back_dc);
                self.back_dc = HDC::default();
                self.back_bmp = HBITMAP::default();
                self.back_old = HGDIOBJ::default();
                self.back_w = 0;
                self.back_h = 0;
            }
        }

        unsafe fn destroy(mut self) {
            self.release_backbuffer();
            let t = self.tools;
            let _ = DeleteObject(t.br_bg);
            let _ = DeleteObject(t.br_row_sel);
            let _ = DeleteObject(t.br_accent);
            let _ = DeleteObject(t.br_border);
            let _ = DeleteObject(t.br_fail);
            let _ = DeleteObject(t.br_pin_tint);
            let _ = DeleteObject(t.br_text);
            let _ = DeleteObject(t.br_muted);
            let _ = DeleteObject(t.br_dir);
            let _ = DeleteObject(t.br_file);
            let _ = DeleteObject(t.pen_border);
            let _ = DeleteObject(t.font);
            let _ = DeleteObject(t.small);
        }
    }

    thread_local! {
        static GDI: std::cell::RefCell<Option<GdiCache>> = const { std::cell::RefCell::new(None) };
    }

    unsafe fn paint_tools() -> PaintTools {
        GDI.with(|cell| {
            let mut slot = cell.borrow_mut();
            let cache = slot.get_or_insert_with(|| GdiCache::new());
            cache.tools
        })
    }

    unsafe fn acquire_backbuffer(screen_hdc: HDC, w: i32, h: i32) -> (PaintTools, Option<HDC>) {
        GDI.with(|cell| {
            let mut slot = cell.borrow_mut();
            let cache = slot.get_or_insert_with(|| GdiCache::new());
            let dc = cache.ensure_backbuffer(screen_hdc, w, h);
            (cache.tools, dc)
        })
    }

    unsafe fn release_backbuffer() {
        GDI.with(|cell| {
            if let Some(cache) = cell.borrow_mut().as_mut() {
                cache.release_backbuffer();
            }
        });
    }

    unsafe fn destroy_gdi_cache() {
        GDI.with(|cell| {
            if let Some(cache) = cell.borrow_mut().take() {
                cache.destroy();
            }
        });
    }

    fn trim_working_set() {
        unsafe {
            use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wndproc_inner(hwnd, msg, w, l)))
        {
            Ok(r) => r,
            Err(_) => {
                if msg == WM_DESTROY {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
        }
    }

    unsafe fn wndproc_inner(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match msg {
            m if m == WM_WAKE => {
                show(hwnd);
                LRESULT(0)
            }
            m if m == WM_SHELL_DONE => {
                let ptr = l.0 as *mut ShellDone;
                if !ptr.is_null() {
                    let done = Box::from_raw(ptr);
                    finish_shell_message(hwnd, done.cmdline, done.result);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            WM_TIMER => {
                if w.0 == TIMER_FAIL {
                    let n = FAIL_FLASH.fetch_sub(1, Ordering::SeqCst) - 1;
                    if n <= 0 {
                        FAIL_FLASH.store(0, Ordering::SeqCst);
                        let _ = KillTimer(hwnd, TIMER_FAIL);
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                } else if w.0 == TIMER_CLOCK {
                    let events = crate::timer::tick_one_second();
                    for ev in events {
                        crate::timer::play_chime(ev.is_pomo);
                        tray_info(hwnd, &ev.title, &ev.body);
                    }
                    sync_clock_ui(hwnd);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if w.0 as u32 == 0 && VISIBLE.load(Ordering::SeqCst) {
                    hide(hwnd);
                }
                LRESULT(0)
            }
            WM_CHAR => {
                let ch = w.0 as u32;
                if (32..127).contains(&ch) && !alt_down() {
                    let c = char::from_u32(ch).unwrap_or('?');
                    if let Ok(mut g) = STATE.lock() {
                        if let Some(ln) = g.as_mut() {
                            if ln.composing() {
                                ln.insert_at_caret(c);
                            } else if crate::search::todo_list_mode(&ln.query) && c == '+' {
                                ln.begin_todo_add();
                            } else if crate::search::todo_list_mode(&ln.query) && c == '%' {
                                ln.begin_todo_progress();
                            } else if crate::search::todo_list_mode(&ln.query) && c == '/' {
                                ln.begin_todo_filter();
                            } else {
                                ln.insert_at_caret(c);
                            }
                        }
                    }
                    relayout(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = w.0 as u16;
                let paste_key = (vk == VK_V && ctrl_down() && !alt_down())
                    || (vk == VK_INSERT && shift_down() && !ctrl_down() && !alt_down());
                if paste_key {
                    if let Some(text) = crate::capture::read_clipboard_text(4096) {
                        if let Ok(mut g) = STATE.lock() {
                            if let Some(ln) = g.as_mut() {
                                let _ = ln.paste_keyword_arg(&text);
                            }
                        }
                    }
                    relayout(hwnd);
                    return LRESULT(0);
                }
                if vk == 0x43 && ctrl_down() && !alt_down() {
                    let copied = STATE.lock().ok().and_then(|g| {
                        g.as_ref().and_then(|ln| {
                            if ln.composing() {
                                None
                            } else {
                                ln.copy_selected_path().ok()
                            }
                        })
                    });
                    if let Some(path) = copied {
                        tray_info(hwnd, "Path copied", &path);
                        return LRESULT(0);
                    }
                }
                if vk == VK_V && alt_down() {
                    if let Ok(mut g) = STATE.lock() {
                        if let Some(ln) = g.as_mut() {
                            if crate::search::is_todo_blade(&ln.query) && !ln.composing() {
                                match ln.mark_selected_todo_done() {
                                    Ok(_) => {}
                                    Err(e) => tray_info(hwnd, "Katana", &e),
                                }
                            }
                        }
                    }
                    relayout(hwnd);
                    return LRESULT(0);
                }
                if alt_down() && !ctrl_down() {
                    let win_sel = STATE.lock().ok().and_then(|g| {
                        g.as_ref().and_then(|ln| {
                            if crate::search::is_win_blade(&ln.query) && !ln.composing() {
                                ln.selected_window_hwnd().map(|h| (h, ln.selected))
                            } else {
                                None
                            }
                        })
                    });
                    if let Some((target_hwnd, sel_idx)) = win_sel {
                        let step = OPACITY_STEP.load(Ordering::Relaxed) as i16;
                        let handled = match vk {
                            VK_T => {
                                if let Err(e) = crate::window_ops::toggle_topmost(target_hwnd) {
                                    tray_info(hwnd, "Katana", &e.user_message());
                                }
                                true
                            }
                            VK_LEFT => {
                                if let Err(e) = crate::window_ops::step_opacity(target_hwnd, -step) {
                                    tray_info(hwnd, "Katana", &e.user_message());
                                }
                                true
                            }
                            VK_RIGHT => {
                                if let Err(e) = crate::window_ops::step_opacity(target_hwnd, step) {
                                    tray_info(hwnd, "Katana", &e.user_message());
                                }
                                true
                            }
                            VK_0 | VK_NUMPAD0 => {
                                if let Err(e) = crate::window_ops::reset_window(target_hwnd) {
                                    tray_info(hwnd, "Katana", &e.user_message());
                                }
                                true
                            }
                            _ => false,
                        };
                        if handled {
                            if let Ok(mut g) = STATE.lock() {
                                if let Some(ln) = g.as_mut() {
                                    ln.refresh_windows_keeping(target_hwnd, sel_idx);
                                }
                            }
                            let _ = SetWindowPos(
                                hwnd,
                                HWND_TOPMOST,
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                            relayout(hwnd);
                            return LRESULT(0);
                        }
                    }
                }
                if msg == WM_SYSKEYDOWN {
                    return DefWindowProcW(hwnd, msg, w, l);
                }
                if vk == VK_TAB && !ctrl_down() {
                    if let Ok(mut g) = STATE.lock() {
                        if let Some(ln) = g.as_mut() {
                            ln.handle_tab(shift_down());
                        }
                    }
                    relayout(hwnd);
                    return LRESULT(0);
                }
                match vk {
                    VK_ESCAPE => {
                        let hide_overlay = if let Ok(mut g) = STATE.lock() {
                            if let Some(ln) = g.as_mut() {
                                ln.go_back()
                            } else {
                                true
                            }
                        } else {
                            true
                        };
                        if hide_overlay {
                            hide(hwnd);
                        } else {
                            relayout(hwnd);
                        }
                    }
                    VK_RETURN => {
                        let is_shift = shift_down();
                        let handled = if let Ok(mut g) = STATE.lock() {
                            if let Some(ln) = g.as_mut() {
                                if ln.composing() {
                                    if let Err(e) = ln.commit_todo_input() {
                                        tray_info(hwnd, "Katana", &e);
                                    }
                                    true
                                } else if !is_shift && crate::search::todo_list_mode(&ln.query) {
                                    ln.begin_todo_edit();
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if handled {
                            relayout(hwnd);
                        } else if is_shift {
                            if let Err(e) = execute_explorer_and_maybe_hide(hwnd) {
                                tray_info(hwnd, "Katana", &e);
                            }
                        } else if let Err(e) = execute_and_maybe_hide(hwnd) {
                            tray_info(hwnd, "Katana", &e);
                        }
                    }
                    VK_BACK => {
                        if let Ok(mut g) = STATE.lock() {
                            if let Some(ln) = g.as_mut() {
                                ln.backspace_at_caret();
                            }
                        }
                        relayout(hwnd);
                    }
                    VK_LEFT => {
                        let changed = STATE
                            .lock()
                            .ok()
                            .and_then(|mut g| {
                                g.as_mut().map(|ln| {
                                    let prev = ln.caret;
                                    ln.move_caret(-1);
                                    ln.caret != prev
                                })
                            })
                            .unwrap_or(false);
                        if changed {
                            relayout(hwnd);
                        }
                    }
                    VK_RIGHT => {
                        let changed = STATE
                            .lock()
                            .ok()
                            .and_then(|mut g| {
                                g.as_mut().map(|ln| {
                                    // → at the end takes the ghost completion, like a shell.
                                    if ln.accept_completion() {
                                        true
                                    } else {
                                        let prev = ln.caret;
                                        ln.move_caret(1);
                                        ln.caret != prev
                                    }
                                })
                            })
                            .unwrap_or(false);
                        if changed {
                            relayout(hwnd);
                        }
                    }
                    VK_HOME => {
                        let changed = STATE
                            .lock()
                            .ok()
                            .and_then(|mut g| {
                                g.as_mut().map(|ln| {
                                    let prev = ln.caret;
                                    ln.caret_home();
                                    ln.caret != prev
                                })
                            })
                            .unwrap_or(false);
                        if changed {
                            relayout(hwnd);
                        }
                    }
                    VK_END => {
                        let changed = STATE
                            .lock()
                            .ok()
                            .and_then(|mut g| {
                                g.as_mut().map(|ln| {
                                    let prev = ln.caret;
                                    ln.caret_end();
                                    ln.caret != prev
                                })
                            })
                            .unwrap_or(false);
                        if changed {
                            relayout(hwnd);
                        }
                    }
                    VK_PRIOR => {
                        let changed = STATE
                            .lock()
                            .ok()
                            .and_then(|mut g| {
                                g.as_mut().map(|ln| {
                                    if crate::search::list_scroll_mode(&ln.query) && !ln.composing()
                                    {
                                        let prev = (ln.selected, ln.file_scroll);
                                        ln.page_files(false);
                                        (ln.selected, ln.file_scroll) != prev
                                    } else {
                                        false
                                    }
                                })
                            })
                            .unwrap_or(false);
                        if changed {
                            relayout(hwnd);
                        }
                    }
                    VK_NEXT => {
                        let changed = STATE
                            .lock()
                            .ok()
                            .and_then(|mut g| {
                                g.as_mut().map(|ln| {
                                    if crate::search::list_scroll_mode(&ln.query) && !ln.composing()
                                    {
                                        let prev = (ln.selected, ln.file_scroll);
                                        ln.page_files(true);
                                        (ln.selected, ln.file_scroll) != prev
                                    } else {
                                        false
                                    }
                                })
                            })
                            .unwrap_or(false);
                        if changed {
                            relayout(hwnd);
                        }
                    }
                    VK_DOWN => {
                        let changed = STATE
                            .lock()
                            .ok()
                            .and_then(|mut g| {
                                g.as_mut().map(|ln| {
                                    if !ln.hits.is_empty() && !ln.composing() {
                                        let next = (ln.selected + 1).min(ln.hits.len() - 1);
                                        if next != ln.selected {
                                            ln.selected = next;
                                            ln.ensure_file_scroll();
                                            return true;
                                        }
                                    }
                                    false
                                })
                            })
                            .unwrap_or(false);
                        if changed {
                            relayout(hwnd);
                        }
                    }
                    VK_UP => {
                        let changed = STATE
                            .lock()
                            .ok()
                            .and_then(|mut g| {
                                g.as_mut().map(|ln| {
                                    if !ln.composing() && ln.selected > 0 {
                                        ln.selected -= 1;
                                        ln.ensure_file_scroll();
                                        return true;
                                    }
                                    false
                                })
                            })
                            .unwrap_or(false);
                        if changed {
                            relayout(hwnd);
                        }
                    }
                    VK_DELETE => {
                        let is_clip = STATE
                            .lock()
                            .ok()
                            .and_then(|g| {
                                g.as_ref().map(|ln| crate::search::is_clip_blade(&ln.query))
                            })
                            .unwrap_or(false);
                        if is_clip {
                            if let Ok(mut g) = STATE.lock() {
                                if let Some(ln) = g.as_mut() {
                                    match ln.delete_selected_clip() {
                                        Ok(_) => {}
                                        Err(e) => tray_info(hwnd, "Katana", &e),
                                    }
                                }
                            }
                            relayout(hwnd);
                        } else {
                            // Drop the lock before relayout, which takes it again.
                            if let Ok(mut g) = STATE.lock() {
                                if let Some(ln) = g.as_mut() {
                                    // Delete on a recent row with an empty prompt forgets it.
                                    let home = crate::search::is_home_query(&ln.query);
                                    if !(home && ln.forget_selected_recent()) {
                                        ln.delete_at_caret();
                                    }
                                }
                            }
                            relayout(hwnd);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = ((l.0 as u32) & 0xFFFF) as i16 as i32;
                let y = (((l.0 as u32) >> 16) & 0xFFFF) as i16 as i32;
                let header_top = H_BAR + 4;
                let in_header = y >= header_top && y < header_top + 20;
                let (file_mode, scroll_mode) = STATE
                    .lock()
                    .ok()
                    .and_then(|g| {
                        g.as_ref().map(|ln| {
                            (
                                crate::search::is_file_blade(&ln.query),
                                crate::search::list_scroll_mode(&ln.query),
                            )
                        })
                    })
                    .unwrap_or((false, false));
                let row_h = if file_mode { FILE_ROW_H } else { ROW_H };
                let list_top = if file_mode {
                    header_top + 20
                } else {
                    header_top
                };
                let width = if file_mode { FILE_W } else { PALETTE_W };
                let page = crate::search::FILE_PAGE;
                if y < H_BAR {
                    set_caret_from_click(hwnd, x);
                    relayout(hwnd);
                } else if file_mode && in_header {
                    let col = crate::search::file_column_at(x);
                    if let Ok(mut g) = STATE.lock() {
                        if let Some(ln) = g.as_mut() {
                            ln.cycle_file_sort(col);
                        }
                    }
                    relayout(hwnd);
                } else if scroll_mode && x >= width - SCROLLBAR_W - 4 {
                    let track_h = (page as i32) * row_h;
                    let click_y = y - list_top;
                    if click_y >= 0 && click_y <= track_h {
                        if let Ok(mut g) = STATE.lock() {
                            if let Some(ln) = g.as_mut() {
                                let vis = crate::search::list_page(&ln.query);
                                ln.file_scroll = crate::search::scroll_from_track_click(
                                    ln.hits.len(),
                                    vis,
                                    track_h,
                                    click_y,
                                );
                                ln.ensure_file_scroll();
                            }
                        }
                        relayout(hwnd);
                    }
                } else if scroll_mode && y >= list_top {
                    let row = ((y - list_top) / row_h) as usize;
                    if let Ok(mut g) = STATE.lock() {
                        if let Some(ln) = g.as_mut() {
                            let abs = ln.file_scroll + row;
                            if abs < ln.hits.len() {
                                ln.selected = abs;
                            }
                        }
                    }
                    relayout(hwnd);
                }
                LRESULT(0)
            }
            m if m == WM_MOUSEWHEEL => {
                let delta = ((w.0 as u32 >> 16) as i16) as i32;
                let steps = -delta / 120;
                if steps != 0 {
                    if let Ok(mut g) = STATE.lock() {
                        if let Some(ln) = g.as_mut() {
                            if crate::search::list_scroll_mode(&ln.query) {
                                ln.scroll_files_by(steps);
                            }
                        }
                    }
                    relayout(hwnd);
                }
                LRESULT(0)
            }
            m if m == WM_SYSCHAR => {
                // Suppress Windows menu beep for Alt+key blade shortcuts (Alt+V, Alt+T, Alt+0).
                LRESULT(0)
            }
            WM_HOTKEY => {
                match w.0 as i32 {
                    HOT_PALETTE => toggle(hwnd),
                    HOT_CLIP => show_blade(hwnd, "/clip"),
                    HOT_FILES => show_blade(hwnd, "/f "),
                    HOT_REC => {
                        if crate::record::is_recording() {
                            crate::record::request_stop();
                        } else {
                            begin_recording(hwnd, katana_core::RecAction::Screen);
                        }
                    }
                    HOT_SHOT_REGION => run_shot(hwnd, ShotMode::Region),
                    HOT_SHOT_WIN => run_shot(hwnd, ShotMode::Window),
                    HOT_SHOT_SCREEN => run_shot(hwnd, ShotMode::Screen),
                    HOT_SHOT_LAST => run_shot(hwnd, ShotMode::Last),
                    HOT_PIN => run_hotkey_pin(hwnd),
                    HOT_ALPHA_DOWN => {
                        let step = OPACITY_STEP.load(Ordering::Relaxed) as i16;
                        run_hotkey_opacity(hwnd, -step);
                    }
                    HOT_ALPHA_UP => {
                        let step = OPACITY_STEP.load(Ordering::Relaxed) as i16;
                        run_hotkey_opacity(hwnd, step);
                    }
                    HOT_POMO => {
                        let snap = crate::timer::pomo_toggle_pause();
                        sync_clock_ui(hwnd);
                        let title = if snap.paused {
                            "Pomodoro paused"
                        } else {
                            "Pomodoro running"
                        };
                        tray_info(
                            hwnd,
                            title,
                            &format!(
                                "{} {} (#{})",
                                snap.phase.label(),
                                crate::timer::format_mmss(snap.remaining_secs),
                                snap.completed
                            ),
                        );
                    }
                    HOT_ZOOM => {
                        if VISIBLE.load(Ordering::SeqCst) {
                            hide(hwnd);
                        }
                        crate::zoom::toggle_screen_zoom(crate::zoom::DEFAULT_SCREEN_ZOOM);
                    }
                    HOT_LOUPE => {
                        if VISIBLE.load(Ordering::SeqCst) {
                            hide(hwnd);
                        }
                        crate::zoom::toggle_loupe(crate::zoom::DEFAULT_LOUPE_ZOOM);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            m if m == TRAY_CB => {
                match crate::ui::classify_tray_event(l.0 as u32) {
                    Some(crate::ui::TrayEvent::Toggle) => toggle(hwnd),
                    Some(crate::ui::TrayEvent::Menu) => tray_menu(hwnd),
                    Some(crate::ui::TrayEvent::OpenLastShot) => open_last_shot(),
                    None => {}
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                match w.0 & 0xFFFF {
                    MENU_SHOW => show(hwnd),
                    MENU_KW => crate::editors::open_studio("shortcuts"),
                    MENU_TODO => crate::editors::open_studio("todos"),
                    MENU_SET => crate::editors::open_studio("settings"),
                    MENU_SHOTS => open_shot_folder(),
                    MENU_AWAKE => toggle_awake_ui(hwnd),
                    MENU_WIN => show_blade(hwnd, "/win"),
                    MENU_WIN_RESET => {
                        let n = crate::window_ops::reset_all();
                        tray_info(
                            hwnd,
                            "Windows restored",
                            &format!("Reset {n} window{}", if n == 1 { "" } else { "s" }),
                        );
                    }
                    MENU_REC_STOP => crate::record::request_stop(),
                    MENU_RECS => open_rec_folder(),
                    MENU_POMO => show_blade(hwnd, "/pomo"),
                    MENU_TIMER => show_blade(hwnd, "/timer "),
                    MENU_ZOOM => {
                        hide(hwnd);
                        crate::zoom::toggle_screen_zoom(crate::zoom::DEFAULT_SCREEN_ZOOM);
                    }
                    MENU_LOUPE => {
                        hide(hwnd);
                        crate::zoom::toggle_loupe(crate::zoom::DEFAULT_LOUPE_ZOOM);
                    }
                    MENU_ZOOM_STOP => crate::zoom::stop_all(),
                    MENU_CLOCK_PAUSE => {
                        if crate::timer::pomo_snapshot().is_some() {
                            let _ = crate::timer::pomo_toggle_pause();
                        } else {
                            let _ = crate::timer::timer_toggle_pause();
                        }
                        sync_clock_ui(hwnd);
                    }
                    MENU_CLOCK_STOP => {
                        crate::timer::pomo_stop();
                        crate::timer::timer_stop();
                        sync_clock_ui(hwnd);
                    }
                    MENU_QUIT => {
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            m if m == WM_CLIPBOARDUPDATE => {
                ingest_clipboard(12);
                LRESULT(0)
            }
            m if m == crate::record::WM_REC_BEGAN => {
                if let Some(ev) = crate::record::pop_event() {
                    set_recording_chrome(hwnd, true);
                    let (x, y, w, h) = ev.bounds;
                    if w > 1 && h > 1 {
                        show_rec_outline(x, y, w, h);
                    }
                }
                LRESULT(0)
            }
            m if m == crate::record::WM_REC_DONE => {
                if let Some(ev) = crate::record::pop_event() {
                    if ev.kind == crate::record::RecEventKind::Saved {
                        present_saved(hwnd, &ev.path, &ev.detail);
                    }
                }
                LRESULT(0)
            }
            m if m == crate::record::WM_REC_FAIL => {
                set_recording_chrome(hwnd, false);
                if let Some(ev) = crate::record::pop_event() {
                    if ev.kind == crate::record::RecEventKind::Failed
                        && !ev.detail.is_empty()
                        && ev.detail != "cancelled"
                    {
                        tray_info(hwnd, "Recording failed", &ev.detail);
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                crate::record::request_stop();
                hide_rec_dot();
                hide_rec_outline();
                remove_tray(hwnd);
                for id in [
                    HOT_PALETTE,
                    HOT_SHOT_REGION,
                    HOT_SHOT_WIN,
                    HOT_SHOT_SCREEN,
                    HOT_SHOT_LAST,
                    HOT_CLIP,
                    HOT_FILES,
                    HOT_REC,
                    HOT_PIN,
                    HOT_ALPHA_DOWN,
                    HOT_ALPHA_UP,
                    HOT_POMO,
                    HOT_ZOOM,
                    HOT_LOUPE,
                ] {
                    let _ = UnregisterHotKey(hwnd, id);
                }
                let h = SINGLETON.swap(0, Ordering::SeqCst);
                if h != 0 {
                    let _ = CloseHandle(HANDLE(h as *mut _));
                }
                crate::keepawake::set(false);
                let _ = KillTimer(hwnd, TIMER_CLOCK);
                hide_clock_hud();
                crate::zoom::stop_all();
                if RESTORE_WINDOWS_ON_EXIT.load(Ordering::SeqCst) {
                    let _ = crate::window_ops::reset_all();
                }
                destroy_gdi_cache();
                destroy_cached_icons();
                let _ = KillTimer(hwnd, TIMER_FAIL);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }

    const PREVIEW_H: i32 = 148;

    fn alt_down() -> bool {
        unsafe { GetKeyState(VK_MENU as i32) as u16 & 0x8000 != 0 }
    }

    fn ctrl_down() -> bool {
        unsafe { GetKeyState(0x11) as u16 & 0x8000 != 0 }
    }

    fn shift_down() -> bool {
        unsafe { GetKeyState(0x10) as u16 & 0x8000 != 0 }
    }

    fn overlay_height(hits: usize, file_mode: bool, preview: bool, footer: bool) -> i32 {
        let rows = (hits as i32).min(MAX_ROWS);
        if rows == 0 {
            H_BAR
        } else {
            let row_h = if file_mode { FILE_ROW_H } else { ROW_H };
            H_BAR
                + 6
                + rows * row_h
                + if footer {
                    if file_mode {
                        40
                    } else {
                        28
                    }
                } else {
                    8
                }
                + if file_mode { 22 } else { 0 }
                + if preview { PREVIEW_H } else { 0 }
        }
    }

    fn overlay_width(file_mode: bool) -> i32 {
        if file_mode { FILE_W } else { PALETTE_W }
    }

    fn work_area_at(x: i32, y: i32) -> RECT {
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        unsafe {
            let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                return mi.rcWork;
            }
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            }
        }
    }

    fn place_near_cursor(width: i32, h: i32) -> (i32, i32) {
        let ax = ANCHOR_X.load(Ordering::Relaxed);
        let ay = ANCHOR_Y.load(Ordering::Relaxed);
        let gap = 16;
        let work = work_area_at(ax, ay);
        let mut x = ax + gap;
        let mut y = ay + gap;
        if x + width > work.right {
            x = ax - width - gap;
        }
        if y + h > work.bottom {
            y = ay - h - gap;
        }
        x = x.max(work.left).min(work.right.saturating_sub(width));
        y = y.max(work.top).min(work.bottom.saturating_sub(h));
        (x, y)
    }

    unsafe fn apply_dwm_round_once(hwnd: HWND) {
        use windows::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWCP_ROUND, DWMWA_WINDOW_CORNER_PREFERENCE,
        };
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&pref) as u32,
        );
    }

    unsafe fn apply_round(hwnd: HWND, width: i32, h: i32) {
        let rgn = CreateRoundRectRgn(0, 0, width + 1, h + 1, RADIUS * 2, RADIUS * 2);
        let _ = SetWindowRgn(hwnd, rgn, true);
    }

    fn relayout(hwnd: HWND) {
        let (n, files, preview, footer) = STATE
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|l| {
                    let sel = l.hits.get(l.selected);
                    let preview = sel
                        .map(crate::search::clip_hit_is_image)
                        .unwrap_or(false);
                    let footer = l.footer().is_some();
                    (
                        l.hits.len(),
                        crate::search::is_file_blade(&l.query),
                        preview,
                        footer,
                    )
                })
            })
            .unwrap_or((0, false, false, false));
        let h = overlay_height(n, files, preview, footer);
        let width = overlay_width(files);
        if h == LAST_H.load(Ordering::Relaxed)
            && width == LAST_W.load(Ordering::Relaxed)
            && VISIBLE.load(Ordering::SeqCst)
        {
            unsafe {
                let _ = InvalidateRect(hwnd, None, false);
            }
            return;
        }
        LAST_H.store(h, Ordering::Relaxed);
        LAST_W.store(width, Ordering::Relaxed);
        let (x, y) = place_near_cursor(width, h);
        unsafe {
            apply_round(hwnd, width, h);
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                width,
                h,
                if VISIBLE.load(Ordering::SeqCst) {
                    SWP_SHOWWINDOW
                } else {
                    SWP_NOACTIVATE
                },
            );
            let _ = InvalidateRect(hwnd, None, false);
        }
    }

    fn ingest_clipboard(retries: usize) {
        unsafe {
            use windows::Win32::System::DataExchange::{
                CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
                RegisterClipboardFormatW,
            };
            use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
            use windows::core::w;
            const CF_UNICODETEXT: u32 = 13;
            const CF_TEXT: u32 = 1;
            const CF_DIB: u32 = 8;
            let seq = GetClipboardSequenceNumber();
            if seq == LAST_CLIP_SEQ.load(Ordering::Relaxed) && seq != 0 {
                return;
            }
            let mut opened = false;
            let attempts = retries.max(1);
            for i in 0..attempts {
                if OpenClipboard(HWND(std::ptr::null_mut())).is_ok() {
                    opened = true;
                    break;
                }
                if i + 1 < attempts {
                    std::thread::sleep(std::time::Duration::from_millis(8));
                }
            }
            if !opened {
                return;
            }
            let png_fmt = RegisterClipboardFormatW(w!("PNG"));
            let png = if png_fmt != 0 {
                GetClipboardData(png_fmt).ok().and_then(|h| hglobal_bytes(h.0))
            } else {
                None
            };
            let dib = GetClipboardData(CF_DIB)
                .ok()
                .and_then(|h| hglobal_bytes(h.0));
            let text = GetClipboardData(CF_UNICODETEXT)
                .ok()
                .and_then(|h| {
                    let p = GlobalLock(windows::Win32::Foundation::HGLOBAL(h.0));
                    if p.is_null() {
                        return None;
                    }
                    let mut n = 0usize;
                    let ptr = p as *const u16;
                    while *ptr.add(n) != 0 && n < 1_000_000 {
                        n += 1;
                    }
                    let slice = std::slice::from_raw_parts(ptr, n);
                    let s = String::from_utf16(slice).ok();
                    let _ = GlobalUnlock(windows::Win32::Foundation::HGLOBAL(h.0));
                    s
                })
                .or_else(|| {
                    GetClipboardData(CF_TEXT).ok().and_then(|h| {
                        let bytes = hglobal_bytes(h.0)?;
                        let n = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                        Some(String::from_utf8_lossy(&bytes[..n]).into_owned())
                    })
                });
            let _ = CloseClipboard();
            let Some(payload) = crate::capture::pick_clip_payload(text, png, dib) else {
                return;
            };
            LAST_CLIP_SEQ.store(seq, Ordering::Relaxed);
            if let Ok(mut g) = STATE.lock() {
                if let Some(ln) = g.as_mut() {
                    match payload {
                        crate::capture::ClipPayload::Text(s) => {
                            let _ = ln.ingest_clipboard_text(&s);
                        }
                        crate::capture::ClipPayload::Image(b) => {
                            let _ = ln.ingest_clipboard_image(&b);
                        }
                    }
                }
            }

            fn hglobal_bytes(raw: *mut core::ffi::c_void) -> Option<Vec<u8>> {
                if raw.is_null() {
                    return None;
                }
                let hg = windows::Win32::Foundation::HGLOBAL(raw);
                let p = unsafe { GlobalLock(hg) };
                if p.is_null() {
                    return None;
                }
                let n = unsafe { GlobalSize(hg) };
                let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, n) }.to_vec();
                let _ = unsafe { GlobalUnlock(hg) };
                if bytes.is_empty() {
                    None
                } else {
                    Some(bytes)
                }
            }
        }
    }

    fn remember_foreground(overlay: HWND) {
        unsafe {
            use windows::Win32::Graphics::Gdi::ClientToScreen;
            use windows::Win32::UI::WindowsAndMessaging::{
                GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
            };
            let fg = GetForegroundWindow();
            if fg.0.is_null() || fg == overlay {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                ANCHOR_X.store(pt.x, Ordering::SeqCst);
                ANCHOR_Y.store(pt.y, Ordering::SeqCst);
                return;
            }
            LAST_TARGET.store(fg.0 as isize, Ordering::SeqCst);
            LAST_FOCUS.store(fg.0 as isize, Ordering::SeqCst);
            let tid = GetWindowThreadProcessId(fg, None);
            let mut info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let mut anchored = false;
            if GetGUIThreadInfo(tid, &mut info).is_ok() {
                if !info.hwndFocus.0.is_null() {
                    LAST_FOCUS.store(info.hwndFocus.0 as isize, Ordering::SeqCst);
                }
                if !info.hwndCaret.0.is_null() {
                    let mut pt = POINT {
                        x: info.rcCaret.left,
                        y: info.rcCaret.bottom,
                    };
                    if ClientToScreen(info.hwndCaret, &mut pt).as_bool() {
                        ANCHOR_X.store(pt.x, Ordering::SeqCst);
                        ANCHOR_Y.store(pt.y, Ordering::SeqCst);
                        anchored = true;
                    }
                }
            }
            if !anchored {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                ANCHOR_X.store(pt.x, Ordering::SeqCst);
                ANCHOR_Y.store(pt.y, Ordering::SeqCst);
            }
        }
    }

    fn restore_target() {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_RESTORE};
            let h = LAST_TARGET.load(Ordering::SeqCst);
            if h != 0 {
                let target = HWND(h as *mut _);
                let _ = ShowWindow(target, SW_RESTORE);
                let _ = SetForegroundWindow(target);
            }
        }
    }

    fn run_shot(hwnd: HWND, mode: ShotMode) {
        hide(hwnd);
        restore_target();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let last = STATE
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|l| l.last_region));
        let frame = match capture(mode, last) {
            Ok(f) => f,
            Err(e) => {
                if e != "cancelled" {
                    tray_info(hwnd, "Katana", &format!("Screenshot failed: {e}"));
                }
                return;
            }
        };
        if let Ok(mut g) = STATE.lock() {
            if let Some(ln) = g.as_mut() {
                let _ = ln.complete_capture(mode, frame.rect, &frame.bgra);
            }
        }
        if let (Ok(png), Ok(dib)) = (
            png_from_bgra(frame.rect.w as u32, frame.rect.h as u32, &frame.bgra),
            dib_from_bgra(frame.rect.w as u32, frame.rect.h as u32, &frame.bgra),
        ) {
            let _ = set_clipboard_png_dib(&png, &dib);
            let path = crate::persist::next_shot_path();
            let saved = std::fs::write(&path, &png).is_ok();
            if saved {
                if let Ok(mut g) = super::LAST_SHOT.lock() {
                    *g = Some(path.clone());
                }
                tray_info(
                    hwnd,
                    "Screenshot saved",
                    &format!("{}\nClick to open  ·  also on clipboard", path.display()),
                );
            } else {
                tray_info(
                    hwnd,
                    "Screenshot copied",
                    "On the clipboard.\nCould not write Pictures\\Katana",
                );
            }
        }
    }

    static REC_DOT: AtomicIsize = AtomicIsize::new(0);
    static REC_ICON: AtomicIsize = AtomicIsize::new(0);
    static REC_OUTLINE: AtomicIsize = AtomicIsize::new(0);

    fn exclude_from_capture(hwnd: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
        };
        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
    }

    fn set_recording_chrome(hwnd: HWND, on: bool) {
        if on {
            show_rec_dot();
            set_tray_icon(hwnd, recording_icon());
        } else {
            hide_rec_dot();
            hide_rec_outline();
            set_tray_icon(hwnd, load_app_icon());
        }
        refresh_tray_tip(hwnd);
    }

    fn show_rec_dot() {
        if REC_DOT.load(Ordering::SeqCst) != 0 {
            return;
        }
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let class = w!("KatanaRecDot");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(dot_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let cx = GetSystemMetrics(SM_CXSCREEN);
            let Ok(dot) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                class,
                w!("Recording — click to stop"),
                WS_POPUP,
                cx - 36,
                16,
                18,
                18,
                None,
                None,
                hinst,
                None,
            ) else {
                return;
            };
            use windows::Win32::UI::WindowsAndMessaging::{
                SetLayeredWindowAttributes, LWA_COLORKEY,
            };
            let _ = SetLayeredWindowAttributes(dot, COLORREF(0x00FF00FF), 0, LWA_COLORKEY);
            exclude_from_capture(dot);
            REC_DOT.store(dot.0 as isize, Ordering::SeqCst);
            let _ = ShowWindow(dot, SW_SHOWNOACTIVATE);
        }
    }

    fn hide_rec_dot() {
        let h = REC_DOT.swap(0, Ordering::SeqCst);
        if h != 0 {
            unsafe {
                let _ = DestroyWindow(HWND(h as *mut _));
            }
        }
    }

    fn show_rec_outline(cap_x: i32, cap_y: i32, cap_w: i32, cap_h: i32) {
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, GetDC, ReleaseDC, AC_SRC_ALPHA,
            AC_SRC_OVER, BLENDFUNCTION,
        };
            use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};
        hide_rec_outline();
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            let frame = crate::record::outline_geometry(cap_x, cap_y, cap_w, cap_h, vx, vy, vw, vh);
            if frame.w < 4 || frame.h < 4 || frame.w > 16_000 || frame.h > 16_000 {
                return;
            }
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let class = w!("KatanaRecOutline");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(outline_proc),
                hInstance: hinst.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TRANSPARENT
                    | WS_EX_LAYERED
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOPMOST,
                class,
                w!("Katana recording"),
                WS_POPUP,
                frame.x,
                frame.y,
                frame.w,
                frame.h,
                None,
                None,
                hinst,
                None,
            ) else {
                return;
            };
            exclude_from_capture(hwnd);
            let pixels = outline_bitmap(&frame);
            let screen = GetDC(HWND(std::ptr::null_mut()));
            let mem = CreateCompatibleDC(screen);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: frame.w,
                    biHeight: -frame.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0 as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .unwrap_or_default();
            if !bits.is_null() && !pixels.is_empty() {
                std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast(), pixels.len());
            }
            let old = SelectObject(mem, bmp);
            let dst = POINT { x: frame.x, y: frame.y };
            let size = SIZE { cx: frame.w, cy: frame.h };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                screen,
                Some(&dst),
                Some(&size),
                mem,
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem, old);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(mem);
            ReleaseDC(HWND(std::ptr::null_mut()), screen);
            REC_OUTLINE.store(hwnd.0 as isize, Ordering::SeqCst);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                frame.x,
                frame.y,
                frame.w,
                frame.h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn outline_bitmap(frame: &crate::record::Outline) -> Vec<u8> {
        let w = frame.w as usize;
        let h = frame.h as usize;
        let mut buf = vec![0u8; w * h * 4];
        let pad = crate::record::OUTLINE_RED + crate::record::OUTLINE_DIM;
        let x0 = (frame.hole_x - pad).max(0);
        let y0 = (frame.hole_y - pad).max(0);
        let x1 = (frame.hole_x + frame.hole_w + pad).min(frame.w);
        let y1 = (frame.hole_y + frame.hole_h + pad).min(frame.h);
        for y in y0..y1 {
            for x in x0..x1 {
                let px = crate::record::outline_pixel(
                    x,
                    y,
                    frame.hole_x,
                    frame.hole_y,
                    frame.hole_w,
                    frame.hole_h,
                );
                if px[3] == 0 {
                    continue;
                }
                let i = (y as usize * w + x as usize) * 4;
                buf[i..i + 4].copy_from_slice(&px);
            }
        }
        buf
    }

    fn hide_rec_outline() {
        let h = REC_OUTLINE.swap(0, Ordering::SeqCst);
        if h != 0 {
            unsafe {
                let _ = DestroyWindow(HWND(h as *mut _));
            }
        }
    }

    unsafe extern "system" fn outline_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match msg {
            m if m == WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_DESTROY => {
                REC_OUTLINE.store(0, Ordering::SeqCst);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }

    unsafe extern "system" fn dot_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match msg {
            WM_LBUTTONUP => {
                crate::record::request_stop();
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let bg = CreateSolidBrush(COLORREF(0x00FF00FF));
                let area = RECT {
                    left: 0,
                    top: 0,
                    right: 18,
                    bottom: 18,
                };
                FillRect(hdc, &area, bg);
                let _ = DeleteObject(bg);
                let pen = CreatePen(PS_SOLID, 2, COLORREF(0x00F4F4F5));
                let brush = CreateSolidBrush(COLORREF(0x00481DE1));
                let old_pen = SelectObject(hdc, pen);
                let old_brush = SelectObject(hdc, brush);
                let _ = Ellipse(hdc, 1, 1, 17, 17);
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_brush);
                let _ = DeleteObject(pen);
                let _ = DeleteObject(brush);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                REC_DOT.store(0, Ordering::SeqCst);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }

    fn recording_icon() -> windows::Win32::UI::WindowsAndMessaging::HICON {
        use windows::Win32::Graphics::Gdi::{
            CreateBitmap, CreateDIBSection, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            DIB_RGB_COLORS,
        };
        use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO, HICON};
        let existing = REC_ICON.load(Ordering::SeqCst);
        if existing != 0 {
            return HICON(existing as *mut _);
        }
        unsafe {
            let mut pixels = vec![0u8; 16 * 16 * 4];
            for y in 0..16 {
                for x in 0..16 {
                    let dx = x as i32 - 7;
                    let dy = y as i32 - 7;
                    if dx * dx + dy * dy <= 30 {
                        let i = (y * 16 + x) * 4;
                        pixels[i] = 0x48;
                        pixels[i + 1] = 0x1D;
                        pixels[i + 2] = 0xE1;
                        pixels[i + 3] = 255;
                    }
                }
            }
            let screen = GetDC(HWND(std::ptr::null_mut()));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 16,
                    biHeight: -16,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0 as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let color = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .unwrap_or_default();
            if !bits.is_null() {
                std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast(), pixels.len());
            }
            let mask_bits = [0u8; 32];
            let mask = CreateBitmap(16, 16, 1, 1, Some(mask_bits.as_ptr().cast()));
            let icon = CreateIconIndirect(&ICONINFO {
                fIcon: windows::Win32::Foundation::BOOL(1),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: color,
            })
            .unwrap_or_else(|_| load_app_icon());
            let _ = DeleteObject(color);
            let _ = DeleteObject(mask);
            ReleaseDC(HWND(std::ptr::null_mut()), screen);
            if !icon.0.is_null() {
                REC_ICON.store(icon.0 as isize, Ordering::SeqCst);
            }
            icon
        }
    }

    fn set_tray_icon(hwnd: HWND, icon: windows::Win32::UI::WindowsAndMessaging::HICON) {
        use windows::Win32::UI::Shell::{
            Shell_NotifyIconW, NIF_ICON, NIM_MODIFY, NOTIFYICONDATAW,
        };
        unsafe {
            let mut nid = NOTIFYICONDATAW::default();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_ICON;
            nid.hIcon = icon;
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn begin_recording(hwnd: HWND, action: katana_core::RecAction) {
        use katana_core::RecAction;
        match action {
            RecAction::Menu => {}
            RecAction::Stop => {
                hide(hwnd);
                if crate::record::is_recording() {
                    crate::record::request_stop();
                } else {
                    tray_info(hwnd, "Katana", "Not recording");
                }
            }
            RecAction::Screen | RecAction::Region => {
                hide(hwnd);
                if crate::record::is_recording() {
                    tray_info(hwnd, "Katana", "Already recording — stop it first");
                    return;
                }
                let settings = crate::persist::Settings::load(&crate::persist::settings_path());
                let job = crate::record::RecJob {
                    fps: settings.rec_fps,
                    system_audio: settings.rec_audio_system,
                    mic: settings.rec_audio_mic,
                    output_dir: crate::persist::rec_dir_from_setting(&settings.rec_output_dir),
                    pick_region: action == RecAction::Region,
                };
                if let Err(e) = crate::record::start(hwnd, job) {
                    tray_info(hwnd, "Recording failed", &e);
                }
            }
        }
    }

    fn present_saved(hwnd: HWND, path: &std::path::Path, detail: &str) {
        set_recording_chrome(hwnd, false);
        if let Ok(mut g) = super::LAST_SHOT.lock() {
            *g = Some(path.to_path_buf());
        }
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let line = if detail.is_empty() {
            format!("{name}\nOpen file  ·  Open folder")
        } else {
            format!("{name}\n{detail}\nOpen file  ·  Open folder")
        };
        tray_info(hwnd, "Recording saved", &line);
        let dir = path.parent().unwrap_or(path);
        if let Ok(mut g) = STATE.lock() {
            if let Some(ln) = g.as_mut() {
                ln.offer_recording(path, dir);
            }
        }
        VISIBLE.store(true, Ordering::SeqCst);
        relayout(hwnd);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    fn open_rec_folder() {
        let settings = crate::persist::Settings::load(&crate::persist::settings_path());
        let dir = crate::persist::rec_dir_from_setting(&settings.rec_output_dir);
        let _ = std::fs::create_dir_all(&dir);
        let _ = crate::exec::open_in_shell(&dir);
    }

    fn sync_clock_ui(hwnd: HWND) {
        let running = crate::timer::any_running();
        let active = crate::timer::any_active();
        let was_running = CLOCK_TIMER_ON.swap(running, Ordering::SeqCst);
        unsafe {
            if running && !was_running {
                let _ = SetTimer(hwnd, TIMER_CLOCK, 1000, None);
            } else if !running && was_running {
                let _ = KillTimer(hwnd, TIMER_CLOCK);
            }
        }
        if active {
            ensure_clock_hud();
            let raw = CLOCK_HUD.load(Ordering::SeqCst);
            if raw != 0 {
                unsafe {
                    let _ = InvalidateRect(HWND(raw as *mut _), None, false);
                }
            }
        } else {
            hide_clock_hud();
        }
        refresh_tray_tip(hwnd);
        // Keep open /pomo or /timer blade ticking live.
        if VISIBLE.load(Ordering::SeqCst) {
            let need_redraw = if let Ok(mut g) = STATE.lock() {
                if let Some(ln) = g.as_mut() {
                    if matches!(
                        katana_core::slash_verb(&ln.query),
                        Some("pomo" | "pomodoro" | "p" | "timer" | "tm" | "countdown")
                    ) {
                        let q = ln.query.clone();
                        let c = ln.caret;
                        ln.update_query_keep_caret(&q, c);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if need_redraw {
                relayout(hwnd);
            }
        }
    }

    const HUD_W: i32 = 178;
    const HUD_H: i32 = 34;
    const HUD_H_SUB: i32 = 48;

    fn ensure_clock_hud() {
        let h = if crate::timer::hud_summary().and_then(|s| s.sub).is_some() {
            HUD_H_SUB
        } else {
            HUD_H
        };
        let existing = CLOCK_HUD.load(Ordering::SeqCst);
        if existing != 0 {
            let hx = HUD_X.load(Ordering::Relaxed);
            let hy = HUD_Y.load(Ordering::Relaxed);
            unsafe {
                let _ = SetWindowPos(
                    HWND(existing as *mut _),
                    HWND_TOPMOST,
                    hx,
                    hy,
                    HUD_W,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            return;
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            if !HUD_CLASS.swap(true, Ordering::SeqCst) {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(clock_hud_proc),
                    hInstance: hinst.into(),
                    lpszClassName: w!("KatanaClockHud"),
                    hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
            }
            let (x, y) = if HUD_POS_SET.load(Ordering::Relaxed) {
                (HUD_X.load(Ordering::Relaxed), HUD_Y.load(Ordering::Relaxed))
            } else {
                let sw = GetSystemMetrics(SM_CXSCREEN);
                let x = (sw - HUD_W - 24).max(12);
                let y = 24;
                HUD_X.store(x, Ordering::Relaxed);
                HUD_Y.store(y, Ordering::Relaxed);
                HUD_POS_SET.store(true, Ordering::Relaxed);
                (x, y)
            };
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                w!("KatanaClockHud"),
                w!("Katana Clock"),
                WS_POPUP,
                x,
                y,
                HUD_W,
                h,
                None,
                None,
                hinst,
                None,
            ) else {
                return;
            };
            let _ = windows::Win32::UI::WindowsAndMessaging::SetLayeredWindowAttributes(
                hwnd,
                COLORREF(0),
                238,
                windows::Win32::UI::WindowsAndMessaging::LWA_ALPHA,
            );
            let rgn = CreateRoundRectRgn(0, 0, HUD_W + 1, h + 1, 14, 14);
            let _ = SetWindowRgn(hwnd, rgn, true);
            CLOCK_HUD.store(hwnd.0 as isize, Ordering::SeqCst);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }

    fn hide_clock_hud() {
        let raw = CLOCK_HUD.swap(0, Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                let _ = DestroyWindow(HWND(raw as *mut _));
            }
        }
    }

    unsafe extern "system" fn clock_hud_proc(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::RoundRect;
        use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
        const WM_LBUTTONDOWN: u32 = 0x0201;
        const WM_MOUSEMOVE: u32 = 0x0200;
        const WM_RBUTTONUP: u32 = 0x0205;
        match msg {
            WM_LBUTTONDOWN => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                HUD_DOWN_X.store(pt.x, Ordering::Relaxed);
                HUD_DOWN_Y.store(pt.y, Ordering::Relaxed);
                HUD_DRAG_DX.store(pt.x - HUD_X.load(Ordering::Relaxed), Ordering::Relaxed);
                HUD_DRAG_DY.store(pt.y - HUD_Y.load(Ordering::Relaxed), Ordering::Relaxed);
                HUD_DRAG.store(true, Ordering::Relaxed);
                HUD_MOVED.store(false, Ordering::Relaxed);
                let _ = SetCapture(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if HUD_DRAG.load(Ordering::Relaxed) {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let dx = (pt.x - HUD_DOWN_X.load(Ordering::Relaxed)).abs();
                    let dy = (pt.y - HUD_DOWN_Y.load(Ordering::Relaxed)).abs();
                    if dx > 4 || dy > 4 {
                        HUD_MOVED.store(true, Ordering::Relaxed);
                    }
                    if HUD_MOVED.load(Ordering::Relaxed) {
                        let nx = pt.x - HUD_DRAG_DX.load(Ordering::Relaxed);
                        let ny = pt.y - HUD_DRAG_DY.load(Ordering::Relaxed);
                        HUD_X.store(nx, Ordering::Relaxed);
                        HUD_Y.store(ny, Ordering::Relaxed);
                        let _ = SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            nx,
                            ny,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if HUD_DRAG.swap(false, Ordering::Relaxed) {
                    let _ = ReleaseCapture();
                    if !HUD_MOVED.load(Ordering::Relaxed) {
                        if crate::timer::pomo_snapshot().is_some() {
                            let _ = crate::timer::pomo_toggle_pause();
                        } else {
                            let _ = crate::timer::timer_toggle_pause();
                        }
                        let main = MAIN_HWND.load(Ordering::SeqCst);
                        if main != 0 {
                            sync_clock_ui(HWND(main as *mut _));
                        }
                    }
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let main = MAIN_HWND.load(Ordering::SeqCst);
                if main != 0 {
                    let q = if crate::timer::pomo_snapshot().is_some() {
                        "/pomo"
                    } else {
                        "/timer"
                    };
                    show_blade(HWND(main as *mut _), q);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let Some(sum) = crate::timer::hud_summary() else {
                    let _ = EndPaint(hwnd, &ps);
                    return LRESULT(0);
                };
                let h = if sum.sub.is_some() { HUD_H_SUB } else { HUD_H };
                let rgn = CreateRoundRectRgn(0, 0, HUD_W + 1, h + 1, 14, 14);
                let _ = SetWindowRgn(hwnd, rgn, false);
                let accent = match sum.kind {
                    crate::timer::HudKind::Focus => ACCENT,            // amber
                    crate::timer::HudKind::Break => 0x0081_B910,       // emerald (BGR)
                    crate::timer::HudKind::Timer => 0x00F1_6663,       // indigo (BGR)
                };
                let br_bg = CreateSolidBrush(COLORREF(BG));
                let pen = CreatePen(PS_SOLID, 1, COLORREF(if sum.paused { MUTED } else { accent }));
                let old_b = SelectObject(hdc, br_bg);
                let old_p = SelectObject(hdc, pen);
                let _ = RoundRect(hdc, 0, 0, HUD_W, h, 14, 14);
                SelectObject(hdc, old_b);
                SelectObject(hdc, old_p);
                let _ = DeleteObject(br_bg);
                let _ = DeleteObject(pen);

                let _ = SetBkMode(hdc, TRANSPARENT);
                let font = CreateFontW(-13, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI"));
                let old_f = SelectObject(hdc, font);
                let _ = SetTextColor(hdc, COLORREF(if sum.paused { MUTED } else { TEXT }));
                let wtxt: Vec<u16> = sum.text.encode_utf16().collect();
                let _ = TextOutW(hdc, 12, 8, &wtxt);
                SelectObject(hdc, old_f);
                let _ = DeleteObject(font);

                if let Some(sub) = &sum.sub {
                    let sfont = CreateFontW(-11, 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI"));
                    let old_sf = SelectObject(hdc, sfont);
                    let _ = SetTextColor(hdc, COLORREF(MUTED));
                    let wsub: Vec<u16> = sub.encode_utf16().collect();
                    let _ = TextOutW(hdc, 12, 26, &wsub);
                    SelectObject(hdc, old_sf);
                    let _ = DeleteObject(sfont);
                }

                // Thin progress bar along bottom edge
                let bar_w = ((HUD_W - 20) as f32 * sum.progress.clamp(0.0, 1.0)).round() as i32;
                if bar_w > 0 {
                    let bar = RECT {
                        left: 10,
                        top: h - 5,
                        right: 10 + bar_w,
                        bottom: h - 3,
                    };
                    let br_acc = CreateSolidBrush(COLORREF(accent));
                    FillRect(hdc, &bar, br_acc);
                    let _ = DeleteObject(br_acc);
                }

                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                CLOCK_HUD.store(0, Ordering::SeqCst);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }

    fn tray_info(hwnd: HWND, title: &str, text: &str) {
        use windows::Win32::UI::Shell::{
            Shell_NotifyIconW, NIF_INFO, NIIF_INFO, NIM_MODIFY, NOTIFYICONDATAW,
        };
        unsafe {
            let mut nid = NOTIFYICONDATAW::default();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_INFO;
            nid.dwInfoFlags = NIIF_INFO;
            let t: Vec<u16> = title.encode_utf16().chain([0]).collect();
            let b: Vec<u16> = text.encode_utf16().chain([0]).collect();
            let nt = t.len().min(nid.szInfoTitle.len());
            nid.szInfoTitle[..nt].copy_from_slice(&t[..nt]);
            let nb = b.len().min(nid.szInfo.len());
            nid.szInfo[..nb].copy_from_slice(&b[..nb]);
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn run_hotkey_pin(hwnd: HWND) {
        let Some(target) = crate::window_ops::foreground_target() else {
            tray_info(hwnd, "Katana", "No modifiable active window");
            return;
        };
        match crate::window_ops::toggle_topmost(target) {
            Ok(res) => tray_info(
                hwnd,
                if res.is_topmost {
                    "Pinned on top"
                } else {
                    "Unpinned"
                },
                &res.title,
            ),
            Err(e) => tray_info(hwnd, "Katana", &e.user_message()),
        }
    }

    fn run_hotkey_opacity(hwnd: HWND, delta: i16) {
        let Some(target) = crate::window_ops::foreground_target() else {
            tray_info(hwnd, "Katana", "No modifiable active window");
            return;
        };
        match crate::window_ops::step_opacity(target, delta) {
            Ok(res) => tray_info(hwnd, &format!("Opacity {}%", res.opacity_pct), &res.title),
            Err(e) => tray_info(hwnd, "Katana", &e.user_message()),
        }
    }

    fn execute_explorer_and_maybe_hide(hwnd: HWND) -> Result<(), String> {
        let out = {
            let mut g = STATE.lock().map_err(|e| e.to_string())?;
            let ln = g.as_mut().ok_or("no launcher")?;
            ln.execute_in_explorer()?
        };
        if matches!(out, Outcome::Ran(_)) {
            hide(hwnd);
        }
        Ok(())
    }

    fn execute_and_maybe_hide(hwnd: HWND) -> Result<(), String> {
        let out = {
            let mut g = STATE.lock().map_err(|e| e.to_string())?;
            let ln = g.as_mut().ok_or("no launcher")?;
            ln.execute_current()?
        };
        match out {
            Outcome::NeedCapture(mode) => run_shot(hwnd, mode),
            Outcome::NeedRecord(action) => begin_recording(hwnd, action),
            Outcome::OpenStudio(tab) => {
                hide(hwnd);
                crate::editors::open_studio(tab);
            }
            Outcome::Paste => {
                hide(hwnd);
                let target = HWND(LAST_TARGET.load(Ordering::SeqCst) as *mut _);
                let focus = HWND(LAST_FOCUS.load(Ordering::SeqCst) as *mut _);
                if let Err(e) = crate::capture::paste_into_hwnd(target, focus) {
                    tray_info(hwnd, "Katana", &e);
                }
            }
            Outcome::FocusWindow(target) => {
                let res = crate::window_ops::focus_window(target);
                hide(hwnd);
                if let Err(e) = res {
                    tray_info(hwnd, "Katana", &e.user_message());
                }
            }
            Outcome::Toast { title, text } => {
                hide(hwnd);
                tray_info(hwnd, &title, &text);
            }
            Outcome::Ran(_) | Outcome::Todo(_) | Outcome::Shot { .. } | Outcome::Copied(_) => {
                hide(hwnd);
            }
            Outcome::Listed(_) => {
                refresh_tray_tip(hwnd);
                relayout(hwnd);
            }
            Outcome::CmdFailed { message } => {
                blink_fail(hwnd);
                tray_info(hwnd, "Command failed", &message);
                relayout(hwnd);
            }
            Outcome::PendingShell { cmdline, admin } => {
                // Return to the message loop. The spawn thread posts WM_SHELL_DONE.
                begin_shell(hwnd, cmdline, admin);
            }
            Outcome::ClockChanged { toast, keep_open } => {
                sync_clock_ui(hwnd);
                if let Some((title, text)) = toast {
                    tray_info(hwnd, &title, &text);
                }
                if keep_open {
                    relayout(hwnd);
                } else {
                    hide(hwnd);
                }
            }
            Outcome::ZoomAction(cmd) => {
                // Hide overlay before capturing screen so Katana never appears inside zoom/color pick.
                hide(hwnd);
                if let Some(hex) = crate::zoom::run_cmd(cmd) {
                    tray_info(hwnd, "Color copied", &hex);
                }
            }
        }
        Ok(())
    }

    struct ShellDone {
        cmdline: String,
        result: Result<(), String>,
    }

    fn begin_shell(hwnd: HWND, cmdline: String, admin: bool) {
        if admin {
            let result = crate::exec::spawn_shell_here(&cmdline, true);
            finish_shell_message(hwnd, cmdline, result);
            return;
        }
        let hwnd_bits = hwnd.0 as isize;
        let cmd_for_err = cmdline.clone();
        let spawned = std::thread::Builder::new()
            .name("katana-spawn".into())
            .spawn(move || {
                let result = crate::exec::spawn_shell_here(&cmdline, false);
                let done = Box::new(ShellDone { cmdline, result });
                let raw = Box::into_raw(done);
                let posted = unsafe {
                    PostMessageW(
                        HWND(hwnd_bits as *mut _),
                        WM_SHELL_DONE,
                        WPARAM(0),
                        LPARAM(raw as isize),
                    )
                };
                if posted.is_err() {
                    drop(unsafe { Box::from_raw(raw) });
                }
            });
        if spawned.is_err() {
            finish_shell_message(
                hwnd,
                cmd_for_err,
                Err("couldn't start the launcher thread".into()),
            );
        }
    }

    fn finish_shell_message(hwnd: HWND, cmdline: String, result: Result<(), String>) {
        let outcome = {
            let Ok(mut g) = STATE.lock() else {
                return;
            };
            let Some(ln) = g.as_mut() else {
                return;
            };
            ln.settle_shell(&cmdline, result, true)
        };
        match outcome {
            Outcome::Ran(_) => hide(hwnd),
            Outcome::CmdFailed { message } => {
                let row = STATE
                    .lock()
                    .ok()
                    .and_then(|g| {
                        g.as_ref()
                            .and_then(|ln| ln.hits.first().map(|h| h.id == "err:shell"))
                    })
                    .unwrap_or(false);
                tray_info(hwnd, "Command failed", &message);
                if row {
                    blink_fail(hwnd);
                    relayout(hwnd);
                }
            }
            _ => {}
        }
    }

    fn blink_fail(hwnd: HWND) {
        FAIL_FLASH.store(6, Ordering::SeqCst);
        unsafe {
            let _ = SetTimer(hwnd, TIMER_FAIL, 90, None);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }

    unsafe fn blit_bgra(
        hdc: windows::Win32::Graphics::Gdi::HDC,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        bgra: &[u8],
    ) {
        if w <= 0 || h <= 0 || bgra.is_empty() {
            return;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0 as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let _ = SetDIBitsToDevice(
            hdc,
            x,
            y,
            w as u32,
            h as u32,
            0,
            0,
            0,
            h as u32,
            bgra.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
    }

    fn todo_percent_from_subtitle(sub: &str) -> Option<i32> {
        katana_todo::percent_from_label(sub).map(|n| n as i32)
    }

    unsafe fn draw_todo_bar(
        hdc: HDC,
        tools: PaintTools,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        pct: i32,
    ) {
        let track_rc = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        FillRect(hdc, &track_rc, tools.br_border);
        let fw = ((w - 2) * pct / 100).max(if pct > 0 { 2 } else { 0 });
        if fw > 0 {
            let fill_rc = RECT {
                left: x + 1,
                top: y + 1,
                right: x + 1 + fw,
                bottom: y + h - 1,
            };
            FillRect(hdc, &fill_rc, tools.br_accent);
        }
    }

    enum RowIconHint {
        Path(String, bool),
        Stock(crate::icons::StockKind),
        None,
    }

    unsafe fn draw_item_icon(
        hdc: HDC,
        tools: PaintTools,
        x: i32,
        y: i32,
        row_h: i32,
        h: &katana_core::Hit,
        hint: &RowIconHint,
    ) {
        use crate::icons::{icon_for_path, icon_for_stock, StockKind};
        use windows::Win32::UI::WindowsAndMessaging::{DrawIconEx, DI_NORMAL};

        let icon = match hint {
            RowIconHint::Path(p, is_dir) => icon_for_path(p, *is_dir)
                .or_else(|| icon_for_stock(if *is_dir { StockKind::Folder } else { StockKind::App })),
            RowIconHint::Stock(kind) => icon_for_stock(*kind),
            RowIconHint::None => match h.kind {
                katana_core::HitKind::File => {
                    if h.id == "dir:.." {
                        icon_for_stock(StockKind::Folder)
                    } else if let Some(p) = crate::search::launch_path(h) {
                        icon_for_path(&p, h.is_dir).or_else(|| {
                            icon_for_stock(if h.is_dir {
                                StockKind::Folder
                            } else {
                                StockKind::File
                            })
                        })
                    } else {
                        icon_for_stock(if h.is_dir {
                            StockKind::Folder
                        } else {
                            StockKind::File
                        })
                    }
                }
                katana_core::HitKind::App => {
                    if let Some(p) = crate::search::launch_path(h) {
                        icon_for_path(&p, false).or_else(|| icon_for_stock(StockKind::App))
                    } else {
                        icon_for_stock(StockKind::App)
                    }
                }
                katana_core::HitKind::Window if !h.id.starts_with("cmd:") => {
                    icon_for_stock(StockKind::App)
                }
                katana_core::HitKind::Keyword
                    if h.id.starts_with("bm:") || h.id.starts_with("url:") =>
                {
                    icon_for_stock(StockKind::Web)
                }
                katana_core::HitKind::Shell => icon_for_stock(if h.subtitle.contains("elevated") {
                    StockKind::Shield
                } else {
                    StockKind::App
                }),
                _ => None,
            },
        };
        if let Some(hicon) = icon {
            let icon_y = y + (row_h - 16) / 2;
            let _ = DrawIconEx(hdc, x, icon_y, hicon, 16, 16, 0, None, DI_NORMAL);
            return;
        }
        let br = if h.is_dir || h.kind == katana_core::HitKind::File && h.is_dir {
            tools.br_dir
        } else if h.kind == katana_core::HitKind::File {
            tools.br_file
        } else if h.kind == katana_core::HitKind::Window && !h.id.starts_with("cmd:") {
            if crate::search::is_pinned_window_hit(h) {
                tools.br_accent
            } else {
                tools.br_muted
            }
        } else {
            tools.br_accent
        };
        let iy = y + (row_h - 12) / 2;
        let r = RECT {
            left: x,
            top: iy,
            right: x + 14,
            bottom: iy + 12,
        };
        FillRect(hdc, &r, br);
    }

    unsafe fn text_px(hdc: windows::Win32::Graphics::Gdi::HDC, s: &str) -> i32 {
        if s.is_empty() {
            return 0;
        }
        let mut w: Vec<u16> = s.encode_utf16().collect();
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let _ = DrawTextW(hdc, &mut w, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        (r.right - r.left).max(0)
    }

    unsafe fn caret_index_at_x(hdc: HDC, prompt: &str, x: i32) -> usize {
        let scroll = PROMPT_SCROLL.load(Ordering::Relaxed);
        let rel = (x - 20 + scroll).max(0);
        let offsets: Vec<usize> = prompt
            .char_indices()
            .map(|(b, _)| b)
            .chain(std::iter::once(prompt.len()))
            .collect();
        let mut lo = 0usize;
        let mut hi = offsets.len().saturating_sub(1);
        while lo < hi {
            let mid = lo + (hi - lo + 1) / 2;
            if text_px(hdc, &prompt[..offsets[mid]]) <= rel {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    }

    fn set_caret_from_click(hwnd: HWND, x: i32) {
        unsafe {
            use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC};
            let hdc = GetDC(hwnd);
            let tools = paint_tools();
            let old = SelectObject(hdc, tools.font);
            let prompt = STATE
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|ln| ln.prompt_text()))
                .unwrap_or_default();
            let idx = caret_index_at_x(hdc, &prompt, x);
            SelectObject(hdc, old);
            ReleaseDC(hwnd, hdc);
            if let Ok(mut g) = STATE.lock() {
                if let Some(ln) = g.as_mut() {
                    ln.set_prompt_caret(idx);
                }
            }
        }
    }

    unsafe fn paint(hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let screen_hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
        let w = rc.right - rc.left;
        let h_px = rc.bottom - rc.top;
        if w <= 0 || h_px <= 0 {
            let _ = EndPaint(hwnd, &ps);
            return;
        }
        let (tools, back_opt) = acquire_backbuffer(screen_hdc, w, h_px);
        let hdc = back_opt.unwrap_or(screen_hdc);

        let fail = FAIL_FLASH.load(Ordering::SeqCst);
        let bg_br = if fail > 0 && fail % 2 == 1 {
            tools.br_fail
        } else {
            tools.br_bg
        };
        FillRect(hdc, &rc, bg_br);

        let old_pen = SelectObject(hdc, tools.pen_border);
        let hollow = windows::Win32::Graphics::Gdi::GetStockObject(
            windows::Win32::Graphics::Gdi::NULL_BRUSH,
        );
        let old_br = SelectObject(hdc, hollow);
        let _ = windows::Win32::Graphics::Gdi::RoundRect(
            hdc,
            0,
            0,
            rc.right,
            rc.bottom,
            RADIUS * 2,
            RADIUS * 2,
        );
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_br);

        SetBkMode(hdc, TRANSPARENT);
        let (font, small) = (tools.font, tools.small);
        let old_f = SelectObject(hdc, font);

        let (q, prompt, rows, sel, file_sort, file_desc, file_scroll, caret_i, icon_hints, ghost, footer) = {
            let g = STATE.lock().ok();
            match g.as_ref().and_then(|x| x.as_ref()) {
                Some(ln) => {
                    let scroll_m = crate::search::list_scroll_mode(&ln.query);
                    let start = if scroll_m {
                        ln.file_scroll.min(ln.hits.len())
                    } else {
                        0
                    };
                    let shown = ln.hits.len().saturating_sub(start).min(MAX_ROWS as usize);
                    let mut hints = Vec::with_capacity(shown);
                    for h in ln.hits.iter().skip(start).take(shown) {
                        let hint = if h.kind == katana_core::HitKind::Window
                            && !h.id.starts_with("cmd:")
                        {
                            let hwnd_id = h
                                .id
                                .strip_prefix("win:")
                                .or_else(|| h.id.strip_prefix("winpin:"))
                                .or_else(|| {
                                    h.id.strip_prefix("winalpha:")
                                        .and_then(|r| r.split(':').next())
                                })
                                .and_then(|s| s.parse::<isize>().ok());
                            if let Some(exe) = hwnd_id.and_then(|id| ln.engine.window_exe_path(id))
                            {
                                RowIconHint::Path(exe.to_string(), false)
                            } else {
                                RowIconHint::None
                            }
                        } else if h.kind == katana_core::HitKind::Keyword {
                            if let Some(kw_name) = h.id.strip_prefix("kw:") {
                                if let Some(kw) =
                                    katana_core::find_keyword(&ln.engine.keywords, kw_name)
                                {
                                    if let Some(p) = &kw.path {
                                        RowIconHint::Path(
                                            p.clone(),
                                            std::path::Path::new(p).is_dir(),
                                        )
                                    } else if kw.url.is_some() {
                                        RowIconHint::Stock(crate::icons::StockKind::Web)
                                    } else {
                                        RowIconHint::None
                                    }
                                } else {
                                    RowIconHint::None
                                }
                            } else {
                                RowIconHint::None
                            }
                        } else {
                            RowIconHint::None
                        };
                        hints.push(hint);
                    }
                    (
                        ln.query.clone(),
                        ln.prompt_text(),
                        ln.hits.clone(),
                        ln.selected,
                        ln.file_sort,
                        ln.file_sort_desc,
                        ln.file_scroll,
                        ln.prompt_caret_index(),
                        hints,
                        ln.inline_completion(),
                        ln.footer(),
                    )
                }
                None => (
                    String::new(),
                    String::new(),
                    Vec::new(),
                    0,
                    crate::search::FileSort::Score,
                    false,
                    0,
                    0,
                    Vec::new(),
                    None,
                    None,
                ),
            }
        };

        let empty = prompt.is_empty();
        SetTextColor(hdc, COLORREF(if empty { MUTED } else { TEXT }));
        let shown_prompt = if empty { "Search" } else { prompt.as_str() };
        let pad_l = 20;
        let pad_r = 16;
        let avail = (rc.right - pad_l - pad_r).max(8);
        let prefix: String = shown_prompt.chars().take(if empty { 0 } else { caret_i }).collect();
        let caret_px = text_px(hdc, &prefix);
        let scroll = crate::search::prompt_scroll_px(caret_px, avail);
        PROMPT_SCROLL.store(scroll, Ordering::Relaxed);
        let x0 = pad_l - scroll;
        let saved = SaveDC(hdc);
        let _ = IntersectClipRect(hdc, pad_l, 8, rc.right - pad_r, H_BAR);
        let wide: Vec<u16> = shown_prompt.encode_utf16().collect();
        let _ = TextOutW(hdc, x0, 18, &wide);
        if let (false, Some(g)) = (empty, ghost.as_deref()) {
            // Type-ahead from history, dimmed after the caret (Tab / → accepts).
            SetTextColor(hdc, COLORREF(MUTED));
            let gw: Vec<u16> = g.encode_utf16().collect();
            let _ = TextOutW(hdc, x0 + text_px(hdc, shown_prompt), 18, &gw);
            SetTextColor(hdc, COLORREF(TEXT));
        }
        if !empty {
            let cx = (x0 + caret_px).clamp(pad_l, rc.right - pad_r - 2);
            let caret_rc = RECT {
                left: cx,
                top: 16,
                right: cx + 2,
                bottom: 40,
            };
            FillRect(hdc, &caret_rc, tools.br_accent);
        }
        let _ = RestoreDC(hdc, saved);

        // accent strip
        let bar = RECT {
            left: 0,
            top: 14,
            right: 3,
            bottom: 42,
        };
        FillRect(hdc, &bar, tools.br_accent);

        let file_mode = crate::search::is_file_blade(&q);
        let scroll_mode = crate::search::list_scroll_mode(&q);
        let row_h = if file_mode { FILE_ROW_H } else { ROW_H };
        let mut y0 = H_BAR + 4;
        if file_mode {
            SelectObject(hdc, small);
            let mark = |col: crate::search::FileSort, label: &str| -> String {
                if file_sort != col {
                    return label.to_string();
                }
                format!("{} {}", label, if file_desc { "▼" } else { "▲" })
            };
            let draw_hdr = |hdc: HDC, x: i32, col: crate::search::FileSort, label: &str| {
                let active = file_sort == col;
                SetTextColor(hdc, COLORREF(if active { TEXT } else { MUTED }));
                let w: Vec<u16> = mark(col, label).encode_utf16().collect();
                let _ = TextOutW(hdc, x, y0, &w);
            };
            draw_hdr(hdc, 40, crate::search::FileSort::Name, "Name");
            draw_hdr(hdc, 340, crate::search::FileSort::Modified, "Date modified");
            draw_hdr(hdc, 500, crate::search::FileSort::Type, "Type");
            draw_hdr(hdc, 650, crate::search::FileSort::Size, "Size");
            let old_p = SelectObject(hdc, tools.pen_border);
            let _ = MoveToEx(hdc, 12, y0 + 16, None);
            let _ = LineTo(hdc, rc.right - 12, y0 + 16);
            SelectObject(hdc, old_p);
            y0 += 20;
        }
        let list_top = y0;
        let start = if scroll_mode {
            file_scroll.min(rows.len())
        } else {
            0
        };
        let shown = rows.len().saturating_sub(start).min(MAX_ROWS as usize);
        for (i, h) in rows.iter().skip(start).take(shown).enumerate() {
            let abs = start + i;
            let y = y0 + (i as i32) * row_h;
            let awake_on = h.id == "cmd:/awake" && crate::keepawake::is_on();
            let win_pinned = crate::search::is_pinned_window_hit(h);
            if abs == sel || awake_on || win_pinned {
                let fill = if awake_on {
                    tools.br_accent
                } else if abs == sel {
                    tools.br_row_sel
                } else {
                    tools.br_pin_tint
                };
                let rr = RECT {
                    left: 8,
                    top: y,
                    right: rc.right - 8,
                    bottom: y + row_h - 2,
                };
                FillRect(hdc, &rr, fill);
                let mark = if awake_on {
                    tools.br_text
                } else {
                    tools.br_accent
                };
                let mk = RECT {
                    left: 8,
                    top: y + 6,
                    right: if win_pinned { 12 } else { 11 },
                    bottom: y + row_h - 8,
                };
                FillRect(hdc, &mk, mark);
            }
            let hint = icon_hints.get(i).unwrap_or(&RowIconHint::None);
            draw_item_icon(hdc, tools, 16, y, row_h, h, hint);
            SetTextColor(hdc, COLORREF(TEXT));
            SelectObject(hdc, if file_mode { small } else { font });
            let win_bar_pct = if h.kind == katana_core::HitKind::Window {
                crate::search::window_opacity_from_subtitle(&h.subtitle).filter(|&pct| pct < 100)
            } else {
                None
            };
            let todo_bar_pct = if !file_mode && h.kind == katana_core::HitKind::Todo {
                todo_percent_from_subtitle(&h.subtitle)
            } else {
                None
            };
            let has_right_bar = win_bar_pct.is_some() || todo_bar_pct.is_some();
            let text_right = if has_right_bar {
                rc.right - 102
            } else if scroll_mode {
                rc.right - SCROLLBAR_W - 14
            } else {
                rc.right - 16
            }
            .max(48);
            let mut title: Vec<u16> = h.title.encode_utf16().collect();
            if file_mode {
                // Keep the name out of the date / type / size columns.
                let mut tr = RECT {
                    left: 40,
                    top: y + 2,
                    right: 332,
                    bottom: y + row_h - 2,
                };
                let _ = DrawTextW(
                    hdc,
                    &mut title,
                    &mut tr,
                    DT_END_ELLIPSIS | DT_SINGLELINE | DT_NOPREFIX | DT_VCENTER,
                );
            } else {
                let mut tr = RECT {
                    left: 40,
                    top: y + 2,
                    right: text_right,
                    bottom: y + 22,
                };
                let _ = DrawTextW(
                    hdc,
                    &mut title,
                    &mut tr,
                    DT_END_ELLIPSIS | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            SetTextColor(hdc, COLORREF(MUTED));
            SelectObject(hdc, small);
            if file_mode && h.kind == katana_core::HitKind::File {
                let typ = h.type_name.as_deref().unwrap_or(if h.is_dir {
                    "File folder"
                } else {
                    "File"
                });
                let sz = match h.size {
                    Some(n) => katana_index::format_size(n),
                    None if h.is_dir => String::new(),
                    None => "—".into(),
                };
                let date = h
                    .modified
                    .map(crate::search::format_modified)
                    .unwrap_or_default();
                let date_w: Vec<u16> = date.encode_utf16().collect();
                let typ_w: Vec<u16> = typ.encode_utf16().collect();
                let sz_w: Vec<u16> = sz.encode_utf16().collect();
                let _ = TextOutW(hdc, 340, y + 6, &date_w);
                let _ = TextOutW(hdc, 500, y + 6, &typ_w);
                let _ = TextOutW(hdc, 650, y + 6, &sz_w);
            } else if !file_mode {
                let sub = if h.kind == katana_core::HitKind::File {
                    if h.is_dir {
                        format!("Folder  ·  {}", h.subtitle)
                    } else {
                        let typ = h.type_name.as_deref().unwrap_or("File");
                        match h.size {
                            Some(n) => {
                                format!("{typ}  ·  {}  ·  {}", katana_index::format_size(n), h.subtitle)
                            }
                            None => format!("{typ}  ·  {}", h.subtitle),
                        }
                    }
                } else if h.kind == katana_core::HitKind::App {
                    h.subtitle.clone()
                } else {
                    crate::search::row_detail(h)
                };
                let mut sw: Vec<u16> = sub.encode_utf16().collect();
                let mut sr = RECT {
                    left: 40,
                    top: y + 22,
                    right: text_right,
                    bottom: y + row_h - 2,
                };
                let _ = DrawTextW(
                    hdc,
                    &mut sw,
                    &mut sr,
                    DT_END_ELLIPSIS | DT_SINGLELINE | DT_NOPREFIX,
                );
                if let Some(pct) = win_bar_pct {
                    draw_todo_bar(hdc, tools, rc.right - 92, y + 12, 68, 8, pct as i32);
                } else if let Some(pct) = todo_bar_pct {
                    draw_todo_bar(hdc, tools, rc.right - 92, y + 12, 68, 8, pct);
                }
            }
        }

        if scroll_mode {
            let page = crate::search::list_page(&q);
            let track_h = (page as i32) * row_h;
            if let Some((ty, th)) = crate::search::scrollbar_thumb(
                rows.len(),
                page,
                file_scroll,
                track_h,
            ) {
                let bx = rc.right - SCROLLBAR_W - 6;
                let tr = RECT {
                    left: bx,
                    top: list_top,
                    right: bx + SCROLLBAR_W,
                    bottom: list_top + track_h,
                };
                FillRect(hdc, &tr, tools.br_border);
                let tm = RECT {
                    left: bx + 2,
                    top: list_top + ty,
                    right: bx + SCROLLBAR_W - 2,
                    bottom: list_top + ty + th,
                };
                FillRect(hdc, &tm, tools.br_accent);
            }
        }

        if shown > 0 {
            SelectObject(hdc, small);
            SetTextColor(hdc, COLORREF(MUTED));
            let foot_y = H_BAR
                + 6
                + shown as i32 * row_h
                + 6
                + if file_mode { 20 } else { 0 };
            if let Some(foot) = footer.as_deref() {
                let foot: Vec<u16> = foot.encode_utf16().collect();
                let _ = TextOutW(hdc, 20, foot_y, &foot);
            }
            if file_mode {
                if let Some(h) = rows.get(sel) {
                    let path_txt =
                        crate::search::launch_path(h).unwrap_or_else(|| h.subtitle.clone());
                    let mut path_w: Vec<u16> = path_txt.encode_utf16().collect();
                    let mut pr = RECT {
                        left: 20,
                        top: foot_y + 14,
                        right: (rc.right - 16).max(48),
                        bottom: foot_y + 30,
                    };
                    let _ = DrawTextW(
                        hdc,
                        &mut path_w,
                        &mut pr,
                        DT_END_ELLIPSIS | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
            }
            if let Some(h) = rows.get(sel) {
                if crate::search::clip_hit_is_image(h) {
                    if let Some(id) = h.id.strip_prefix("clip:").and_then(|s| s.parse::<i64>().ok())
                    {
                        let preview = STATE.lock().ok().and_then(|mut g| {
                            g.as_mut().and_then(|ln| ln.clip_preview(id))
                        });
                        if let Some((tw, th, bgra)) = preview {
                            let x = 20;
                            let y = foot_y + 22;
                            let old_p = SelectObject(hdc, tools.pen_border);
                            let _ = MoveToEx(hdc, x - 1, y - 1, None);
                            let _ = LineTo(hdc, x + tw as i32 + 1, y - 1);
                            let _ = LineTo(hdc, x + tw as i32 + 1, y + th as i32 + 1);
                            let _ = LineTo(hdc, x - 1, y + th as i32 + 1);
                            let _ = LineTo(hdc, x - 1, y - 1);
                            SelectObject(hdc, old_p);
                            blit_bgra(hdc, x, y, tw as i32, th as i32, &bgra);
                        }
                    }
                }
            }
        }

        SelectObject(hdc, old_f);
        if let Some(back_dc) = back_opt {
            let _ = BitBlt(screen_hdc, 0, 0, w, h_px, back_dc, 0, 0, SRCCOPY);
        }
        let _ = EndPaint(hwnd, &ps);
    }

    pub(super) fn load_app_icon_size(cx: i32, cy: i32) -> windows::Win32::UI::WindowsAndMessaging::HICON {
        use windows::Win32::UI::WindowsAndMessaging::{
            LoadIconW, LoadImageW, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR,
        };
        unsafe {
            if let Ok(hinst) = GetModuleHandleW(None) {
                if let Ok(h) = LoadImageW(
                    hinst,
                    windows::core::PCWSTR(1usize as *const u16),
                    IMAGE_ICON,
                    cx,
                    cy,
                    LR_DEFAULTCOLOR,
                ) {
                    return windows::Win32::UI::WindowsAndMessaging::HICON(h.0);
                }
            }
            LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
        }
    }

    fn load_app_icon() -> windows::Win32::UI::WindowsAndMessaging::HICON {
        let icon = load_app_icon_size(16, 16);
        TRAY_ICON.store(icon.0 as isize, Ordering::SeqCst);
        icon
    }

    unsafe fn destroy_cached_icons() {
        use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
        let t = TRAY_ICON.swap(0, Ordering::SeqCst);
        if t != 0 {
            let _ = DestroyIcon(HICON(t as *mut _));
        }
        let w = WND_ICON.swap(0, Ordering::SeqCst);
        if w != 0 {
            let _ = DestroyIcon(HICON(w as *mut _));
        }
        crate::icons::clear_all();
    }

    unsafe fn add_tray(hwnd: HWND) {
        use windows::Win32::UI::Shell::{
            Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NOTIFYICONDATAW,
        };
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_TIP | NIF_ICON;
        nid.uCallbackMessage = TRAY_CB;
        nid.hIcon = load_app_icon();
        let tip: Vec<u16> = "Katana — Alt+Space · Win+Alt+C clip · Win+Alt+Space files\0"
            .encode_utf16()
            .collect();
        let n = tip.len().min(nid.szTip.len());
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        refresh_tray_tip(hwnd);
        nid.Anonymous.uVersion = 4; // NOTIFYICON_VERSION_4 — balloon click messages
        let _ = Shell_NotifyIconW(
            windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE(4), // NIM_SETVERSION
            &nid,
        );
    }

    unsafe fn remove_tray(hwnd: HWND) {
        use windows::Win32::UI::Shell::{Shell_NotifyIconW, NIM_DELETE, NOTIFYICONDATAW};
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }

    fn open_last_shot() {
        let path = super::LAST_SHOT.lock().ok().and_then(|g| g.clone());
        if let Some(p) = path {
            if let Err(e) = crate::exec::open_in_shell(&p) {
                // fall back to the folder if the file was moved
                let _ = e;
                open_shot_folder();
            }
        } else {
            open_shot_folder();
        }
    }

    fn open_shot_folder() {
        let dir = crate::persist::shot_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = crate::exec::open_in_shell(&dir);
    }

    fn refresh_tray_tip(hwnd: HWND) {
        use windows::Win32::UI::Shell::{
            Shell_NotifyIconW, NIF_TIP, NIM_MODIFY, NOTIFYICONDATAW,
        };
        unsafe {
            let mut nid = NOTIFYICONDATAW::default();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_TIP;
            let tip_owned;
            let tip = if crate::record::is_recording() {
                "Katana — recording · click the dot to stop\0"
            } else if let Some(status) = crate::timer::tray_status() {
                tip_owned = format!("Katana — {status}\0");
                tip_owned.as_str()
            } else if crate::keepawake::is_on() {
                "Katana — screen awake\0"
            } else {
                "Katana — Alt+Space · Win+Alt+C clip · Win+Alt+Space files\0"
            };
            let t: Vec<u16> = tip.encode_utf16().collect();
            let n = t.len().min(nid.szTip.len());
            nid.szTip[..n].copy_from_slice(&t[..n]);
            if nid.szTip.len() > 0 && n == nid.szTip.len() {
                nid.szTip[n - 1] = 0;
            }
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn toggle_awake_ui(hwnd: HWND) {
        crate::keepawake::toggle();
        if let Ok(mut g) = STATE.lock() {
            if let Some(ln) = g.as_mut() {
                if ln.query.is_empty()
                    || matches!(ln.engine.route_str(&ln.query), katana_core::Route::KeepAwake)
                {
                    let q = ln.query.clone();
                    ln.update_query(&q);
                }
            }
        }
        refresh_tray_tip(hwnd);
        relayout(hwnd);
    }

    fn tray_menu(hwnd: HWND) {
        unsafe {
            let menu = CreatePopupMenu().unwrap_or_default();
            let _ = AppendMenuW(menu, MF_STRING, MENU_SHOW, w!("Show Katana\tAlt+Space"));
            let awake_flags = if crate::keepawake::is_on() {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let awake_label = if crate::keepawake::is_on() {
                w!("Keep screen awake  ● ON")
            } else {
                w!("Keep screen awake")
            };
            let _ = AppendMenuW(menu, awake_flags, MENU_AWAKE, awake_label);
            if crate::record::is_recording() {
                let _ = AppendMenuW(menu, MF_STRING, MENU_REC_STOP, w!("Stop recording"));
            }
            let _ = AppendMenuW(menu, MF_STRING, MENU_WIN, w!("Windows (pin / opacity)…"));
            let modified = crate::window_ops::modified_count();
            if modified > 0 {
                let label: Vec<u16> = format!(
                    "Reset pinned && transparent windows ({modified})\0"
                )
                .encode_utf16()
                .collect();
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    MENU_WIN_RESET,
                    windows::core::PCWSTR(label.as_ptr()),
                );
            }
            if crate::zoom::is_active() {
                let _ = AppendMenuW(menu, MF_STRING, MENU_ZOOM_STOP, w!("Stop zoom / loupe"));
            }
            if let Some(status) = crate::timer::tray_status() {
                let pause_label: Vec<u16> = format!(
                    "{}  ({status})\0",
                    if crate::timer::any_running() {
                        "Pause clock"
                    } else {
                        "Resume clock"
                    }
                )
                .encode_utf16()
                .collect();
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    MENU_CLOCK_PAUSE,
                    windows::core::PCWSTR(pause_label.as_ptr()),
                );
                let _ = AppendMenuW(menu, MF_STRING, MENU_CLOCK_STOP, w!("Stop clock"));
            }
            let _ = AppendMenuW(menu, MF_STRING, MENU_POMO, w!("Pomodoro…\tWin+Alt+P"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_TIMER, w!("Countdown timer…"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_ZOOM, w!("Screen zoom\tCtrl+Alt+1"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_LOUPE, w!("Cursor loupe\tCtrl+Alt+2"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_KW, w!("Edit shortcuts…"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_TODO, w!("Edit todos…"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_SET, w!("Settings…"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_SHOTS, w!("Open screenshots folder"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_RECS, w!("Open recordings folder"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit"));
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
        }
    }

    fn lower_thread_priority() {
        #[cfg(windows)]
        unsafe {
            use windows::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            };
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }

    fn hide(hwnd: HWND) {
        if !VISIBLE.swap(false, Ordering::SeqCst) {
            return;
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
            release_backbuffer();
        }
        LAST_H.store(0, Ordering::Relaxed);
        LAST_W.store(0, Ordering::Relaxed);
        if let Ok(mut g) = STATE.lock() {
            if let Some(ln) = g.as_mut() {
                ln.on_hide();
            }
        }
        crate::icons::trim_on_hide();
        trim_working_set();
    }

    fn show_blade(hwnd: HWND, query: &str) {
        remember_foreground(hwnd);
        // Fast non-blocking check: skip retry sleeps when opening overlay.
        ingest_clipboard(1);
        if let Ok(mut g) = STATE.lock() {
            if let Some(ln) = g.as_mut() {
                ln.update_query(query);
            }
        }
        VISIBLE.store(true, Ordering::SeqCst);
        relayout(hwnd);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    fn show(hwnd: HWND) {
        show_blade(hwnd, "");
    }

    unsafe fn toggle(hwnd: HWND) {
        if VISIBLE.load(Ordering::SeqCst) {
            hide(hwnd);
        } else {
            show(hwnd);
        }
    }

    fn claim_singleton() -> bool {
        use windows::Win32::System::Threading::CreateMutexW;
        unsafe {
            let Ok(handle) = CreateMutexW(None, true, w!("Local\\KatanaSingleton")) else {
                return true;
            };
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                if let Ok(hwnd) = FindWindowW(w!("KatanaOverlay"), None) {
                    let _ = PostMessageW(hwnd, WM_WAKE, WPARAM(0), LPARAM(0));
                }
                false
            } else {
                SINGLETON.store(handle.0 as isize, Ordering::SeqCst);
                true
            }
        }
    }

    pub fn run_overlay(smoke: bool) -> Result<(), String> {
        if !smoke && !claim_singleton() {
            return Ok(());
        }
        let _com = crate::icons::init_com();
        let splash = if smoke {
            None
        } else {
            crate::splash::Splash::show()
        };
        let launcher = if smoke {
            let dir = std::env::temp_dir().join("katana-smoke");
            let _ = std::fs::create_dir_all(&dir);
            Launcher::open(
                &dir.join("t.db"),
                &dir.join("c.db"),
                katana_index::NameIndex::new(),
                true,
            )?
        } else {
            Launcher::open_default(false)?
        };
        *STATE.lock().map_err(|e| e.to_string())? = Some(launcher);

        unsafe {
            let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let class = w!("KatanaOverlay");
            let wnd_icon = load_app_icon_size(32, 32);
            WND_ICON.store(wnd_icon.0 as isize, Ordering::SeqCst);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: wnd_icon,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let (x, y) = place_near_cursor(PALETTE_W, H_BAR);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                class,
                w!("Katana"),
                WS_POPUP,
                x,
                y,
                PALETTE_W,
                H_BAR,
                None,
                None,
                hinst,
                None,
            )
            .map_err(|e| e.to_string())?;

            use windows::Win32::UI::WindowsAndMessaging::{
                SetLayeredWindowAttributes, LWA_ALPHA,
            };
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 245, LWA_ALPHA);
            apply_dwm_round_once(hwnd);
            apply_round(hwnd, PALETTE_W, H_BAR);
            let _ = ShowWindow(hwnd, SW_HIDE);
            add_tray(hwnd);

            if !smoke {
                std::thread::Builder::new()
                    .name("katana-index".into())
                    .spawn(|| {
                        lower_thread_priority();
                        let (files, apps, bookmarks) = crate::launcher::build_indexes();
                        let old = if let Ok(mut g) = STATE.lock() {
                            g.as_mut().map(|ln| {
                                let prev = (
                                    std::mem::replace(&mut ln.engine.files, files),
                                    std::mem::replace(&mut ln.engine.apps, apps),
                                    std::mem::replace(&mut ln.engine.bookmarks, bookmarks),
                                );
                                ln.engine.refresh_folders();
                                prev
                            })
                        } else {
                            None
                        };
                        drop(old);
                        trim_working_set();
                    })
                    .ok();
            }

            use windows::Win32::System::DataExchange::AddClipboardFormatListener;
            let _ = AddClipboardFormatListener(hwnd);

            let settings = crate::persist::Settings::load(&crate::persist::settings_path());
            MAIN_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            OPACITY_STEP.store(settings.opacity_step as i32, Ordering::SeqCst);
            RESTORE_WINDOWS_ON_EXIT.store(settings.restore_windows_on_exit, Ordering::SeqCst);
            crate::timer::configure_pomo(crate::timer::PomoConfig {
                work_mins: settings.pomo_work_mins,
                short_mins: settings.pomo_short_mins,
                long_mins: settings.pomo_long_mins,
                cycles: settings.pomo_cycles,
            });
            let reg = |id: i32, spec: &str, fallback_mod: HOT_KEY_MODIFIERS, fallback_vk: u32| {
                if let Some((mods, vk)) = crate::persist::parse_hotkey(spec) {
                    let _ = RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(mods), vk);
                } else {
                    let _ = RegisterHotKey(hwnd, id, fallback_mod, fallback_vk);
                }
            };
            let reg_opt =
                |id: i32, spec: &str, fallback_mod: HOT_KEY_MODIFIERS, fallback_vk: u32| {
                    if spec.trim().is_empty() {
                        return;
                    }
                    reg(id, spec, fallback_mod, fallback_vk);
                };
            reg(HOT_PALETTE, &settings.hotkey, MOD_ALT, 0x20);
            reg(
                HOT_CLIP,
                &settings.clip_hotkey,
                MOD_WIN | MOD_ALT,
                b'C' as u32,
            );
            reg(
                HOT_FILES,
                &settings.files_hotkey,
                MOD_WIN | MOD_ALT,
                0x20,
            );
            reg(
                HOT_REC,
                &settings.rec_hotkey,
                MOD_CONTROL | MOD_ALT,
                b'R' as u32,
            );
            reg_opt(
                HOT_PIN,
                &settings.pin_hotkey,
                MOD_WIN | MOD_ALT,
                b'T' as u32,
            );
            reg_opt(
                HOT_ALPHA_DOWN,
                &settings.opacity_down_hotkey,
                MOD_WIN | MOD_ALT,
                0x28,
            );
            reg_opt(
                HOT_ALPHA_UP,
                &settings.opacity_up_hotkey,
                MOD_WIN | MOD_ALT,
                0x26,
            );
            reg_opt(
                HOT_POMO,
                &settings.pomo_hotkey,
                MOD_WIN | MOD_ALT,
                b'P' as u32,
            );
            reg_opt(
                HOT_ZOOM,
                &settings.zoom_hotkey,
                MOD_CONTROL | MOD_ALT,
                b'1' as u32,
            );
            reg_opt(
                HOT_LOUPE,
                &settings.loupe_hotkey,
                MOD_CONTROL | MOD_ALT,
                b'2' as u32,
            );
            let _ = RegisterHotKey(hwnd, HOT_SHOT_REGION, HOT_KEY_MODIFIERS(0), 0x2C);
            let _ = RegisterHotKey(hwnd, HOT_SHOT_WIN, MOD_ALT, 0x2C);
            let _ = RegisterHotKey(hwnd, HOT_SHOT_SCREEN, MOD_CONTROL, 0x2C);
            let _ = RegisterHotKey(hwnd, HOT_SHOT_LAST, MOD_SHIFT, 0x2C);

            if !smoke {
                std::thread::Builder::new()
                    .name("katana-usn".into())
                    .spawn(|| {
                        lower_thread_priority();
                        let Some(letter) = std::env::var("SystemDrive")
                            .ok()
                            .and_then(|s| s.chars().next())
                        else {
                            return;
                        };
                        // Exit immediately when non-elevated (no zombie thread / 750ms STATE locks).
                        let Ok(mut cur) = katana_index::open_usn_cursor(letter) else {
                            return;
                        };
                        loop {
                            std::thread::sleep(std::time::Duration::from_millis(750));
                            // Probe USN cursor outside STATE.lock(); skip locking if nothing changed.
                            let live = match katana_index::open_usn_cursor(letter) {
                                Ok(c) => c,
                                Err(_) => return,
                            };
                            if live == cur {
                                continue;
                            }
                            let rebuild = {
                                let mut g = match STATE.lock() {
                                    Ok(g) => g,
                                    Err(_) => break,
                                };
                                match g.as_mut() {
                                    Some(ln) => {
                                        match std::panic::catch_unwind(
                                            std::panic::AssertUnwindSafe(|| {
                                                katana_index::poll_usn(
                                                    letter,
                                                    &mut cur,
                                                    &mut ln.engine.files,
                                                )
                                            }),
                                        ) {
                                            Ok(Ok(_)) => false,
                                            Ok(Err(katana_index::IndexError::NeedsRebuild)) => true,
                                            _ => false,
                                        }
                                    }
                                    None => break,
                                }
                            };
                            if rebuild {
                                let files = crate::launcher::rebuild_file_index();
                                let old = if let Ok(mut g) = STATE.lock() {
                                    g.as_mut()
                                        .map(|ln| std::mem::replace(&mut ln.engine.files, files))
                                } else {
                                    None
                                };
                                drop(old);
                                trim_working_set();
                                if let Ok(c) = katana_index::open_usn_cursor(letter) {
                                    cur = c;
                                }
                            }
                        }
                    })
                    .ok();
            }

            if let Some(s) = splash {
                s.finish();
            }

            if smoke {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0, PM_REMOVE);
                if let Ok(mut g) = STATE.lock() {
                    if let Some(ln) = g.as_mut() {
                        let _ = ln.set_query("");
                        let _ = ln.set_query("g rust");
                        let _ = ln.execute_query("g rust");
                    }
                }
                let _ = DestroyWindow(hwnd);
                return Ok(());
            }

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0).into() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
pub fn run(smoke: bool) -> Result<(), String> {
    win::run_overlay(smoke)
}

#[cfg(windows)]
pub(crate) fn load_app_icon_size(cx: i32, cy: i32) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    win::load_app_icon_size(cx, cy)
}

#[cfg(windows)]
pub(crate) fn last_target_hwnd() -> isize {
    win::last_target_hwnd()
}

#[cfg(not(windows))]
pub(crate) fn last_target_hwnd() -> isize {
    0
}

#[cfg(not(windows))]
pub fn run(_smoke: bool) -> Result<(), String> {
    Err("Katana GUI is Windows-only".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_balloon_click_opens_last_shot() {
        assert_eq!(classify_tray_event(0x0202), Some(TrayEvent::Toggle));
        assert_eq!(classify_tray_event(0x0400), Some(TrayEvent::Toggle));
        assert_eq!(classify_tray_event(0x0205), Some(TrayEvent::Menu));
        assert_eq!(classify_tray_event(0x007B), Some(TrayEvent::Menu));
        assert_eq!(classify_tray_event(0x0405), Some(TrayEvent::OpenLastShot));
        assert_eq!(classify_tray_event(0x0405 | (1 << 16)), Some(TrayEvent::OpenLastShot));
        assert_eq!(classify_tray_event(0), None);
    }
}
