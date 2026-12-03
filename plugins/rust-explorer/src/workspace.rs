//! Extra file pane and two independent shortcut collections.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use std::os::windows::ffi::OsStringExt;
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, DT_CALCRECT, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, GetDC, HDC, PAINTSTRUCT, ReleaseDC, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT};
use winrust_common::style::mix;

const GROUP: usize = 4102;
const UP: usize = 4103;
const RENAME: usize = 4104;
const REMOVE: usize = 4105;
const OPEN_LEFT: usize = 4106;
const OPEN_RIGHT: usize = 4107;
const RIGHT_GO: usize = 4108;
const RIGHT_UP: usize = 4109;
const REFRESH: usize = 4110;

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
    History,
}

struct Workspace {
    right: HWND,
    address: HWND,
    chrome: HWND,
    tabs: Vec<Hist>,
    active: usize,
    filter: Option<String>,
    type_edits: [HWND; 2],
    type_open: [bool; 2],
    type_base: [Option<Vec<Row>>; 2],
    bars: [HWND; 2],
    favorites: Vec<RECT>,
    favorite_scroll: i32,
    favorite_max_scroll: i32,
    favorite_press: Option<(usize, POINT)>,
    favorite_edit: Option<(HWND, u64)>,
    dir: PathBuf,
    files: Vec<(PathBuf, bool)>,
    file_rows: Vec<Row>,
    sort: (usize, bool),
    shortcuts: Vec<Shortcut>,
    group: [u64; 2],
    visible: [Vec<u64>; 2],
    drag: Option<(usize, usize)>,
    active_right: bool,
    frames: [RECT; 2],
    splitters: [HWND; 2],
    hover_splitter: HWND,
    width_dip: i32,
    rail_text: usize,
    rail_icon: i32,
    rail_rows: Vec<RailRow>,
    rail_hot: Option<usize>,
    rail_colors: std::collections::BTreeMap<String, usize>,
    drives: Vec<PathBuf>,
    visits: Vec<PathBuf>,
    resizing: Option<(i32, i32)>,
}

thread_local! { static WORK: RefCell<Option<Workspace>> = const { RefCell::new(None) }; }

fn with<T>(f: impl FnOnce(&Workspace) -> T) -> Option<T> {
    WORK.with_borrow(|w| w.as_ref().map(f))
}

fn update<T>(f: impl FnOnce(&mut Workspace) -> T) -> Option<T> {
    WORK.with_borrow_mut(|w| w.as_mut().map(f))
}

pub fn pref(key: &str) -> Option<String> {
    fs::read_to_string(place_file().with_file_name(key)).ok()
}

pub unsafe fn save_pref(h: HWND, key: &str, value: &str) -> bool {
    let path = place_file().with_file_name(key);
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let result = fs::create_dir_all(path.parent().unwrap()).and_then(|_| fs::write(&temp, value))
        .and_then(|_| fs::rename(&temp, &path));
    if let Err(err) = result {
        let _ = fs::remove_file(temp);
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

unsafe extern "system" fn rail_mouse(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TRACKMOUSEEVENT, TME_LEAVE, TrackMouseEvent};
    if matches!(m, WM_MOUSEMOVE | WM_MOUSELEAVE) {
        let hot = if m == WM_MOUSEMOVE {
            let mut hit: LVHITTESTINFO = std::mem::zeroed();
            hit.pt.x = lp as i16 as i32;
            hit.pt.y = (lp >> 16) as i16 as i32;
            usize::try_from(put(h, LVM_HITTEST, 0, &mut hit as *mut _ as isize)).ok()
        } else { None };
        if update(|w| std::mem::replace(&mut w.rail_hot, hot)).is_some_and(|old| old != hot) {
            if hot.is_some() {
                let mut event = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                TrackMouseEvent(&mut event);
            }
            InvalidateRect(h, ptr::null(), 0);
        }
    }
    DefSubclassProc(h, m, wp, lp)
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
            let owner_side = with(|w| h == w.splitters[1]).unwrap_or(false);
            let pane_active = with(|w| w.active_right == owner_side).unwrap_or(false);
            let line = if pane_active { mix(ui::pal().line, ui::pal().accent, 0.60) } else { ui::pal().line };
            let blue = winrust_common::style::rgb(126, 182, 244);
            let color = if active { mix(line, blue, 0.86) } else if hot { mix(line, blue, 0.58) } else { line };
            let x = if owner_side { 0 } else { (r.right - 1).max(0) };
            ui::fill(dc, RECT { left: x, right: x + 1, top: 0, bottom: r.bottom }, color, 0);
            EndPaint(h, &ps);
            0
        }
        WM_SETCURSOR => { SetCursor(LoadCursorW(ptr::null_mut(), IDC_SIZEWE)); 1 }
        WM_LBUTTONDOWN => {
            let mut p: POINT = std::mem::zeroed();
            if GetCursorPos(&mut p) != 0 {
                update(|w| w.resizing = Some((p.x, w.width_dip)));
                SetCapture(h);
                InvalidateRect(h, ptr::null(), 0);
            }
            0
        }
        WM_MOUSEMOVE if GetCapture() == h => {
            track_splitter(h);
            let mut p: POINT = std::mem::zeroed();
            if GetCursorPos(&mut p) != 0 {
                if let Some(Some((old, next))) = with(|w| w.resizing.map(|(start, width)| {
                    let direction = if h == w.splitters[0] { -1 } else { 1 };
                    let dx = ((p.x - start) * 200 / ui::sc(100).max(1)) * direction;
                    let next = (width + dx).clamp(24, 240);
                    (w.width_dip, next)
                })) {
                    if next != old {
                        update(|w| w.width_dip = next);
                        relayout(owner);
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
            update(|w| w.resizing = None);
            ReleaseCapture();
            if let Some(width) = with(|w| w.width_dip) { save_pref(owner, "rail-width.txt", &width.to_string()); }
            0
        }
        WM_CAPTURECHANGED => { update(|w| w.resizing = None); InvalidateRect(h, ptr::null(), 0); 0 }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

pub unsafe fn relayout(h: HWND) {
    let mut r: RECT = std::mem::zeroed();
    if GetClientRect(h, &mut r) != 0 {
        layout(r.right, r.bottom);
        InvalidateRect(h, ptr::null(), 0);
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

pub unsafe fn init(h: HWND, dir: PathBuf) {
    let right = child(h, "SysListView32", "", WS_TABSTOP | LVS_REPORT | LVS_SINGLESEL | LVS_SHAREIMAGELISTS | LVS_EDITLABELS, 0);
    put(right, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
    col(right, 0, "名称", ui::sc(270), false);
    col(right, 1, "修改日期", ui::sc(100), false);
    col(right, 2, "类型", 0, false);
    col(right, 3, "大小", ui::sc(66), true);
    ui::compact_columns(right);
    let left = ST.with_borrow(|st| st.list);
    put(right, LVM_SETIMAGELIST, LVSIL_SMALL as usize, put(left, LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0));
    let middle = child(h, "SysListView32", "", WS_TABSTOP | LVS_REPORT | LVS_NOCOLUMNHEADER | LVS_SINGLESEL | LVS_EDITLABELS, 0);
    let rail_styles = LVS_EX_INFOTIP | LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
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
    RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(splitter), hInstance: GetModuleHandleW(ptr::null()),
        lpszClassName: name.as_ptr(), hCursor: LoadCursorW(ptr::null_mut(), IDC_SIZEWE), ..std::mem::zeroed() });
    let splitters = [child(h, "RxSplit", "", 0, 0), child(h, "RxSplit", "", 0, 0)];
    let rail_text = pref("rail-text.txt").and_then(|s| s.trim().parse::<usize>().ok()).filter(|v| *v < 3).unwrap_or(0);
    let rail_icon = pref("rail-icon.txt").and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|n| matches!(n, 16 | 32)).unwrap_or(16);
    let rail_colors = pref("rail-colors.txt").unwrap_or_default().lines().filter_map(|line| {
        let (key, value) = line.split_once('\t')?;
        let value = value.parse::<usize>().ok()?;
        (value > 0 && value < RAIL_COLORS.len()).then(|| (key.to_owned(), value))
    }).collect();
    let visits = pref("folder-history.txt").unwrap_or_default().lines()
        .filter(|s| !s.is_empty()).take(40).map(PathBuf::from).collect();
    let width_dip = pref("rail-width.txt").and_then(|s| s.trim().parse::<i32>().ok()).unwrap_or(64).clamp(24, 240);
    let left_chrome = ST.with_borrow(|st| st.tab);
    let type_edits = [left_chrome, chrome].map(|bar| {
        let input = child(bar, "EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32, 0);
        put(input, WM_SETFONT, ui::font(13, 400, ui::ui_face()) as usize, 1);
        put(input, EM_SETCUEBANNER, 1, w("筛选当前文件夹").as_ptr() as isize);
        ShowWindow(input, SW_HIDE);
        input
    });
    WORK.set(Some(Workspace {
        right, address, chrome, tabs: vec![Hist::default()], active: 0, filter: None, type_edits, type_open: [false; 2], type_base: Default::default(), bars: [middle, bottom],
        favorites: Vec::new(), favorite_scroll: 0, favorite_max_scroll: 0, favorite_press: None, favorite_edit: None, dir: PathBuf::new(),
        files: Vec::new(), file_rows: Vec::new(), sort: default_sort(), shortcuts: read(), group: [0; 2], visible: Default::default(), drag: None, active_right: false, frames: Default::default(), splitters, hover_splitter: ptr::null_mut(), width_dip, rail_text, rail_icon, rail_rows: Vec::new(), rail_hot: None, rail_colors, drives: drive_paths(), visits, resizing: None,
    }));
    ui::style_list(right);
    for target in [right, middle, bottom] { let _ = sh::register_drop(target, h as isize); }
    style_rail();
    open_right(h, dir, true);
    refresh_bars();
}

pub unsafe fn layout(cw: i32, ch: i32) -> bool {
    let Some((right, chrome, bars, splitters, width)) =
        with(|w| (w.right, w.chrome, w.bars, w.splitters, w.width_dip)) else { return false };
    let middle = ui::sc(width).min(cw / 3);
    let left = ((cw - middle) / 2).max(0);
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
    let frame = |l, r| RECT { left: l, top: margin, right: r, bottom: (split - margin).max(margin) };
    let frames = [frame(margin, left), frame(x, cw - margin)];
    update(|w| w.frames = frames);
    let inset = ui::sc(3);
    let l = frames[0];
    ui::layout_children_at(l.left + inset, l.top + inset,
        l.right - l.left - 2 * inset, l.bottom - l.top - 2 * inset, false);
    let move_to = |h, x, y, w: i32, ht: i32| { MoveWindow(h, x, y, w.max(0), ht.max(0), 1); };
    let r = frames[1];
    move_to(chrome, r.left + inset, r.top + inset, r.right - r.left - 2 * inset, list_top);
    ui::place_edit(chrome);
    move_to(right, r.left + inset, r.top + inset + list_top, r.right - r.left - 2 * inset,
        r.bottom - r.top - 2 * inset - list_top);
    ui::fit_columns(right);
    let rail_top = margin + inset + ui::sc(8);
    SetWindowPos(bars[0], ptr::null_mut(), left, rail_top, middle, (split - rail_top).max(0), SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS);
    ui::fit_rail_columns(bars[0]);
    use windows_sys::Win32::Graphics::Gdi::{RedrawWindow, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW};
    RedrawWindow(bars[0], ptr::null(), ptr::null_mut(), RDW_ERASE | RDW_INVALIDATE | RDW_UPDATENOW);
    let grip = 6;
    for (grip_hwnd, px) in splitters.into_iter().zip([left - grip, x]) {
        SetWindowPos(grip_hwnd, HWND_TOP, px, margin + 4, grip, (split - 2 * margin - 8).max(0), SWP_NOACTIVATE);
    }
    move_to(bars[1], pad, split, fw, foot);
    InvalidateRect(bars[1], ptr::null(), 1);
    true
}

pub unsafe fn focus_pane(h: HWND, right: bool) {
    if update(|w| std::mem::replace(&mut w.active_right, right)).is_some_and(|was| was != right) {
        InvalidateRect(h, ptr::null(), 0);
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
            ui::fill(dc, r, tint, ui::sc(9));
            r.left += 1; r.top += 1; r.right -= 1; r.bottom -= 1;
            ui::fill(dc, r, ui::pal().bg, ui::sc(8));
        }
    }
}

thread_local! { static RAIL_FONT: std::cell::Cell<isize> = const { std::cell::Cell::new(0) }; }

const RAIL_COLORS: [(&str, u32); 7] = [
    ("默认", 0), ("蓝色", 0x00f1a170), ("绿色", 0x0087d577), ("橙色", 0x0058b9ff),
    ("红色", 0x007b78f8), ("紫色", 0x00ee98c5), ("青色", 0x00ddd66f),
];

fn rail_color_key(row: usize) -> Option<String> {
    with(|w| match w.rail_rows.get(row)? {
        RailRow::Shortcut(id) => Some(format!("shortcut:{id}")),
        RailRow::Place(s) => Some(format!("path:{}", s.path.as_ref()?.to_string_lossy().to_lowercase())),
        RailRow::History => Some("history".into()),
        RailRow::Parent => Some("parent".into()),
    }).flatten()
}

unsafe fn set_rail_color(h: HWND, key: String, value: usize) {
    let Some(mut next) = with(|w| w.rail_colors.clone()) else { return };
    if value == 0 { next.remove(&key); } else { next.insert(key, value); }
    let content = next.iter().map(|(key, value)| format!("{key}\t{value}\n")).collect::<String>();
    if save_pref(h, "rail-colors.txt", &content) {
        if let Some(rail) = update(|w| { w.rail_colors = next; w.bars[0] }) {
            InvalidateRect(rail, ptr::null(), 0);
        }
    }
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
}

unsafe fn chip(dc: HDC, mut rect: RECT, entry: Option<&Shortcut>, mode: usize, icon_px: i32, selected: bool, wrap: bool, rail: bool, color: Option<u32>, symbol: Option<&str>) {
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
    if let Some(symbol) = symbol {
        ui::text(dc, symbol, icon, color.unwrap_or(ui::pal().dim), DT_CENTER);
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
    } else if folder {
        let gold = color.unwrap_or_else(|| winrust_common::style::rgb(251, 192, 74));
        ui::fill(dc, RECT { left: icon.left, top: iy - iw * 3 / 8, right: icon.left + iw * 2 / 5, bottom: iy + 1 }, gold, ui::sc(2));
        ui::fill(dc, RECT { left: icon.left, top: iy - iw / 4, right: icon.right, bottom: iy + iw * 3 / 8 }, gold, ui::sc(3));
    } else {
        ui::text(dc, if entry.is_none() { "↑" } else { "▤" }, icon, ui::pal().dim, DT_CENTER);
    }
    if icon_only { return; }
    if !rail { rect.left += ui::sc(3); rect.right -= ui::sc(5); }
    if mode == 0 { rect.top = icon.bottom; }
    else if mode == 1 { rect.right = icon.left - if rail { 0 } else { ui::sc(4) }; }
    else { rect.left = icon.right + if rail { 0 } else { ui::sc(6) }; }
    if mode == 0 {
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
    let history = matches!(model, Some(RailRow::History));
    let entry = match &model {
        Some(RailRow::Place(p)) => Some(p.clone()),
        Some(RailRow::History) => Some(Shortcut {
            id: 0, parent: 0, shelf: 0, label: "访问历史".into(), path: None, folder_icon: false,
        }),
        _ => shortcut(0, row),
    };
    let rect = data.nmcd.rc;
    let (mode, icon, hot) = with(|w| (w.rail_text, w.rail_icon, w.rail_hot == Some(row))).unwrap_or((0, 16, false));
    let color = rail_color_key(row).and_then(|key| with(|w| w.rail_colors.get(&key).copied()).flatten())
        .and_then(|i| RAIL_COLORS.get(i)).map(|(_, c)| *c);
    let font = ui::font(11, 400, ui::ui_face());
    let old = SelectObject(data.nmcd.hdc, font as _);
    chip(data.nmcd.hdc, rect, entry.as_ref(), mode, icon, hot, false, true, color, history.then_some("◷"));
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
    let (mut x, mut y, mut line) = (0, gap, base);
    let rects = names.into_iter().map(|name| {
        let mut size: RECT = std::mem::zeroed();
        let title = w(&name);
        DrawTextW(dc, title.as_ptr(), -1, &mut size, DT_CALCRECT | DT_NOPREFIX);
        let natural = size.right + pad;
        let item_w = natural.min(width.max(1)).max(1);
        if x > 0 && x + item_w > width {
            x = 0;
            y += line + gap;
            line = base;
        }
        let height = if natural > width {
            let mut rect = RECT { left: 0, top: 0, right: (item_w - pad).max(1), bottom: 0 };
            DrawTextW(dc, title.as_ptr(), -1, &mut rect, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
            (rect.bottom + ui::sc(11)).max(base)
        } else { base };
        let r = RECT { left: x, top: y, right: x + item_w, bottom: y + height };
        line = line.max(height);
        x += item_w + gap;
        r
    }).collect();
    SelectObject(dc, old);
    DeleteObject(font as _);
    ReleaseDC(hwnd, dc);
    (rects, y + line + gap)
}

fn favorite_hit(x: i32, y: i32) -> Option<usize> {
    with(|w| {
        let y = y + w.favorite_scroll;
        w.favorites.iter().position(|r| r.left <= x && x < r.right && r.top <= y && y < r.bottom)
    }).flatten()
}

unsafe extern "system" fn favorites_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let owner = GetParent(h);
    let x = lp as i16 as i32;
    let y = (lp >> 16) as i16 as i32;
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(h, &mut ps);
            let mut cr: RECT = std::mem::zeroed();
            GetClientRect(h, &mut cr);
            ui::fill(dc, cr, ui::pal().bg, 0);
            let font = ui::font(12, 400, ui::ui_face());
            let old = SelectObject(dc, font as _);
            if let Some((rects, scroll, pressed)) = with(|w| (w.favorites.clone(), w.favorite_scroll, w.favorite_press)) {
                for (i, mut r) in rects.into_iter().enumerate() {
                    r.top -= scroll;
                    r.bottom -= scroll;
                    if r.bottom < 0 || r.top >= cr.bottom { continue; }
                    let entry = shortcut(1, i);
                    chip(dc, r, entry.as_ref(), 2, 16, pressed.is_some_and(|(row, _)| row == i), r.bottom-r.top > ui::sc(28), false, None, None);
                }
            }
            SelectObject(dc, old);
            DeleteObject(font as _);
            EndPaint(h, &ps);
            0
        }
        WM_ERASEBKGND => 1,
        WM_LBUTTONDOWN => {
            if let Some(row) = favorite_hit(x, y) {
                SetFocus(h);
                SetCapture(h);
                update(|w| w.favorite_press = Some((row, POINT { x, y })));
                InvalidateRect(h, ptr::null(), 0);
            }
            0
        }
        WM_LBUTTONUP => {
            if let Some(Some((row, start))) = update(|w| w.favorite_press.take()) {
                ReleaseCapture();
                if (x-start.x).abs() + (y-start.y).abs() <= ui::sc(5) {
                    if favorite_hit(x,y) == Some(row) { open_shortcut(owner, 1, row, false); }
                } else {
                    let mut pt = POINT { x, y };
                    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
                    ClientToScreen(h, &mut pt);
                    reorder_at(owner, 1, row, pt);
                }
                InvalidateRect(h, ptr::null(), 0);
            }
            0
        }
        WM_CAPTURECHANGED => {
            update(|w| w.favorite_press = None);
            InvalidateRect(h, ptr::null(), 0);
            0
        }
        WM_RBUTTONUP => {
            let mut pt = POINT { x, y };
            use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
            ClientToScreen(h, &mut pt);
            menu_at(owner, 1, favorite_hit(x,y), pt);
            0
        }
        WM_MOUSEWHEEL => {
            let dy = (wp >> 16) as i16 as i32;
            update(|w| w.favorite_scroll = (w.favorite_scroll - dy.signum() * ui::sc(33)).clamp(0, w.favorite_max_scroll));
            InvalidateRect(h, ptr::null(), 0);
            0
        }
        WM_CTLCOLOREDIT => {
            SetTextColor(wp as _, ui::pal().text);
            SetBkColor(wp as _, ui::pal().bg);
            GetClassLongPtrW(owner, GCLP_HBRBACKGROUND) as LRESULT
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

unsafe fn start_favorite_rename(owner: HWND, row: usize) {
    let Some(s) = shortcut(1, row) else { return };
    let Some((parent, Some(rect), scroll)) = with(|w| (w.bars[1], w.favorites.get(row).copied(), w.favorite_scroll)) else { return };
    end_favorite_rename(owner, false);
    let edit = child(parent, "EDIT", &s.label, WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32, 0);
    MoveWindow(edit, rect.left, rect.top - scroll, rect.right - rect.left, rect.bottom - rect.top, 1);
    update(|w| w.favorite_edit = Some((edit, s.id)));
    SetFocus(edit);
    put(edit, EM_SETSEL, 0, -1);
}

unsafe fn end_favorite_rename(owner: HWND, commit: bool) {
    let Some(Some((edit, id))) = update(|w| w.favorite_edit.take()) else { return };
    if commit {
        let mut buf = vec![0; GetWindowTextLengthW(edit) as usize + 1];
        let n = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        let name = field(&String::from_utf16_lossy(&buf[..n.max(0) as usize])).trim().to_owned();
        if !name.is_empty() {
            update(|w| if let Some(s) = w.shortcuts.iter_mut().find(|s| s.id == id) { s.label = name; });
            save(owner);
        }
    }
    DestroyWindow(edit);
    refresh_bars();
}

pub fn right_dir() -> Option<PathBuf> { with(|w| w.dir.clone()) }

unsafe fn item(list: HWND, row: usize, name: &str, image: Option<i32>) {
    let mut name = w(name);
    let mut it: LVITEMW = std::mem::zeroed();
    it.mask = LVIF_TEXT | image.map_or(0, |_| LVIF_IMAGE);
    it.iItem = row as i32;
    it.iImage = image.unwrap_or(0);
    it.pszText = name.as_mut_ptr();
    put(list, LVM_INSERTITEMW, 0, &it as *const _ as isize);
}

pub fn type_edit(chrome: HWND) -> Option<HWND> {
    let pane = usize::from(is_chrome(chrome));
    with(|w| w.type_open[pane].then_some(w.type_edits[pane])).flatten()
}

pub fn discard_type_filter(pane: usize) {
    let Some(Some(edit)) = update(|w| {
        w.type_base[pane] = None;
        std::mem::replace(&mut w.type_open[pane], false).then_some(w.type_edits[pane])
    }) else { return };
    unsafe {
        ShowWindow(edit, SW_HIDE);
        let chrome = GetParent(edit);
        ui::place_edit(chrome);
        InvalidateRect(chrome, ptr::null(), 0);
    }
}

pub unsafe fn start_type(h: HWND, pane: usize, c: WPARAM) -> bool {
    let dir = if pane == 0 { cur_dir() } else { right_dir().unwrap_or_default() };
    if is_pc(&dir) || dir.as_os_str().is_empty() { return false; }
    let Some(edit) = with(|w| w.type_edits[pane]) else { return false };
    if !with(|w| w.type_open[pane]).unwrap_or(false) {
        let base = if pane == 0 { ST.with_borrow(|st| st.rows.clone()) }
            else { with(|w| w.file_rows.clone()).unwrap_or_default() };
        SetWindowTextW(edit, w("").as_ptr());
        update(|w| { w.type_open[pane] = true; w.type_base[pane] = Some(base); });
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

fn matches_terms(name: &str, query: &str) -> bool {
    let name = name.to_lowercase();
    query.split_whitespace().all(|term| name.contains(term))
}

unsafe fn apply_typed_filter(pane: usize, query: &str) {
    let Some(mut rows) = with(|w| w.type_base[pane].clone()).flatten() else { return };
    let query = query.to_lowercase();
    if !query.trim().is_empty() { rows.retain(|r| !r.hdr && matches_terms(&r.name, &query)); }
    if pane == 0 {
        let dir = cur_dir();
        folder_sizes::populate(&dir, &mut rows);
        let list = ST.with_borrow_mut(|st| { st.rows = rows; st.list });
        let n = ST.with_borrow(|st| st.rows.len());
        let clear = LVITEMW { stateMask: LVIS_SELECTED | LVIS_FOCUSED, ..std::mem::zeroed() };
        put(list, LVM_SETITEMSTATE, usize::MAX, &clear as *const _ as isize);
        put(list, LVM_SETITEMCOUNT, n, 0);
        InvalidateRect(list, ptr::null(), 1);
    } else {
        let Some((list, dir)) = with(|w| (w.right, w.dir.clone())) else { return };
        folder_sizes::populate(&dir, &mut rows);
        replace_right_rows(list, &dir, rows);
    }
}

pub unsafe fn filter_command(input: HWND, code: u16) -> bool {
    let Some(pane) = with(|w| w.type_edits.iter().position(|&x| x == input)).flatten() else { return false };
    if code == EN_CHANGE as u16 && with(|w| w.type_open[pane]).unwrap_or(false) {
        let mut text = vec![0; GetWindowTextLengthW(input) as usize + 1];
        let n = GetWindowTextW(input, text.as_mut_ptr(), text.len() as i32);
        apply_typed_filter(pane, &String::from_utf16_lossy(&text[..n.max(0) as usize]));
    }
    true
}

pub unsafe fn close_type_filter(pane: usize) -> bool {
    if !with(|w| w.type_open[pane]).unwrap_or(false) { return false; }
    apply_typed_filter(pane, "");
    discard_type_filter(pane);
    let list = if pane == 0 { ST.with_borrow(|st| st.list) } else { with(|w| w.right).unwrap_or_default() };
    SetFocus(list);
    true
}

unsafe fn select_filtered(pane: usize) {
    let list = if pane == 0 { ST.with_borrow(|st| st.list) } else { with(|w| w.right).unwrap_or_default() };
    SetFocus(list);
    if put(list, LVM_GETITEMCOUNT, 0, 0) > 0 {
        let it = LVITEMW { state: LVIS_SELECTED | LVIS_FOCUSED, stateMask: LVIS_SELECTED | LVIS_FOCUSED, ..std::mem::zeroed() };
        put(list, LVM_SETITEMSTATE, 0, &it as *const _ as isize);
        put(list, LVM_ENSUREVISIBLE, 0, 0);
    }
}

pub fn default_sort() -> (usize, bool) {
    pref("default-sort.txt").as_deref().and_then(parse_sort).unwrap_or((1, false))
}

pub unsafe fn set_default_sort(h: HWND, col: usize, asc: bool) {
    if !save_pref(h, "default-sort.txt", &format!("{col} {}", u8::from(asc))) { return; }
    SORT_COL.store(col, Relaxed);
    SORT_ASC.store(asc, Relaxed);
    update(|w| w.sort = (col, asc));
    let left = ST.with_borrow(|st| st.list);
    InvalidateRect(put(left, LVM_GETHEADER, 0, 0) as HWND, ptr::null(), 1);
    if let Some(right) = with(|w| w.right) {
        InvalidateRect(put(right, LVM_GETHEADER, 0, 0) as HWND, ptr::null(), 1);
    }
    reload(h);
    if let Some(dir) = right_dir() { load_right(h, dir, false, filter()); }
    InvalidateRect(h, ptr::null(), 0);
}

pub fn right_sort() -> (usize, bool) { with(|w| w.sort).unwrap_or((0, true)) }

pub fn redraw_right_list() {
    if let Some(list) = with(|w| w.right) {
        unsafe { InvalidateRect(list, ptr::null(), 0); }
    }
}

pub fn right_size(name: &str, bytes: Option<u64>) {
    let Some((list, row)) = update(|w| {
        let row = w.file_rows.iter_mut().position(|r| {
            if r.dir && r.name == name { if let Some(n) = bytes { r.size = n; } true } else { false }
        });
        (w.right, row)
    }) else { return };
    if let Some(i) = row { put(list, LVM_REDRAWITEMS, i, i as isize); }
}

pub fn right_row(i: usize) -> Option<(String, bool, u64, u64, i32, bool)> {
    update(|w| {
        let r = w.file_rows.get_mut(i)?;
        if r.icon < 0 { r.icon = icon_of(&w.dir.join(&r.name), r.dir); }
        Some((r.name.clone(), r.dir, r.time, r.size, r.icon, false))
    }).flatten()
}

pub unsafe fn redraw_chrome() {
    if let Some(chrome) = with(|w| w.chrome) {
        ui::place_edit(chrome);
        InvalidateRect(chrome, ptr::null(), 0);
    }
}

pub fn is_chrome(h: HWND) -> bool { with(|w| w.chrome == h).unwrap_or(false) }

pub fn chrome_snapshot() -> Option<(Vec<String>, usize, bool, bool, bool, HWND, PathBuf)> {
    with(|w| {
        let hist = &w.tabs[w.active];
        (w.tabs.iter().map(|t| t.v.get(t.pos).map_or_else(|| "新标签页".to_string(), label)).collect(),
            w.active, hist.pos > 0, hist.pos + 1 < hist.v.len(), false, w.address, w.dir.clone())
    })
}

pub fn filter() -> Option<String> { with(|w| w.filter.clone()).flatten() }

pub unsafe fn focus_address(search: bool) {
    if let Some((chrome, edit)) = with(|w| (w.chrome, w.address)) {
        ui::place_edit(chrome);
        ShowWindow(edit, SW_SHOW);
        SetFocus(edit);
        if search {
            SetWindowTextW(edit, w("? ").as_ptr());
            put(edit, EM_SETSEL, 2, 2);
        } else {
            put(edit, EM_SETSEL, 0, -1);
        }
    }
}

pub unsafe fn chrome_action(h: HWND, action: usize, idx: usize) {
    match action {
        1..=5 => {
            let Some(dir) = update(|w| match action {
                1 if idx < w.tabs.len() => { w.active = idx; w.tabs[idx].v.get(w.tabs[idx].pos).cloned() }
                2 if idx < w.tabs.len() && w.tabs.len() > 1 => {
                    w.tabs.remove(idx);
                    if w.active > idx || w.active == w.tabs.len() { w.active -= 1; }
                    let t = &w.tabs[w.active]; t.v.get(t.pos).cloned()
                }
                3 => {
                    let mut tab = Hist::default();
                    tab.visit(w.dir.clone());
                    w.tabs.push(tab);
                    w.active = w.tabs.len() - 1;
                    Some(w.dir.clone())
                }
                4 => w.tabs[w.active].back(),
                5 => w.tabs[w.active].forward(),
                _ => None,
            }).flatten() else { return };
            open_right(h, dir, false);
        }
        6 => right_action(h, RIGHT_UP),
        7 => right_action(h, REFRESH),
        8 => if let Some(list) = with(|w| w.right) {
            let mode = put(list, LVM_GETVIEW, 0, 0);
            put(list, LVM_SETVIEW, if mode == LV_VIEW_DETAILS as isize { LV_VIEW_LIST } else { LV_VIEW_DETAILS } as usize, 0);
        },
        9 => { start_type(h, 1, 0); },
        10..=14 if !right_dir().is_some_and(|p| is_pc(&p)) => {
            let Some(list) = with(|w| w.right) else { return };
            let row = put(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
            match action {
                10 | 11 => if let Some((p, _)) = picked_right(row as usize) { let _ = sh::clip_set(h, &[p], action == 10); },
                12 => if let Some(dir) = right_dir() { paste(h, &dir); right_action(h, REFRESH); },
                13 => if row >= 0 { SetFocus(list); put(list, LVM_EDITLABELW, row as usize, 0); },
                14 => if let (Some((p, _)), Some(dir)) = (picked_right(row as usize), right_dir()) {
                    let _ = sh::fileop(h, sh::Op::Delete, &[p], &dir);
                    right_action(h, REFRESH);
                },
                _ => {}
            }
        }
        _ => {}
    }
}

pub unsafe fn open_right(h: HWND, dir: PathBuf, quiet: bool) {
    load_right(h, dir, quiet, None);
}
unsafe fn load_right(h: HWND, dir: PathBuf, quiet: bool, query: Option<String>) {
    let dir = if is_pc(&dir) { PathBuf::from(THIS_PC) } else { dir };
    let changed = right_dir().as_ref() != Some(&dir);
    let mut rows = if is_pc(&dir) { drive_rows() } else {
        let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) => {
            if !quiet { warn(h, &format!("无法打开目录：{err}")); }
            return;
        }
    };
        let mut rows: Vec<Row> = entries.flatten().filter(|e|
        query.as_ref().is_none_or(|q| e.file_name().to_string_lossy().to_lowercase().contains(q))
    ).map(|entry| {
        let meta = entry.metadata().ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        Row {
            name: entry.file_name().to_string_lossy().into_owned(),
            dir: is_dir,
            size: meta.as_ref().map_or(0, |m| m.file_size()),
            time: meta.as_ref().map_or(0, |m| m.last_write_time()),
            icon: -1, thumb: -2, hdr: false,
        }
    }).collect();
        let (sort, asc) = right_sort();
        sort_rows(&mut rows, sort, asc);
        rows
    };
    folder_sizes::new_listing(1);
    folder_sizes::populate(&dir, &mut rows);
    discard_type_filter(1);
    let Some((list, address, chrome)) = with(|w| (w.right, w.address, w.chrome)) else { return };
    update(|w| {
        w.tabs[w.active].visit(dir.clone());
        w.dir = dir.clone();
        w.filter = query;
    });
    replace_right_rows(list, &dir, rows);
    SetWindowTextW(address, w(&dir.to_string_lossy()).as_ptr());
    InvalidateRect(chrome, ptr::null(), 0);
    if changed { record_visit(&dir); }
    put(list, WM_SETREDRAW, 1, 0);
    InvalidateRect(list, ptr::null(), 1);
}

unsafe fn replace_right_rows(list: HWND, dir: &Path, rows: Vec<Row>) {
    let files = rows.iter().map(|r| (dir.join(&r.name), r.dir)).collect();
    put(list, WM_SETREDRAW, 0, 0);
    put(list, LVM_DELETEALLITEMS, 0, 0);
    for (i, row) in rows.iter().enumerate() { item(list, i, &row.name, None); }
    update(|w| { w.files = files; w.file_rows = rows; });
    put(list, WM_SETREDRAW, 1, 0);
    InvalidateRect(list, ptr::null(), 1);
}

fn rail_place(path: PathBuf, name: String) -> RailRow {
    RailRow::Place(Shortcut { id: 0, parent: 0, shelf: 0, label: name, path: Some(path), folder_icon: true })
}

unsafe fn refresh_rail() {
    let Some((list, items)) = with(|w| {
        let mut items = vec![rail_place(PathBuf::from(THIS_PC), "此电脑".into()), RailRow::History];
        items.extend(w.drives.iter().map(|p| rail_place(p.clone(), p.to_string_lossy().trim_end_matches('\\').to_owned())));
        if w.group[0] != 0 { items.push(RailRow::Parent); }
        items.extend(w.visible[0].iter().copied().filter(|id| *id != 0).map(RailRow::Shortcut));
        (w.bars[0], items)
    }) else { return };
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
            RailRow::History => "访问历史".into(),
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
    let Some(Some((rail, contents))) = update(|w| {
        let same = |p: &Path| p.to_string_lossy().eq_ignore_ascii_case(&dir.to_string_lossy());
        if w.visits.first().is_some_and(|p| same(p)) { return None; }
        w.visits.retain(|p| !same(p));
        w.visits.insert(0, dir.to_path_buf());
        w.visits.truncate(40);
        let contents = w.visits.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
        Some((w.bars[0], contents))
    }) else { return };
    unsafe {
        save_pref(GetParent(rail), "folder-history.txt", &contents);
        refresh_rail();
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
            if let Some((list, Some(row))) = with(|w| (w.bars[shelf], if shelf == 0 {
                w.rail_rows.iter().position(|row| matches!(row, RailRow::Shortcut(v) if *v == id))
            } else { w.visible[shelf].iter().position(|v| *v == id) })) {
                if shelf == 1 { start_favorite_rename(h, row); }
                else { SetFocus(list); put(list, LVM_EDITLABELW, row, 0); }
            }
        }
    } else { refresh_bars(); }
}

unsafe fn favorite_group_menu(h: HWND, group: u64, point: POINT, right: bool) {
    fn append(parent: HMENU, group: u64, all: &[Shortcut], commands: &mut Vec<Shortcut>) {
        for item in all.iter().filter(|s| s.shelf == 1 && s.parent == group) {
            unsafe {
                if item.path.is_some() {
                    commands.push(item.clone());
                    AppendMenuW(parent, MF_STRING, commands.len(), w(&item.label).as_ptr());
                } else {
                    let menu = CreatePopupMenu();
                    append(menu, item.id, all, commands);
                    AppendMenuW(parent, MF_POPUP, menu as usize, w(&item.label).as_ptr());
                }
            }
        }
    }
    let items = with(|w| w.shortcuts.clone()).unwrap_or_default();
    let popup = CreatePopupMenu();
    let mut commands = Vec::new();
    append(popup, group, &items, &mut commands);
    if !commands.is_empty() { AppendMenuW(popup, MF_SEPARATOR, 0, ptr::null()); }
    let manage = commands.len() + 1;
    AppendMenuW(popup, MF_STRING, manage, w("管理此收藏组").as_ptr());
    let picked = TrackPopupMenu(popup, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, 0, h, ptr::null()) as usize;
    DestroyMenu(popup);
    if picked == manage {
        update(|w| w.group[1] = group);
        refresh_bars();
    } else if let Some(path) = picked.checked_sub(1).and_then(|i| commands.get(i)).and_then(|s| s.path.clone()) {
        if path.is_dir() {
            if right { open_right(h, path, false); } else { load(h, path); }
        } else if path.is_file() {
            ShellExecuteW(h, ptr::null(), w(&path.to_string_lossy()).as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL);
        } else { warn(h, "快捷项的目标已不存在"); }
    }
}

pub unsafe fn open_history_path(h: HWND, path: PathBuf) {
    if !path.is_dir() { warn(h, "此历史目录当前不可访问"); return; }
    if with(|w| w.active_right).unwrap_or(false) { open_right(h, path, false); }
    else { load(h, path); }
}

unsafe fn open_shortcut(h: HWND, shelf: usize, row: usize, right: bool) {
    if shelf == 0 && with(|w| matches!(w.rail_rows.get(row), Some(RailRow::History))).unwrap_or(false) {
        if let Some((rail, paths)) = with(|w| (w.bars[0], w.visits.clone())) {
            rail_history::show(h, rail, row, paths);
        }
        return;
    }
    if shelf == 0 && let Some(RailRow::Place(entry)) = with(|w| w.rail_rows.get(row).cloned()).flatten() {
        if let Some(path) = entry.path {
            if !is_pc(&path) && !path.is_dir() { warn(h, "此目录当前不可访问"); return; }
            if right || with(|w| w.active_right).unwrap_or(false) { open_right(h, path, false); }
            else { load(h, path); }
        }
        return;
    }
    if let Some(entry) = shortcut(shelf, row) {
        if let Some(path) = entry.path {
            if path.is_dir() {
                if right { open_right(h, path, false); } else { load(h, path); }
            } else if path.is_file() {
                ShellExecuteW(h, ptr::null(), w(&path.to_string_lossy()).as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL);
            } else {
                warn(h, "快捷项的目标已不存在");
            }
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

unsafe fn menu_at(h: HWND, shelf: usize, row: Option<usize>, pt: POINT) {
    let valid = row.and_then(|r| shortcut(shelf, r));
    let color_key = if shelf == 0 { row.and_then(rail_color_key) } else { None };
    let m = CreatePopupMenu();
    let add = |id, s: &str| { AppendMenuW(m, MF_STRING, id, w(s).as_ptr()); };
    add(GROUP, "新建收藏目录");
    if with(|w| w.group[shelf] != 0) == Some(true) { add(UP, "返回上一级"); }
    if valid.is_some() {
        AppendMenuW(m, MF_SEPARATOR, 0, ptr::null());
        add(OPEN_LEFT, "在左栏打开");
        add(OPEN_RIGHT, "在右栏打开");
        add(RENAME, "重命名");
        add(REMOVE, "删除快捷项");
    }
    if shelf == 0 {
        AppendMenuW(m, MF_SEPARATOR, 0, ptr::null());
        let (mode, icon) = with(|w| (w.rail_text, w.rail_icon)).unwrap_or((0, 16));
        for (id, size, title) in [(4160, 16, "图标 16 像素"), (4161, 32, "图标 32 像素")] {
            AppendMenuW(m, MF_STRING | if icon == size { MF_CHECKED } else { 0 }, id, w(title).as_ptr());
        }
        AppendMenuW(m, MF_SEPARATOR, 0, ptr::null());
        for (i, label) in ["文字在下", "文字在左", "文字在右"].into_iter().enumerate() {
            AppendMenuW(m, MF_STRING | if mode == i { MF_CHECKED } else { 0 }, 4150 + i, w(label).as_ptr());
        }
    }
    if let Some(key) = &color_key {
        let picked = with(|w| w.rail_colors.get(key).copied().unwrap_or(0)).unwrap_or(0);
        AppendMenuW(m, MF_SEPARATOR, 0, ptr::null());
        AppendMenuW(m, MF_STRING | MF_DISABLED, 0, w("当前按钮颜色").as_ptr());
        for (i, (label, _)) in RAIL_COLORS.iter().enumerate() {
            AppendMenuW(m, MF_STRING | if i == picked { MF_CHECKED } else { 0 }, 4170 + i, w(label).as_ptr());
        }
    }
    let action = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, h, ptr::null()) as usize;
    DestroyMenu(m);
    match action {
        GROUP => add_items(h, shelf, &[PathBuf::new()], true, None),
        UP => {
            let row = if shelf == 0 { with(|w| w.rail_rows.iter().position(|row| matches!(row, RailRow::Parent))).flatten() } else { Some(0) };
            if let Some(row) = row { open_shortcut(h, shelf, row, false); }
        },
        OPEN_LEFT | OPEN_RIGHT => if let Some(row) = row { open_shortcut(h, shelf, row, action == OPEN_RIGHT); },
        RENAME => if let (Some(row), Some(list)) = (row, with(|w| w.bars[shelf])) {
            if shelf == 1 { start_favorite_rename(h, row); }
            else { SetFocus(list); put(list, LVM_EDITLABELW, row, 0); }
        },
        REMOVE => if let Some(entry) = valid { remove(h, entry); },
        4150..=4152 | 4160..=4161 => { command(h, action); },
        4170..=4176 => if let Some(key) = color_key { set_rail_color(h, key, action - 4170); },
        _ => {}
    }
}

unsafe fn remove(h: HWND, entry: Shortcut) {
    if entry.path.is_none() && MessageBoxW(h, w("删除这个收藏目录及其快捷项？磁盘文件不会被删除。").as_ptr(), w("收藏目录").as_ptr(), MB_YESNO | MB_ICONQUESTION) != IDYES { return; }
    update(|w| {
        let mut removed = vec![entry.id];
        loop {
            let extra: Vec<_> = w.shortcuts.iter().filter(|s| removed.contains(&s.parent) && !removed.contains(&s.id)).map(|s| s.id).collect();
            if extra.is_empty() { break; }
            removed.extend(extra);
        }
        w.shortcuts.retain(|s| !removed.contains(&s.id));
    });
    save(h);
    refresh_bars();
}

unsafe fn right_action(h: HWND, action: usize) {
    if action == RIGHT_GO {
        if let Some(edit) = with(|w| w.address) {
            let mut buf = vec![0u16; GetWindowTextLengthW(edit) as usize + 1];
            let n = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
            if n > 0 {
                let value = std::ffi::OsString::from_wide(&buf[..n as usize]);
                if let Some(query) = value.to_string_lossy().strip_prefix('?') {
                    if let Some(dir) = right_dir() {
                        let q = query.trim().to_lowercase();
                        load_right(h, dir, false, (!q.is_empty()).then_some(q));
                    }
                } else {
                    let path = PathBuf::from(value);
                    let path = if path.is_relative() && !is_pc(&path) { right_dir().unwrap_or_default().join(path) } else { path };
                    open_right(h, path, false);
                }
            }
            if let Some(list) = with(|w| w.right) { SetFocus(list); }
        }
    } else if let Some(dir) = right_dir() {
        if action == RIGHT_UP {
            if let Some(parent) = up_from(&dir) { open_right(h, parent, false); }
        } else { open_right(h, dir, false); }
    }
}

pub unsafe fn command(h: HWND, id: usize) -> bool {
    match id {
        RIGHT_GO | RIGHT_UP | REFRESH => right_action(h, id),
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

fn picked_right(row: usize) -> Option<(PathBuf, bool)> {
    with(|w| w.files.get(row).cloned()).flatten()
}

unsafe fn right_open(h: HWND, row: usize) {
    if let Some((path, dir)) = picked_right(row) {
        if dir { open_right(h, path, false); }
        else { ShellExecuteW(h, ptr::null(), w(&path.to_string_lossy()).as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL); }
    }
}

pub unsafe fn notify(h: HWND, hdr: &NMHDR, lp: LPARAM) -> Option<LRESULT> {
    let (right, bars) = with(|w| (w.right, w.bars))?;
    let list = hdr.hwndFrom;
    let shelf = bars.iter().position(|&bar| bar == list);
    if right != list && shelf.is_none() { return None; }
    match hdr.code {
        NM_CUSTOMDRAW if right == list => return Some(ui::list_draw(lp)),
        LVN_COLUMNCLICK if right == list => {
            let col = (*(lp as *const NMLISTVIEW)).iSubItem as usize;
            update(|w| w.sort = (col, w.sort.0 != col || !w.sort.1));
            if let Some(dir) = right_dir() { load_right(h, dir, false, filter()); }
        }
        NM_CUSTOMDRAW if shelf.is_some() => {
            let data = &*(lp as *const NMLVCUSTOMDRAW);
            return Some(match data.nmcd.dwDrawStage {
                CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW as LRESULT,
                CDDS_ITEMPREPAINT => draw_shortcut(data),
                _ => CDRF_DODEFAULT as LRESULT,
            });
        }
        NM_CLICK if shelf == Some(0) => {
            let hit = &*(lp as *const NMITEMACTIVATE);
            if hit.iItem >= 0 && GetCapture() != h { open_shortcut(h, 0, hit.iItem as usize, false); }
        }
        NM_DBLCLK if right == list => {
            let hit = &*(lp as *const NMITEMACTIVATE);
            if hit.iItem >= 0 { right_open(h, hit.iItem as usize); }
        }
        NM_RCLICK => {
            let hit = &*(lp as *const NMITEMACTIVATE);
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            if let Some(s) = shelf { menu_at(h, s, usize::try_from(hit.iItem).ok(), pt); }
            else {
                let menu = CreatePopupMenu();
                AppendMenuW(menu, MF_STRING, REFRESH, w("刷新").as_ptr());
                if hit.iItem >= 0 {
                    AppendMenuW(menu, MF_STRING, 4141, w("打开").as_ptr());
                }
                let action = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, h, ptr::null()) as usize;
                DestroyMenu(menu);
                match action {
                    REFRESH => right_action(h, REFRESH),
                    4141 => right_open(h, hit.iItem as usize),
                    _ => {}
                }
            }
        }
        LVN_GETINFOTIPW if shelf == Some(0) => {
            let tip = &*(lp as *const NMLVGETINFOTIPW);
            let row = tip.iItem as usize;
            let item = shortcut(0, row).or_else(|| with(|w| match w.rail_rows.get(row) {
                Some(RailRow::Place(s)) => Some(s.clone()),
                Some(RailRow::History) => Some(Shortcut {
                    id: 0, parent: 0, shelf: 0, label: "访问历史".into(), path: None, folder_icon: false,
                }),
                _ => None,
            }).flatten());
            if let Some(item) = item {
                let text = w(&item.label);
                let max = tip.cchTextMax.max(0) as usize;
                if max > 0 && !tip.pszText.is_null() {
                    let count = (text.len() - 1).min(max - 1);
                    ptr::copy_nonoverlapping(text.as_ptr(), tip.pszText, count);
                    *tip.pszText.add(count) = 0;
                }
            }
        }
        LVN_BEGINLABELEDITW if shelf.is_some() => {
            let edit = &*(lp as *const NMLVDISPINFOW);
            return Some(isize::from(shortcut(shelf.unwrap(), edit.item.iItem as usize).is_none()));
        }
        LVN_BEGINLABELEDITW if right == list && right_dir().is_some_and(|p| is_pc(&p)) => return Some(1),
        LVN_ENDLABELEDITW if right == list => {
            let edit = &*(lp as *const NMLVDISPINFOW);
            let Some((old, _)) = picked_right(edit.item.iItem as usize) else { return Some(0) };
            if edit.item.pszText.is_null() { return Some(0); }
            let p = edit.item.pszText;
            let len = (0..).take_while(|i| *p.add(*i) != 0).count();
            let name = PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, len)));
            if name.file_name() != Some(name.as_os_str()) { return Some(0); }
            let to = old.with_file_name(name);
            if old == to { return Some(1); }
            if to.exists() { warn(h, "目标名称已存在"); return Some(0); }
            if let Err(e) = fs::rename(&old, &to) { warn(h, &e.to_string()); return Some(0); }
            PostMessageW(h, WM_APP, 0, 0);
            return Some(1);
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
                if shortcut(s, hit.iItem as usize).is_some() {
                    update(|w| w.drag = Some((s, hit.iItem as usize)));
                    SetCapture(h);
                }
            } else if !right_dir().is_some_and(|p| is_pc(&p)) && let Some((p, _)) = picked_right(hit.iItem as usize) {
                let _ = sh::drag(h, &[p]);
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
        let row = favorite_hit(pt.x, pt.y);
        let after = with(|w| row.and_then(|i| w.favorites.get(i)).is_some_and(|r| pt.x > (r.left + r.right) / 2)).unwrap_or(false);
        return (row, after);
    }
    let mut hit: LVHITTESTINFO = std::mem::zeroed();
    hit.pt = pt;
    let row = put(target, LVM_HITTEST, 0, &mut hit as *mut _ as isize);
    let mut rect = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    let after = row >= 0 && put(target, LVM_GETITEMRECT, row as usize, &mut rect as *mut _ as isize) != 0
        && pt.y > (rect.top + rect.bottom) / 2;
    (usize::try_from(row).ok(), after)
}

unsafe fn reorder_at(h: HWND, shelf: usize, row: usize, pt: POINT) {
    let Some(entry) = shortcut(shelf, row) else { return };
    let target = WindowFromPoint(pt);
    let Some(dest) = shelf_of(target) else { return };
    if shelf != dest {
        if let Some(path) = entry.path { add_items(h, dest, &[path], false, None); }
        return;
    }
    let (row, after) = hit_shelf(target, shelf, pt);
    let target_entry = row.and_then(|row| shortcut(shelf, row));
    if target_entry.as_ref().is_some_and(|s| s.id == entry.id) { return; }
    if shelf == 1 && let (Some(target_item), Some(row)) = (&target_entry, row) {
        let mut local = pt;
        ScreenToClient(target, &mut local);
        let center_drop = with(|w| w.favorites.get(row).is_some_and(|r| {
            let inset = (r.right - r.left) / 5;
            (r.left + inset..r.right - inset).contains(&local.x)
        })).unwrap_or(false);
        if center_drop && entry.folder_icon && target_item.folder_icon {
            update(|w| {
                let Some(pos) = w.shortcuts.iter().position(|s| s.id == target_item.id) else { return };
                let group = if target_item.path.is_none() { target_item.id } else {
                    let id = w.shortcuts.iter().map(|s| s.id).max().unwrap_or(0) + 1;
                    w.shortcuts[pos].parent = id;
                    w.shortcuts.insert(pos, Shortcut {
                        id, parent: target_item.parent, shelf: 1, label: target_item.label.clone(),
                        path: None, folder_icon: true,
                    });
                    id
                };
                if let Some(source) = w.shortcuts.iter_mut().find(|s| s.id == entry.id) { source.parent = group; }
            });
            save(h);
            refresh_bars();
            return;
        }
    }
    update(|w| {
        if let Some(old) = w.shortcuts.iter().position(|s| s.id == entry.id) {
            let item = w.shortcuts.remove(old);
            let new = target_entry.as_ref().and_then(|s| w.shortcuts.iter().position(|p| p.id == s.id)).map(|i| i + usize::from(after)).unwrap_or(w.shortcuts.len());
            w.shortcuts.insert(new, item);
        }
    });
    save(h);
    refresh_bars();
}

pub fn cancel_drag() { update(|w| w.drag = None); }

pub fn shelf_of(list: HWND) -> Option<usize> { with(|w| w.bars.iter().position(|&bar| bar == list)).flatten() }
pub fn drag_accepts(paths: &[PathBuf]) -> bool { paths.iter().any(|path| path.is_dir()) }

pub fn is_right(list: HWND) -> bool { with(|w| w.right == list).unwrap_or(false) }

pub unsafe fn add_drop(h: HWND, shelf: usize, paths: &[PathBuf], x: i32, y: i32) {
    let Some(list) = with(|w| w.bars[shelf]) else { return };
    let (row, _) = hit_shelf(list, shelf, POINT { x, y });
    let parent = row.and_then(|row| shortcut(shelf, row)).filter(|s| s.path.is_none()).map(|s| s.id);
    let dirs: Vec<_> = paths.iter().filter(|p| p.is_dir()).cloned().collect();
    if !dirs.is_empty() { add_items(h, shelf, &dirs, false, parent); }
}

pub unsafe fn key(h: HWND, control: HWND, key: usize) -> bool {
    let Some((right, address)) = with(|w| (w.right, w.address)) else { return false };
    if with(|w| w.favorite_edit.is_some_and(|(edit, _)| edit == control)).unwrap_or(false) && matches!(key, 13 | 27) {
        end_favorite_rename(h, key == 13);
        return true;
    }
    if let Some(pane) = with(|w| w.type_edits.iter().position(|&e| e == control)).flatten() {
        if key == 27 { return close_type_filter(pane); }
        if matches!(key, 13 | 0x28) { select_filtered(pane); return true; }
        return false;
    }
    if key == 27 {
        if control == right && close_type_filter(1) { return true; }
        if ST.with_borrow(|st| st.list == control) && close_type_filter(0) { return true; }
    }
    if control == address {
        if key == 13 { right_action(h, RIGHT_GO); return true; }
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
    if control != right { return false; }
    let selected = put(right, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
    if right_dir().is_some_and(|p| is_pc(&p)) && GetKeyState(VK_CONTROL as i32) < 0 && matches!(key, 0x43 | 0x58 | 0x56 | 0x46) { return true; }
    match key {
        0x4c if GetKeyState(VK_CONTROL as i32) < 0 => focus_address(false),
        0x46 if GetKeyState(VK_CONTROL as i32) < 0 => { start_type(h, 1, 0); },
        0x54 if GetKeyState(VK_CONTROL as i32) < 0 => chrome_action(h, 3, 0),
        0x57 if GetKeyState(VK_CONTROL as i32) < 0 => {
            if let Some(active) = with(|w| w.active) { chrome_action(h, 2, active); }
        },
        0x71 => chrome_action(h, 13, 0),
        0x2e => chrome_action(h, 14, 0),
        13 => right_open(h, selected as usize),
        8 => right_action(h, RIGHT_UP),
        0x74 => right_action(h, REFRESH),
        0x56 if GetKeyState(VK_CONTROL as i32) < 0 => if let Some(dir) = right_dir() { paste(h, &dir); right_action(h, REFRESH); },
        0x43 | 0x58 if GetKeyState(VK_CONTROL as i32) < 0 => if let Some((p, _)) = picked_right(selected as usize) {
            let _ = sh::clip_set(h, &[p], key == 0x58);
        },
        _ => return false,
    }
    true
}


pub unsafe fn sys_key(h: HWND, control: HWND, key: usize) -> bool {
    if !with(|w| control == w.right || control == w.address).unwrap_or(false) { return false; }
    let action = match key { 0x25 => 4, 0x27 => 5, 0x26 => 6, _ => return false };
    chrome_action(h, action, 0);
    true
}
