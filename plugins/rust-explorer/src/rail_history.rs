//! The scrollable history menu attached to the middle rail.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST, SetBkColor, SetTextColor};

struct Popup {
    hwnd: HWND,
    owner: HWND,
    paths: Vec<PathBuf>,
    brush: isize,
    font: isize,
}

thread_local! { static OPEN: RefCell<Option<Popup>> = const { RefCell::new(None) }; }

unsafe fn select(hwnd: HWND, index: usize) {
    let choice = OPEN.with_borrow(|p| {
        let p = p.as_ref()?;
        Some((p.owner, p.paths.get(index)?.clone()))
    });
    if let Some((owner, path)) = choice {
        DestroyWindow(hwnd);
        workspace::open_history_path(owner, path);
    }
}

unsafe extern "system" fn list_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    if m == WM_KEYDOWN && wp == 27 {
        DestroyWindow(GetParent(h));
        return 0;
    }
    if m == WM_KEYDOWN && wp == 13 {
        let i = SendMessageW(h, LB_GETCURSEL, 0, 0);
        if i >= 0 { select(GetParent(h), i as usize); }
        return 0;
    }
    if m == WM_LBUTTONUP {
        let i = SendMessageW(h, LB_ITEMFROMPOINT, 0, lp);
        if i >> 16 == 0 {
            select(GetParent(h), (i & 0xffff) as usize);
            return 0;
        }
    }
    DefSubclassProc(h, m, wp, lp)
}

unsafe extern "system" fn popup_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_ACTIVATE if wp & 0xffff == WA_INACTIVE as usize => { PostMessageW(h, WM_CLOSE, 0, 0); 0 }
        WM_CTLCOLORLISTBOX => {
            SetTextColor(wp as _, ui::pal().text);
            SetBkColor(wp as _, ui::pal().bg);
            OPEN.with_borrow(|p| p.as_ref().map_or(0, |p| p.brush))
        }
        WM_DESTROY => {
            if let Some(p) = OPEN.take() {
                DeleteObject(p.brush as _);
                DeleteObject(p.font as _);
            }
            0
        }
        _ => DefWindowProcW(h, m, wp, lp),
    }
}

pub(crate) unsafe fn show(owner: HWND, rail: HWND, index: usize, paths: Vec<PathBuf>) {
    let previous = OPEN.with_borrow(|p| p.as_ref().map(|x| x.hwnd));
    if let Some(hwnd) = previous { DestroyWindow(hwnd); }
    let instance = GetModuleHandleW(ptr::null());
    let name = w("RxHistoryMenu");
    RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(popup_proc), hInstance: instance,
        lpszClassName: name.as_ptr(), hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW), ..std::mem::zeroed() });
    let mut row = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    put(rail, LVM_GETITEMRECT, index, &mut row as *mut _ as isize);
    let mut anchor = POINT { x: row.right, y: row.top };
    windows_sys::Win32::Graphics::Gdi::ClientToScreen(rail, &mut anchor);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    let point = RECT { left: anchor.x, right: anchor.x + 1, top: anchor.y, bottom: anchor.y + 1 };
    let monitor = MonitorFromRect(&point, MONITOR_DEFAULTTONEAREST);
    if GetMonitorInfoW(monitor, &mut info) == 0 { return; }
    let work = info.rcWork;
    let step = ui::sc(23);
    let visible = paths.len().clamp(1, 20).min(((work.bottom - work.top - 2) / step).max(1) as usize);
    let height = step * visible as i32;
    let width = ui::sc(395).min(work.right - work.left - 2);
    let x = anchor.x.clamp(work.left, work.right - width - 2);
    let y = anchor.y.clamp(work.top, work.bottom - height - 2);
    let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, name.as_ptr(), w("访问历史").as_ptr(),
        WS_POPUP | WS_BORDER | WS_CLIPCHILDREN, x, y, width + 2, height + 2,
        owner, ptr::null_mut(), instance, ptr::null());
    if hwnd.is_null() { return; }
    let list = CreateWindowExW(0, w("LISTBOX").as_ptr(), ptr::null(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32,
        0, 0, width, height, hwnd, ptr::null_mut(), instance, ptr::null());
    if list.is_null() { DestroyWindow(hwnd); return; }
    let font = ui::font(13, 400, ui::ui_face());
    let brush = CreateSolidBrush(ui::pal().bg) as isize;
    put(list, WM_SETFONT, font as usize, 0);
    put(list, LB_SETITEMHEIGHT, 0, step as isize);
    SetWindowTheme(list, w("DarkMode_Explorer").as_ptr(), ptr::null());
    if paths.is_empty() {
        put(list, LB_ADDSTRING, 0, w("暂无访问记录").as_ptr() as isize);
    } else {
        for path in &paths {
            put(list, LB_ADDSTRING, 0, w(&path.to_string_lossy()).as_ptr() as isize);
        }
    }
    SetWindowSubclass(list, Some(list_proc), 1, 0);
    OPEN.set(Some(Popup { hwnd, owner, paths, brush, font }));
    ShowWindow(hwnd, SW_SHOWNORMAL);
    SetFocus(list);
}
