//! Extra file pane and two independent shortcut collections.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, DC_BRUSH, DT_CALCRECT, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, GetDC, HDC, PAINTSTRUCT, ReleaseDC, SelectObject, SetBkColor, SetBkMode, SetDCBrushColor, SetTextColor, TRANSPARENT};
use winrust_common::style::mix;

const GROUP: usize = 4102;
const UP: usize = 4103;
const RENAME: usize = 4104;
const MANAGE_FAVORITE_GROUP: usize = 4111;
const MOVE_FAVORITE_UP: usize = 4112;
const REMOVE: usize = 4105;
const OPEN_LEFT: usize = 4106;
const OPEN_RIGHT: usize = 4107;
const RIGHT_GO: usize = 4108;
const RIGHT_UP: usize = 4109;
const REFRESH: usize = 4110;
const CAPTION_FIRST: usize = 4191;
const COPY_PATH: usize = 4194;

#[derive(Clone)]
struct Shortcut {
    id: u64,
    parent: u64,
    shelf: usize,
    label: String,
    path: Option<PathBuf>,
    folder_icon: bool,
}

#[derive(Clone)]
enum RailRow {
    Place(Shortcut),
    Shortcut(u64),
    Parent,
    History(String),
}

enum RenameTarget { Shortcut(u64), Rail(String) }

struct SearchSession {
    pane: usize,
    rows: Option<Vec<Row>>,
}

struct Workspace {
    right: HWND,
    address: HWND,
    chrome: HWND,
    pairs: HWND,
    caption_buttons: [HWND; 3],
    copy_path: HWND,
    bars: [HWND; 2],
    favorites: Vec<RECT>,
    favorite_scroll: i32,
    favorite_max_scroll: i32,
    favorite_press: Option<(usize, POINT)>,
    favorite_marker: Option<(i32, i32, i32)>,
    /// Group chip a dragged favourite would drop into (drawn with an accent frame).
    favorite_target: Option<usize>,
    favorite_edit: Option<(HWND, RenameTarget)>,
    shortcuts: Vec<Shortcut>,
    group: [u64; 2],
    visible: [Vec<u64>; 2],
    drag: Option<(usize, usize)>,
    active_right: bool,
    search: Option<SearchSession>,
    frames: [RECT; 2],
    splitters: [HWND; 2],
    hover_splitter: HWND,
    width_dip: i32,
    left_share: i32,
    rail_text: usize,
    rail_icon: i32,
    rail_rows: Vec<RailRow>,
    rail_hot: Option<usize>,
    rail_colors: std::collections::BTreeMap<String, usize>,
    rail_glyphs: std::collections::BTreeMap<String, usize>,
    rail_ico_paths: std::collections::BTreeMap<String, String>,
    drives: Vec<PathBuf>,
    visits: Vec<workspace_config::Visit>,
    resizing: Option<(i32, i32, i32, bool)>,
}

thread_local! { static WORK: RefCell<Option<Workspace>> = const { RefCell::new(None) }; }

fn with<T>(f: impl FnOnce(&Workspace) -> T) -> Option<T> {
    WORK.with_borrow(|w| w.as_ref().map(f))
}

fn update<T>(f: impl FnOnce(&mut Workspace) -> T) -> Option<T> {
    WORK.with_borrow_mut(|w| w.as_mut().map(f))
}

pub(crate) use workspace_config::preference as pref;

pub unsafe fn save_pref(h: HWND, key: &str, value: &str) -> bool {
    if let Err(err) = workspace_config::save_preference(key, value) {
        warn(h, &format!("无法保存界面设置：{err}"));
        return false;
    }
    true
}

unsafe fn track_splitter(h: HWND) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TRACKMOUSEEVENT, TME_LEAVE, TrackMouseEvent};
    if update(|w| std::mem::replace(&mut w.hover_splitter, h)).is_some_and(|old| old != h) {
        let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
        TrackMouseEvent(&mut track);
        InvalidateRect(h, ptr::null(), 0);
    }
}

const WM_FIT_RAIL: u32 = WM_APP + 80;
thread_local! { static RAIL_FIT_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

thread_local! {
    static RAIL_PRESS: std::cell::Cell<Option<(HWND, usize, i32, i32, bool)>> = const { std::cell::Cell::new(None) };
}

unsafe extern "system" fn rail_mouse(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    let local = POINT { x: lp as i16 as i32, y: (lp >> 16) as i16 as i32 };
    if matches!(m, WM_CAPTURECHANGED | WM_CANCELMODE | WM_NCDESTROY) {
        if RAIL_PRESS.get().is_some_and(|p| p.0 == h) { RAIL_PRESS.set(None); }
        if m == WM_CANCELMODE && GetCapture() == h { ReleaseCapture(); }
    }
    if m == WM_LBUTTONDOWN {
        let mut hit: LVHITTESTINFO = std::mem::zeroed();
        hit.pt = local;
        let row = usize::try_from(put(h, LVM_HITTEST, 0, &mut hit as *mut _ as isize)).ok();
        if let Some(row) = row && with(|w| matches!(w.rail_rows.get(row), Some(RailRow::History(_) | RailRow::Place(_)))).unwrap_or(false) {
            SetFocus(h);
            let mut selected = LVITEMW { state: LVIS_SELECTED | LVIS_FOCUSED, stateMask: LVIS_SELECTED | LVIS_FOCUSED, ..std::mem::zeroed() };
            put(h, LVM_SETITEMSTATE, row, &mut selected as *mut _ as isize);
            RAIL_PRESS.set(Some((h, row, local.x, local.y, false)));
            SetCapture(h);
            return 0;
        }
    }
    if let Some((owner, row, x, y, moved)) = RAIL_PRESS.get().filter(|p| p.0 == h) {
        let dragged = moved || (local.x - x).abs().max((local.y - y).abs()) >= ui::sc(5).max(1);
        if m == WM_MOUSEMOVE {
            RAIL_PRESS.set(Some((owner, row, x, y, dragged)));
            if dragged { ui::hide_name_tail(h); return 0; }
        } else if m == WM_LBUTTONUP {
            RAIL_PRESS.set(None);
            if GetCapture() == h { ReleaseCapture(); }
            let mut screen = local;
            windows_sys::Win32::Graphics::Gdi::ClientToScreen(h, &mut screen);
            if dragged {
                let mut bounds: RECT = std::mem::zeroed();
                if GetClientRect(h, &mut bounds) != 0 && windows_sys::Win32::Graphics::Gdi::PtInRect(&bounds, local) != 0 {
                    reorder_rail_at(GetParent(h), h, row, screen);
                }
            } else if hit_shelf(h, 0, screen).0 == Some(row) { open_shortcut(GetParent(h), 0, row, false); }
            return 0;
        }
    }

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TRACKMOUSEEVENT, TME_LEAVE, TrackMouseEvent};
    if m == WM_FIT_RAIL {
        ui::fit_rail_columns(h);
        RAIL_FIT_PENDING.set(false);
        return 0;
    }
    if m == WM_NCDESTROY { RAIL_FIT_PENDING.set(false); }
    if matches!(m, WM_MOUSEMOVE | WM_MOUSELEAVE) {
        let hot = if m == WM_MOUSEMOVE {
            let mut hit: LVHITTESTINFO = std::mem::zeroed();
            hit.pt.x = lp as i16 as i32;
            hit.pt.y = (lp >> 16) as i16 as i32;
            usize::try_from(put(h, LVM_HITTEST, 0, &mut hit as *mut _ as isize)).ok()
        } else { None };
        if let Some(old) = update(|w| std::mem::replace(&mut w.rail_hot, hot)).filter(|old| *old != hot) {
            ui::hide_name_tail(h);
            if old.is_none() && hot.is_some() {
                let mut event = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                TrackMouseEvent(&mut event);
            }
            for row in old.into_iter().chain(hot) {
                let mut rect: RECT = std::mem::zeroed();
                if put(h, LVM_GETITEMRECT, row, &mut rect as *mut _ as isize) != 0 { InvalidateRect(h, &rect, 0); }
            }
            windows_sys::Win32::Graphics::Gdi::UpdateWindow(h);
        }
    }
    if matches!(m, WM_NCDESTROY | WM_MOUSEWHEEL | WM_VSCROLL | WM_SIZE) { ui::hide_name_tail(h); }
    let result = DefSubclassProc(h, m, wp, lp);
    if matches!(m, WM_SIZE | WM_STYLECHANGED | WM_DPICHANGED | WM_DPICHANGED_AFTERPARENT |
        WM_VSCROLL | WM_HSCROLL | WM_MOUSEWHEEL | WM_SETFONT | WM_SETREDRAW |
        LVM_INSERTITEMA | LVM_INSERTITEMW | LVM_DELETEITEM | LVM_DELETEALLITEMS |
        LVM_SETIMAGELIST | LVM_SETVIEW | LVM_SETCOLUMNWIDTH)
        && !RAIL_FIT_PENDING.replace(true)
        && PostMessageW(h, WM_FIT_RAIL, 0, 0) == 0
    {
        RAIL_FIT_PENDING.set(false);
    }
    result
}

pub fn redraw_pairs() {
    if let Some(h) = WORK.with(|work| work.try_borrow().ok().and_then(|w| w.as_ref().map(|w| w.pairs))) {
        unsafe { InvalidateRect(h, ptr::null(), 0); }
    }
}

fn pair_labels() -> (Vec<[String; 2]>, usize) {
    let (left, active) = in_pane(0, || ST.with_borrow(|p| (p.tabs.clone(), p.active)));
    let right = in_pane(1, || ST.with_borrow(|p| p.tabs.clone()));
    (left.iter().zip(&right).map(|(l, r)| {
        let title = |path: &PathBuf| if path.as_os_str().is_empty() { "…".into() } else { label(path) };
        [title(l), title(r)]
    }).collect(), active)
}

unsafe extern "system" fn pairs_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    const HEIGHT: i32 = 28;
    if m == WM_ERASEBKGND { return 1; }
    if !matches!(m, WM_PAINT | WM_LBUTTONUP | WM_MBUTTONUP | WM_NCHITTEST) { return DefWindowProcW(h, m, wp, lp); }
    let mut r: RECT = std::mem::zeroed();
    GetClientRect(h, &mut r);
    let (labels, active) = pair_labels();
    let width = ui::sc(326).min((r.right - ui::sc(74)).max(ui::sc(120)));
    let visible = ((r.right - ui::sc(70)) / width.max(1)).max(1) as usize;
    let first = active.saturating_add(1).saturating_sub(visible);
    let count = labels.len().saturating_sub(first).min(visible);
    let t = ui::sc(3);
    let tab = |index: usize| RECT { left: index as i32 * width + ui::sc(4), top: t, right: (index as i32 + 1) * width, bottom: t + ui::sc(HEIGHT) };
    let plus = tab(count);
    let more_x = plus.left + ui::sc(34);
    let active_pane = usize::from(with(|w| w.active_right).unwrap_or(false));
    if m == WM_NCHITTEST {
        let mut point = POINT { x: lp as i16 as i32, y: (lp >> 16) as i16 as i32 };
        ScreenToClient(h, &mut point);
        let end = more_x + if labels.len() > count { ui::sc(28) } else { 0 };
        let hit = point.y >= t && point.y < t + ui::sc(HEIGHT) && point.x >= ui::sc(4) && point.x < end;
        return if hit { HTCLIENT as LRESULT } else { HTTRANSPARENT as LRESULT };
    }
    if m == WM_PAINT {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let dc = BeginPaint(h, &mut ps);
        let pal = ui::pal();
        ui::fill(dc, r, pal.bg, 0);
        let font = ui::font(13, 400, ui::ui_face()) as windows_sys::Win32::Graphics::Gdi::HFONT;
        let old = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        for index in 0..count {
            let area = tab(index);
            let on = index + first == active;
            let shell = if on { pal.line } else { pal.hover };
            ui::fill(dc, area, shell, ui::sc(9));
            let inner = RECT { left: area.left + 1, right: area.right - 1, top: area.top + 1, bottom: area.bottom - 1 };
            ui::fill(dc, inner, pal.bg, ui::sc(8));
            let body_end = area.right - ui::sc(29);
            let middle = (area.left + body_end) / 2;
            for (pane, (l, r)) in [(area.left + ui::sc(4), middle), (middle, body_end)].into_iter().enumerate() {
                let selected = on && pane == active_pane;
                let cell = RECT { left: l, right: r - ui::sc(2), top: area.top + ui::sc(3), bottom: area.bottom - ui::sc(3) };
                let gold = winrust_common::style::rgb(251, 192, 74);
                if selected { ui::fill(dc, cell, mix(pal.bg, gold, 0.12), ui::sc(6)); }
                let cy = (cell.top + cell.bottom) / 2;
                let ix = cell.left + ui::sc(5);
                ui::fill(dc, RECT { left: ix, top: cy - ui::sc(6), right: ix + ui::sc(7), bottom: cy + 1 }, gold, ui::sc(2));
                ui::fill(dc, RECT { left: ix, top: cy - ui::sc(4), right: ix + ui::sc(15), bottom: cy + ui::sc(6) }, gold, ui::sc(2));
                ui::text(dc, &format!("{}", labels[index + first][pane]),
                    RECT { left: cell.left + ui::sc(26), right: cell.right - ui::sc(4), ..cell },
                    if selected { pal.text } else { pal.dim }, DT_LEFT);
            }
            let (x, y) = (area.right - ui::sc(15), (area.top + area.bottom) / 2);
            let pen = windows_sys::Win32::Graphics::Gdi::CreatePen(0, ui::sc(2).max(1), pal.dim);
            let saved = SelectObject(dc, pen);
            let a = ui::sc(4);
            use windows_sys::Win32::Graphics::Gdi::{LineTo, MoveToEx};
            MoveToEx(dc, x - a, y - a, ptr::null_mut());
            LineTo(dc, x + a, y + a);
            MoveToEx(dc, x + a, y - a, ptr::null_mut());
            LineTo(dc, x - a, y + a);
            SelectObject(dc, saved);
            DeleteObject(pen);
        }
        let (x, y) = ((plus.left + more_x) / 2, (plus.top + plus.bottom) / 2);
        let arm = ui::sc(8);
        let stroke = ui::sc(2).max(2);
        ui::fill(dc, RECT { left: x - arm, right: x + arm + 1, top: y - stroke / 2, bottom: y - stroke / 2 + stroke }, pal.dim, stroke);
        ui::fill(dc, RECT { left: x - stroke / 2, right: x - stroke / 2 + stroke, top: y - arm, bottom: y + arm + 1 }, pal.dim, stroke);
        if labels.len() > count {
            ui::text(dc, "⋯", RECT { left: more_x, right: more_x + ui::sc(28), ..plus }, pal.text, DT_CENTER);
        }
        SelectObject(dc, old);
        DeleteObject(font);
        EndPaint(h, &ps);
        return 0;
    }
    let x = (lp & 0xffff) as i16 as i32;
    let y = ((lp >> 16) & 0xffff) as i16 as i32;
    if y < t || y >= t + ui::sc(HEIGHT) { return 0; }
    let owner = GetParent(h);
    for index in 0..count {
        let area = tab(index);
        if x >= area.left && x < area.right {
            let close = m == WM_MBUTTONUP || x >= area.right - ui::sc(29);
            PostMessageW(owner, ui::WM_UI, if close { 2 } else { 1 }, (first + index) as isize);
            return 0;
        }
    }
    if m == WM_LBUTTONUP && x >= plus.left {
        if x < more_x {
            PostMessageW(owner, ui::WM_UI, 3, 0);
        } else if x < more_x + ui::sc(28) && labels.len() > count {
            let menu = CreatePopupMenu();
            for (index, name) in labels.iter().enumerate() {
                AppendMenuW(menu, MF_STRING | if index == active { MF_CHECKED } else { 0 }, index + 1, w(&format!("{}  |  {}", name[0], name[1])).as_ptr());
            }
            let mut cursor: POINT = std::mem::zeroed();
            GetCursorPos(&mut cursor);
            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NOANIMATION, cursor.x, cursor.y, 0, owner, ptr::null()) as usize;
            DestroyMenu(menu);
            if chosen > 0 { PostMessageW(owner, ui::WM_UI, 1, (chosen - 1) as isize); }
        }
    }
    0
}

const SPLIT_LAYOUT_TIMER: usize = 31;
thread_local! {
    static SPLIT_INTERVAL: std::cell::Cell<u32> = const { std::cell::Cell::new(17) };
    static RESIZE_QUEUED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

unsafe fn frame_interval(hwnd: HWND) -> u32 {
    use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow};
    let mut monitor: MONITORINFOEXW = std::mem::zeroed();
    monitor.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode: DEVMODEW = std::mem::zeroed();
    mode.dmSize = size_of::<DEVMODEW>() as u16;
    if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor.monitorInfo) != 0
        && EnumDisplaySettingsW(monitor.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) != 0
        && (30..=360).contains(&mode.dmDisplayFrequency) {
        return 1000u32.div_ceil(mode.dmDisplayFrequency);
    }
    17
}

unsafe extern "system" fn splitter(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let owner = GetParent(h);
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(h, &mut ps);
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(h, &mut r);
            ui::fill(dc, r, ui::pal().bg, 0);
            let active = GetCapture() == h;
            let hot = with(|w| w.hover_splitter == h).unwrap_or(false);
            if active || hot {
                let x = r.right / 2;
                let color = winrust_common::style::rgb(126, 182, 244);
                ui::fill(dc, RECT { left: x, right: x + 1, top: 0, bottom: r.bottom }, color, 0);
            }
            EndPaint(h, &ps);
            0
        }
        WM_SETCURSOR => { SetCursor(LoadCursorW(ptr::null_mut(), IDC_SIZEWE)); 1 }
        WM_LBUTTONDBLCLK => {
            reset_split(owner);
            0
        }
        WM_LBUTTONDOWN => {
            if search_pane().is_some() { return 0; }
            let mut p: POINT = std::mem::zeroed();
            if GetCursorPos(&mut p) != 0 {
                update(|w| w.resizing = Some((p.x, w.width_dip, w.left_share, wp & 4 != 0)));
                SPLIT_INTERVAL.set(frame_interval(owner));
                SetCapture(h);
                InvalidateRect(h, ptr::null(), 0);
            }
            0
        }
        WM_TIMER if wp == SPLIT_LAYOUT_TIMER => {
            KillTimer(h, SPLIT_LAYOUT_TIMER);
            RESIZE_QUEUED.set(false);
            if GetCapture() == h { relayout(owner); }
            0
        }
        WM_MOUSEMOVE if GetCapture() == h => {
            track_splitter(h);
            let mut p: POINT = std::mem::zeroed();
            if GetCursorPos(&mut p) != 0 {
                let mut bounds: RECT = std::mem::zeroed();
                GetClientRect(owner, &mut bounds);
                if let Some(Some((start, width, share, resize_rail))) = with(|w| w.resizing) {
                    let available = (bounds.right - ui::sc(width)).max(1);
                    let dx = p.x - start;
                    let changed = update(|w| {
                        if resize_rail {
                            let direction = if h == w.splitters[0] { -1 } else { 1 };
                            let next = (width + dx * 100 * direction / ui::sc(100).max(1)).clamp(24, 240);
                            std::mem::replace(&mut w.width_dip, next) != next
                        } else {
                            let min = ui::sc(155).min(available / 2) * 1000 / available;
                            let next = (share + dx * 1000 / available).clamp(min, 1000 - min);
                            std::mem::replace(&mut w.left_share, next) != next
                        }
                    });
                    if changed == Some(true) && !RESIZE_QUEUED.replace(true) {
                        if SetTimer(h, SPLIT_LAYOUT_TIMER, SPLIT_INTERVAL.get(), None) == 0 {
                            RESIZE_QUEUED.set(false);
                            relayout(owner);
                        }
                    }
                }
            }
            0
        }
        WM_MOUSEMOVE => { track_splitter(h); 0 }
        WM_MOUSELEAVE => {
            update(|w| if w.hover_splitter == h { w.hover_splitter = ptr::null_mut(); });
            InvalidateRect(h, ptr::null(), 0);
            0
        }
        WM_LBUTTONUP if GetCapture() == h => {
            KillTimer(h, SPLIT_LAYOUT_TIMER);
            RESIZE_QUEUED.set(false);
            update(|w| w.resizing = None);
            ReleaseCapture();
            relayout(owner);
            if let Some((width, share)) = with(|w| (w.width_dip, w.left_share)) {
                save_pref(owner, "rail-width.txt", &width.to_string());
                save_pref(owner, "pane-share", &share.to_string());
            }
            0
        }
        WM_CAPTURECHANGED => {
            KillTimer(h, SPLIT_LAYOUT_TIMER);
            RESIZE_QUEUED.set(false);
            if update(|w| w.resizing.take()).flatten().is_some() { relayout(owner); }
            InvalidateRect(h, ptr::null(), 0);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

unsafe fn reset_split(h: HWND) {
    if search_pane().is_none() && update(|w| w.left_share = 500).is_some() {
        save_pref(h, "pane-share", "500");
        relayout(h);
    }
}

pub unsafe fn double_click_frame(h: HWND, lp: LPARAM) -> bool {
    let x = (lp & 0xffff) as i16 as i32;
    let y = ((lp >> 16) & 0xffff) as i16 as i32;
    let edge = ui::sc(4);
    let on_frame = with(|w| w.frames.iter().any(|r| {
        x >= r.left - 1 && x <= r.right && y >= r.top - 1 && y <= r.bottom &&
            (x - r.left < edge || r.right - x <= edge || y - r.top < edge || r.bottom - y <= edge)
    })) == Some(true);
    if on_frame { reset_split(h); }
    on_frame
}

pub(crate) fn dragging_splitter() -> bool {
    with(|w| w.resizing.is_some()).unwrap_or(false)
}

pub unsafe fn relayout(h: HWND) {
    let mut r: RECT = std::mem::zeroed();
    if GetClientRect(h, &mut r) != 0 {
        layout(r.right, r.bottom);
    }
}

fn store() -> PathBuf {
    place_file().with_file_name("workspace-shortcuts.tsv")
}

fn field(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn read() -> Vec<Shortcut> {
    let mut rows: Vec<Shortcut> = fs::read_to_string(store()).unwrap_or_default().lines().filter_map(|line| {
        let mut parts = line.splitn(5, '\t');
        let id = parts.next()?.parse().ok()?;
        let parent = parts.next()?.parse().ok()?;
        let shelf = parts.next()?.parse::<usize>().ok()?;
        let label = parts.next()?.to_owned();
        let path = parts.next()?;
        (id > 0 && shelf < 2).then(|| Shortcut {
            id, parent, shelf, label, path: (!path.is_empty()).then(|| PathBuf::from(path)),
            folder_icon: path.is_empty() || Path::new(path).is_dir(),
        })
    }).collect();
    let groups: std::collections::HashMap<_, _> = rows.iter().filter(|s| s.path.is_none())
        .map(|s| ((s.shelf, s.id), s.parent)).collect();
    rows.retain(|s| {
        let mut p = s.parent;
        let mut seen = std::collections::HashSet::new();
        while p != 0 {
            if p == s.id || !seen.insert(p) { return false; }
            let Some(&next) = groups.get(&(s.shelf, p)) else { return false; };
            p = next;
        }
        true
    });
    rows
}

fn save(h: HWND) -> bool {
    let Some(data) = with(|w| w.shortcuts.iter().map(|s| format!(
        "{}\t{}\t{}\t{}\t{}\n", s.id, s.parent, s.shelf, field(&s.label),
        s.path.as_ref().map(|p| field(&p.to_string_lossy())).unwrap_or_default(),
    )).collect::<String>()) else { return false };
    let path = store();
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let result = fs::create_dir_all(path.parent().unwrap()).and_then(|_| fs::write(&tmp, data))
        .and_then(|_| fs::rename(&tmp, &path));
    if let Err(err) = result {
        let _ = fs::remove_file(tmp);
        let _ = update(|w| w.shortcuts = read());
        warn(h, &format!("保存快捷项失败：{err}"));
        return false;
    }
    true
}

unsafe fn child(parent: HWND, class: &str, label: &str, style: u32, id: usize) -> HWND {
    let h = CreateWindowExW(0, w(class).as_ptr(), w(label).as_ptr(), WS_CHILD | WS_VISIBLE | style,
        0, 0, 0, 0, parent, id as _, GetModuleHandleW(ptr::null()), ptr::null());
    let font = GetStockObject(windows_sys::Win32::Graphics::Gdi::DEFAULT_GUI_FONT);
    put(h, WM_SETFONT, font as usize, 1);
    if !winrust_common::style::style().light() && matches!(class, "EDIT" | "BUTTON") {
        SetWindowTheme(h, w("DarkMode_Explorer").as_ptr(), ptr::null());
    }
    h
}

pub unsafe fn init(h: HWND) {
    let right = child(h, "SysListView32", "", WS_TABSTOP | LVS_REPORT | LVS_OWNERDATA | LVS_SINGLESEL | LVS_SHAREIMAGELISTS | LVS_EDITLABELS, 0);
    put(right, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
    col(right, 0, "名称", ui::sc(270), false);
    col(right, 1, "修改日期", ui::sc(100), false);
    col(right, 2, "类型", 0, false);
    col(right, 3, "大小", ui::sc(66), true);
    ui::compact_columns(right);
    let left = ST.with_borrow(|st| st.list);
    put(right, LVM_SETIMAGELIST, LVSIL_SMALL as usize, put(left, LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0));
    let middle = child(h, "SysListView32", "", WS_TABSTOP | LVS_REPORT | LVS_NOCOLUMNHEADER | LVS_SINGLESEL | LVS_EDITLABELS, 0);
    let rail_styles = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
    put(middle, LVM_SETEXTENDEDLISTVIEWSTYLE, rail_styles as usize, rail_styles as isize);
    SetWindowTheme(middle, w("DarkMode_Explorer").as_ptr(), ptr::null());
    SetWindowSubclass(middle, Some(rail_mouse), 3, 0);
    col(middle, 0, "快捷项", ui::sc(120), false);
    let name = w("RxFavorites");
    RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(favorites_proc), hInstance: GetModuleHandleW(ptr::null()),
        lpszClassName: name.as_ptr(), hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW), ..std::mem::zeroed() });
    let bottom = child(h, "RxFavorites", "", WS_TABSTOP | WS_CLIPCHILDREN, 0);
    let chrome = child(h, "RxChrome", "", WS_CLIPCHILDREN, 0);
    let address = child(chrome, "EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32, 0);
    let name = w("RxSplit");
    RegisterClassW(&WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(splitter), hInstance: GetModuleHandleW(ptr::null()),
        lpszClassName: name.as_ptr(), hCursor: LoadCursorW(ptr::null_mut(), IDC_SIZEWE), ..std::mem::zeroed() });
    let splitters = [child(h, "RxSplit", "", 0, 0), child(h, "RxSplit", "", 0, 0)];
    for grip in splitters {
        SetWindowPos(grip, HWND_TOP, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
    }
    let rail_text = pref("rail-text.txt").and_then(|s| s.trim().parse::<usize>().ok()).filter(|v| *v < 3).unwrap_or(0);
    let rail_icon = pref("rail-icon.txt").and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|n| matches!(n, 16 | 32)).unwrap_or(16);
    let rail_colors = read_rail_choices("rail-colors.txt", RAIL_COLORS.len());
    let rail_glyphs = read_rail_choices("rail-glyphs.txt", RAIL_GLYPHS.len());
    let rail_ico_paths = pref("rail-custom-icons.txt").unwrap_or_default().lines()
        .filter_map(|line| line.split_once('\t')).map(|(key, path)| (key.to_owned(), path.to_owned())).collect();
    let width_dip = pref("rail-width.txt").and_then(|s| s.trim().parse::<i32>().ok()).unwrap_or(64).clamp(24, 240);
    let left_chrome = ST.with_borrow(|st| st.tab);
    let type_edits = [left_chrome, chrome].map(|bar| {
        let input = child(bar, "EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32, 0);
        put(input, WM_SETFONT, ui::font(13, 400, ui::ui_face()) as usize, 1);
        put(input, EM_SETCUEBANNER, 1, w("筛选当前文件夹").as_ptr() as isize);
        ShowWindow(input, SW_HIDE);
        input
    });
    let name = w("RxPairs");
    RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(pairs_proc), hInstance: GetModuleHandleW(ptr::null()),
        lpszClassName: name.as_ptr(), hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW), ..std::mem::zeroed() });
    let pairs = child(h, "RxPairs", "", 0, 0);
    let caption_buttons = ["最小化", "最大化或还原", "关闭"].map(|name| {
        // A native button keeps its accessible name and sends a standard click notification.
        child(h, "BUTTON", name, BS_OWNERDRAW as u32 | WS_TABSTOP, 0)
    });
    for (i, button) in caption_buttons.into_iter().enumerate() {
        SetWindowLongPtrW(button, GWLP_ID, (CAPTION_FIRST + i) as isize);
        SetWindowSubclass(button, Some(caption_mouse), 9, 0); // hover highlight, like the system caption buttons
    }
    let copy_path = child(h, "BUTTON", "路径", BS_OWNERDRAW as u32 | WS_TABSTOP, COPY_PATH);
    SetWindowSubclass(copy_path, Some(caption_mouse), 9, 0);
    let left_share = pref("pane-share").and_then(|s| s.parse::<i32>().ok()).unwrap_or(500).clamp(0, 1000);
    WORK.set(Some(Workspace {
        right, address, chrome, pairs, caption_buttons, copy_path, bars: [middle, bottom],
        favorites: Vec::new(), favorite_scroll: 0, favorite_max_scroll: 0, favorite_press: None, favorite_marker: None, favorite_target: None, favorite_edit: None,
        shortcuts: Vec::new(), group: [0; 2], visible: Default::default(), drag: None, active_right: false, search: None, frames: Default::default(), splitters, hover_splitter: ptr::null_mut(), width_dip, left_share, rail_text, rail_icon, rail_rows: Vec::new(), rail_hot: None, rail_colors, rail_glyphs, rail_ico_paths, drives: Vec::new(), visits: Vec::new(), resizing: None,
    }));
    in_pane(1, || {
        let himl = ImageList_Create(THUMB, THUMB, ILC_COLOR32, 0, 16);
        put(right, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, himl as isize);
        put(right, LVM_SETICONSPACING, 0, ((THUMB as isize + 34) << 16) | (THUMB as isize + 24));
        if single_click() { put(right, LVM_SETEXTENDEDLISTVIEWSTYLE, LVS_EX_ONECLICKACTIVATE as usize, LVS_EX_ONECLICKACTIVATE as isize); }
        ST.with_borrow_mut(|p| { p.list = right; p.tab = chrome; p.edit = address; p.himl = himl as isize; p.tabs.push(PathBuf::new()); });
        let (col, asc) = default_sort();
        set_sort(col, asc);
    });
    for (pane, edit) in type_edits.into_iter().enumerate() { in_pane(pane, || ST.with_borrow_mut(|p| p.filter_edit = edit)); }
    ui::style_list(right);
    for target in [right, middle, copy_path, bottom] { let _ = sh::register_drop(target, h as isize); }
    style_rail();
}

pub unsafe fn hydrate() {
    let shortcuts = read();
    let drives = drive_paths();
    let visits = workspace_config::visits();
    update(|workspace| {
        workspace.shortcuts = shortcuts;
        workspace.drives = drives;
        workspace.visits = visits;
    });
    refresh_bars();
}

pub unsafe fn layout(cw: i32, ch: i32) -> bool {
    let Some((right, chrome, pairs, caption_buttons, copy_path, bars, splitters, width, share, rail_icon, rail_text, search)) =
        with(|w| (w.right, w.chrome, w.pairs, w.caption_buttons, w.copy_path, w.bars, w.splitters, w.width_dip, w.left_share, w.rail_icon, w.rail_text, w.search.as_ref().map(|s| s.pane))) else { return false };
    let middle = ui::sc(width).min(cw / 3);
    let available = (cw - middle).max(0);
    let min = ui::sc(155).min(available / 2);
    let left = (available * share / 1000).clamp(min, available - min);
    let x = left + middle;
    let pad = ui::sc(8);
    let fw = (cw - 2 * pad).max(0);
    let (chips, natural_height) = favorite_geometry(bars[1], fw);
    let foot = natural_height.min((ch - ui::sc(200)).max(ui::sc(32)));
    update(|w| {
        w.favorites = chips;
        w.favorite_max_scroll = (natural_height - foot).max(0);
        w.favorite_scroll = w.favorite_scroll.min(w.favorite_max_scroll);
    });
    let status = ui::sc(ui::STATUS_H);
    let split = (ch - foot - status).max(0);
    let list_top = ui::sc(ui::CHROME_H);
    let margin = ui::sc(5);
    let top = ui::sc(ui::TITLE_H);
    let frame = |l, r| RECT { left: l, top, right: r, bottom: (split - margin).max(top) };
    let frames = match search {
        Some(0) => [frame(margin, cw - margin), RECT::default()],
        Some(_) => [RECT::default(), frame(margin, cw - margin)],
        None => [frame(margin, left), frame(x, cw - margin)],
    };
    let old_frames = update(|w| std::mem::replace(&mut w.frames, frames)).unwrap_or_default();
    let owner = GetParent(right);
    let inset = ui::sc(5);
    let l = frames[0];
    let r = frames[1];
    let (left_chrome, left_list) = in_pane(0, || ST.with_borrow(|st| (st.tab, st.list)));
    let button_width = ui::sc(44);
    let buttons_left = cw - 3 * button_width;
    let rail_top = top + inset;
    let grip = ui::sc(6);
    let hidden = match search {
        Some(0) => [chrome, right, bars[0], splitters[0], splitters[1], copy_path],
        Some(_) => [left_chrome, left_list, bars[0], splitters[0], splitters[1], copy_path],
        None => [ptr::null_mut(); 6],
    };
    let search_controls = [left_chrome, left_list, chrome, right, bars[0], splitters[0], splitters[1], copy_path];
    let mut positions = Vec::with_capacity(13);
    let mut place = |h: HWND, x, y, width: i32, height: i32| {
        if h.is_null() { return; }
        let (width, height) = (width.max(0), height.max(0));
        let mut former: RECT = std::mem::zeroed();
        GetWindowRect(h, &mut former);
        windows_sys::Win32::Graphics::Gdi::MapWindowPoints(ptr::null_mut(), owner, (&mut former as *mut RECT).cast(), 2);
        let visibility = if search_controls.contains(&h) {
            let visible = GetWindowLongW(h, GWL_STYLE) as u32 & WS_VISIBLE != 0;
            match (visible, hidden.contains(&h)) {
                (true, true) => SWP_HIDEWINDOW,
                (false, false) => SWP_SHOWWINDOW,
                _ => 0,
            }
        } else { 0 };
        if visibility != 0 || former.left != x || former.top != y || former.right - former.left != width || former.bottom - former.top != height {
            positions.push((h, x, y, width, height, visibility));
        }
    };
    place(left_chrome, l.left + inset, l.top + inset, l.right - l.left - 2 * inset, list_top);
    place(left_list, l.left + inset, l.top + inset + list_top, l.right - l.left - 2 * inset, l.bottom - l.top - 2 * inset - list_top);
    place(ui::nav_wnd(), l.left + inset, l.top + inset + list_top, 0, 0);
    place(pairs, margin, 0, buttons_left - margin - ui::sc(36), top);
    for (i, button) in caption_buttons.into_iter().enumerate() {
        place(button, buttons_left + i as i32 * button_width, 0, button_width, top);
    }
    place(chrome, r.left + inset, r.top + inset, r.right - r.left - 2 * inset, list_top);
    place(right, r.left + inset, r.top + inset + list_top, r.right - r.left - 2 * inset, r.bottom - r.top - 2 * inset - list_top);
    let path_h = ui::sc(if rail_text == 0 { rail_icon + 16 } else { rail_icon.max(16) }).min((split - rail_top).max(0));
    let path_top = split - path_h;
    place(bars[0], left + grip, rail_top, middle - 2 * grip, path_top - rail_top);
    place(copy_path, left + grip, path_top, middle - 2 * grip, path_h);
    for (grip_hwnd, px) in splitters.into_iter().zip([left, x - grip]) {
        place(grip_hwnd, px, top + ui::sc(10), grip, split - top - margin - ui::sc(20));
    }
    place(bars[1], pad, split, fw, foot);
    if !positions.is_empty() {
        #[cfg(debug_assertions)] ui::name_qa("split-layout", positions.len());
        let suspend_parent = dragging_splitter() && IsWindowVisible(owner) != 0;
        if suspend_parent { put(owner, WM_SETREDRAW, 0, 0); }
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW | SWP_DEFERERASE;
        let mut deferred = BeginDeferWindowPos(positions.len() as i32);
        for &(h, x, y, width, height, visibility) in &positions {
            if deferred.is_null() { break; }
            deferred = DeferWindowPos(deferred, h, ptr::null_mut(), x, y, width, height, flags | visibility);
        }
        use windows_sys::Win32::Graphics::Gdi::{RedrawWindow, RDW_NOCHILDREN, RDW_NOERASE};
        RedrawWindow(owner, ptr::null(), ptr::null_mut(), RDW_NOERASE | RDW_NOCHILDREN);
        if deferred.is_null() || EndDeferWindowPos(deferred) == 0 {
            for &(h, x, y, width, height, visibility) in &positions {
                SetWindowPos(h, ptr::null_mut(), x, y, width, height, flags | visibility);
            }
        }
        ui::fit_columns_for_layout(left_list, false);
        ui::fit_columns_for_layout(right, false);
        if suspend_parent { put(owner, WM_SETREDRAW, 1, 0); }
        for &(h, ..) in &positions {
            use windows_sys::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_INVALIDATE};
            RedrawWindow(h, ptr::null(), ptr::null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_NOERASE);
        }
    }
    let (old_left, old_right) = (old_frames[0], old_frames[1]);
    if old_right.right != r.right || old_right.bottom != r.bottom || old_left.top != l.top {
        InvalidateRect(owner, ptr::null(), 0);
    } else if old_left.right != l.right || old_right.left != r.left {
        let radius = ui::sc(15);
        let changed = RECT {
            left: old_left.right.min(l.right) - radius,
            right: old_right.left.max(r.left) + radius,
            top: old_left.top,
            bottom: old_left.bottom,
        };
        InvalidateRect(owner, &changed, 0);
    }
    true
}

/// The pane the user works in (0 left, 1 right): the status line counts its rows.
pub fn active_pane() -> usize { usize::from(with(|w| w.active_right).unwrap_or(false)) }

pub unsafe fn focus_pane(h: HWND, right: bool) {
    if update(|w| std::mem::replace(&mut w.active_right, right)).is_some_and(|was| was != right) {
        InvalidateRect(h, ptr::null(), 0);
        ui::status_dirty(GetAncestor(h, GA_ROOT));
        redraw_pairs();
        if let Some(splitters) = with(|w| w.splitters) {
            for splitter in splitters { InvalidateRect(splitter, ptr::null(), 0); }
        }
    }
}

pub unsafe fn paint_frames(dc: HDC) {
    if let Some((frames, active)) = with(|w| (w.frames, usize::from(w.active_right))) {
        for (i, mut r) in frames.into_iter().enumerate() {
            if r.right <= r.left || r.bottom <= r.top { continue; }
            let tint = if i == active { mix(ui::pal().line, ui::pal().accent, 0.60) } else { ui::pal().line };
            ui::fill(dc, r, tint, ui::sc(14));
            r.left += 1; r.top += 1; r.right -= 1; r.bottom -= 1;
            ui::fill(dc, r, ui::pal().bg, ui::sc(12));
        }
    }
}

thread_local! { static RAIL_FONT: std::cell::Cell<isize> = const { std::cell::Cell::new(0) }; }

const RAIL_COLORS: [(&str, u32); 7] = [
    ("默认", 0), ("蓝色", 0x00f1a170), ("绿色", 0x0087d577), ("橙色", 0x0058b9ff),
    ("红色", 0x007b78f8), ("紫色", 0x00ee98c5), ("青色", 0x00ddd66f),
];

const PATH_RAIL_KEY: &str = "copy-full-path";
const RAIL_IMPORT_ICON: usize = 4140;
const RAIL_GLYPH_FIRST: usize = 4130;
const RAIL_GLYPHS: [(&str, &str); 9] = [
    ("默认图标", ""), ("复制", "\u{E8C8}"), ("链接", "\u{E71B}"),
    ("文件夹", "\u{E8B7}"), ("星标", "\u{E734}"), ("历史", "\u{E81C}"),
    ("电脑", "\u{E7F4}"), ("文档", "\u{E8A5}"), ("书签", "\u{E8A4}"),
];

fn read_rail_choices(file: &str, limit: usize) -> std::collections::BTreeMap<String, usize> {
    pref(file).unwrap_or_default().lines().filter_map(|line| {
        let (key, value) = line.split_once('\t')?;
        let value = value.parse::<usize>().ok()?;
        (value > 0 && value < limit).then(|| (key.to_owned(), value))
    }).collect()
}

fn rail_color(key: &str) -> Option<u32> {
    with(|w| w.rail_colors.get(key).copied()).flatten()
        .and_then(|i| RAIL_COLORS.get(i)).map(|(_, color)| *color)
}

fn rail_glyph(key: &str) -> Option<&'static str> {
    with(|w| w.rail_glyphs.get(key).or_else(|| w.rail_glyphs.get("default")).copied()).flatten()
        .and_then(|i| RAIL_GLYPHS.get(i)).map(|(_, glyph)| *glyph)
}

thread_local! {
    static RAIL_ICO_CACHE: RefCell<std::collections::BTreeMap<(String, i32), HICON>> = RefCell::new(Default::default());
}

unsafe fn rail_ico(key: &str, size: i32) -> HICON {
    let Some(path) = with(|w| w.rail_ico_paths.get(key).or_else(|| if w.rail_glyphs.contains_key(key) { None } else { w.rail_ico_paths.get("default") }).cloned()).flatten() else {
        return ptr::null_mut();
    };
    RAIL_ICO_CACHE.with_borrow_mut(|cache| {
        *cache.entry((path, size)).or_insert_with_key(|(path, size)| {
            LoadImageW(ptr::null_mut(), w(path).as_ptr(), IMAGE_ICON, *size, *size, LR_LOADFROMFILE) as HICON
        })
    })
}

unsafe fn set_rail_ico(h: HWND, key: &str, path: Option<String>) {
    let Some(mut next) = with(|w| w.rail_ico_paths.clone()) else { return };
    if let Some(path) = path { next.insert(key.to_owned(), path); }
    else if next.remove(key).is_none() { return; }
    let content = next.iter().map(|(key, path)| format!("{key}\t{path}\n")).collect::<String>();
    if save_pref(h, "rail-custom-icons.txt", &content) {
        RAIL_ICO_CACHE.with_borrow_mut(|cache| {
            for icon in std::mem::take(cache).into_values().filter(|icon| !icon.is_null()) { DestroyIcon(icon); }
        });
        if let Some(controls) = update(|w| { w.rail_ico_paths = next; [w.bars[0], w.copy_path] }) {
            for control in controls { InvalidateRect(control, ptr::null(), 0); }
        }
    }
}

unsafe fn pick_rail_ico(h: HWND, key: &str) {
    use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OPENFILENAMEW, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OFN_NOCHANGEDIR};
    let mut file = vec![0u16; 32768];
    let filter = w("Windows 图标 (*.ico)\0*.ico\0");
    let mut dialog: OPENFILENAMEW = std::mem::zeroed();
    dialog.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    dialog.hwndOwner = h;
    dialog.lpstrFilter = filter.as_ptr();
    dialog.lpstrFile = file.as_mut_ptr();
    dialog.nMaxFile = file.len() as u32;
    dialog.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    if GetOpenFileNameW(&mut dialog) == 0 { return; }
    let icon = LoadImageW(ptr::null_mut(), file.as_ptr(), IMAGE_ICON, 32, 32, LR_LOADFROMFILE) as HICON;
    if icon.is_null() { warn(h, "无法读取这个 ICO 图标。"); return; }
    DestroyIcon(icon);
    let n = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    set_rail_ico(h, key, Some(String::from_utf16_lossy(&file[..n])));
}

unsafe fn rail_style_menu(menu: HMENU, key: &str, colors: bool) {
    let icon_menu = CreatePopupMenu();
    let icon = with(|w| w.rail_glyphs.get(key).copied().unwrap_or(0)).unwrap_or(0);
    for (i, (title, glyph)) in RAIL_GLYPHS.iter().enumerate() {
        crate::menu::item(icon_menu, RAIL_GLYPH_FIRST + i, glyph, title, i == icon);
    }
    crate::menu::sep(icon_menu);
    crate::menu::item(icon_menu, RAIL_IMPORT_ICON, "\u{E8B7}", "选择 ICO 文件…", false);
    crate::menu::submenu(menu, "\u{E790}", if colors { "更换图标" } else { "更换默认图标" }, icon_menu);
    if colors {
        let color_menu = CreatePopupMenu();
        let color = with(|w| w.rail_colors.get(key).copied().unwrap_or(0)).unwrap_or(0);
        for (i, (title, _)) in RAIL_COLORS.iter().enumerate() {
            crate::menu::item(color_menu, 4170 + i, "", title, i == color);
        }
        crate::menu::submenu(menu, "\u{E790}", "更换颜色", color_menu);
    }
}

unsafe fn apply_rail_style(h: HWND, key: &str, action: usize) {
    if action == RAIL_IMPORT_ICON { pick_rail_ico(h, key); return; }
    let glyph = (RAIL_GLYPH_FIRST..RAIL_GLYPH_FIRST + RAIL_GLYPHS.len()).contains(&action);
    let value = if glyph { action - RAIL_GLYPH_FIRST } else if (4170..=4176).contains(&action) {
        action - 4170
    } else { return };
    if glyph { set_rail_ico(h, key, None); }
    let Some(mut next) = with(|w| if glyph { w.rail_glyphs.clone() } else { w.rail_colors.clone() }) else { return };
    if value == 0 { next.remove(key); } else { next.insert(key.to_owned(), value); }
    let content = next.iter().map(|(key, value)| format!("{key}\t{value}\n")).collect::<String>();
    if save_pref(h, if glyph { "rail-glyphs.txt" } else { "rail-colors.txt" }, &content) {
        if let Some(controls) = update(|w| {
            if glyph { w.rail_glyphs = next; } else { w.rail_colors = next; }
            [w.bars[0], w.copy_path]
        }) {
            for control in controls { InvalidateRect(control, ptr::null(), 0); }
        }
    }
}

fn rail_row_key(row: &RailRow) -> Option<String> {
    match row {
        RailRow::Shortcut(id) => Some(format!("shortcut:{id}")),
        RailRow::Place(s) => Some(format!("path:{}", s.path.as_ref()?.to_string_lossy().to_lowercase())),
        RailRow::History(_) => Some("history".into()),
        RailRow::Parent => Some("parent".into()),
    }
}

fn rail_color_key(row: usize) -> Option<String> {
    with(|w| w.rail_rows.get(row).and_then(rail_row_key)).flatten()
}

fn rail_order_key(group: u64) -> String { format!("rail-order:{group}") }

fn reorder_rail_keys(keys: &mut Vec<String>, from: usize, target: Option<usize>, after: bool) -> bool {
    if from >= keys.len() || target == Some(from) { return false; }
    let insert = target.map_or(keys.len(), |i| i + usize::from(after));
    let insert = insert - usize::from(from < insert);
    if insert == from { return false; }
    let key = keys.remove(from);
    keys.insert(insert.min(keys.len()), key);
    true
}

pub unsafe fn style_rail() {
    let Some((rail, mode, icon)) = with(|w| (w.bars[0], w.rail_text, w.rail_icon)) else { return };
    use windows_sys::Win32::Graphics::Gdi::{GetTextMetricsW, TEXTMETRICW};
    let dc = GetDC(rail);
    let font = ui::font(11, 400, ui::ui_face());
    let old_font = SelectObject(dc, font as _);
    let mut metrics: TEXTMETRICW = std::mem::zeroed();
    let line = if GetTextMetricsW(dc, &mut metrics) != 0 { metrics.tmHeight } else { ui::sc(14) };
    SelectObject(dc, old_font);
    DeleteObject(font as _);
    ReleaseDC(rail, dc);
    let icon = ui::sc(icon);
    // A smaller list font avoids the minimum row height imposed by the normal file list.
    let rail_font = RAIL_FONT.with(|f| {
        if f.get() == 0 { f.set(ui::font(11, 400, ui::ui_face())); }
        f.get()
    });
    put(rail, WM_SETFONT, rail_font as usize, 0);
    put(rail, LVM_SETBKCOLOR, 0, ui::pal().bg as isize);
    put(rail, LVM_SETTEXTBKCOLOR, 0, ui::pal().bg as isize);
    let height = if mode == 0 { icon + (line - metrics.tmExternalLeading).max(1) } else { icon.max(line) };
    let image = ImageList_Create(1, height, ILC_COLOR32, 1, 1);
    let old = put(rail, LVM_SETIMAGELIST, LVSIL_STATE as usize, image as isize);
    // Refresh the report view's cached minimum height when reducing icon size.
    put(rail, LVM_SETVIEW, LV_VIEW_LIST as usize, 0);
    put(rail, LVM_SETVIEW, LV_VIEW_DETAILS as usize, 0);
    if old != 0 { ImageList_Destroy(old as _); }
    InvalidateRect(rail, ptr::null(), 1);
    relayout(GetParent(rail));
    if let Some(button) = with(|w| w.copy_path) { InvalidateRect(button, ptr::null(), 0); }
}

unsafe fn chip(dc: HDC, mut rect: RECT, entry: Option<&Shortcut>, mode: usize, icon_px: i32, selected: bool, wrap: bool, rail: bool, color: Option<u32>, symbol: Option<&str>, rail_list: HWND, editing: bool, custom: HICON) {
    let name = entry.map_or("上一级", |s| s.label.as_str());
    let folder = entry.is_some_and(|s| s.folder_icon);
    let tone = color.unwrap_or(ui::pal().accent);
    let base = if rail {
        if selected { mix(ui::pal().bg, tone, 0.13) } else { ui::pal().bg }
    } else if selected { mix(ui::pal().active, tone, 0.16) } else { ui::pal().hover };
    ui::fill(dc, rect, base, if rail { 0 } else { ui::sc(7) });
    SetBkMode(dc, TRANSPARENT as i32);
    let available = (rect.right - rect.left).max(0);
    let icon_only = rail && available < ui::sc(19);
    let mode = if icon_only { 0 } else { mode };
    let iw = ui::sc(icon_px).min(available);
    let ix = match mode {
        0 => (rect.left + rect.right - iw) / 2,
        1 => rect.right - iw - if rail { 0 } else { ui::sc(5) },
        _ => rect.left + if rail { 0 } else { ui::sc(7) },
    };
    let iy = if mode == 0 && !icon_only { rect.top + iw / 2 } else { (rect.top + rect.bottom) / 2 };
    let icon = RECT { left: ix, right: ix + iw, top: iy - iw / 2, bottom: iy + iw / 2 };
    if !custom.is_null() {
        DrawIconEx(dc, icon.left, icon.top, custom, iw, iw, 0, ptr::null_mut(), DI_NORMAL);
    } else if let Some(symbol) = symbol {
        if symbol.chars().next().is_some_and(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)) {
            let face = winrust_common::style::icon_face();
            let font = ui::font(icon_px.min((iw * 96 / ui::sc(96).max(1)).max(8)), 400, face);
            let old = SelectObject(dc, font as _);
            ui::text(dc, symbol, icon, color.unwrap_or(ui::pal().dim), DT_CENTER);
            SelectObject(dc, old);
            DeleteObject(font as _);
        } else {
            ui::text(dc, symbol, icon, color.unwrap_or(ui::pal().dim), DT_CENTER);
        }
    } else if entry.is_some_and(|s| s.path.as_ref().is_some_and(|p| is_pc(p) || p.has_root() && p.parent().is_none())) {
        let computer = entry.and_then(|s| s.path.as_ref()).is_some_and(|p| is_pc(p));
        let fill = color.unwrap_or_else(|| mix(ui::pal().dim, ui::pal().text, 0.25));
        let body = if computer { RECT { bottom: icon.bottom - iw / 5, ..icon } }
            else { RECT { top: iy - iw / 3, bottom: iy + iw / 3, ..icon } };
        ui::fill(dc, body, fill, ui::sc(3));
        if computer {
            ui::fill(dc, RECT { left: ix + iw / 4, right: ix + iw * 3 / 4, top: icon.bottom - iw / 7, bottom: icon.bottom }, fill, 1);
        } else {
            ui::fill(dc, RECT { left: ix + iw * 3 / 4, right: ix + iw * 7 / 8, top: iy, bottom: iy + ui::sc(2) }, ui::pal().accent, 1);
        }
    } else if !rail && entry.is_some_and(|s| s.path.is_none()) {
        for offset in [-4, 0, 4] {
            let top = iy + ui::sc(offset);
            ui::fill(dc, RECT { left: ix, top, right: ix + iw, bottom: top + ui::sc(2) }, tone, ui::sc(2));
        }
    } else if folder {
        let gold = color.unwrap_or_else(|| winrust_common::style::rgb(251, 192, 74));
        ui::fill(dc, RECT { left: icon.left, top: iy - iw * 3 / 8, right: icon.left + iw * 2 / 5, bottom: iy + 1 }, gold, ui::sc(2));
        ui::fill(dc, RECT { left: icon.left, top: iy - iw / 4, right: icon.right, bottom: iy + iw * 3 / 8 }, gold, ui::sc(3));
    } else {
        ui::text(dc, if entry.is_none() { "↑" } else { "▤" }, icon, ui::pal().dim, DT_CENTER);
    }
    if icon_only || editing { return; }
    if !rail { rect.left += ui::sc(3); rect.right -= ui::sc(5); }
    if mode == 0 { rect.top = icon.bottom; }
    else if mode == 1 { rect.right = icon.left - if rail { 0 } else { ui::sc(4) }; }
    else { rect.left = icon.right + if rail { 0 } else { ui::sc(6) }; }
    if rail && !rail_list.is_null() {
        ui::inline_name(rail_list, dc, name, rect, color.unwrap_or(ui::pal().text),
            if mode == 0 { DT_CENTER } else { DT_LEFT }, selected, 0, 0, base);
    } else if mode == 0 {
        ui::text(dc, name, rect, color.unwrap_or(ui::pal().text), DT_CENTER);
    } else if wrap {
        rect.top += ui::sc(5);
        SetTextColor(dc, ui::pal().text);
        DrawTextW(dc, w(name).as_ptr(), -1, &mut rect, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);
    } else {
        ui::text(dc, name, rect, color.unwrap_or(ui::pal().text), DT_LEFT);
    }
}

unsafe fn draw_shortcut(data: &NMLVCUSTOMDRAW) -> LRESULT {
    let row = data.nmcd.dwItemSpec;
    let model = with(|w| w.rail_rows.get(row).cloned()).flatten();
    let history = matches!(model, Some(RailRow::History(_)));
    let entry = match &model {
        Some(RailRow::Place(p)) => Some(p.clone()),
        Some(RailRow::History(name)) => Some(Shortcut {
            id: 0, parent: 0, shelf: 0, label: name.clone(), path: None, folder_icon: false,
        }),
        _ => shortcut(0, row),
    };
    let rect = data.nmcd.rc;
    let (mode, icon, hot) = with(|w| (w.rail_text, w.rail_icon, w.rail_hot == Some(row))).unwrap_or((0, 16, false));
    let key = rail_color_key(row);
    let color = key.as_deref().and_then(rail_color);
    let symbol = rail_glyph(key.as_deref().unwrap_or("default")).or_else(|| history.then_some("◷"));
    let font = ui::font(11, 400, ui::ui_face());
    let old = SelectObject(data.nmcd.hdc, font as _);
    chip(data.nmcd.hdc, rect, entry.as_ref(), mode, icon, hot, false, true, color, symbol, data.nmcd.hdr.hwndFrom, false, rail_ico(key.as_deref().unwrap_or("default"), ui::sc(icon)));
    SelectObject(data.nmcd.hdc, old);
    DeleteObject(font as _);
    CDRF_SKIPDEFAULT as LRESULT
}

unsafe fn favorite_geometry(hwnd: HWND, width: i32) -> (Vec<RECT>, i32) {
    let names = with(|w| w.visible[1].iter().map(|&id| w.shortcuts.iter().find(|s| s.id == id)
        .map_or_else(|| "上一级".to_string(), |s| s.label.clone())).collect::<Vec<_>>()).unwrap_or_default();
    let dc = GetDC(hwnd);
    let font = ui::font(12, 400, ui::ui_face());
    let old = SelectObject(dc, font as _);
    let gap = ui::sc(5);
    let base = ui::sc(28);
    let pad = ui::sc(37);
    let items = names.into_iter().map(|name| {
        let mut size: RECT = std::mem::zeroed();
        let title = w(&name);
        DrawTextW(dc, title.as_ptr(), -1, &mut size, DT_CALCRECT | DT_NOPREFIX);
        let natural = size.right + pad;
        let item_w = natural.min(width.max(1)).max(1);
        let height = if natural > width {
            let mut rect = RECT { left: 0, top: 0, right: (item_w - pad).max(1), bottom: 0 };
            DrawTextW(dc, title.as_ptr(), -1, &mut rect, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
            (rect.bottom + ui::sc(11)).max(base)
        } else { base };
        (item_w, height)
    });
    let geometry = layout_favorites(width, gap, base, items);
    SelectObject(dc, old);
    DeleteObject(font as _);
    ReleaseDC(hwnd, dc);
    geometry
}

fn layout_favorites(width: i32, gap: i32, base: i32, items: impl IntoIterator<Item = (i32, i32)>) -> (Vec<RECT>, i32) {
    let (mut x, mut y, mut line) = (0, gap, base);
    let rects = items.into_iter().map(|(item_w, height)| {
        if x > 0 && x + item_w > width {
            x = 0;
            y += line + gap;
            line = base;
        }
        let rect = RECT { left: x, top: y, right: x + item_w, bottom: y + height };
        line = line.max(height);
        x += item_w + gap;
        rect
    }).collect();
    (rects, y + line + gap)
}

fn favorite_hit(x: i32, y: i32) -> Option<usize> {
    with(|w| {
        let y = y + w.favorite_scroll;
        w.favorites.iter().position(|r| r.left <= x && x < r.right && r.top <= y && y < r.bottom)
    }).flatten()
}

fn favorite_insert(rects: &[RECT], x: i32, y: i32) -> (Option<usize>, bool) {
    if rects.is_empty() || rects.iter().all(|r| y >= r.bottom) { return (None, true); }
    let top = rects.iter().rfind(|r| r.top <= y).unwrap_or(&rects[0]).top;
    let mut last = None;
    for (i, r) in rects.iter().enumerate().filter(|(_, r)| r.top == top) {
        if x < (r.left + r.right) / 2 { return (Some(i), false); }
        last = Some(i);
    }
    (last, true)
}

/// The chip under client point (x, y) that favourite `id` would drop onto: a group (`id` goes into it) or
/// another folder (both go into a new group). Only the middle half of a chip counts, its edges still reorder.
fn favorite_into(x: i32, y: i32, id: u64) -> Option<(usize, u64)> {
    let row = favorite_hit(x, y)?;
    let r = with(|w| w.favorites.get(row).copied()).flatten()?;
    let quarter = (r.right - r.left) / 4;
    if x < r.left + quarter || x >= r.right - quarter { return None; }
    let target = shortcut(1, row).filter(|s| s.id != id)?;
    if target.path.is_some() { return Some((row, target.id)); }
    if favorite_within(target.id, id) { return None; }
    let current = with(|w| w.shortcuts.iter().find(|s| s.id == id).map_or(0, |s| s.parent)).unwrap_or(0);
    (current != target.id).then_some((row, target.id))
}

unsafe fn favorite_marker(h: HWND, point: Option<POINT>, id: u64) {
    let into = point.and_then(|pt| favorite_into(pt.x, pt.y, id)).map(|(row, _)| row);
    if let Some(old) = update(|w| std::mem::replace(&mut w.favorite_target, into)) {
        if old != into { for row in old.into_iter().chain(into) { invalidate_favorite(h, row); } }
    }
    let marker = point.filter(|_| into.is_none()).and_then(|pt| with(|w| {
        let mut client = RECT::default();
        GetClientRect(h, &mut client);
        if windows_sys::Win32::Graphics::Gdi::PtInRect(&client, pt) == 0 { return None; }
        let (row, after) = favorite_insert(&w.favorites, pt.x, pt.y + w.favorite_scroll);
        let (r, after) = match row {
            Some(0) if w.group[1] != 0 => (w.favorites.first().copied(), true),
            Some(i) => (w.favorites.get(i).copied(), after),
            None => (w.favorites.last().copied(), true),
        };
        let Some(r) = r else { return Some((1, ui::sc(5), client.bottom - ui::sc(5))); };
        let half_gap = ui::sc(5) / 2;
        let x = if after { r.right + half_gap } else { r.left - half_gap };
        Some((x.clamp(1, (client.right - 2).max(1)), r.top - w.favorite_scroll, r.bottom - w.favorite_scroll))
    }).flatten());
    let Some(previous) = update(|w| std::mem::replace(&mut w.favorite_marker, marker)) else { return };
    if marker == previous { return; }
    let edge = ui::sc(2).max(2);
    for (x, top, bottom) in previous.into_iter().chain(marker) {
        InvalidateRect(h, &RECT { left: x - edge, right: x + edge + 1, top, bottom }, 0);
    }
}

unsafe fn invalidate_favorite(h: HWND, row: usize) {
    if let Some(Some(rect)) = with(|w| w.favorites.get(row).copied().map(|mut r| {
        r.top -= w.favorite_scroll;
        r.bottom -= w.favorite_scroll;
        r
    })) {
        InvalidateRect(h, &rect, 0);
    }
}

unsafe extern "system" fn favorites_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let owner = GetParent(h);
    let x = lp as i16 as i32;
    let y = (lp >> 16) as i16 as i32;
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            use windows_sys::Win32::Graphics::Gdi::{BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, SRCCOPY};
            let screen = BeginPaint(h, &mut ps);
            #[cfg(debug_assertions)] ui::name_qa("favorite-paint", 0);
            let mut cr: RECT = std::mem::zeroed();
            GetClientRect(h, &mut cr);
            let buffer = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, cr.right.max(1), cr.bottom.max(1));
            let buffered = !buffer.is_null() && !bitmap.is_null();
            let previous = if buffered { SelectObject(buffer, bitmap) } else { ptr::null_mut() };
            let dc = if buffered { buffer } else { screen };
            ui::fill(dc, ps.rcPaint, ui::pal().bg, 0);
            let font = ui::font(12, 400, ui::ui_face());
            let old = SelectObject(dc, font as _);
            if let Some((rects, scroll, pressed)) = with(|w| (w.favorites.clone(), w.favorite_scroll, w.favorite_press)) {
                for (i, mut r) in rects.into_iter().enumerate() {
                    r.top -= scroll;
                    r.bottom -= scroll;
                    if r.bottom <= ps.rcPaint.top || r.top >= ps.rcPaint.bottom || r.right <= ps.rcPaint.left || r.left >= ps.rcPaint.right { continue; }
                    let entry = shortcut(1, i);
                    let editing = entry.as_ref().is_some_and(|s| with(|w| matches!(
                        w.favorite_edit.as_ref(), Some((_, RenameTarget::Shortcut(id))) if *id == s.id
                    )).unwrap_or(false));
                    if editing || with(|w| w.favorite_target == Some(i)) == Some(true) {
                        ui::fill(dc, r, ui::pal().accent, ui::sc(7));
                        r = RECT { left: r.left + 1, top: r.top + 1, right: r.right - 1, bottom: r.bottom - 1 };
                    }
                    chip(dc, r, entry.as_ref(), 2, 16, pressed.is_some_and(|(row, _)| row == i), r.bottom-r.top > ui::sc(28), false, None, None, ptr::null_mut(), editing, ptr::null_mut());
                }
            }
            if let Some(Some((x, top, bottom))) = with(|w| w.favorite_marker) {
                let edge = ui::sc(1).max(1);
                ui::fill(dc, RECT { left: x - edge, right: x + edge, top, bottom }, ui::pal().accent, edge);
            }
            SelectObject(dc, old);
            DeleteObject(font as _);
            if buffered {
                let r = ps.rcPaint;
                BitBlt(screen, r.left, r.top, r.right - r.left, r.bottom - r.top, buffer, r.left, r.top, SRCCOPY);
                SelectObject(buffer, previous);
            }
            if !bitmap.is_null() { DeleteObject(bitmap); }
            if !buffer.is_null() { DeleteDC(buffer); }
            EndPaint(h, &ps);
            0
        }
        WM_ERASEBKGND => 1,
        WM_LBUTTONDOWN => {
            end_inline_favorite_rename(owner, h);
            if let Some(row) = favorite_hit(x, y) {
                SetFocus(h);
                SetCapture(h);
                update(|w| w.favorite_press = Some((row, POINT { x, y })));
                invalidate_favorite(h, row);
            }
            0
        }
        WM_MOUSEMOVE => {
            if GetCapture() == h && with(|w| w.favorite_press.is_some_and(|(_, start)| {
                (x - start.x).abs() + (y - start.y).abs() > ui::sc(5)
            })) == Some(true) {
                let id = with(|w| w.favorite_press.map(|(row, _)| row)).flatten().and_then(|row| shortcut(1, row)).map_or(0, |s| s.id);
                favorite_marker(h, Some(POINT { x, y }), id);
            } else {
                favorite_marker(h, None, 0);
            }
            0
        }
        WM_LBUTTONUP => {
            favorite_marker(h, None, 0);
            if let Some(Some((row, start))) = update(|w| w.favorite_press.take()) {
                ReleaseCapture();
                if (x-start.x).abs() + (y-start.y).abs() <= ui::sc(5) {
                    if favorite_hit(x,y) == Some(row) { open_shortcut(owner, 1, row, active_pane() == 1); }
                } else {
                    let mut pt = POINT { x, y };
                    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
                    ClientToScreen(h, &mut pt);
                    reorder_at(owner, 1, row, pt);
                }
                invalidate_favorite(h, row);
            }
            0
        }
        WM_CAPTURECHANGED => {
            favorite_marker(h, None, 0);
            if let Some(Some((row, _))) = update(|w| w.favorite_press.take()) {
                invalidate_favorite(h, row);
            }
            0
        }
        WM_RBUTTONUP => {
            end_inline_favorite_rename(owner, h);
            let mut pt = POINT { x, y };
            use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
            ClientToScreen(h, &mut pt);
            menu_at(owner, 1, favorite_hit(x,y), pt);
            0
        }
        WM_MOUSEWHEEL => {
            end_inline_favorite_rename(owner, h);
            let dy = (wp >> 16) as i16 as i32;
            if update(|w| {
                let next = (w.favorite_scroll - dy.signum() * ui::sc(33)).clamp(0, w.favorite_max_scroll);
                std::mem::replace(&mut w.favorite_scroll, next) != next
            }) == Some(true) { InvalidateRect(h, ptr::null(), 0); }
            0
        }
        WM_CTLCOLOREDIT => {
            SetTextColor(wp as _, ui::pal().text);
            SetBkColor(wp as _, ui::pal().bg);
            SetDCBrushColor(wp as _, ui::pal().bg);
            GetStockObject(DC_BRUSH) as LRESULT
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

fn rename_target(shelf: usize, row: usize) -> Option<(RenameTarget, String)> {
    if let Some(s) = shortcut(shelf, row) { return Some((RenameTarget::Shortcut(s.id), s.label)); }
    if shelf != 0 { return None; }
    let name = with(|w| match w.rail_rows.get(row)? {
        RailRow::Place(s) => Some(s.label.clone()),
        RailRow::History(name) => Some(name.clone()),
        _ => None,
    }).flatten()?;
    Some((RenameTarget::Rail(format!("rail-label:{}", rail_color_key(row)?)), name))
}

unsafe fn end_inline_favorite_rename(owner: HWND, bar: HWND) {
    if with(|w| w.favorite_edit.as_ref().is_some_and(|(edit, _)| GetParent(*edit) == bar)).unwrap_or(false) {
        end_favorite_rename(owner, false);
    }
}

unsafe fn start_shortcut_rename(owner: HWND, shelf: usize, row: usize) {
    let Some((target, name)) = rename_target(shelf, row) else { return };
    let Some((bar, favorite, scroll)) = with(|w| (w.bars[shelf], w.favorites.get(row).copied(), w.favorite_scroll)) else { return };
    let rect = if shelf == 1 {
        let Some(mut rect) = favorite else { return };
        rect.top -= scroll;
        rect.bottom -= scroll;
        rect
    } else {
        let mut rect = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
        if put(bar, LVM_GETITEMRECT, row, &mut rect as *mut _ as isize) == 0 { return; }
        rect
    };
    end_favorite_rename(owner, false);
    if shelf == 1 {
        let edit = child(bar, "EDIT", &name, WS_TABSTOP | ES_AUTOHSCROLL as u32, 0);
        if edit.is_null() { return; }
        let font = ui::font(12, 400, ui::ui_face());
        put(edit, WM_SETFONT, font as usize, 0);
        put(edit, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
        let height = ui::sc(17);
        let inset = ui::sc(30);
        SetWindowPos(edit, HWND_TOP, rect.left + inset, (rect.top + rect.bottom - height) / 2,
            (rect.right - rect.left - inset - ui::sc(4)).max(1), height, SWP_NOACTIVATE);
        update(|w| w.favorite_edit = Some((edit, target)));
        InvalidateRect(bar, &rect, 0);
        SetFocus(edit);
        put(edit, EM_SETSEL, 0, -1);
        return;
    }
    let mut anchor = POINT { x: rect.left, y: rect.top };
    windows_sys::Win32::Graphics::Gdi::ClientToScreen(bar, &mut anchor);
    windows_sys::Win32::Graphics::Gdi::ScreenToClient(owner, &mut anchor);
    let edit = child(owner, "EDIT", &name, WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32, 0);
    let width = (rect.right - rect.left).max(ui::sc(210));
    SetWindowPos(edit, HWND_TOP, anchor.x, anchor.y, width, ui::sc(28), 0);
    update(|w| w.favorite_edit = Some((edit, target)));
    SetFocus(edit);
    put(edit, EM_SETSEL, 0, -1);
}
unsafe fn end_favorite_rename(owner: HWND, commit: bool) {
    let Some(Some((edit, target))) = update(|w| w.favorite_edit.take()) else { return };
    if commit {
        let mut buf = vec![0; GetWindowTextLengthW(edit) as usize + 1];
        let n = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        let name = field(&String::from_utf16_lossy(&buf[..n.max(0) as usize])).trim().to_owned();
        if !name.is_empty() {
            match target {
                RenameTarget::Shortcut(id) => {
                    update(|w| if let Some(s) = w.shortcuts.iter_mut().find(|s| s.id == id) { s.label = name; });
                    save(owner);
                }
                RenameTarget::Rail(key) => { save_pref(owner, &key, &name); }
            }
        }
    }
    let parent = GetParent(edit);
    let font = if parent != owner { put(edit, WM_GETFONT, 0, 0) } else { 0 };
    DestroyWindow(edit);
    if font != 0 { DeleteObject(font as _); }
    if class_is(parent, MENU_RENAME_CLASS) { DestroyWindow(parent); }
    refresh_bars();
}

pub fn right_dir() -> Option<PathBuf> { with(|_| in_pane(1, cur_dir)) }

unsafe fn item(list: HWND, row: usize, name: &str, image: Option<i32>) {
    let mut name = w(name);
    let mut it: LVITEMW = std::mem::zeroed();
    it.mask = LVIF_TEXT | image.map_or(0, |_| LVIF_IMAGE);
    it.iItem = row as i32;
    it.iImage = image.unwrap_or(0);
    it.pszText = name.as_mut_ptr();
    put(list, LVM_INSERTITEMW, 0, &it as *const _ as isize);
}

pub fn search_pane() -> Option<usize> {
    with(|w| w.search.as_ref().map(|s| s.pane)).flatten()
}

pub unsafe fn begin_search(h: HWND, pane: usize) {
    if let Some(other) = search_pane() {
        if other == pane { return; }
        cancel_search(h);
    }
    close_type_filter(pane);
    if update(|w| w.search = Some(SearchSession { pane, rows: None })).is_none() { return; }
    in_pane(pane, || {
        ui::set_search(Some(String::new()));
        let (list, thumbs) = ST.with_borrow(|p| (p.list, p.thumbs));
        if thumbs {
            ui::row_height(list, true);
            put(list, LVM_SETVIEW, LV_VIEW_DETAILS as usize, 0);
        }
        ui::fit_columns(list);
    });
    focus_pane(h, pane == 1);
    relayout(h);
    let chrome = in_pane(pane, || ST.with_borrow(|p| p.tab));
    ui::place_edit(chrome);
    InvalidateRect(chrome, ptr::null(), 0);
}

pub fn replace_search_rows(pane: usize, rows: Vec<Row>) -> HWND {
    let (original, list) = ST.with_borrow_mut(|st| (std::mem::replace(&mut st.rows, rows), st.list));
    update(|w| {
        if let Some(s) = &mut w.search && s.pane == pane && s.rows.is_none() {
            s.rows = Some(original);
        }
    });
    list
}

unsafe fn end_search(h: HWND, pane: usize) -> Option<SearchSession> {
    let old = update(|w| {
        if !w.search.as_ref().is_some_and(|s| s.pane == pane) { return None; }
        w.left_share = 500;
        w.search.take()
    }).flatten()?;
    full_search::cancel(pane);
    in_pane(pane, || {
        ui::set_search(None);
        let (list, thumbs) = ST.with_borrow(|p| (p.list, p.thumbs));
        if thumbs {
            ui::row_height(list, false);
            put(list, LVM_SETVIEW, LV_VIEW_ICON as usize, 0);
        }
        ui::fit_columns(list);
    });
    relayout(h);
    let chrome = in_pane(pane, || ST.with_borrow(|p| p.tab));
    ui::place_edit(chrome);
    InvalidateRect(chrome, ptr::null(), 0);
    Some(old)
}

pub unsafe fn leave_search_for_navigation(h: HWND, pane: usize) {
    end_search(h, pane);
}

pub unsafe fn cancel_search(h: HWND) -> bool {
    let Some(pane) = search_pane() else { return false };
    let Some(session) = end_search(h, pane) else { return false };
    in_pane(pane, || {
        let dir = cur_dir();
        if let Some(rows) = session.rows {
            apply_rows(h, dir, rows);
        }
        let edit = ST.with_borrow(|p| p.edit);
        SetWindowTextW(edit, w(&cur_dir().to_string_lossy()).as_ptr());
        SetWindowTextW(h, w(&cur_dir().to_string_lossy()).as_ptr());
        let list = ST.with_borrow(|p| p.list);
        SetFocus(list);
    });
    true
}

pub fn type_edit(chrome: HWND) -> Option<HWND> {
    let pane = usize::from(is_chrome(chrome));
    in_pane(pane, || ST.with(|p| p.try_borrow().ok().and_then(|p| p.filter_rows.as_ref().map(|_| p.filter_edit))))
}

pub fn discard_type_filter(pane: usize) {
    let Some(edit) = in_pane(pane, || ST.with_borrow_mut(|p| p.filter_rows.take().map(|_| p.filter_edit))) else { return };
    unsafe {
        ShowWindow(edit, SW_HIDE);
        let chrome = GetParent(edit);
        ui::place_edit(chrome);
        InvalidateRect(chrome, ptr::null(), 0);
    }
}

pub unsafe fn start_type(h: HWND, pane: usize, c: WPARAM) -> bool {
    let dir = in_pane(pane, cur_dir);
    if is_pc(&dir) || dir.as_os_str().is_empty() { return false; }
    let (edit, open) = in_pane(pane, || ST.with_borrow(|p| (p.filter_edit, p.filter_rows.is_some())));
    if edit.is_null() { return false; }
    focus_pane(h, pane == 1); // typing into a pane makes it the one the status line counts
    if !open {
        let base = in_pane(pane, || ST.with_borrow(|st| st.rows.clone()));
        SetWindowTextW(edit, w("").as_ptr());
        in_pane(pane, || ST.with_borrow_mut(|p| p.filter_rows = Some(base)));
    }
    let chrome = GetParent(edit);
    ui::place_edit(chrome);
    ShowWindow(edit, SW_SHOW);
    SetFocus(edit);
    SendMessageW(edit, EM_SETSEL, usize::MAX, -1);
    if c != 0 { SendMessageW(edit, WM_CHAR, c, 0); }
    InvalidateRect(chrome, ptr::null(), 0);
    InvalidateRect(h, ptr::null(), 0);
    true
}

fn filter_terms(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

fn matches_terms(name: &str, terms: &[String]) -> bool {
    let name = name.to_lowercase();
    terms.iter().all(|term| name.contains(term))
}

unsafe fn apply_typed_filter(pane: usize, query: &str) {
    let Some(mut rows) = in_pane(pane, || ST.with_borrow(|p| p.filter_rows.clone())) else { return };
    let terms = filter_terms(query);
    if !terms.is_empty() { rows.retain(|r| !r.hdr && matches_terms(&r.name, &terms)); }
    in_pane(pane, || {
        folder_sizes::populate(&cur_dir(), &mut rows);
        let n = rows.len();
        let list = ST.with_borrow_mut(|p| { p.rows = rows; p.list });
        let clear = LVITEMW { stateMask: LVIS_SELECTED | LVIS_FOCUSED, ..std::mem::zeroed() };
        put(list, LVM_SETITEMSTATE, usize::MAX, &clear as *const _ as isize);
        put(list, LVM_SETITEMCOUNT, n, 0);
        InvalidateRect(list, ptr::null(), 1);
        ui::status_dirty(GetAncestor(list, GA_ROOT)); // the count follows the filter
    });
}

fn filter_pane(edit: HWND) -> Option<usize> {
    if edit.is_null() { return None; }
    PANES.with(|panes| panes.iter().position(|p| p.try_borrow().is_ok_and(|p| p.filter_edit == edit)))
}

pub unsafe fn filter_command(input: HWND, code: u16) -> bool {
    let Some(pane) = filter_pane(input) else { return false };
    if code == EN_CHANGE as u16 && in_pane(pane, || ST.with_borrow(|p| p.filter_rows.is_some())) {
        let mut text = vec![0; GetWindowTextLengthW(input) as usize + 1];
        let n = GetWindowTextW(input, text.as_mut_ptr(), text.len() as i32);
        apply_typed_filter(pane, &String::from_utf16_lossy(&text[..n.max(0) as usize]));
    }
    true
}

pub unsafe fn close_type_filter(pane: usize) -> bool {
    if !in_pane(pane, || ST.with_borrow(|p| p.filter_rows.is_some())) { return false; }
    apply_typed_filter(pane, "");
    discard_type_filter(pane);
    let list = in_pane(pane, || ST.with_borrow(|p| p.list));
    SetFocus(list);
    true
}

unsafe fn select_filtered(pane: usize) {
    let list = in_pane(pane, || ST.with_borrow(|p| p.list));
    SetFocus(list);
    if put(list, LVM_GETITEMCOUNT, 0, 0) > 0 {
        let it = LVITEMW { state: LVIS_SELECTED | LVIS_FOCUSED, stateMask: LVIS_SELECTED | LVIS_FOCUSED, ..std::mem::zeroed() };
        put(list, LVM_SETITEMSTATE, 0, &it as *const _ as isize);
        put(list, LVM_ENSUREVISIBLE, 0, 0);
    }
}

fn configured_sort(value: Option<&str>) -> (usize, bool) { value.and_then(parse_sort).unwrap_or((1, false)) }

pub fn default_sort() -> (usize, bool) {
    configured_sort(pref("default-sort.txt").as_deref())
}

pub unsafe fn set_default_sort(h: HWND, col: usize, asc: bool) {
    if !save_pref(h, "default-sort.txt", &format!("{col} {}", u8::from(asc))) { return; }
    for pane in 0..2 {
        in_pane(pane, || {
            set_sort(col, asc);
            let list = ST.with_borrow(|p| p.list);
            InvalidateRect(put(list, LVM_GETHEADER, 0, 0) as HWND, ptr::null(), 1);
            reload(h);
        });
    }
    InvalidateRect(h, ptr::null(), 0);
}

pub unsafe fn redraw_chrome() {
    if let Some(chrome) = with(|w| w.chrome) {
        ui::place_edit(chrome);
        InvalidateRect(chrome, ptr::null(), 0);
    }
}

pub fn is_chrome(h: HWND) -> bool { with(|w| w.chrome == h).unwrap_or(false) }

pub unsafe fn open_right(h: HWND, dir: PathBuf, _quiet: bool) {
    in_pane(1, || load(h, dir));
}

fn rail_place(path: PathBuf, name: String) -> RailRow {
    let key = format!("rail-label:path:{}", path.to_string_lossy().to_lowercase());
    let label = pref(&key).unwrap_or(name);
    RailRow::Place(Shortcut { id: 0, parent: 0, shelf: 0, label, path: Some(path), folder_icon: true })
}

unsafe fn refresh_rail() {
    let Some((list, mut items, group)) = with(|w| {
        let mut items = vec![rail_place(PathBuf::from(THIS_PC), "此电脑".into()), RailRow::History(pref("rail-label:history").unwrap_or_else(|| "访问历史".into()))];
        items.extend(w.drives.iter().map(|p| rail_place(p.clone(), p.to_string_lossy().trim_end_matches('\\').to_owned())));
        if w.group[0] != 0 { items.push(RailRow::Parent); }
        items.extend(w.visible[0].iter().copied().filter(|id| *id != 0).map(RailRow::Shortcut));
        (w.bars[0], items, w.group[0])
    }) else { return };
    let order = pref(&rail_order_key(group)).unwrap_or_default();
    let order: std::collections::HashMap<_, _> = order.lines().enumerate().map(|(i, key)| (key, i)).collect();
    items.sort_by_cached_key(|row| rail_row_key(row).and_then(|key| order.get(key.as_str()).copied()).unwrap_or(usize::MAX));
    let top = put(list, LVM_GETTOPINDEX, 0, 0).max(0);
    let mut old_rect = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    put(list, LVM_GETITEMRECT, 0, &mut old_rect as *mut _ as isize);
    let step = (old_rect.bottom - old_rect.top).max(1);
    update(|w| w.rail_rows = items.clone());
    put(list, WM_SETREDRAW, 0, 0);
    put(list, LVM_DELETEALLITEMS, 0, 0);
    for (i, entry) in items.iter().enumerate() {
        let title = match entry {
            RailRow::Place(s) => s.label.clone(),
            RailRow::Shortcut(id) => with(|w| w.shortcuts.iter().find(|s| s.id == *id).map(|s| s.label.clone())).flatten().unwrap_or_default(),
            RailRow::Parent => "↑ 上一级".into(),
            RailRow::History(name) => name.clone(),
        };
        item(list, i, &title, None);
    }
    if top > 0 {
        put(list, LVM_SCROLL, 0, top.min(items.len().saturating_sub(1) as isize) * step as isize);
    }
    put(list, WM_SETREDRAW, 1, 0);
    InvalidateRect(list, ptr::null(), 1);
}

pub fn record_visit(dir: &Path) {
    if is_pc(dir) || !dir.is_absolute() || desk() { return; }
    let visit = workspace_config::Visit::new(dir.to_owned());
    if update(|w| workspace_config::merge_visits(&mut w.visits, [visit.clone()])).is_some() {
        workspace_config::queue_visit(visit);
    }
}

pub unsafe fn drives_changed(h: HWND) {
    update(|w| w.drives = drive_paths());
    refresh_rail();
    if is_pc(&cur_dir()) { reload(h); }
    if right_dir().is_some_and(|p| is_pc(&p)) { open_right(h, PathBuf::from(THIS_PC), true); }
}

unsafe fn refresh_bars() {
    let Some(list) = update(|w| {
        for shelf in 0..2 {
            let group = w.group[shelf];
            w.visible[shelf] = (if group != 0 { vec![0] } else { vec![] }).into_iter()
                .chain(w.shortcuts.iter().filter(|s| s.shelf == shelf && s.parent == group).map(|s| s.id)).collect();
        }
        w.bars[0]
    }) else { return };
    refresh_rail();
    relayout(GetParent(list));
    if let Some(bar) = with(|w| w.bars[1]) { InvalidateRect(bar, ptr::null(), 0); }
}

fn shortcut(shelf: usize, row: usize) -> Option<Shortcut> {
    with(|w| {
        let id = if shelf == 0 { match w.rail_rows.get(row)? { RailRow::Shortcut(id) => *id, _ => return None } }
            else { *w.visible[shelf].get(row)? };
        w.shortcuts.iter().find(|s| s.id == id).cloned()
    }).flatten()
}

unsafe fn add_items(h: HWND, shelf: usize, paths: &[PathBuf], group: bool, parent: Option<u64>) {
    let Some(id) = update(|w| {
        let mut id = w.shortcuts.iter().map(|s| s.id).max().unwrap_or(0);
        let parent = parent.unwrap_or(w.group[shelf]);
        for path in paths {
            if !group && w.shortcuts.iter().any(|s| s.shelf == shelf && s.parent == parent && s.path.as_ref() == Some(path)) { continue; }
            id += 1;
            let label = if group { "新建收藏目录".into() } else {
                path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
            };
            w.shortcuts.push(Shortcut { id, parent, shelf, label, path: (!group).then(|| path.clone()), folder_icon: group || path.is_dir() });
        }
        id
    }) else { return };
    if save(h) {
        refresh_bars();
        if group {
            if let Some(Some(row)) = with(|w| if shelf == 0 {
                w.rail_rows.iter().position(|row| matches!(row, RailRow::Shortcut(v) if *v == id))
            } else { w.visible[shelf].iter().position(|v| *v == id) }) { start_shortcut_rename(h, shelf, row); }
        }
    } else { refresh_bars(); }
}

struct FavoritePopupDrag {
    /// (menu, position, shortcut id, group the menu lists) for every shortcut row.
    rows: Vec<(HMENU, u32, u64, u64)>,
    /// Every popup we built and the group it lists (empty groups included).
    menus: Vec<(HMENU, u64)>,
    open_menus: Vec<HMENU>,
    press: Option<(u64, u64, POINT)>,
    drop: Option<(u64, u64, Option<u64>, bool)>,
    dragging: bool,
    /// Right-click or F2 on a row: (id, row rectangle on screen, rename at once).
    action: Option<(u64, RECT, bool)>,
    line: HWND,
    /// Translucent box over a group row: "drop into this group".
    target: HWND,
}

/// `group` is `id` itself or lies somewhere inside it.
fn favorite_within(mut group: u64, id: u64) -> bool {
    while group != 0 {
        if group == id { return true; }
        group = with(|w| w.shortcuts.iter().find(|s| s.id == group).map_or(0, |s| s.parent)).unwrap_or(0);
    }
    false
}

thread_local! {
    static FAVORITE_POPUP_DRAG: std::cell::RefCell<Option<FavoritePopupDrag>> = const { std::cell::RefCell::new(None) };
}

const MENU_LINE_CLASS: &str = "RxMenuDropLine";
const MENU_RENAME_CLASS: &str = "RxMenuRename";
const MENU_RENAME_COMMIT: u32 = WM_APP + 0x31;

unsafe fn class_is(h: HWND, class: &str) -> bool {
    let mut name = [0u16; 64];
    let n = GetClassNameW(h, name.as_mut_ptr(), name.len() as i32);
    n > 0 && String::from_utf16_lossy(&name[..n as usize]) == class
}

/// Visible popup-menu windows of this thread, topmost first.
unsafe fn menu_windows() -> Vec<HWND> {
    unsafe extern "system" fn visit(h: HWND, lp: LPARAM) -> i32 {
        if IsWindowVisible(h) != 0 && class_is(h, "#32768") { (*(lp as *mut Vec<HWND>)).push(h); }
        1
    }
    let mut found: Vec<HWND> = Vec::new();
    EnumThreadWindows(windows_sys::Win32::System::Threading::GetCurrentThreadId(), Some(visit), &mut found as *mut _ as LPARAM);
    found
}

impl FavoritePopupDrag {
    /// One of our popups under `pt`: its menu handle and the group it lists.
    unsafe fn menu_at(&self, pt: POINT) -> Option<(HMENU, u64)> {
        menu_windows().into_iter().find_map(|hwnd| {
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r) == 0 || windows_sys::Win32::Graphics::Gdi::PtInRect(&r, pt) == 0 { return None; }
            let menu = SendMessageW(hwnd, 0x01E1 /* MN_GETHMENU */, 0, 0) as HMENU;
            self.menus.iter().find(|&&(m, _)| m == menu).copied()
        })
    }

    /// Shortcut rows of `menu` with their screen rectangles, in menu order.
    unsafe fn row_rects(&self, menu: HMENU) -> Vec<(u64, u32, RECT)> {
        let mut rows: Vec<_> = self.rows.iter().filter(|r| r.0 == menu).map(|r| (r.2, r.1)).collect();
        rows.sort_by_key(|r| r.1);
        rows.into_iter().filter_map(|(id, i)| {
            let mut r = RECT::default();
            (GetMenuItemRect(ptr::null_mut(), menu, i, &mut r) != 0).then_some((id, i, r))
        }).collect()
    }

    /// The shortcut row exactly under `pt`.
    unsafe fn row_at(&self, pt: POINT) -> Option<(u64, u64, RECT)> {
        let (menu, group) = self.menu_at(pt)?;
        self.row_rects(menu).into_iter()
            .find(|(_, _, r)| windows_sys::Win32::Graphics::Gdi::PtInRect(r, pt) != 0)
            .map(|(id, _, r)| (id, group, r))
    }

    /// Where dropping `id` at `pt` puts it: (group, neighbour, after, marker on screen, into a group row).
    /// Anywhere inside one of our popups counts: gaps, the separator, "管理此收藏组" and the
    /// border snap to the nearest row, the middle of a group row drops into that group, and an
    /// empty group takes the item as its first child.
    unsafe fn drop_at(&self, pt: POINT, id: u64) -> Option<(u64, Option<u64>, bool, RECT, bool)> {
        let (menu, group) = self.menu_at(pt)?;
        if favorite_within(group, id) { return None; }
        let rows = self.row_rects(menu);
        let inside = rows.iter().find(|(_, _, r)| pt.y >= r.top && pt.y < r.bottom);
        if let Some(&(other, _, r)) = inside {
            let third = (r.bottom - r.top) / 3;
            let (is_group, current) = with(|w| (
                w.shortcuts.iter().any(|s| s.id == other && s.path.is_none()),
                w.shortcuts.iter().find(|s| s.id == id).map_or(0, |s| s.parent),
            )).unwrap_or((false, 0));
            if is_group && current != other && !favorite_within(other, id)
                && pt.y >= r.top + third && pt.y < r.bottom - third {
                return Some((other, None, true, r, true));
            }
        }
        let (neighbor, after, r) = match (inside, rows.first(), rows.last()) {
            (Some(&(other, _, r)), ..) => (Some(other), pt.y >= (r.top + r.bottom) / 2, r),
            (None, Some(&(first, _, r)), _) if pt.y < r.top => (Some(first), false, r),
            (None, _, Some(&(last, _, r))) => (Some(last), true, r),
            _ => {
                let mut r = RECT::default();
                if GetMenuItemRect(ptr::null_mut(), menu, 0, &mut r) == 0 { return None; }
                let mid = (r.top + r.bottom) / 2;
                return Some((group, None, true, RECT { left: r.left + ui::sc(4), right: r.right - ui::sc(4), top: mid - 1, bottom: mid + ui::sc(2).max(2) - 1 }, false));
            }
        };
        let thick = ui::sc(2).max(2);
        let y = if after { r.bottom } else { r.top };
        Some((group, neighbor, after, RECT { left: r.left + ui::sc(4), right: r.right - ui::sc(4), top: y - thick / 2, bottom: y - thick / 2 + thick }, false))
    }

    /// The highlighted shortcut row of the deepest open popup (for F2).
    unsafe fn highlighted(&self) -> Option<(u64, RECT)> {
        self.open_menus.iter().rev().find_map(|&menu| {
            self.rows.iter().filter(|r| r.0 == menu).find_map(|&(_, i, id, _)| {
                if GetMenuState(menu, i, MF_BYPOSITION) & MF_HILITE == 0 { return None; }
                let mut r = RECT::default();
                (GetMenuItemRect(ptr::null_mut(), menu, i, &mut r) != 0).then_some((id, r))
            })
        })
    }
}

unsafe extern "system" fn menu_line_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => -1, // HTTRANSPARENT
        WM_ERASEBKGND => {
            let mut r = RECT::default();
            GetClientRect(h, &mut r);
            ui::fill(wp as _, r, ui::pal().accent, 0);
            1
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

unsafe fn register_class(name: &str, proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT, cursor: windows_sys::core::PCWSTR) {
    let inst = GetModuleHandleW(ptr::null());
    let class = w(name);
    let mut known: WNDCLASSW = std::mem::zeroed();
    if GetClassInfoW(inst, class.as_ptr(), &mut known) == 0 {
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(ptr::null_mut(), cursor), ..std::mem::zeroed() });
    }
}

/// A thin accent bar floating above the popups that shows where a dragged favourite will land.
unsafe fn menu_line(alpha: Option<u8>) -> HWND {
    register_class(MENU_LINE_CLASS, menu_line_proc, IDC_ARROW);
    let layered = if alpha.is_some() { WS_EX_LAYERED } else { 0 };
    let h = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | layered, w(MENU_LINE_CLASS).as_ptr(), ptr::null(),
        WS_POPUP, 0, 0, 0, 0, ptr::null_mut(), ptr::null_mut(), GetModuleHandleW(ptr::null()), ptr::null());
    if let Some(alpha) = alpha { SetLayeredWindowAttributes(h, 0, alpha, LWA_ALPHA); }
    h
}

unsafe fn show_menu_line(line: HWND, rect: Option<RECT>) {
    if line.is_null() { return; }
    match rect {
        Some(r) => {
            SetWindowPos(line, HWND_TOPMOST, r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1), SWP_NOACTIVATE | SWP_SHOWWINDOW);
            InvalidateRect(line, ptr::null(), 1);
        }
        None => { ShowWindow(line, SW_HIDE); }
    }
}

pub unsafe fn favorite_menu_open(menu: HMENU, open: bool) {
    FAVORITE_POPUP_DRAG.with_borrow_mut(|state| {
        if let Some(state) = state {
            state.open_menus.retain(|&m| m != menu);
            if open { state.open_menus.push(menu); }
        }
    });
}

unsafe extern "system" fn favorite_menu_filter(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == MSGF_MENU as i32 {
        let msg = &*(lp as *const MSG);
        let (swallow, close) = FAVORITE_POPUP_DRAG.with_borrow_mut(|state| {
            let Some(state) = state else { return (false, false) };
            match msg.message {
                WM_LBUTTONDOWN => {
                    state.press = state.row_at(msg.pt).map(|(id, parent, _)| (id, parent, msg.pt));
                    state.dragging = false;
                    #[cfg(debug_assertions)] ui::name_qa("favorite-menu-down", state.press.map_or(0, |(id, ..)| id as usize));
                }
                WM_MOUSEMOVE => if let Some((id, _, origin)) = state.press {
                    state.dragging |= (msg.pt.x - origin.x).abs().max((msg.pt.y - origin.y).abs()) >= ui::sc(5);
                    if state.dragging {
                        #[cfg(debug_assertions)] ui::name_qa("favorite-menu-moving", 0);
                        let bar = with(|w| w.bars[1]).filter(|&bar| WindowFromPoint(msg.pt) == bar);
                        if let Some(shelf) = with(|w| w.bars[1]) {
                            favorite_marker(shelf, bar.map(|bar| { let mut local = msg.pt; ScreenToClient(bar, &mut local); local }), id);
                        }
                        let spot = if bar.is_some() { None } else { state.drop_at(msg.pt, id) };
                        show_menu_line(state.line, spot.filter(|d| !d.4).map(|d| d.3));
                        show_menu_line(state.target, spot.filter(|d| d.4).map(|d| d.3));
                        return (true, false);
                    }
                },
                WM_LBUTTONUP => if let Some((id, _, origin)) = state.press.take() {
                    #[cfg(debug_assertions)] ui::name_qa("favorite-menu-up", id as usize);
                    let moved = (msg.pt.x - origin.x).abs().max((msg.pt.y - origin.y).abs()) >= ui::sc(5);
                    if state.dragging || moved {
                        state.dragging = false;
                        show_menu_line(state.line, None);
                        show_menu_line(state.target, None);
                        if let Some((bar, dest)) = with(|w| (w.bars[1], w.group[1])) {
                            let mut local = msg.pt;
                            ScreenToClient(bar, &mut local);
                            let into = (WindowFromPoint(msg.pt) == bar).then(|| favorite_into(local.x, local.y, id)).flatten();
                            if let Some((_, group)) = into {
                                state.drop = Some((id, group, None, true));
                            } else if WindowFromPoint(msg.pt) == bar {
                                let (row, after) = hit_shelf(bar, 1, msg.pt);
                                let neighbor = row.and_then(|i| shortcut(1, i));
                                if neighbor.as_ref().is_none_or(|s| s.id != id) && dest != id {
                                    state.drop = Some((id, dest, neighbor.map(|s| s.id), after));
                                }
                            } else if let Some((group, neighbor, after, ..)) = state.drop_at(msg.pt, id) {
                                if neighbor != Some(id) {
                                    state.drop = Some((id, group, neighbor, after));
                                }
                            }
                        }
                        #[cfg(debug_assertions)] ui::name_qa("favorite-menu-drop", state.drop.map_or(0, |(_, g, ..)| g as usize));
                        return (true, true);
                    }
                },
                WM_RBUTTONDOWN => if state.row_at(msg.pt).is_some() { return (true, false); },
                WM_RBUTTONUP => if let Some((id, _, r)) = state.row_at(msg.pt) {
                    state.action = Some((id, r, false));
                    return (true, true);
                },
                WM_KEYDOWN if msg.wParam == 0x71 /* F2 */ => if let Some((id, r)) = state.highlighted() {
                    state.action = Some((id, r, true));
                    return (true, true);
                },
                _ => {}
            }
            (false, false)
        });
        if close { EndMenu(); }
        if swallow { return 1; }
    }
    CallNextHookEx(ptr::null_mut(), code, wp, lp)
}

unsafe fn favorite_popup_move(h: HWND, id: u64, parent: u64, neighbor: Option<u64>, after: bool) {
    if with(|w| w.shortcuts.iter().any(|s| s.id == parent && s.path.is_some())) == Some(true) {
        favorite_merge(h, id, parent);
        return;
    }
    if update(|w| {
        let mut ancestor = parent;
        while ancestor != 0 {
            if ancestor == id { return false; }
            ancestor = w.shortcuts.iter().find(|s| s.id == ancestor).map_or(0, |s| s.parent);
        }
        let Some(old) = w.shortcuts.iter().position(|s| s.id == id) else { return false };
        let mut moved = w.shortcuts.remove(old);
        moved.parent = parent;
        let new = neighbor.and_then(|id| w.shortcuts.iter().position(|s| s.id == id))
            .map_or(w.shortcuts.len(), |i| i + usize::from(after));
        w.shortcuts.insert(new, moved);
        true
    }) == Some(true) {
        save(h);
        refresh_bars();
    }
}

/// Favourite `id` dropped onto folder `target`: a new group takes the folder's place and holds both, the folder
/// first; its name is open for editing at once, like a group made from the menu.
unsafe fn favorite_merge(h: HWND, id: u64, target: u64) {
    let Some(Some(group)) = update(|w| {
        let at = w.shortcuts.iter().position(|s| s.id == target)?;
        let (parent, shelf) = (w.shortcuts[at].parent, w.shortcuts[at].shelf);
        let group = w.shortcuts.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        let old = w.shortcuts.iter().position(|s| s.id == id)?;
        let mut moved = w.shortcuts.remove(old);
        moved.parent = group;
        let at = w.shortcuts.iter().position(|s| s.id == target)?;
        w.shortcuts[at].parent = group;
        w.shortcuts.insert(at + 1, moved);
        w.shortcuts.insert(at, Shortcut { id: group, parent, shelf, label: "新建收藏目录".into(), path: None, folder_icon: true });
        Some(group)
    }) else { return };
    if save(h) {
        refresh_bars();
        if let Some(Some(row)) = with(|w| w.visible[1].iter().position(|v| *v == group)) { start_shortcut_rename(h, 1, row); }
    } else { refresh_bars(); }
}

unsafe fn open_favorite_path(h: HWND, path: PathBuf, right: bool) {
    if path.is_dir() {
        if right { open_right(h, path, false); } else { load(h, path); }
    } else if path.is_file() {
        ShellExecuteW(h, ptr::null(), w(&path.to_string_lossy()).as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL);
    } else { warn(h, "快捷项的目标已不存在"); }
}

/// Right-click (context menu) or F2 (rename at once) on a row inside a favourites popup.
unsafe fn favorite_popup_item(h: HWND, id: u64, rect: RECT, rename: bool) {
    let Some(entry) = with(|w| w.shortcuts.iter().find(|s| s.id == id).cloned()).flatten() else { return };
    let key_target = user_shortcut_key(entry.id);
    let action = if rename { RENAME } else {
        let m = CreatePopupMenu();
        if entry.path.is_some() {
            crate::menu::item(m, OPEN_LEFT, "\u{E8A7}", "在左栏打开", false);
            crate::menu::item(m, OPEN_RIGHT, "\u{E8A7}", "在右栏打开", false);
        } else {
            crate::menu::item(m, MANAGE_FAVORITE_GROUP, "\u{E713}", "管理此收藏组", false);
        }
        crate::menu::sep(m);
        crate::menu::item(m, RENAME, "\u{E8AC}", "重命名 (F2)", false);
        if entry.parent != 0 { crate::menu::item(m, MOVE_FAVORITE_UP, "\u{E74A}", "移到上一级", false); }
        crate::menu::item(m, REMOVE, "\u{E74D}", "删除快捷项", false);
        hotkey_menu(m, &key_target);
        crate::menu::track(h, m).max(0) as usize
    };
    match action {
        HOTKEY_BASE..=HOTKEY_CLEAR => bind_hotkey(h, &key_target, action),
        RENAME => start_popup_rename(h, &entry, rect),
        OPEN_LEFT | OPEN_RIGHT => if let Some(path) = entry.path { open_favorite_path(h, path, action == OPEN_RIGHT); },
        MANAGE_FAVORITE_GROUP => {
            update(|w| w.group[1] = entry.id);
            refresh_bars();
        }
        MOVE_FAVORITE_UP => move_favorite_up(h, &entry),
        REMOVE => remove(h, entry),
        _ => {}
    }
}

unsafe extern "system" fn menu_rename_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => {
            let mut r = RECT::default();
            GetClientRect(h, &mut r);
            let edge = ui::sc(1).max(1);
            ui::fill(wp as _, r, ui::pal().accent, 0);
            ui::fill(wp as _, RECT { left: r.left + edge, top: r.top + edge, right: r.right - edge, bottom: r.bottom - edge }, ui::pal().bg, 0);
            1
        }
        WM_CTLCOLOREDIT => {
            SetTextColor(wp as _, ui::pal().text);
            SetBkColor(wp as _, ui::pal().bg);
            SetDCBrushColor(wp as _, ui::pal().bg);
            GetStockObject(DC_BRUSH) as LRESULT
        }
        WM_COMMAND if (wp >> 16) as u32 == EN_KILLFOCUS => {
            PostMessageW(h, MENU_RENAME_COMMIT, 0, 0);
            0
        }
        MENU_RENAME_COMMIT => {
            if with(|w| w.favorite_edit.as_ref().is_some_and(|(edit, _)| GetParent(*edit) == h)) == Some(true) {
                end_favorite_rename(GetWindow(h, GW_OWNER), true);
            }
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// Renames a favourite that lives inside a popup: a Win11-style edit box takes the row's place.
unsafe fn start_popup_rename(owner: HWND, entry: &Shortcut, rect: RECT) {
    end_favorite_rename(owner, false);
    register_class(MENU_RENAME_CLASS, menu_rename_proc, IDC_IBEAM);
    let height = (rect.bottom - rect.top).max(ui::sc(26));
    let width = (rect.right - rect.left).max(ui::sc(220));
    let host = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST, w(MENU_RENAME_CLASS).as_ptr(), ptr::null(), WS_POPUP,
        rect.left, (rect.top + rect.bottom - height) / 2, width, height, owner, ptr::null_mut(), GetModuleHandleW(ptr::null()), ptr::null());
    if host.is_null() { return; }
    let edit = child(host, "EDIT", &entry.label, ES_AUTOHSCROLL as u32, 0);
    if edit.is_null() { DestroyWindow(host); return; }
    let font = ui::font(12, 400, ui::ui_face());
    put(edit, WM_SETFONT, font as usize, 0);
    put(edit, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
    let line = ui::sc(18);
    let inset = ui::sc(8);
    SetWindowPos(edit, HWND_TOP, inset, (height - line) / 2, (width - inset * 2).max(1), line, SWP_NOACTIVATE);
    update(|w| w.favorite_edit = Some((edit, RenameTarget::Shortcut(entry.id))));
    ShowWindow(host, SW_SHOW);
    SetForegroundWindow(host);
    SetFocus(edit);
    put(edit, EM_SETSEL, 0, -1);
}

unsafe fn favorite_group_menu(h: HWND, group: u64, point: POINT, right: bool) {
    fn append(parent: HMENU, group: u64, all: &[Shortcut], commands: &mut Vec<Shortcut>, rows: &mut Vec<(HMENU, u32, u64, u64)>, menus: &mut Vec<(HMENU, u64)>, nested: bool) {
        menus.push((parent, group));
        let mut count = 0;
        for (i, item) in all.iter().filter(|s| s.shelf == 1 && s.parent == group).enumerate() {
            count += 1;
            rows.push((parent, i as u32, item.id, group));
            unsafe {
                if item.path.is_some() {
                    commands.push(item.clone());
                    crate::menu::item(parent, commands.len(), if item.folder_icon { "\u{E8B7}" } else { "\u{E8A5}" }, &item.label, false);
                } else {
                    let sub = CreatePopupMenu();
                    append(sub, item.id, all, commands, rows, menus, true);
                    crate::menu::submenu(parent, "\u{E8F1}", &item.label, sub);
                }
            }
        }
        // An empty group still opens, so favourites can be dragged into it.
        if nested && count == 0 { unsafe { crate::menu::note(parent, "（空，拖到这里）"); } }
    }
    let items = with(|w| w.shortcuts.clone()).unwrap_or_default();
    let popup = CreatePopupMenu();
    let mut commands = Vec::new();
    let mut rows = Vec::new();
    let mut menus = Vec::new();
    append(popup, group, &items, &mut commands, &mut rows, &mut menus, false);
    if !rows.is_empty() { crate::menu::sep(popup); }
    let manage = commands.len() + 1;
    crate::menu::item(popup, manage, "\u{E713}", "管理此收藏组", false);
    let brush = crate::menu::theme(popup);
    FAVORITE_POPUP_DRAG.set(Some(FavoritePopupDrag {
        rows, menus, open_menus: vec![popup], press: None, drop: None, dragging: false, action: None, line: menu_line(None), target: menu_line(Some(70)),
    }));
    let hook = SetWindowsHookExW(WH_MSGFILTER, Some(favorite_menu_filter), ptr::null_mut(),
        windows_sys::Win32::System::Threading::GetCurrentThreadId());
    let picked = TrackPopupMenu(popup, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NOANIMATION, point.x, point.y, 0, h, ptr::null()) as usize;
    if !hook.is_null() { UnhookWindowsHookEx(hook); }
    crate::menu::release(brush);
    let (dropped, action, markers) = FAVORITE_POPUP_DRAG.take().map_or((None, None, [ptr::null_mut(); 2]), |s| (s.drop, s.action, [s.line, s.target]));
    for marker in markers { if !marker.is_null() { DestroyWindow(marker); } }
    if let Some(bar) = with(|w| w.bars[1]) { favorite_marker(bar, None, 0); }
    DestroyMenu(popup);
    crate::menu::clear();
    if let Some((id, parent, neighbor, after)) = dropped {
        favorite_popup_move(h, id, parent, neighbor, after);
    } else if let Some((id, rect, rename)) = action {
        favorite_popup_item(h, id, rect, rename);
    } else if picked == manage {
        update(|w| w.group[1] = group);
        refresh_bars();
    } else if let Some(path) = picked.checked_sub(1).and_then(|i| commands.get(i)).and_then(|s| s.path.clone()) {
        open_favorite_path(h, path, right);
    }
}

pub unsafe fn open_history_path(h: HWND, path: PathBuf) {
    if !path.is_dir() { warn(h, "此历史目录当前不可访问"); return; }
    if with(|w| w.active_right).unwrap_or(false) { open_right(h, path, false); }
    else { load(h, path); }
}

unsafe fn open_shortcut(h: HWND, shelf: usize, row: usize, right: bool) {
    if shelf == 0 && with(|w| matches!(w.rail_rows.get(row), Some(RailRow::History(_)))).unwrap_or(false) {
        if let Some((rail, paths)) = with(|w| (w.bars[0], w.visits.iter().map(|v| v.path.clone()).collect())) {
            rail_history::show(h, rail, row, paths);
        }
        return;
    }
    if shelf == 0 && let Some(RailRow::Place(entry)) = with(|w| w.rail_rows.get(row).cloned()).flatten() {
        if let Some(path) = entry.path {
            if is_pc(&path) || path.is_dir() {
                if right { open_right(h, path, false); } else { load(h, path); }
            } else {
                warn(h, "\u{6b64}\u{76ee}\u{5f55}\u{5f53}\u{524d}\u{4e0d}\u{53ef}\u{8bbf}\u{95ee}");
            }
        }
        return;
    }
    if let Some(entry) = shortcut(shelf, row) {
        if let Some(path) = entry.path {
            open_favorite_path(h, path, right);
        } else if shelf == 1 {
            let mut point: POINT = std::mem::zeroed();
            GetCursorPos(&mut point);
            favorite_group_menu(h, entry.id, point, right);
        } else {
            update(|w| w.group[shelf] = entry.id);
            refresh_bars();
        }
    } else if (shelf == 1 && row == 0) || (shelf == 0 && with(|w| matches!(w.rail_rows.get(row), Some(RailRow::Parent))).unwrap_or(false)) {
        update(|w| {
            w.group[shelf] = w.shortcuts.iter().find(|s| s.id == w.group[shelf]).map_or(0, |s| s.parent);
        });
        refresh_bars();
    }
}

const HOTKEY_BASE: usize = 4600;
const HOTKEY_CLEAR: usize = HOTKEY_BASE + 10;

fn hotkey_pref(digit: usize) -> String { format!("shortcut-key:{digit}") }

fn user_shortcut_key(id: u64) -> String { format!("shortcut:{id}") }

unsafe fn hotkey_menu(parent: HMENU, target: &str) {
    let menu = CreatePopupMenu();
    if menu.is_null() { return; }
    for digit in 0..10 {
        let bound = pref(&hotkey_pref(digit)).unwrap_or_default();
        let suffix = if !bound.is_empty() && bound != target { " (\u{5df2}\u{5360}\u{7528})" } else { "" };
        crate::menu::item(menu, HOTKEY_BASE + digit, "", &format!("Ctrl+Shift+{digit}{suffix}"), bound == target);
    }
    crate::menu::sep(menu);
    crate::menu::item(menu, HOTKEY_CLEAR, "", "\u{6e05}\u{9664}\u{5feb}\u{6377}\u{952e}", false);
    crate::menu::submenu(parent, "\u{E765}", "\u{8bbe}\u{7f6e}\u{5feb}\u{6377}\u{952e}", menu);
}

unsafe fn bind_hotkey(owner: HWND, target: &str, action: usize) {
    let digit = action - HOTKEY_BASE;
    if digit < 10 {
        let key = hotkey_pref(digit);
        if pref(&key).is_some_and(|v| !v.is_empty() && v != target) {
            warn(owner, "\u{6b64}\u{5feb}\u{6377}\u{952e}\u{5df2}\u{88ab}\u{5360}\u{7528}");
            return;
        }
        if !save_pref(owner, &key, target) { return; }
    }
    for other in 0..10 {
        let key = hotkey_pref(other);
        if other != digit && pref(&key).as_deref() == Some(target) { save_pref(owner, &key, ""); }
    }
}

unsafe fn activate_hotkey(h: HWND, digit: usize) -> bool {
    let Some(target) = pref(&hotkey_pref(digit)).filter(|v| !v.is_empty()) else { return false };
    if target == PATH_RAIL_KEY { copy_selected_path(h); return true; }
    let Some((rail, entry, active_right, bar)) = with(|w| {
        let rail = w.rail_rows.iter().position(|r| rail_row_key(r).as_deref() == Some(target.as_str()));
        let entry = target.strip_prefix("shortcut:").and_then(|v| v.parse::<u64>().ok())
            .and_then(|id| w.shortcuts.iter().find(|s| s.id == id).cloned());
        (rail, entry, w.active_right, w.bars[1])
    }) else { return false };
    if let Some(row) = rail { open_shortcut(h, 0, row, active_right); return true; }
    let Some(entry) = entry else { return false };
    if let Some(path) = entry.path { open_favorite_path(h, path, active_right); }
    else if entry.shelf == 1 {
        let mut rect: RECT = std::mem::zeroed();
        GetWindowRect(bar, &mut rect);
        favorite_group_menu(h, entry.id, POINT { x: rect.left, y: rect.top }, active_right);
    } else {
        update(|w| w.group[0] = entry.id);
        refresh_bars();
    }
    true
}

unsafe fn menu_at(h: HWND, shelf: usize, row: Option<usize>, pt: POINT) {
    let valid = row.and_then(|r| shortcut(shelf, r));
    let color_key = if shelf == 0 { row.and_then(rail_color_key) } else { None };
    let target = if shelf == 0 { color_key.as_ref().filter(|k| k.as_str() != "parent").cloned() }
        else { valid.as_ref().map(|s| user_shortcut_key(s.id)) };
    let m = CreatePopupMenu();
    let add = |id, glyph: &'static str, s: &str| { crate::menu::item(m, id, glyph, s, false); };
    add(GROUP, "\u{E8F4}", "新建收藏目录");
    if with(|w| w.group[shelf] != 0) == Some(true) { add(UP, "\u{E74A}", "返回上一级"); }
    if valid.is_some() {
        crate::menu::sep(m);
        add(OPEN_LEFT, "\u{E8A7}", "在左栏打开");
        add(OPEN_RIGHT, "\u{E8A7}", "在右栏打开");
        add(REMOVE, "\u{E74D}", "删除快捷项");
        if shelf == 1 && valid.as_ref().is_some_and(|s| s.path.is_none()) {
            add(MANAGE_FAVORITE_GROUP, "\u{E713}", "管理此收藏组");
        }
        if shelf == 1 && valid.as_ref().is_some_and(|s| s.parent != 0) {
            add(MOVE_FAVORITE_UP, "\u{E74A}", "移到上一级");
        }
    }
    if row.is_some_and(|row| rename_target(shelf, row).is_some()) {
        add(RENAME, "\u{E8AC}", "重命名");
    }
    if shelf == 0 {
        crate::menu::sep(m);
        let (mode, icon) = with(|w| (w.rail_text, w.rail_icon)).unwrap_or((0, 16));
        for (id, size, title) in [(4160, 16, "图标 16 像素"), (4161, 32, "图标 32 像素")] {
            crate::menu::item(m, id, "", title, icon == size);
        }
        crate::menu::sep(m);
        for (i, label) in ["文字在下", "文字在左", "文字在右"].into_iter().enumerate() {
            crate::menu::item(m, 4150 + i, "", label, mode == i);
        }
    }
    if shelf == 0 {
        crate::menu::sep(m);
        rail_style_menu(m, color_key.as_deref().unwrap_or("default"), color_key.is_some());
    }
    if let Some(target) = &target { hotkey_menu(m, target); }
    let _ = pt;
    let action = crate::menu::track(h, m).max(0) as usize;
    match action {
        HOTKEY_BASE..=HOTKEY_CLEAR => if let Some(target) = &target { bind_hotkey(h, target, action); },
        GROUP => add_items(h, shelf, &[PathBuf::new()], true, None),
        UP => {
            let row = if shelf == 0 { with(|w| w.rail_rows.iter().position(|row| matches!(row, RailRow::Parent))).flatten() } else { Some(0) };
            if let Some(row) = row { open_shortcut(h, shelf, row, false); }
        },
        OPEN_LEFT | OPEN_RIGHT => if let Some(row) = row { open_shortcut(h, shelf, row, action == OPEN_RIGHT); },
        RENAME => if let Some(row) = row { start_shortcut_rename(h, shelf, row); },
        REMOVE => if let Some(entry) = valid { remove(h, entry); },
        MANAGE_FAVORITE_GROUP => if let Some(entry) = valid {
            update(|w| w.group[1] = entry.id);
            refresh_bars();
        },
        MOVE_FAVORITE_UP => if let Some(entry) = valid { move_favorite_up(h, &entry); },
        4150..=4152 | 4160..=4161 => { command(h, action); },
        _ if shelf == 0 => apply_rail_style(h, color_key.as_deref().unwrap_or("default"), action),
        _ => {}
    }
}

unsafe fn remove(h: HWND, entry: Shortcut) {
    if entry.path.is_none() && MessageBoxW(h, w("删除这个收藏目录及其快捷项？磁盘文件不会被删除。").as_ptr(), w("收藏目录").as_ptr(), MB_YESNO | MB_ICONQUESTION) != IDYES { return; }
    let removed = update(|w| {
        let mut removed = vec![entry.id];
        loop {
            let extra: Vec<_> = w.shortcuts.iter().filter(|s| removed.contains(&s.parent) && !removed.contains(&s.id)).map(|s| s.id).collect();
            if extra.is_empty() { break; }
            removed.extend(extra);
        }
        w.shortcuts.retain(|s| !removed.contains(&s.id));
        removed
    });
    for id in removed.unwrap_or_default() { bind_hotkey(h, &user_shortcut_key(id), HOTKEY_CLEAR); }
    save(h);
    refresh_bars();
}

unsafe fn right_action(h: HWND, action: usize) {
    match action {
        RIGHT_GO => { SendMessageW(h, WM_GO, 13 | (1 << 16), 0); }
        RIGHT_UP => { SendMessageW(h, ui::WM_UI, 6 | (1 << 16), 0); }
        _ => in_pane(1, || refresh_folder(h)),
    }
}

thread_local! { static CAPTION_HOT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// The caption button under the pointer lights up (close turns red), as Windows' own do.
unsafe extern "system" fn caption_mouse(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TRACKMOUSEEVENT, TME_LEAVE, TrackMouseEvent};
    if m == WM_CONTEXTMENU && GetDlgCtrlID(h) == COPY_PATH as i32 {
        let owner = GetParent(h);
        let menu = CreatePopupMenu();
        rail_style_menu(menu, PATH_RAIL_KEY, true);
        hotkey_menu(menu, PATH_RAIL_KEY);
        let action = crate::menu::track(owner, menu).max(0) as usize;
        if (HOTKEY_BASE..=HOTKEY_CLEAR).contains(&action) { bind_hotkey(owner, PATH_RAIL_KEY, action); }
        else { apply_rail_style(owner, PATH_RAIL_KEY, action); }
        return 0;
    }
    match m {
        WM_MOUSEMOVE if CAPTION_HOT.get() != h as usize => {
            let old = CAPTION_HOT.replace(h as usize);
            if old != 0 { InvalidateRect(old as HWND, ptr::null(), 0); }
            let mut event = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut event);
            InvalidateRect(h, ptr::null(), 0);
        }
        WM_MOUSELEAVE | WM_NCDESTROY if CAPTION_HOT.get() == h as usize => {
            CAPTION_HOT.set(0);
            InvalidateRect(h, ptr::null(), 0);
        }
        _ => {}
    }
    DefSubclassProc(h, m, wp, lp)
}

unsafe fn copy_selected_path(owner: HWND) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE, HWND as WinHwnd},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::CF_UNICODETEXT,
        },
    };
    let (list, dir, mut paths) = in_pane(active_pane(), selected);
    if paths.is_empty() && !dir.as_os_str().is_empty() { paths.push(dir); }
    if paths.is_empty() { return; }
    let mut text = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        if i != 0 { text.extend([13, 10]); }
        text.extend(path.as_os_str().encode_wide());
    }
    text.push(0);
    let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, text.len() * size_of::<u16>()) else { return; };
    let data = GlobalLock(memory).cast::<u16>();
    let copied = if data.is_null() {
        false
    } else {
        ptr::copy_nonoverlapping(text.as_ptr(), data, text.len());
        let _ = GlobalUnlock(memory);
        let opened = (0..4).any(|attempt| {
            if attempt != 0 { std::thread::sleep(std::time::Duration::from_millis(8)); }
            OpenClipboard(Some(WinHwnd(owner))).is_ok()
        });
        if opened {
            let ok = EmptyClipboard().is_ok()
                && SetClipboardData(CF_UNICODETEXT.0.into(), Some(HANDLE(memory.0))).is_ok();
            let _ = CloseClipboard();
            ok
        } else { false }
    };
    if !copied {
        let _ = GlobalFree(Some(memory));
        warn(owner, "剪贴板暂时不可用，请重试。");
    }
    SetFocus(list);
}

pub unsafe fn draw_caption_button(owner: HWND, lp: LPARAM) -> bool {
    let item = &*(lp as *const DRAWITEMSTRUCT);
    if item.CtlID as usize == COPY_PATH {
        let (mode, icon) = with(|w| (w.rail_text, w.rail_icon)).unwrap_or((0, 16));
        let color = rail_color(PATH_RAIL_KEY);
        let glyph = rail_glyph(PATH_RAIL_KEY).unwrap_or("\u{E8C8}");
        let entry = Shortcut { id: 0, parent: 0, shelf: 0, label: "路径".into(), path: None, folder_icon: false };
        let hot = CAPTION_HOT.get() == item.hwndItem as usize || item.itemState & ODS_SELECTED as u32 != 0;
        let font = ui::font(11, 400, ui::ui_face());
        let old = SelectObject(item.hDC, font as _);
        chip(item.hDC, item.rcItem, Some(&entry), mode, icon, hot, false, true, color, Some(glyph), ptr::null_mut(), false, rail_ico(PATH_RAIL_KEY, ui::sc(icon)));
        SelectObject(item.hDC, old);
        DeleteObject(font as _);
        return true;
    }
    let i = (item.CtlID as usize).wrapping_sub(CAPTION_FIRST);
    if i >= 3 { return false; }
    let pal = ui::pal();
    let selected = item.itemState & ODS_SELECTED as u32 != 0;
    let hot = CAPTION_HOT.get() == item.hwndItem as usize;
    let bg = match (i == 2, selected, hot) {
        (true, true, _) => winrust_common::style::rgb(148, 32, 22),
        (true, false, true) => winrust_common::style::rgb(196, 43, 28), // the system close red
        (false, true, _) => mix(pal.bg, pal.text, 0.06),
        (false, false, true) => mix(pal.bg, pal.text, 0.10),
        _ => pal.bg,
    };
    let glyph = match i {
        0 => "\u{E921}",
        1 if IsZoomed(owner) != 0 => "\u{E923}",
        1 => "\u{E922}",
        _ => "\u{E8BB}",
    };
    ui::fill(item.hDC, item.rcItem, bg, 0);
    let font = ui::font(10, 400, winrust_common::style::icon_face());
    let old = SelectObject(item.hDC, font as _);
    SetBkMode(item.hDC, TRANSPARENT as i32);
    ui::text(item.hDC, glyph, item.rcItem, if i == 2 && (hot || selected) { winrust_common::style::rgb(255, 255, 255) } else { pal.text }, DT_CENTER);
    SelectObject(item.hDC, old);
    DeleteObject(font as _);
    true
}

pub unsafe fn command(h: HWND, id: usize) -> bool {
    let system = match id.wrapping_sub(CAPTION_FIRST) {
        0 => SC_MINIMIZE,
        1 if IsZoomed(h) != 0 => SC_RESTORE,
        1 => SC_MAXIMIZE,
        2 => SC_CLOSE,
        _ => 0,
    };
    if system != 0 {
        PostMessageW(h, WM_SYSCOMMAND, system as usize, 0);
        return true;
    }
    match id {
        RIGHT_GO | RIGHT_UP | REFRESH => right_action(h, id),
        COPY_PATH => copy_selected_path(h),
        4160..=4161 => {
            let icon = if id == 4160 { 16 } else { 32 };
            if save_pref(h, "rail-icon.txt", &icon.to_string()) {
                update(|w| w.rail_icon = icon);
                style_rail();
                refresh_rail();
            }
        }
        4150..=4152 => {
            let mode = id - 4150;
            if save_pref(h, "rail-text.txt", &mode.to_string()) {
                update(|w| w.rail_text = mode);
                style_rail();
            }
        }

        _ => return false,
    }
    true
}

pub unsafe fn notify(h: HWND, hdr: &NMHDR, lp: LPARAM) -> Option<LRESULT> {
    let bars = with(|w| w.bars)?;
    let list = hdr.hwndFrom;
    let shelf = bars.iter().position(|&bar| bar == list);
    shelf?;
    match hdr.code {
        NM_CUSTOMDRAW if shelf.is_some() => {
            let data = &*(lp as *const NMLVCUSTOMDRAW);
            return Some(match data.nmcd.dwDrawStage {
                CDDS_PREPAINT => (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT,
                CDDS_POSTPAINT => {
                    ui::paint_list_background(list, data.nmcd.hdc, ui::pal().bg, false);
                    CDRF_DODEFAULT as LRESULT
                }
                CDDS_ITEMPREPAINT => draw_shortcut(data),
                _ => CDRF_DODEFAULT as LRESULT,
            });
        }
        NM_CLICK if shelf == Some(0) => {
            let hit = &*(lp as *const NMITEMACTIVATE);
            if hit.iItem >= 0 && GetCapture() != h { open_shortcut(h, 0, hit.iItem as usize, false); }
        }
        NM_RCLICK => {
            let hit = &*(lp as *const NMITEMACTIVATE);
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            let shelf = shelf.unwrap();
            let row = hit_shelf(list, shelf, pt).0.or_else(|| usize::try_from(hit.iItem).ok());
            menu_at(h, shelf, row, pt);
            return Some(1);
        }
        LVN_BEGINLABELEDITW if shelf.is_some() => {
            let edit = &*(lp as *const NMLVDISPINFOW);
            return Some(isize::from(shortcut(shelf.unwrap(), edit.item.iItem as usize).is_none()));
        }
        LVN_ENDLABELEDITW if shelf.is_some() => {
            let edit = &*(lp as *const NMLVDISPINFOW);
            if !edit.item.pszText.is_null() {
                if let Some(entry) = shortcut(shelf.unwrap(), edit.item.iItem as usize) {
                    let p = edit.item.pszText;
                    let name = field(&String::from_utf16_lossy(std::slice::from_raw_parts(p, (0..).take_while(|i| *p.add(*i) != 0).count()))).trim().to_owned();
                    if !name.is_empty() {
                        update(|w| if let Some(s) = w.shortcuts.iter_mut().find(|s| s.id == entry.id) { s.label = name; });
                        return Some(isize::from(save(h)));
                    }
                }
            }
        }
        LVN_BEGINDRAG => {
            let hit = &*(lp as *const NMLISTVIEW);
            if let Some(s) = shelf {
                if (s == 0 && rail_color_key(hit.iItem as usize).is_some()) || shortcut(s, hit.iItem as usize).is_some() {
                    update(|w| w.drag = Some((s, hit.iItem as usize)));
                    SetCapture(h);
                }
            }
        }
        _ => {}
    }
    Some(0)
}

pub unsafe fn finish_drag(h: HWND) -> bool {
    let Some(Some((shelf, row))) = update(|w| w.drag.take()) else { return false };
    ReleaseCapture();
    let mut pt: POINT = std::mem::zeroed();
    GetCursorPos(&mut pt);
    reorder_at(h, shelf, row, pt);
    true
}

unsafe fn hit_shelf(target: HWND, shelf: usize, screen: POINT) -> (Option<usize>, bool) {
    let mut pt = screen;
    ScreenToClient(target, &mut pt);
    if shelf == 1 {
        return with(|w| favorite_insert(&w.favorites, pt.x, pt.y + w.favorite_scroll)).unwrap_or((None, true));
    }
    let mut hit: LVHITTESTINFO = std::mem::zeroed();
    hit.pt = pt;
    let row = put(target, LVM_SUBITEMHITTEST, 0, &mut hit as *mut _ as isize);
    let mut rect = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    let after = row >= 0 && put(target, LVM_GETITEMRECT, row as usize, &mut rect as *mut _ as isize) != 0
        && pt.y > (rect.top + rect.bottom) / 2;
    (usize::try_from(row).ok(), after)
}

unsafe fn reorder_rail_at(h: HWND, rail: HWND, row: usize, pt: POINT) {
    let (target_row, after) = hit_shelf(rail, 0, pt);
    let Some((mut keys, group)) = with(|w| (w.rail_rows.iter().filter_map(rail_row_key).collect(), w.group[0])) else { return };
    if reorder_rail_keys(&mut keys, row, target_row, after) && save_pref(h, &rail_order_key(group), &keys.join("\n")) {
        refresh_rail();
    }
}

unsafe fn reorder_at(h: HWND, shelf: usize, row: usize, pt: POINT) {
    let target = WindowFromPoint(pt);
    let Some(dest) = shelf_of(target) else { return };
    if shelf == 0 && dest == 0 {
        reorder_rail_at(h, target, row, pt);
        return;
    }
    let Some(entry) = shortcut(shelf, row) else { return };
    if shelf != dest {
        if let Some(path) = entry.path { add_items(h, dest, &[path], false, None); }
        return;
    }
    if shelf == 1 {
        let mut local = pt;
        ScreenToClient(target, &mut local);
        if let Some((_, group)) = favorite_into(local.x, local.y, entry.id) {
            favorite_popup_move(h, entry.id, group, None, true);
            return;
        }
    }
    if shelf == 1 && entry.parent != 0 {
        let mut local = pt;
        ScreenToClient(target, &mut local);
        if favorite_hit(local.x, local.y) == Some(0) {
            move_favorite_up(h, &entry);
            return;
        }
    }
    let (row, after) = hit_shelf(target, shelf, pt);
    let target_entry = row.and_then(|row| shortcut(shelf, row)).or_else(|| {
        (shelf == 1 && row == Some(0)).then(|| shortcut(shelf, 1)).flatten()
    });
    if target_entry.as_ref().is_some_and(|s| s.id == entry.id) { return; }
    update(|w| {
        if let Some(old) = w.shortcuts.iter().position(|s| s.id == entry.id) {
            let item = w.shortcuts.remove(old);
            let new = target_entry.as_ref().and_then(|s| w.shortcuts.iter().position(|p| p.id == s.id)).map(|i| i + usize::from(after && !(shelf == 1 && row == Some(0) && entry.parent != 0))).unwrap_or(w.shortcuts.len());
            w.shortcuts.insert(new, item);
        }
    });
    save(h);
    refresh_bars();
}

unsafe fn move_favorite_up(h: HWND, entry: &Shortcut) {
    if entry.parent == 0 { return; }
    if update(|w| {
        let Some(parent) = w.shortcuts.iter().find(|s| s.id == entry.parent).map(|s| s.parent) else { return false };
        let Some(i) = w.shortcuts.iter().position(|s| s.id == entry.id) else { return false };
        let mut moved = w.shortcuts.remove(i);
        moved.parent = parent;
        let dest = w.shortcuts.iter().position(|s| s.id == entry.parent).map_or(w.shortcuts.len(), |i| i + 1);
        w.shortcuts.insert(dest, moved);
        true
    }) == Some(true) {
        save(h);
        refresh_bars();
    }
}

pub fn cancel_drag() { update(|w| w.drag = None); }

pub fn shelf_of(list: HWND) -> Option<usize> { with(|w| if w.copy_path == list { Some(0) } else { w.bars.iter().position(|&bar| bar == list) }).flatten() }

pub fn is_right(list: HWND) -> bool { with(|w| w.right == list).unwrap_or(false) }

pub unsafe fn add_drop(h: HWND, shelf: usize, dirs: &[PathBuf], x: i32, y: i32) {
    let Some(list) = with(|w| w.bars[shelf]) else { return };
    let row = if shelf == 1 {
        let mut local = POINT { x, y };
        ScreenToClient(list, &mut local);
        favorite_hit(local.x, local.y)
    } else {
        hit_shelf(list, shelf, POINT { x, y }).0
    };
    let parent = row.and_then(|row| shortcut(shelf, row)).filter(|s| s.path.is_none()).map(|s| s.id);
    if !dirs.is_empty() { add_items(h, shelf, dirs, false, parent); }
}

pub unsafe fn key(h: HWND, control: HWND, key: usize, repeated: bool) -> bool {
    let Some((right, address, rail, right_chrome, active_right)) =
        with(|w| (w.right, w.address, w.bars[0], w.chrome, w.active_right)) else { return false };
    if (0x30..=0x39).contains(&key) && GetKeyState(0x11) < 0 && GetKeyState(0x10) < 0 && GetKeyState(0x12) >= 0 {
        let digit = key - 0x30;
        if repeated { return pref(&hotkey_pref(digit)).is_some_and(|v| !v.is_empty()); }
        if activate_hotkey(h, digit) { return true; }
    }
    if key == 27 && cancel_search(h) { return true; }
    if key == 0x46 && GetKeyState(0x11) < 0 {
        if repeated || cancel_search(h) { return true; }
        let pane = filter_pane(control).or_else(|| pane_for_list(control)).unwrap_or_else(|| {
            if control == right_chrome || control == address { 1 } else { usize::from(active_right) }
        });
        in_pane(pane, || search_focus());
        return true;
    }
    if key == 0x71 && control == rail {
        let row = put(rail, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
        if let Ok(row) = usize::try_from(row) { start_shortcut_rename(h, 0, row); }
        return true;
    }
    if key == 9 && GetKeyState(0x11) < 0 {
        let (len, active) = in_pane(0, || ST.with_borrow(|p| (p.tabs.len(), p.active)));
        if len > 1 {
            let next = if GetKeyState(0x10) < 0 { (active + len - 1) % len } else { (active + 1) % len };
            tab_select(h, next);
        }
        return true;
    }
    if with(|w| w.favorite_edit.as_ref().is_some_and(|(edit, _)| *edit == control)).unwrap_or(false) && matches!(key, 13 | 27) {
        // A rename inside a favourites popup is hosted by its own small window: commit on behalf of its owner.
        let owner = if class_is(h, MENU_RENAME_CLASS) { GetWindow(h, GW_OWNER) } else { h };
        end_favorite_rename(owner, key == 13);
        return true;
    }
    if let Some(pane) = filter_pane(control) {
        if key == 27 { return close_type_filter(pane); }
        if matches!(key, 13 | 0x28) { select_filtered(pane); return true; }
        return false;
    }
    if key == 27 {
        if control == right && close_type_filter(1) { return true; }
        if ST.with_borrow(|st| st.list == control) && close_type_filter(0) { return true; }
    }
    if control == address {
        if key == 13 { SendMessageW(h, WM_GO, 13 | (1 << 16), 0); return true; }
        if key == 27 { SetFocus(right); return true; }
    }
    if let Some(shelf) = shelf_of(control) {
        let row = put(control, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
        if row >= 0 {
            match key {
                13 => open_shortcut(h, shelf, row as usize, false),
                0x71 => { put(control, LVM_EDITLABELW, row as usize, 0); }
                0x2e => if let Some(entry) = shortcut(shelf, row as usize) { remove(h, entry); },
                _ => return false,
            }
            return true;
        }
    }
    false
}


pub unsafe fn sys_key(h: HWND, control: HWND, key: usize) -> bool {
    if !with(|w| control == w.right || control == w.address).unwrap_or(false) { return false; }
    let action = match key { 0x25 => 1, 0x27 => 2, 0x0d => 3, 0x26 => 4, _ => return false };
    PostMessageW(h, WM_NAV, action | (1 << 16), 0);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_terms_ignores_case_and_requires_every_term() {
        assert!(matches_terms("项目REPORT-甲方.xlsx", &filter_terms("甲方  report")));
        assert!(matches_terms("Àrchive 2026", &filter_terms("2026 ÀRCH")));
        assert!(!matches_terms("项目REPORT-甲方.xlsx", &filter_terms("report 乙方")));
        assert!(matches_terms("任意名称", &filter_terms("  ")));
    }

    #[test]
    fn default_modified_sort_places_folders_first_and_newest_first_within_each_group() {
        let mut rows = [
            Row { name: "file_new".into(), dir: false, time: 9, size: 0, icon: -1, thumb: -2, hdr: false },
            Row { name: "dir_old".into(), dir: true, time: 1, size: 0, icon: -1, thumb: -2, hdr: false },
            Row { name: "file_old".into(), dir: false, time: 7, size: 0, icon: -1, thumb: -2, hdr: false },
            Row { name: "dir_new".into(), dir: true, time: 3, size: 0, icon: -1, thumb: -2, hdr: false },
        ];
        let (col, asc) = configured_sort(None);
        assert_eq!((col, asc), (1, false));
        sort_rows_by(&mut rows, col, asc, false);
        assert_eq!(rows.map(|row| row.name), ["dir_new", "dir_old", "file_new", "file_old"]);
    }

    #[test]
    fn favorite_geometry_wraps_left_and_uses_tallest_item_as_row_height() {
        let (rects, height) = layout_favorites(120, 5, 28, [(55, 28), (60, 47), (30, 28), (80, 28)]);
        let coords: Vec<_> = rects.iter().map(|r| (r.left, r.top, r.right, r.bottom)).collect();
        assert_eq!(coords, [(0, 5, 55, 33), (60, 5, 120, 52), (0, 57, 30, 85), (35, 57, 115, 85)]);
        assert_eq!(height, 90);
    }
}

#[cfg(test)]
#[test]
fn favorite_insert_accepts_centers_gaps_and_wrapped_rows() {
    let chip = |left, top| RECT { left, top, right: left + 50, bottom: top + 25 };
    let rects = [chip(0, 5), chip(55, 5), chip(0, 35), chip(55, 35)];
    assert_eq!(favorite_insert(&rects, 20, 15), (Some(0), false));
    assert_eq!(favorite_insert(&rects, 52, 15), (Some(1), false));
    assert_eq!(favorite_insert(&rects, 500, 31), (Some(1), true));
    assert_eq!(favorite_insert(&rects, 2, 40), (Some(2), false));
    assert_eq!(favorite_insert(&rects, 90, 40), (Some(3), true));
    assert_eq!(favorite_insert(&rects, 2, 65), (None, true));
}

#[cfg(test)]
mod rail_order_tests {
    use super::reorder_rail_keys;

    #[test]
    fn history_can_move_below_drives_and_back() {
        let mut keys = ["pc", "history", "C:", "D:"].map(String::from).to_vec();
        assert!(reorder_rail_keys(&mut keys, 1, Some(3), true));
        assert_eq!(keys, ["pc", "C:", "D:", "history"]);
        assert!(reorder_rail_keys(&mut keys, 3, Some(0), true));
        assert_eq!(keys, ["pc", "history", "C:", "D:"]);
        assert!(!reorder_rail_keys(&mut keys, 1, Some(2), false));
    }
}
