//! Fullscreen zoom + freehand annotation + live mode + floating cursor loupe & color picker.
//! Zero background threads and zero retained GDI memory when closed.

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZoomCmd {
    Screen { factor: f32, live: bool },
    Loupe { factor: f32 },
    PickColor,
    Stop,
}

pub const DEFAULT_SCREEN_ZOOM: f32 = 2.0;
pub const DEFAULT_LOUPE_ZOOM: f32 = 4.0;
pub const MIN_SCREEN_ZOOM: f32 = 1.25;
pub const MAX_SCREEN_ZOOM: f32 = 8.0;
pub const MIN_LOUPE_ZOOM: f32 = 2.0;
pub const MAX_LOUPE_ZOOM: f32 = 10.0;

pub fn clamp_zoom(factor: f32) -> f32 {
    if factor.is_finite() {
        factor.clamp(MIN_SCREEN_ZOOM, MAX_SCREEN_ZOOM)
    } else {
        DEFAULT_SCREEN_ZOOM
    }
}

pub fn clamp_loupe_zoom(factor: f32) -> f32 {
    if factor.is_finite() {
        factor.clamp(MIN_LOUPE_ZOOM, MAX_LOUPE_ZOOM)
    } else {
        DEFAULT_LOUPE_ZOOM
    }
}

/// Parse `/zoom` remainder. Empty returns `None` so `/zoom` shows the menu.
pub fn parse_zoom_rest(rest: &str) -> Option<ZoomCmd> {
    let r = rest.trim();
    if r.is_empty() {
        return None;
    }
    let low = r.to_ascii_lowercase();
    let mut parts = low.split_whitespace();
    let first = parts.next()?;
    let second = parts.next();

    match first {
        "stop" | "off" | "close" | "exit" => return Some(ZoomCmd::Stop),
        "pick" | "color" | "hex" | "eyedropper" => return Some(ZoomCmd::PickColor),
        "live" => {
            let f = second.and_then(parse_factor).unwrap_or(DEFAULT_SCREEN_ZOOM);
            return Some(ZoomCmd::Screen {
                factor: clamp_zoom(f),
                live: true,
            });
        }
        "loupe" | "lens" | "cursor" => {
            let f = second.and_then(parse_factor).unwrap_or(DEFAULT_LOUPE_ZOOM);
            return Some(ZoomCmd::Loupe {
                factor: clamp_loupe_zoom(f),
            });
        }
        "screen" | "full" | "zoom" => {
            let live = second == Some("live");
            let f = if live {
                parts.next().and_then(parse_factor)
            } else {
                second.and_then(parse_factor)
            }
            .unwrap_or(DEFAULT_SCREEN_ZOOM);
            return Some(ZoomCmd::Screen {
                factor: clamp_zoom(f),
                live,
            });
        }
        _ => {}
    }
    if let Some(f) = parse_factor(first) {
        let live = second == Some("live");
        return Some(ZoomCmd::Screen {
            factor: clamp_zoom(f),
            live,
        });
    }
    None
}

fn parse_factor(s: &str) -> Option<f32> {
    let t = s.trim().trim_end_matches(['x', 'X', '×']);
    if t.is_empty() {
        return None;
    }
    t.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

/// Compute clamped `(src_x, src_y, src_w, src_h)` inside monitor bounds `(0..mon_w, 0..mon_h)`.
pub fn source_rect(mon_w: i32, mon_h: i32, cx: i32, cy: i32, zoom: f32) -> (i32, i32, i32, i32) {
    let mw = mon_w.max(1);
    let mh = mon_h.max(1);
    let z = clamp_zoom(zoom);
    let sw = ((mw as f32 / z).round() as i32).clamp(1, mw);
    let sh = ((mh as f32 / z).round() as i32).clamp(1, mh);
    let sx = (cx - sw / 2).clamp(0, mw - sw);
    let sy = (cy - sh / 2).clamp(0, mh - sh);
    (sx, sy, sw, sh)
}

/// Convert Win32 `COLORREF` (`0x00BBGGRR`) to uppercase `#RRGGBB`.
pub fn format_hex_rgb(colorref: u32) -> String {
    let r = colorref & 0xFF;
    let g = (colorref >> 8) & 0xFF;
    let b = (colorref >> 16) & 0xFF;
    format!("#{r:02X}{g:02X}{b:02X}")
}

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use windows::core::w;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, FillRect, FrameRect, GetDC,
        GetMonitorInfoW, GetPixel, InvalidateRect, MonitorFromPoint, Polyline, ReleaseDC,
        RoundRect, SelectObject, SetBkMode, SetStretchBltMode, SetTextColor, StretchBlt,
        TextOutW, COLORONCOLOR, HALFTONE, HBITMAP, HDC, HGDIOBJ, MONITORINFO,
        MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetKeyState, RegisterHotKey, ReleaseCapture, SetCapture,
        UnregisterHotKey, MOD_NOREPEAT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, KillTimer, LoadCursorW,
        RegisterClassW, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer,
        SetWindowDisplayAffinity, SetWindowPos, ShowWindow, HWND_TOPMOST, IDC_ARROW, IDC_CROSS,
        LWA_ALPHA, SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_SHOW, SW_SHOWNOACTIVATE,
        WDA_EXCLUDEFROMCAPTURE, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR,
        WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };

    use super::{clamp_loupe_zoom, clamp_zoom, format_hex_rgb, source_rect, ZoomCmd, DEFAULT_LOUPE_ZOOM};

    const TIMER_LIVE: usize = 1;
    const TIMER_LOUPE: usize = 2;
    const HOT_ZOOM_ESC: i32 = 9001;
    const HOT_LOUPE_ESC: i32 = 9002;
    const VK_ESCAPE_U32: u32 = 0x1B;
    const LOUPE_IMG: i32 = 260;
    const LOUPE_BAR: i32 = 26;
    const LOUPE_W: i32 = LOUPE_IMG;
    const LOUPE_H: i32 = LOUPE_IMG + LOUPE_BAR;
    const CF_BITMAP_ID: u32 = 2;
    const CF_UNICODETEXT_ID: u32 = 13;

    const COL_RED: u32 = 0x0044_44EF;
    const COL_GREEN: u32 = 0x0081_B910;
    const COL_BLUE: u32 = 0x00F6_823B;
    const COL_YELLOW: u32 = 0x000B_9EF5;
    const COL_WHITE: u32 = 0x00F5_F5F5;

    static ZOOM_HWND: AtomicIsize = AtomicIsize::new(0);
    static LOUPE_HWND: AtomicIsize = AtomicIsize::new(0);

    struct Stroke {
        color: u32,
        pts: Vec<(f32, f32)>,
    }

    struct ZoomState {
        mon_x: i32,
        mon_y: i32,
        mon_w: i32,
        mon_h: i32,
        cap_dc: HDC,
        cap_bmp: HBITMAP,
        cap_old: HGDIOBJ,
        zoom: f32,
        cx: i32,
        cy: i32,
        live: bool,
        smooth: bool,
        draw_mode: bool,
        drawing: bool,
        pen_color: u32,
        pen_name: &'static str,
        strokes: Vec<Stroke>,
    }

    impl Drop for ZoomState {
        fn drop(&mut self) {
            unsafe {
                if !self.cap_dc.0.is_null() {
                    let _ = SelectObject(self.cap_dc, self.cap_old);
                    if !self.cap_bmp.0.is_null() {
                        let _ = DeleteObject(self.cap_bmp);
                    }
                    let _ = DeleteDC(self.cap_dc);
                }
            }
        }
    }

    struct LoupeState {
        zoom: f32,
        last_x: i32,
        last_y: i32,
        colorref: u32,
        esc_hk: bool,
    }

    thread_local! {
        static ZOOM_STATE: RefCell<Option<ZoomState>> = const { RefCell::new(None) };
        static LOUPE_STATE: RefCell<Option<LoupeState>> = const { RefCell::new(None) };
        static ZOOM_CLASS: RefCell<bool> = const { RefCell::new(false) };
        static LOUPE_CLASS: RefCell<bool> = const { RefCell::new(false) };
    }

    pub fn is_active() -> bool {
        ZOOM_HWND.load(Ordering::SeqCst) != 0 || LOUPE_HWND.load(Ordering::SeqCst) != 0
    }

    pub fn stop_all() {
        stop_zoom();
        stop_loupe();
    }

    pub fn stop_zoom() {
        let raw = ZOOM_HWND.swap(0, Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                let _ = DestroyWindow(HWND(raw as *mut _));
            }
        }
    }

    pub fn stop_loupe() {
        let raw = LOUPE_HWND.swap(0, Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                let _ = DestroyWindow(HWND(raw as *mut _));
            }
        }
    }

    pub fn toggle_screen_zoom(factor: f32) {
        if ZOOM_HWND.load(Ordering::SeqCst) != 0 {
            stop_zoom();
        } else {
            start_screen_zoom(factor, false);
        }
    }

    pub fn toggle_loupe(factor: f32) {
        if LOUPE_HWND.load(Ordering::SeqCst) != 0 {
            stop_loupe();
        } else {
            start_loupe(factor);
        }
    }

    pub fn run_cmd(cmd: ZoomCmd) -> Option<String> {
        match cmd {
            ZoomCmd::Screen { factor, live } => {
                start_screen_zoom(factor, live);
                None
            }
            ZoomCmd::Loupe { factor } => {
                start_loupe(factor);
                None
            }
            ZoomCmd::PickColor => pick_cursor_color(),
            ZoomCmd::Stop => {
                stop_all();
                None
            }
        }
    }

    fn monitor_for_cursor() -> (RECT, POINT) {
        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                (mi.rcMonitor, pt)
            } else {
                (
                    RECT {
                        left: 0,
                        top: 0,
                        right: 1920,
                        bottom: 1080,
                    },
                    pt,
                )
            }
        }
    }

    fn capture_into(st: &ZoomState) {
        unsafe {
            let screen_dc = GetDC(HWND::default());
            if !screen_dc.0.is_null() {
                let _ = BitBlt(
                    st.cap_dc,
                    0,
                    0,
                    st.mon_w,
                    st.mon_h,
                    screen_dc,
                    st.mon_x,
                    st.mon_y,
                    SRCCOPY,
                );
                let _ = ReleaseDC(HWND::default(), screen_dc);
            }
        }
    }

    pub fn start_screen_zoom(factor: f32, live: bool) {
        stop_all();
        let (rc, pt) = monitor_for_cursor();
        let mon_w = (rc.right - rc.left).max(1);
        let mon_h = (rc.bottom - rc.top).max(1);
        unsafe {
            let screen_dc = GetDC(HWND::default());
            if screen_dc.0.is_null() {
                return;
            }
            let cap_dc = CreateCompatibleDC(screen_dc);
            let cap_bmp = CreateCompatibleBitmap(screen_dc, mon_w, mon_h);
            let _ = ReleaseDC(HWND::default(), screen_dc);
            if cap_dc.0.is_null() || cap_bmp.0.is_null() {
                if !cap_bmp.0.is_null() {
                    let _ = DeleteObject(cap_bmp);
                }
                if !cap_dc.0.is_null() {
                    let _ = DeleteDC(cap_dc);
                }
                return;
            }
            let cap_old = SelectObject(cap_dc, cap_bmp);
            let st = ZoomState {
                mon_x: rc.left,
                mon_y: rc.top,
                mon_w,
                mon_h,
                cap_dc,
                cap_bmp,
                cap_old,
                zoom: clamp_zoom(factor),
                cx: (pt.x - rc.left).clamp(0, mon_w - 1),
                cy: (pt.y - rc.top).clamp(0, mon_h - 1),
                live,
                smooth: true,
                draw_mode: false,
                drawing: false,
                pen_color: COL_RED,
                pen_name: "Red",
                strokes: Vec::new(),
            };
            capture_into(&st);
            ZOOM_STATE.with(|c| *c.borrow_mut() = Some(st));

            let hinst = GetModuleHandleW(None).unwrap_or_default();
            ZOOM_CLASS.with(|reg| {
                if !*reg.borrow() {
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(zoom_wndproc),
                        hInstance: hinst.into(),
                        lpszClassName: w!("KatanaZoom"),
                        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                        ..Default::default()
                    };
                    let _ = RegisterClassW(&wc);
                    *reg.borrow_mut() = true;
                }
            });

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("KatanaZoom"),
                w!("Katana Zoom"),
                WS_POPUP,
                rc.left,
                rc.top,
                mon_w,
                mon_h,
                None,
                None,
                hinst,
                None,
            );
            let Ok(hwnd) = hwnd else {
                ZOOM_STATE.with(|c| *c.borrow_mut() = None);
                return;
            };
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let _ = RegisterHotKey(hwnd, HOT_ZOOM_ESC, MOD_NOREPEAT, VK_ESCAPE_U32);
            ZOOM_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            if live {
                let _ = SetTimer(hwnd, TIMER_LIVE, 33, None);
            }
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }

    pub fn start_loupe(factor: f32) {
        stop_zoom();
        stop_loupe();
        let zoom = clamp_loupe_zoom(factor);
        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            let _ = GetCursorPos(&mut pt);
            LOUPE_STATE.with(|c| {
                *c.borrow_mut() = Some(LoupeState {
                    zoom,
                    last_x: pt.x,
                    last_y: pt.y,
                    colorref: 0,
                    esc_hk: false,
                });
            });
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            LOUPE_CLASS.with(|reg| {
                if !*reg.borrow() {
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(loupe_wndproc),
                        hInstance: hinst.into(),
                        lpszClassName: w!("KatanaLoupe"),
                        ..Default::default()
                    };
                    let _ = RegisterClassW(&wc);
                    *reg.borrow_mut() = true;
                }
            });
            let (wx, wy) = place_loupe(pt);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT
                    | WS_EX_LAYERED,
                w!("KatanaLoupe"),
                w!("Katana Loupe"),
                WS_POPUP,
                wx,
                wy,
                LOUPE_W,
                LOUPE_H,
                None,
                None,
                hinst,
                None,
            );
            let Ok(hwnd) = hwnd else {
                LOUPE_STATE.with(|c| *c.borrow_mut() = None);
                return;
            };
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 250, LWA_ALPHA);
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let esc_hk = RegisterHotKey(hwnd, HOT_LOUPE_ESC, MOD_NOREPEAT, VK_ESCAPE_U32).is_ok();
            LOUPE_STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.esc_hk = esc_hk;
                }
            });
            LOUPE_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            let _ = SetTimer(hwnd, TIMER_LOUPE, 33, None);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }

    pub fn pick_cursor_color() -> Option<String> {
        unsafe {
            let mut pt = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut pt).is_err() {
                return None;
            }
            let dc = GetDC(HWND::default());
            if dc.0.is_null() {
                return None;
            }
            let cr = GetPixel(dc, pt.x, pt.y);
            let _ = ReleaseDC(HWND::default(), dc);
            if cr.0 == u32::MAX {
                return None;
            }
            let hex = format_hex_rgb(cr.0);
            copy_text_clipboard(&hex);
            Some(hex)
        }
    }

    fn copy_text_clipboard(text: &str) {
        unsafe {
            if OpenClipboard(HWND::default()).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
            let bytes = wide.len() * 2;
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
                let ptr = GlobalLock(hmem) as *mut u16;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(CF_UNICODETEXT_ID, windows::Win32::Foundation::HANDLE(hmem.0));
                }
            }
            let _ = CloseClipboard();
        }
    }

    fn copy_viewport_bitmap(st: &ZoomState) {
        unsafe {
            let screen_dc = GetDC(HWND::default());
            if screen_dc.0.is_null() {
                return;
            }
            let mem = CreateCompatibleDC(screen_dc);
            let bmp = CreateCompatibleBitmap(screen_dc, st.mon_w, st.mon_h);
            let _ = ReleaseDC(HWND::default(), screen_dc);
            if mem.0.is_null() || bmp.0.is_null() {
                if !bmp.0.is_null() {
                    let _ = DeleteObject(bmp);
                }
                if !mem.0.is_null() {
                    let _ = DeleteDC(mem);
                }
                return;
            }
            let old = SelectObject(mem, bmp);
            render_zoom_contents(mem, st);
            let _ = SelectObject(mem, old);
            let _ = DeleteDC(mem);
            if OpenClipboard(HWND::default()).is_ok() {
                let _ = EmptyClipboard();
                let res = SetClipboardData(
                    CF_BITMAP_ID,
                    windows::Win32::Foundation::HANDLE(bmp.0),
                );
                let _ = CloseClipboard();
                if res.is_err() {
                    let _ = DeleteObject(bmp);
                }
            } else {
                let _ = DeleteObject(bmp);
            }
        }
    }

    fn render_zoom_contents(hdc: HDC, st: &ZoomState) {
        let (sx, sy, sw, sh) = source_rect(st.mon_w, st.mon_h, st.cx, st.cy, st.zoom);
        unsafe {
            let _ = SetStretchBltMode(hdc, if st.smooth { HALFTONE } else { COLORONCOLOR });
            let _ = StretchBlt(
                hdc,
                0,
                0,
                st.mon_w,
                st.mon_h,
                st.cap_dc,
                sx,
                sy,
                sw,
                sh,
                SRCCOPY,
            );
            // Draw freehand strokes stored in monitor coordinates so they track pan/zoom.
            let scale_x = st.mon_w as f32 / sw as f32;
            let scale_y = st.mon_h as f32 / sh as f32;
            let pen_w = (3.0 * (st.zoom / 2.0)).clamp(2.0, 8.0) as i32;
            for stroke in &st.strokes {
                if stroke.pts.len() < 2 {
                    continue;
                }
                let pen = CreatePen(PS_SOLID, pen_w, COLORREF(stroke.color));
                let old = SelectObject(hdc, pen);
                let pts: Vec<POINT> = stroke
                    .pts
                    .iter()
                    .map(|&(mx, my)| POINT {
                        x: ((mx - sx as f32) * scale_x).round() as i32,
                        y: ((my - sy as f32) * scale_y).round() as i32,
                    })
                    .collect();
                let _ = Polyline(hdc, &pts);
                let _ = SelectObject(hdc, old);
                let _ = DeleteObject(pen);
            }
        }
    }

    fn draw_zoom_hud(hdc: HDC, st: &ZoomState) {
        unsafe {
            let br_bg = CreateSolidBrush(COLORREF(0x001C_1818));
            let pen = CreatePen(PS_SOLID, 1, COLORREF(if st.draw_mode { st.pen_color } else { 0x0046_3E3A }));
            let old_b = SelectObject(hdc, br_bg);
            let old_p = SelectObject(hdc, pen);
            let _ = RoundRect(hdc, 14, 14, 595, 44, 10, 10);
            let _ = SelectObject(hdc, old_b);
            let _ = SelectObject(hdc, old_p);
            let _ = DeleteObject(br_bg);
            let _ = DeleteObject(pen);

            let font = CreateFontW(
                -13,
                0,
                0,
                0,
                600,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                w!("Segoe UI"),
            );
            let old_f = SelectObject(hdc, font);
            let _ = SetBkMode(hdc, TRANSPARENT);
            let _ = SetTextColor(hdc, COLORREF(0x00F4_F4F5));
            let mode = if st.draw_mode {
                format!("DRAW ({})", st.pen_name)
            } else {
                "PAN".into()
            };
            let live = if st.live { " · LIVE" } else { "" };
            let txt = format!(
                "{:.2}×{live} · {mode}   |   Wheel/+/- zoom · L live · D draw · R/G/B/Y/W · C copy · Esc exit",
                st.zoom
            );
            let wide: Vec<u16> = txt.encode_utf16().collect();
            let _ = TextOutW(hdc, 26, 21, &wide);
            let _ = SelectObject(hdc, old_f);
            let _ = DeleteObject(font);
        }
    }

    fn client_to_mon(st: &ZoomState, px: i32, py: i32) -> (f32, f32) {
        let (sx, sy, sw, sh) = source_rect(st.mon_w, st.mon_h, st.cx, st.cy, st.zoom);
        let mx = sx as f32 + (px as f32 / st.mon_w.max(1) as f32) * sw as f32;
        let my = sy as f32 + (py as f32 / st.mon_h.max(1) as f32) * sh as f32;
        (mx, my)
    }

    unsafe extern "system" fn zoom_wndproc(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_SETCURSOR => {
                let draw = ZOOM_STATE.with(|c| c.borrow().as_ref().is_some_and(|s| s.draw_mode));
                let cur = LoadCursorW(None, if draw { IDC_CROSS } else { IDC_ARROW }).unwrap_or_default();
                let _ = windows::Win32::UI::WindowsAndMessaging::SetCursor(cur);
                LRESULT(1)
            }
            WM_TIMER => {
                if w.0 == TIMER_LIVE {
                    ZOOM_STATE.with(|c| {
                        if let Some(st) = c.borrow().as_ref() {
                            if st.live {
                                capture_into(st);
                            }
                        }
                    });
                    let _ = InvalidateRect(hwnd, None, false);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let px = (l.0 & 0xFFFF) as i16 as i32;
                let py = ((l.0 >> 16) & 0xFFFF) as i16 as i32;
                ZOOM_STATE.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut() {
                        if st.drawing {
                            let pt = client_to_mon(st, px, py);
                            if let Some(last) = st.strokes.last_mut() {
                                last.pts.push(pt);
                            }
                        } else if !st.draw_mode {
                            st.cx = px.clamp(0, st.mon_w - 1);
                            st.cy = py.clamp(0, st.mon_h - 1);
                        }
                    }
                });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let px = (l.0 & 0xFFFF) as i16 as i32;
                let py = ((l.0 >> 16) & 0xFFFF) as i16 as i32;
                let started = ZOOM_STATE.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut() {
                        if st.draw_mode {
                            let pt = client_to_mon(st, px, py);
                            st.strokes.push(Stroke {
                                color: st.pen_color,
                                pts: vec![pt, pt],
                            });
                            st.drawing = true;
                            return true;
                        }
                    }
                    false
                });
                if started {
                    let _ = SetCapture(hwnd);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let was = ZOOM_STATE.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut() {
                        if st.drawing {
                            st.drawing = false;
                            return true;
                        }
                    }
                    false
                });
                if was {
                    let _ = ReleaseCapture();
                    let _ = InvalidateRect(hwnd, None, false);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((w.0 >> 16) & 0xFFFF) as i16;
                let step = if delta > 0 { 1.25 } else { 0.8 };
                ZOOM_STATE.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut() {
                        st.zoom = clamp_zoom(st.zoom * step);
                    }
                });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_HOTKEY => {
                if w.0 as i32 == HOT_ZOOM_ESC {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = w.0 as u16;
                let ctrl = (GetKeyState(0x11) as u16 & 0x8000) != 0;
                match vk {
                    0x1B => {
                        let _ = DestroyWindow(hwnd);
                    }
                    0xBB | 0x6B | 0x26 => {
                        ZOOM_STATE.with(|c| {
                            if let Some(st) = c.borrow_mut().as_mut() {
                                st.zoom = clamp_zoom(st.zoom * 1.25);
                            }
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    0xBD | 0x6D | 0x28 => {
                        ZOOM_STATE.with(|c| {
                            if let Some(st) = c.borrow_mut().as_mut() {
                                st.zoom = clamp_zoom(st.zoom * 0.8);
                            }
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    x if x == b'L' as u16 => {
                        let live = ZOOM_STATE.with(|c| {
                            if let Some(st) = c.borrow_mut().as_mut() {
                                st.live = !st.live;
                                if st.live {
                                    capture_into(st);
                                }
                                return Some(st.live);
                            }
                            None
                        });
                        match live {
                            Some(true) => {
                                let _ = SetTimer(hwnd, TIMER_LIVE, 33, None);
                            }
                            Some(false) => {
                                let _ = KillTimer(hwnd, TIMER_LIVE);
                            }
                            None => {}
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    x if x == b'D' as u16 => {
                        ZOOM_STATE.with(|c| {
                            if let Some(st) = c.borrow_mut().as_mut() {
                                st.draw_mode = !st.draw_mode;
                                st.drawing = false;
                            }
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    x if x == b'T' as u16 => {
                        ZOOM_STATE.with(|c| {
                            if let Some(st) = c.borrow_mut().as_mut() {
                                st.smooth = !st.smooth;
                            }
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    x if x == b'R' as u16 => set_pen(hwnd, COL_RED, "Red"),
                    x if x == b'G' as u16 => set_pen(hwnd, COL_GREEN, "Green"),
                    x if x == b'B' as u16 => set_pen(hwnd, COL_BLUE, "Blue"),
                    x if x == b'Y' as u16 => set_pen(hwnd, COL_YELLOW, "Yellow"),
                    x if x == b'W' as u16 => set_pen(hwnd, COL_WHITE, "White"),
                    x if x == b'E' as u16 => {
                        ZOOM_STATE.with(|c| {
                            if let Some(st) = c.borrow_mut().as_mut() {
                                st.strokes.clear();
                            }
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    x if x == b'Z' as u16 && ctrl => {
                        ZOOM_STATE.with(|c| {
                            if let Some(st) = c.borrow_mut().as_mut() {
                                st.strokes.pop();
                            }
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    x if x == b'C' as u16 => {
                        ZOOM_STATE.with(|c| {
                            if let Some(st) = c.borrow().as_ref() {
                                copy_viewport_bitmap(st);
                            }
                        });
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                ZOOM_STATE.with(|c| {
                    if let Some(st) = c.borrow().as_ref() {
                        let mem = CreateCompatibleDC(hdc);
                        let bmp = CreateCompatibleBitmap(hdc, st.mon_w, st.mon_h);
                        if !mem.0.is_null() && !bmp.0.is_null() {
                            let old = SelectObject(mem, bmp);
                            render_zoom_contents(mem, st);
                            draw_zoom_hud(mem, st);
                            let _ = BitBlt(hdc, 0, 0, st.mon_w, st.mon_h, mem, 0, 0, SRCCOPY);
                            let _ = SelectObject(mem, old);
                            let _ = DeleteObject(bmp);
                            let _ = DeleteDC(mem);
                        } else {
                            if !bmp.0.is_null() {
                                let _ = DeleteObject(bmp);
                            }
                            if !mem.0.is_null() {
                                let _ = DeleteDC(mem);
                            }
                            render_zoom_contents(hdc, st);
                            draw_zoom_hud(hdc, st);
                        }
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = UnregisterHotKey(hwnd, HOT_ZOOM_ESC);
                let _ = KillTimer(hwnd, TIMER_LIVE);
                let _ = ReleaseCapture();
                ZOOM_HWND.store(0, Ordering::SeqCst);
                ZOOM_STATE.with(|c| *c.borrow_mut() = None);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }

    unsafe fn set_pen(hwnd: HWND, color: u32, name: &'static str) {
        ZOOM_STATE.with(|c| {
            if let Some(st) = c.borrow_mut().as_mut() {
                st.pen_color = color;
                st.pen_name = name;
                st.draw_mode = true;
            }
        });
        let _ = InvalidateRect(hwnd, None, false);
    }

    fn place_loupe(pt: POINT) -> (i32, i32) {
        unsafe {
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let rc = if GetMonitorInfoW(mon, &mut mi).as_bool() {
                mi.rcMonitor
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                }
            };
            let off = 24;
            let mut x = pt.x + off;
            let mut y = pt.y + off;
            if x + LOUPE_W > rc.right {
                x = pt.x - LOUPE_W - off;
            }
            if y + LOUPE_H > rc.bottom {
                y = pt.y - LOUPE_H - off;
            }
            (x.max(rc.left), y.max(rc.top))
        }
    }

    unsafe extern "system" fn loupe_wndproc(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_HOTKEY => {
                if w.0 as i32 == HOT_LOUPE_ESC {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if w.0 == TIMER_LOUPE {
                    let esc_hk = LOUPE_STATE.with(|c| c.borrow().as_ref().is_some_and(|s| s.esc_hk));
                    if !esc_hk && (GetAsyncKeyState(VK_ESCAPE_U32 as i32) as u16 & 0x8001) != 0 {
                        let _ = DestroyWindow(hwnd);
                        return LRESULT(0);
                    }
                    let mut pt = POINT { x: 0, y: 0 };
                    let _ = GetCursorPos(&mut pt);
                    let (wx, wy) = place_loupe(pt);
                    LOUPE_STATE.with(|c| {
                        if let Some(st) = c.borrow_mut().as_mut() {
                            st.last_x = pt.x;
                            st.last_y = pt.y;
                        }
                    });
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        wx,
                        wy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    let _ = InvalidateRect(hwnd, None, false);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let (pt_x, pt_y, zoom) = LOUPE_STATE.with(|c| {
                    c.borrow()
                        .as_ref()
                        .map_or((0, 0, DEFAULT_LOUPE_ZOOM), |s| (s.last_x, s.last_y, s.zoom))
                });
                let screen_dc = GetDC(HWND::default());
                let patch = ((LOUPE_IMG as f32 / zoom).round() as i32).clamp(16, LOUPE_IMG);
                let sx = pt_x - patch / 2;
                let sy = pt_y - patch / 2;
                let cr = if !screen_dc.0.is_null() {
                    let c = GetPixel(screen_dc, pt_x, pt_y);
                    let _ = SetStretchBltMode(hdc, COLORONCOLOR);
                    let _ = StretchBlt(
                        hdc,
                        0,
                        0,
                        LOUPE_IMG,
                        LOUPE_IMG,
                        screen_dc,
                        sx,
                        sy,
                        patch,
                        patch,
                        SRCCOPY,
                    );
                    let _ = ReleaseDC(HWND::default(), screen_dc);
                    if c.0 == u32::MAX { 0 } else { c.0 }
                } else {
                    0
                };
                LOUPE_STATE.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut() {
                        st.colorref = cr;
                    }
                });

                // Center pixel crosshair box
                let px_sz = (LOUPE_IMG as f32 / patch as f32).round().max(4.0) as i32;
                let mid = LOUPE_IMG / 2;
                let cross = RECT {
                    left: mid - px_sz / 2,
                    top: mid - px_sz / 2,
                    right: mid + (px_sz + 1) / 2,
                    bottom: mid + (px_sz + 1) / 2,
                };
                let br_cross = CreateSolidBrush(COLORREF(0x000B_9EF5));
                FrameRect(hdc, &cross, br_cross);
                let _ = DeleteObject(br_cross);

                // Footer bar with swatch + hex + coords + zoom
                let bar = RECT {
                    left: 0,
                    top: LOUPE_IMG,
                    right: LOUPE_W,
                    bottom: LOUPE_H,
                };
                let br_bar = CreateSolidBrush(COLORREF(0x001B_1717));
                FillRect(hdc, &bar, br_bar);
                let _ = DeleteObject(br_bar);

                let swatch = RECT {
                    left: 8,
                    top: LOUPE_IMG + 6,
                    right: 22,
                    bottom: LOUPE_IMG + 20,
                };
                let br_sw = CreateSolidBrush(COLORREF(cr));
                FillRect(hdc, &swatch, br_sw);
                let _ = DeleteObject(br_sw);

                let font = CreateFontW(
                    -12,
                    0,
                    0,
                    0,
                    600,
                    0,
                    0,
                    0,
                    1,
                    0,
                    0,
                    5,
                    0,
                    w!("Consolas"),
                );
                let old_f = SelectObject(hdc, font);
                let _ = SetBkMode(hdc, TRANSPARENT);
                let _ = SetTextColor(hdc, COLORREF(0x00F4_F4F5));
                let txt = format!("{} ({pt_x},{pt_y}) {zoom:.0}×  Esc", format_hex_rgb(cr));
                let wide: Vec<u16> = txt.encode_utf16().collect();
                let _ = TextOutW(hdc, 28, LOUPE_IMG + 6, &wide);
                let _ = SelectObject(hdc, old_f);
                let _ = DeleteObject(font);

                // Outer crisp border
                let outer = RECT {
                    left: 0,
                    top: 0,
                    right: LOUPE_W,
                    bottom: LOUPE_H,
                };
                let br_b = CreateSolidBrush(COLORREF(0x000B_9EF5));
                FrameRect(hdc, &outer, br_b);
                let _ = DeleteObject(br_b);

                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = UnregisterHotKey(hwnd, HOT_LOUPE_ESC);
                let _ = KillTimer(hwnd, TIMER_LOUPE);
                LOUPE_HWND.store(0, Ordering::SeqCst);
                LOUPE_STATE.with(|c| *c.borrow_mut() = None);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

#[cfg(windows)]
pub use win::{is_active, run_cmd, stop_all, toggle_loupe, toggle_screen_zoom};

#[cfg(not(windows))]
pub fn is_active() -> bool {
    false
}
#[cfg(not(windows))]
pub fn stop_all() {}
#[cfg(not(windows))]
pub fn toggle_screen_zoom(_factor: f32) {}
#[cfg(not(windows))]
pub fn toggle_loupe(_factor: f32) {}
#[cfg(not(windows))]
pub fn pick_cursor_color() -> Option<String> {
    None
}
#[cfg(not(windows))]
pub fn run_cmd(_cmd: ZoomCmd) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_zoom_rest_variants() {
        assert_eq!(parse_zoom_rest(""), None);
        assert_eq!(
            parse_zoom_rest("live"),
            Some(ZoomCmd::Screen {
                factor: 2.0,
                live: true
            })
        );
        assert_eq!(
            parse_zoom_rest("3x"),
            Some(ZoomCmd::Screen {
                factor: 3.0,
                live: false
            })
        );
        assert_eq!(
            parse_zoom_rest("12"),
            Some(ZoomCmd::Screen {
                factor: 8.0,
                live: false
            })
        );
        assert_eq!(
            parse_zoom_rest("loupe"),
            Some(ZoomCmd::Loupe { factor: 4.0 })
        );
        assert_eq!(
            parse_zoom_rest("loupe 5"),
            Some(ZoomCmd::Loupe { factor: 5.0 })
        );
        assert_eq!(parse_zoom_rest("pick"), Some(ZoomCmd::PickColor));
        assert_eq!(parse_zoom_rest("color"), Some(ZoomCmd::PickColor));
        assert_eq!(parse_zoom_rest("stop"), Some(ZoomCmd::Stop));
        assert_eq!(parse_zoom_rest("off"), Some(ZoomCmd::Stop));
        assert_eq!(parse_zoom_rest("wat"), None);
    }

    #[test]
    fn clamp_helpers_handle_bounds_and_nan() {
        assert_eq!(clamp_zoom(0.5), MIN_SCREEN_ZOOM);
        assert_eq!(clamp_zoom(100.0), MAX_SCREEN_ZOOM);
        assert_eq!(clamp_zoom(f32::NAN), DEFAULT_SCREEN_ZOOM);
        assert_eq!(clamp_loupe_zoom(1.0), MIN_LOUPE_ZOOM);
        assert_eq!(clamp_loupe_zoom(99.0), MAX_LOUPE_ZOOM);
        assert_eq!(clamp_loupe_zoom(f32::INFINITY), DEFAULT_LOUPE_ZOOM);
    }

    #[test]
    fn source_rect_clamps_inside_monitor() {
        assert_eq!(source_rect(1920, 1080, 960, 540, 2.0), (480, 270, 960, 540));
        assert_eq!(source_rect(1920, 1080, 0, 0, 2.0), (0, 0, 960, 540));
        assert_eq!(source_rect(1920, 1080, 1920, 1080, 2.0), (960, 540, 960, 540));
    }

    #[test]
    fn format_hex_rgb_converts_bgr_colorref() {
        assert_eq!(format_hex_rgb(0x0000_00FF), "#FF0000");
        assert_eq!(format_hex_rgb(0x0000_FF00), "#00FF00");
        assert_eq!(format_hex_rgb(0x00FF_0000), "#0000FF");
        assert_eq!(format_hex_rgb(0x000B_9EF5), "#F59E0B");
    }
}
