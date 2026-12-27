//! The icon next to the clock. Closing the window only hides it; this brings it back or quits.

use crate::theme::{INK, RED, TEXT};
use eframe::egui::Color32;
use std::cell::{Cell, OnceCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("SoundboardTray");
const ICON_EVENT: u32 = WM_APP + 1;
const SHOW_APP: u32 = WM_APP + 2;
const OPEN: usize = 1;
const QUIT: usize = 2;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TrayEvent {
    Open,
    Quit,
}

pub struct Tray {
    ready: Arc<AtomicBool>,
    window: Arc<AtomicIsize>,
}

struct Shared {
    send: Box<dyn Fn(TrayEvent)>,
    ready: Arc<AtomicBool>,
    icon: HICON,
    taskbar_created: u32,
}

thread_local! {
    static SHARED: OnceCell<Shared> = const { OnceCell::new() };
    static MENU_OPEN: Cell<bool> = const { Cell::new(false) };
}

impl Tray {
    pub fn start(send: impl Fn(TrayEvent) + Send + 'static) -> Self {
        let tray = Self { ready: Arc::default(), window: Arc::default() };
        let (ready, window) = (tray.ready.clone(), tray.window.clone());
        std::thread::Builder::new()
            .name("tray".into())
            .spawn(move || unsafe { run(Box::new(send), ready, window) })
            .expect("start tray thread");
        tray
    }

    /// Whether the icon is really there. Without it, a hidden window could not be reached.
    pub fn ready(&self) -> bool {
        self.ready.load(Relaxed)
    }

    /// Take the icon away; otherwise it lingers until the mouse passes over it.
    pub fn remove(&self) {
        let window = self.window.swap(0, Relaxed);
        if window != 0 {
            unsafe { SendMessageW(HWND(window as _), WM_CLOSE, None, None) };
        }
    }
}

/// Ask the copy that is already running to show its window.
pub fn show_running_app() -> bool {
    unsafe {
        let Ok(window) = FindWindowW(CLASS, None) else { return false };
        // Only the program the user just started may put a window in front, so pass that on.
        let mut pid = 0;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        PostMessageW(Some(window), SHOW_APP, WPARAM(0), LPARAM(0)).is_ok()
    }
}

unsafe fn run(send: Box<dyn Fn(TrayEvent)>, ready: Arc<AtomicBool>, slot: Arc<AtomicIsize>) {
    unsafe {
        let shared = Shared {
            send,
            ready,
            icon: draw_icon(GetSystemMetrics(SM_CXSMICON)),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        };
        SHARED.with(|s| s.set(shared).ok());
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(on_message), lpszClassName: CLASS, ..Default::default() });
        // A normal window that is never shown: message-only windows don't hear TaskbarCreated.
        let Ok(window) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            PCWSTR::null(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        ) else {
            return;
        };
        slot.store(window.0 as isize, Relaxed);
        add_icon(window);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    }
}

fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: 1, ..Default::default() }
}

fn add_icon(window: HWND) {
    SHARED.with(|s| {
        let Some(s) = s.get() else { return };
        let mut data = icon_data(window);
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = ICON_EVENT;
        data.hIcon = s.icon;
        for (to, from) in data.szTip.iter_mut().zip("Soundboard".encode_utf16()) {
            *to = from;
        }
        s.ready.store(unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool(), Relaxed);
    });
}

fn send(event: TrayEvent) {
    SHARED.with(|s| {
        if let Some(s) = s.get() {
            (s.send)(event);
        }
    });
}

fn show_menu(window: HWND) {
    if MENU_OPEN.replace(true) {
        return;
    }
    unsafe {
        if let Ok(menu) = CreatePopupMenu() {
            let _ = AppendMenuW(menu, MF_STRING, OPEN, w!("Open Soundboard"));
            let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Quit"));
            let _ = SetMenuDefaultItem(menu, OPEN as u32, 0);
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            // Without this, the menu stays open when you click elsewhere.
            let _ = SetForegroundWindow(window);
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, window, None);
            let _ = DestroyMenu(menu);
            match picked.0 as usize {
                OPEN => send(TrayEvent::Open),
                QUIT => send(TrayEvent::Quit),
                _ => {}
            }
        }
    }
    MENU_OPEN.set(false);
}

unsafe extern "system" fn on_message(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        ICON_EVENT => match lparam.0 as u32 {
            WM_LBUTTONUP => send(TrayEvent::Open),
            WM_RBUTTONUP => show_menu(window),
            _ => {}
        },
        SHOW_APP => send(TrayEvent::Open),
        WM_CLOSE => unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(window));
            let _ = DestroyWindow(window);
        },
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        // Explorer started or restarted, so the icon has to be added again.
        _ if SHARED.with(|s| s.get().is_some_and(|s| s.taskbar_created == msg)) => add_icon(window),
        _ => return unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
    LRESULT(0)
}

/// The app icon's dots, placed on whole pixels so they stay sharp at tray size.
fn icon_pixels(size: usize) -> Vec<u8> {
    let cell = size / 5;
    let dot = cell - (cell / 3).max(1);
    let start = (size - (cell * 4 + dot)) / 2;
    let mut bgra = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let on = |v: usize| v.checked_sub(start).filter(|v| v % cell < dot).map(|v| v / cell).filter(|&c| c < 5);
            let corner = (x == 0 || x == size - 1) && (y == 0 || y == size - 1);
            let c = match (on(x), on(y)) {
                (Some(4), Some(2)) => RED,
                (Some(col), Some(row)) if row.abs_diff(2) <= [0, 2, 1, 2, 0][col] => TEXT,
                _ if corner => Color32::TRANSPARENT,
                _ => INK,
            };
            bgra.extend([c.b(), c.g(), c.r(), c.a()]);
        }
    }
    bgra
}

fn draw_icon(size: i32) -> HICON {
    let size = size.clamp(16, 64);
    let color = icon_pixels(size as usize);
    // Windows uses the colour's alpha, but still wants a mask; rows are padded to 16 bits.
    let mask = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
    unsafe { CreateIcon(None, size, size, 1, 32, mask.as_ptr(), color.as_ptr()) }.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_fits_every_size() {
        for size in 16..=64 {
            let px = icon_pixels(size);
            assert_eq!(px.len(), size * size * 4);
            let red = px.chunks(4).filter(|p| p[2] == RED.r() && p[1] == RED.g()).count();
            let dot = size / 5 - (size / 5 / 3).max(1);
            assert_eq!(red, dot * dot, "size {size}");
        }
    }
}
