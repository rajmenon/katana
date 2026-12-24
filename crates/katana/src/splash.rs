//! Non-blocking branded splash on GUI start (auto-dismissed via WM_TIMER).

#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, EndPaint,
    FillRect, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, TextOutW, TRANSPARENT,
    PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, DrawIconEx,
    GetClientRect, GetSystemMetrics, KillTimer, LoadCursorW, PeekMessageW, RegisterClassW,
    SetTimer, ShowWindow, TranslateMessage, CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW, DI_NORMAL,
    HICON, IDC_ARROW, MSG, PM_REMOVE, SM_CXSCREEN, SM_CYSCREEN, SW_SHOWNOACTIVATE, WM_DESTROY,
    WM_KEYDOWN, WM_LBUTTONUP, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

const W: i32 = 360;
const H: i32 = 220;
const BG: u32 = 0x0014_1416;
const TEXT: u32 = 0x00F4_F4F5;
const MUTED: u32 = 0x00A1_A1AA;
const ACCENT: u32 = 0x0024_A5F5;
const TIMER_SPLASH: usize = 1;

static DISMISSED: AtomicBool = AtomicBool::new(false);
static ICON: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let brush = CreateSolidBrush(COLORREF(BG));
            FillRect(hdc, &rc, brush);
            let _ = DeleteObject(brush);

            let icon = windows::Win32::UI::WindowsAndMessaging::HICON(ICON.load(Ordering::SeqCst) as *mut _);
            if !icon.0.is_null() {
                let _ = DrawIconEx(hdc, (W - 72) / 2, 28, icon, 72, 72, 0, None, DI_NORMAL);
            }

            SetBkMode(hdc, TRANSPARENT);
            let title = CreateFontW(
                -28,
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
            let old = SelectObject(hdc, title);
            SetTextColor(hdc, COLORREF(TEXT));
            let name: Vec<u16> = "Katana".encode_utf16().collect();
            let _ = TextOutW(hdc, 132, 112, &name);

            let small = CreateFontW(
                -14,
                0,
                0,
                0,
                400,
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
            SelectObject(hdc, small);
            SetTextColor(hdc, COLORREF(MUTED));
            let hint: Vec<u16> = "fast  ·  small  ·  many talents".encode_utf16().collect();
            let _ = TextOutW(hdc, 72, 156, &hint);
            SetTextColor(hdc, COLORREF(ACCENT));
            let tag: Vec<u16> = "swiss knife".encode_utf16().collect();
            let _ = TextOutW(hdc, 128, 176, &tag);

            SelectObject(hdc, old);
            let _ = DeleteObject(title);
            let _ = DeleteObject(small);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER if w.0 == TIMER_SPLASH => {
            let _ = KillTimer(hwnd, TIMER_SPLASH);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_KEYDOWN => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_SPLASH);
            DISMISSED.store(true, Ordering::SeqCst);
            let old = ICON.swap(0, Ordering::SeqCst);
            if old != 0 {
                let _ = DestroyIcon(HICON(old as *mut _));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

pub struct Splash {
    hwnd: HWND,
}

impl Splash {
    pub fn show() -> Option<Self> {
        DISMISSED.store(false, Ordering::SeqCst);
        unsafe {
            let icon = crate::ui::load_app_icon_size(72, 72);
            let prev = ICON.swap(icon.0 as isize, Ordering::SeqCst);
            if prev != 0 {
                let _ = DestroyIcon(HICON(prev as *mut _));
            }
            let hinst = GetModuleHandleW(None).ok()?;
            let class = w!("KatanaSplash");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
                lpfnWndProc: Some(proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: icon,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let hwnd = match CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class,
                w!("Katana"),
                WS_POPUP,
                (sw - W) / 2,
                (sh - H) / 2,
                W,
                H,
                None,
                None,
                hinst,
                None,
            ) {
                Ok(h) => h,
                Err(_) => {
                    let old = ICON.swap(0, Ordering::SeqCst);
                    if old != 0 {
                        let _ = DestroyIcon(HICON(old as *mut _));
                    }
                    return None;
                }
            };
            let rgn = CreateRoundRectRgn(0, 0, W + 1, H + 1, 20, 20);
            let _ = SetWindowRgn(hwnd, rgn, true);
            let _ = SetTimer(hwnd, TIMER_SPLASH, SPLASH_MS as u32, None);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            pump_pending();
            Some(Self { hwnd })
        }
    }

    #[allow(dead_code)]
    pub fn start() -> Option<Self> {
        Self::show()
    }

    /// Non-blocking handoff: lets the main message loop dismiss the splash on `WM_TIMER`.
    pub fn finish(self) {
        let _ = self.hwnd;
        pump_pending();
    }
}

fn pump_pending() {
    let mut msg = MSG::default();
    unsafe {
        while !DISMISSED.load(Ordering::SeqCst)
            && PeekMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0, PM_REMOVE).as_bool()
        {
            if msg.message == 0x0012 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn splash_duration_is_non_blocking_timer() {
        assert!((500..=2000).contains(&super::SPLASH_MS));
    }
}

pub const SPLASH_MS: u64 = 1500;
