//! The scrollable history menu attached to the middle rail.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE};

struct Popup {
    hwnd: HWND,
    owner: HWND,
    paths: Vec<PathBuf>,
    brush: isize,
    font: isize,
    hot: Option<usize>,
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

fn background() -> u32 {
    if winrust_common::style::style().light() { 0x00fafafa } else { 0x00242423 }
}

unsafe fn mouse_row(list: HWND, point: LPARAM) -> Option<usize> {
    let hit = put(list, LB_ITEMFROMPOINT, 0, point);
    if hit >> 16 != 0 { return None; }
    let row = (hit & 0xffff) as usize;
    let mut rect: RECT = std::mem::zeroed();
    let y = ((point >> 16) as i16) as i32;
    (put(list, LB_GETITEMRECT, row, &mut rect as *mut _ as isize) != LB_ERR as isize
        && (rect.top..rect.bottom).contains(&y)).then_some(row)
}

unsafe fn set_hover(list: HWND, row: Option<usize>) {
    let changed = OPEN.with_borrow_mut(|p| p.as_mut().is_some_and(|p| std::mem::replace(&mut p.hot, row) != row));
    if changed { InvalidateRect(list, ptr::null(), 0); }
}

unsafe fn draw_item(item: &DRAWITEMSTRUCT) {
    let Some((path, hot, font)) = OPEN.with_borrow(|p| {
        let p = p.as_ref()?;
        let row = item.itemID as usize;
        let path = if p.paths.is_empty() && row == 0 { None } else { Some(p.paths.get(row)?.clone()) };
        Some((path, p.hot == Some(row), p.font))
    }) else { return };
    let dc = item.hDC;
    let r = item.rcItem;
    let palette = ui::pal();
    ui::fill(dc, r, background(), 0);
    if hot || item.itemState & (ODS_SELECTED | ODS_FOCUS) != 0 {
        ui::fill(dc, RECT { top: r.top + ui::sc(2), bottom: r.bottom - ui::sc(2), ..r }, palette.hover, ui::sc(9));
    }
    let x = r.left + ui::sc(8);
    let y = (r.top + r.bottom) / 2;
    if path.is_some() {
        let rect = |a, b, c, d| RECT { left: x + ui::sc(a), top: y + ui::sc(b), right: x + ui::sc(c), bottom: y + ui::sc(d) };
        ui::fill(dc, rect(0, -7, 7, -1), 0x004ba6e8, ui::sc(3));
        ui::fill(dc, rect(0, -5, 14, 6), 0x005bc8f6, ui::sc(4));
    }
    let previous = SelectObject(dc, font as _);
    SetBkMode(dc, TRANSPARENT as i32);
    let label = path.as_deref().map(Path::to_string_lossy).unwrap_or_else(|| "暂无访问记录".into());
    ui::text(dc, &label, RECT { left: x + ui::sc(23), right: r.right - ui::sc(8), ..r }, palette.text, DT_LEFT | DT_PATH_ELLIPSIS);
    SelectObject(dc, previous);
}

unsafe extern "system" fn list_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    if m == WM_MOUSEMOVE {
        let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
        TrackMouseEvent(&mut track);
        set_hover(h, mouse_row(h, lp));
    } else if m == WM_MOUSELEAVE {
        set_hover(h, None);
    } else if m == WM_MOUSEWHEEL {
        let delta = ((wp >> 16) as i16) as i32;
        let top = put(h, LB_GETTOPINDEX, 0, 0) as i32;
        let row = put(h, LB_GETITEMHEIGHT, 0, 0) as i32;
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(h, &mut client);
        let max_top = (put(h, LB_GETCOUNT, 0, 0) as i32 - client.bottom / row.max(1)).max(0);
        put(h, LB_SETTOPINDEX, (top - delta / 40).clamp(0, max_top) as usize, 0);
        set_hover(h, None);
        return 0;
    }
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
        if let Some(i) = mouse_row(h, lp) { select(GetParent(h), i); }
        return 0;
    }
    DefSubclassProc(h, m, wp, lp)
}

unsafe extern "system" fn popup_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_ACTIVATE if wp & 0xffff == WA_INACTIVE as usize => { PostMessageW(h, WM_CLOSE, 0, 0); 0 }
        WM_DRAWITEM => { draw_item(&*(lp as *const DRAWITEMSTRUCT)); 1 }
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(h, &mut paint);
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(h, &mut rect);
            ui::fill(dc, rect, ui::pal().line, ui::sc(24));
            ui::fill(dc, RECT { left: 1, top: 1, right: rect.right - 1, bottom: rect.bottom - 1 }, background(), ui::sc(23));
            EndPaint(h, &paint);
            0
        }
        WM_CTLCOLORLISTBOX => {
            SetBkColor(wp as _, background());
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
    let step = ui::sc(29);
    let inset = ui::sc(6);
    let visible = paths.len().clamp(1, 20).min(((work.bottom - work.top - inset * 2) / step).max(1) as usize);
    let height = step * visible as i32 + inset * 2;
    let width = ui::sc(550).min(work.right - work.left);
    let x = anchor.x.clamp(work.left, work.right - width);
    let y = anchor.y.clamp(work.top, work.bottom - height);
    let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, name.as_ptr(), w("访问历史").as_ptr(),
        WS_POPUP | WS_CLIPCHILDREN, x, y, width, height,
        owner, ptr::null_mut(), instance, ptr::null());
    if hwnd.is_null() { return; }
    let radius = ui::sc(24);
    let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius);
    if SetWindowRgn(hwnd, region, 0) == 0 { DeleteObject(region); }
    let list = CreateWindowExW(0, w("LISTBOX").as_ptr(), ptr::null(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | LBS_OWNERDRAWFIXED as u32 | LBS_HASSTRINGS as u32 | LBS_NOINTEGRALHEIGHT as u32,
        inset, inset, width - inset * 2, height - inset * 2, hwnd, ptr::null_mut(), instance, ptr::null());
    if list.is_null() { DestroyWindow(hwnd); return; }
    let font = ui::font(14, 400, ui::ui_face());
    let brush = CreateSolidBrush(background()) as isize;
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
    OPEN.set(Some(Popup { hwnd, owner, paths, brush, font, hot: None }));
    ShowWindow(hwnd, SW_SHOWNORMAL);
    SetFocus(list);
}
