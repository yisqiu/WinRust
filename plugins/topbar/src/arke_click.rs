//! Blank-area double-click on a WinRust bar.
use std::{
    cell::Cell,
    path::PathBuf,
    sync::{
        OnceLock,
        atomic::{AtomicU8, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    },
    System::SystemInformation::GetTickCount64,
    UI::{Input::KeyboardAndMouse::GetDoubleClickTime, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Target { Explorer, Arke, Off }

fn setting() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|root| PathBuf::from(root).join("topbar-blank-double-click.txt"))
}

fn state() -> &'static AtomicU8 {
    static TARGET: OnceLock<AtomicU8> = OnceLock::new();
    TARGET.get_or_init(|| AtomicU8::new(match setting().and_then(|path| std::fs::read_to_string(path).ok()).as_deref().map(str::trim) {
        Some("arke") => Target::Arke,
        Some("off") => Target::Off,
        _ => Target::Explorer,
    } as u8))
}

pub(super) fn target() -> Target {
    match state().load(Ordering::Relaxed) {
        1 => Target::Arke,
        2 => Target::Off,
        _ => Target::Explorer,
    }
}

pub(super) fn set_target(target: Target) {
    let name = match target { Target::Explorer => "explorer", Target::Arke => "arke", Target::Off => "off" };
    if let Some(path) = setting() && std::fs::write(path, name).is_ok() {
        state().store(target as u8, Ordering::Relaxed);
    }
}

unsafe fn explorer_window(exe: &std::path::Path) -> HWND {
    let expected = exe.to_string_lossy();
    let class = super::wide("RustExplorer");
    let mut hwnd = std::ptr::null_mut();
    loop {
        hwnd = FindWindowExW(std::ptr::null_mut(), hwnd, class.as_ptr(), std::ptr::null());
        if hwnd.is_null() || (IsWindowVisible(hwnd) != 0 && super::exe_of(hwnd).eq_ignore_ascii_case(&expected)) {
            return hwnd;
        }
    }
}

unsafe fn activate_explorer(point: POINT) {
    let Some(exe) = std::env::var_os("ProgramFiles").map(|root| PathBuf::from(root).join(r"rust-explorer\rust-explorer.exe")) else { return; };
    let window = explorer_window(&exe);
    if !window.is_null() {
        super::bring(window);
        center(window, point);
        return;
    }
    use std::os::windows::process::CommandExt;
    if std::process::Command::new(&exe).arg("--activate").creation_flags(0x08000000).spawn().is_ok() {
        let _ = std::thread::Builder::new().name("center-rust-explorer".into()).spawn(move || {
            for _ in 0..80 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                unsafe {
                    let window = explorer_window(&exe);
                    if !window.is_null() {
                        center(window, point);
                        super::force_fg(window);
                        break;
                    }
                }
            }
        });
    }
}

#[derive(Clone, Copy)]
struct Click {
    bar: usize,
    x: i32,
    y: i32,
    at: u64,
}

fn is_double(first: Click, second: Click, time: u64, dx: u32, dy: u32) -> bool {
    first.bar == second.bar
        && second.at.saturating_sub(first.at) <= time
        && first.x.abs_diff(second.x) <= dx
        && first.y.abs_diff(second.y) <= dy
}

thread_local! {
    static PREVIOUS: Cell<Option<Click>> = const { Cell::new(None) };
}

/// Called before the normal mouse handler. Buttons clear the candidate and retain their input.
pub(super) unsafe fn press(bar: HWND, blank_left: bool, x: i32, y: i32) {
    let first = PREVIOUS.take();
    let action = target();
    if !blank_left || action == Target::Off {
        return;
    }
    let second = Click {
        bar: bar as usize,
        x,
        y,
        at: GetTickCount64(),
    };
    if !first.is_some_and(|first| {
        is_double(
            first,
            second,
            u64::from(GetDoubleClickTime()),
            GetSystemMetrics(SM_CXDOUBLECLK).max(0) as u32 / 2,
            GetSystemMetrics(SM_CYDOUBLECLK).max(0) as u32 / 2,
        )
    }) {
        PREVIOUS.set(Some(second));
        return;
    }
    let mut point = POINT { x, y };
    if ClientToScreen(bar, &mut point) != 0 {
        if action == Target::Explorer { activate_explorer(point); return; }
        let _ = std::thread::Builder::new()
            .name("activate-arke".into())
            .spawn(move || activate(point));
    }
}

unsafe extern "system" fn find_arke(hwnd: HWND, output: LPARAM) -> windows_sys::core::BOOL {
    let mut class = [0u16; 32];
    let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
    if len > 0
        && IsWindowVisible(hwnd) != 0
        && class[..len as usize]
            .iter()
            .copied()
            .eq("ArkeWindow".encode_utf16())
        && super::exe_of(hwnd).rsplit(['\\', '/']).next() == Some("arke.exe")
    {
        *(output as *mut HWND) = hwnd;
        return 0;
    }
    1
}

fn activate(point: POINT) {
    // SAFETY: the callback writes to a local HWND; the window and monitor APIs validate their handles.
    unsafe {
        let mut hwnd: HWND = std::ptr::null_mut();
        EnumWindows(Some(find_arke), (&mut hwnd as *mut HWND) as LPARAM);
        if hwnd.is_null() {
            return;
        }
        center(hwnd, point);
        super::force_fg(hwnd);
    }
}

unsafe fn center(hwnd: HWND, point: POINT) {
    let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..std::mem::zeroed()
    };
    if GetMonitorInfoW(monitor, &mut info) == 0 {
        return;
    }
    for _ in 0..2 {
        if IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
    }
    let work = info.rcWork;
    for _ in 0..2 {
        let mut bounds: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut bounds) == 0 {
            break;
        }
        let (w, h) = (
            (work.right - work.left).max(1),
            (work.bottom - work.top).max(1),
        );
        let width = (bounds.right - bounds.left).clamp(1, w);
        let height = (bounds.bottom - bounds.top).clamp(1, h);
        let (x, y) = (work.left + (w - width) / 2, work.top + (h - height) / 2);
        if (bounds.left, bounds.top, bounds.right, bounds.bottom)
            == (x, y, x + width, y + height)
        {
            break;
        }
        if SetWindowPos(hwnd, HWND_TOP, x, y, width, height, SWP_NOACTIVATE) == 0 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn double_click_needs_the_same_bar_time_and_position() {
        let first = Click {
            bar: 1,
            x: 10,
            y: 10,
            at: 20,
        };
        assert!(is_double(
            first,
            Click {
                at: 120,
                x: 12,
                ..first
            },
            500,
            3,
            3
        ));
        assert!(!is_double(first, Click { bar: 2, ..first }, 500, 3, 3));
        assert!(!is_double(first, Click { at: 521, ..first }, 500, 3, 3));
        assert!(!is_double(first, Click { y: 14, ..first }, 500, 3, 3));
    }
}
