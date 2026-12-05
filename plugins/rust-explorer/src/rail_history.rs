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
    tracking: bool,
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

unsafe fn invalidate_row(list: HWND, row: usize) {
    let mut rect: RECT = std::mem::zeroed();
    if put(list, LB_GETITEMRECT, row, &mut rect as *mut _ as isize) != LB_ERR as isize {
        InvalidateRect(list, &rect, 0);
    }
}

unsafe fn set_hover(list: HWND, row: Option<usize>) {
    let Some((old, row)) = OPEN.with_borrow_mut(|p| {
        let p = p.as_mut()?;
        let row = row.filter(|&i| i < p.paths.len());
        (p.hot != row).then(|| (std::mem::replace(&mut p.hot, row), row))
    }) else { return };
    ui::hide_name_tail(list);
    if let Some(i) = old { invalidate_row(list, i); }
    if let Some(i) = row { invalidate_row(list, i); }
}

unsafe fn choose(list: HWND, row: Option<usize>) {
    put(list, LB_SETCURSEL, row.unwrap_or(usize::MAX), 0);
}

unsafe fn paint_list(list: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let dc = BeginPaint(list, &mut ps);
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(list, &mut client);
    let count = put(list, LB_GETCOUNT, 0, 0).max(0) as usize;
    let top = put(list, LB_GETTOPINDEX, 0, 0).max(0) as usize;
    for row in top..count {
        let mut r: RECT = std::mem::zeroed();
        if put(list, LB_GETITEMRECT, row, &mut r as *mut _ as isize) == LB_ERR as isize || r.top >= client.bottom {
            break;
        }
        client.top = r.bottom;
        // The clip region can contain two disjoint rows; its bounding box is not sufficient.
        if RectVisible(dc, &r) == 0 { continue; }
        let item = DRAWITEMSTRUCT { CtlType: ODT_LISTBOX, itemID: row as u32, itemAction: ODA_DRAWENTIRE,
            hwndItem: list, hDC: dc, rcItem: r, ..std::mem::zeroed() };
        put(GetParent(list), WM_DRAWITEM, 0, &item as *const _ as isize);
    }
    if client.top < client.bottom { ui::fill(dc, client, background(), 0); }
    EndPaint(list, &ps);
}

unsafe fn draw_item(item: &DRAWITEMSTRUCT) {
    let Some((path, hot, font)) = OPEN.with_borrow(|p| {
        let p = p.as_ref()?;
        let row = item.itemID as usize;
        let path = if p.paths.is_empty() && row == 0 { None } else { Some(p.paths.get(row)?.clone()) };
        Some((path, p.hot == Some(row), p.font))
    }) else { return };
    let dst = item.rcItem;
    let (width, height) = (dst.right - dst.left, dst.bottom - dst.top);
    if width <= 0 || height <= 0 { return; }
    let mem = CreateCompatibleDC(item.hDC);
    let bitmap = if mem.is_null() { ptr::null_mut() } else { CreateCompatibleBitmap(item.hDC, width, height) };
    let (dc, r, bitmap_before) = if bitmap.is_null() { (item.hDC, dst, ptr::null_mut()) } else {
        (mem, RECT { left: 0, top: 0, right: width, bottom: height }, SelectObject(mem, bitmap as _))
    };
    let palette = ui::pal();
    ui::fill(dc, r, background(), 0);
    if hot {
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
    let mouse = hot && OPEN.with_borrow(|p| p.as_ref().is_some_and(|p| p.tracking));
    ui::inline_name(item.hwndItem, dc, &label, RECT { left: x + ui::sc(23), right: r.right - ui::sc(8), ..r },
        palette.text, DT_LEFT | DT_PATH_ELLIPSIS, mouse && path.is_some(),
        dst.left - r.left, dst.top - r.top, background());
    SelectObject(dc, previous);
    if !bitmap.is_null() {
        BitBlt(item.hDC, dst.left, dst.top, width, height, dc, 0, 0, SRCCOPY);
        SelectObject(mem, bitmap_before);
        DeleteObject(bitmap as _);
    }
    if !mem.is_null() { DeleteDC(mem); }
}

unsafe extern "system" fn list_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    match m {
        // Keep one selection for mouse and keyboard. Native selection would redraw separately
        // from owner draw, so expose the same state through the listbox selection messages.
        LB_GETCURSEL => return OPEN.with_borrow(|p| p.as_ref().and_then(|p| p.hot).map_or(LB_ERR as isize, |i| i as isize)),
        LB_SETCURSEL => {
            let row = OPEN.with_borrow(|p| p.as_ref().and_then(|p| (wp < p.paths.len()).then_some(wp)));
            if let Some(i) = row {
                let top = put(h, LB_GETTOPINDEX, 0, 0) as usize;
                let mut r: RECT = std::mem::zeroed();
                GetClientRect(h, &mut r);
                let visible = (r.bottom as usize / (put(h, LB_GETITEMHEIGHT, 0, 0) as usize).max(1)).max(1);
                if i < top { put(h, LB_SETTOPINDEX, i, 0); }
                else if i >= top + visible { put(h, LB_SETTOPINDEX, i + 1 - visible, 0); }
            }
            set_hover(h, row);
            return row.map_or(LB_ERR as isize, |i| i as isize);
        }
        WM_PAINT => { paint_list(h); return 0; }
        WM_ERASEBKGND => return 1,
        WM_MOUSEMOVE => {
            let track = OPEN.with_borrow(|p| p.as_ref().is_some_and(|p| !p.tracking));
            if track {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                if TrackMouseEvent(&mut t) != 0 {
                    OPEN.with_borrow_mut(|p| { if let Some(p) = p.as_mut() { p.tracking = true; } });
                }
            }
            choose(h, mouse_row(h, lp));
            UpdateWindow(h);
            return 0;
        }
        WM_NCDESTROY => { ui::hide_name_tail(h); }
        WM_MOUSELEAVE => {
            OPEN.with_borrow_mut(|p| { if let Some(p) = p.as_mut() { p.tracking = false; } });
            choose(h, None);
            return 0;
        }
        WM_MOUSEWHEEL => {
            ui::hide_name_tail(h);
            let delta = ((wp >> 16) as i16) as i32;
            let top = put(h, LB_GETTOPINDEX, 0, 0) as i32;
            let row = put(h, LB_GETITEMHEIGHT, 0, 0) as i32;
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(h, &mut client);
            let max_top = (put(h, LB_GETCOUNT, 0, 0) as i32 - client.bottom / row.max(1)).max(0);
            put(h, LB_SETTOPINDEX, (top - delta / 40).clamp(0, max_top) as usize, 0);
            let mut point = POINT { x: (lp as i16) as i32, y: ((lp >> 16) as i16) as i32 };
            ScreenToClient(h, &mut point);
            let point = ((point.y as u16 as isize) << 16) | point.x as u16 as isize;
            choose(h, mouse_row(h, point));
            return 0;
        }
        WM_KEYDOWN if wp == 27 => { DestroyWindow(GetParent(h)); return 0; }
        WM_KEYDOWN if wp == 13 => {
            let row = OPEN.with_borrow(|p| p.as_ref().and_then(|p| p.hot));
            if let Some(i) = row { select(GetParent(h), i); }
            return 0;
        }
        WM_KEYDOWN if matches!(wp, 38 | 40 | 33..=36) => {
            let row = OPEN.with_borrow(|p| {
                let p = p.as_ref()?;
                let end = p.paths.len().checked_sub(1)?;
                let mut r: RECT = std::mem::zeroed();
                GetClientRect(h, &mut r);
                let page = (r.bottom as usize / (put(h, LB_GETITEMHEIGHT, 0, 0) as usize).max(1)).max(1);
                Some(match wp {
                    33 => p.hot.unwrap_or(0).saturating_sub(page),
                    34 => p.hot.map_or(0, |i| (i + page).min(end)),
                    35 => end,
                    36 => 0,
                    38 => p.hot.unwrap_or(0).saturating_sub(1),
                    _ => p.hot.map_or(0, |i| (i + 1).min(end)),
                })
            });
            choose(h, row);
            return 0;
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => return 0,
        WM_LBUTTONUP => {
            let hit = mouse_row(h, lp).filter(|&i| OPEN.with_borrow(|p| p.as_ref().is_some_and(|p| i < p.paths.len())));
            if let Some(i) = hit { select(GetParent(h), i); } else { DestroyWindow(GetParent(h)); }
            return 0;
        }
        _ => {}
    }
    DefSubclassProc(h, m, wp, lp)
}

unsafe extern "system" fn popup_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_ACTIVATE if wp & 0xffff == WA_INACTIVE as usize => { PostMessageW(h, WM_CLOSE, 0, 0); 0 }
        WM_LBUTTONUP => { DestroyWindow(h); 0 }
        WM_ERASEBKGND => 1,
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
    OPEN.set(Some(Popup { hwnd, owner, paths, brush, font, hot: None, tracking: false }));
    ShowWindow(hwnd, SW_SHOWNORMAL);
    SetFocus(list);
}
