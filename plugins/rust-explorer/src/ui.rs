//! The look of the file manager window, in the same palette as topbar: the top part (tabs, back / forward / up / reload,
//! address pill) and the status line are painted by hand (double buffered, eased hover, click flash); the file list is the
//! native list themed dark with taller rows. Everything is scaled by the system DPI.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use std::{cell::Cell, collections::HashMap, path::Path};
use windows_sys::Win32::{Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*}, System::{LibraryLoader::{GetProcAddress, LoadLibraryW}, SystemInformation::GetTickCount64}, UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, TRACKMOUSEEVENT, TME_LEAVE, TrackMouseEvent}};

// The colours come from the WinRust style the topbar gear picks (normal, terminal, dock, tiling): the same palette as the bar.
pub use winrust_common::style::{pal, ui_face};
use winrust_common::{lang, Lang, t, tf};
// sunk surfaces: darker than the window on the dark styles, white on the light one
pub fn listbg() -> u32 { if winrust_common::style::style().light() { winrust_common::style::card() } else { mix(pal().bg, 0, 0.22) } }
pub fn pill() -> u32 { if winrust_common::style::style().light() { mix(pal().bg, pal().text, 0.06) } else { mix(pal().bg, 0, 0.35) } }
pub fn off() -> u32 { mix(pal().dim, pal().bg, 0.45) }

#[cfg(debug_assertions)]
pub(crate) fn name_qa(event: &str, row: usize) -> bool {
    use std::io::Write;
    thread_local! {
        static TRACE: std::cell::RefCell<Option<std::fs::File>> = std::cell::RefCell::new(
            std::env::var_os("WINRUST_NAME_QA_TRACE").and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok())
        );
    }
    TRACE.with_borrow_mut(|trace| {
        if let Some(file) = trace {
            let mut qpc = 0;
            unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut qpc); }
            let _ = writeln!(file, "{event}\t{row}\t{qpc}");
            true
        } else {
            false
        }
    })
}

pub const CHROME_H: i32 = 40;
pub const TITLE_H: i32 = 35;
pub const STATUS_H: i32 = 26;
pub const WM_UI: u32 = WM_APP + 4; // chrome -> window: wp = action (see Hit), lp = tab index
const WM_MOUSELEAVE: u32 = 0x02A3; // not exported under the enabled features

// what the pointer is over / what a click does
const NONE: i32 = -1;
const BACK: i32 = 1;
const FWD: i32 = 2;
const UP: i32 = 3;
const RELOAD: i32 = 4;
const SEARCH: i32 = 5;
const VIEW: i32 = 6;
const CANCEL_SEARCH: i32 = 7;
const MORE: i32 = 8; // the folder menu
const CMD: i32 = 10; // + 0..5: cut, copy, paste, rename, delete (Windows 11 command buttons)
const CMD_GLYPHS: [&str; 5] = ["\u{E8C6}", "\u{E8C8}", "\u{E77F}", "\u{E8AC}", "\u{E74D}"];
const CRUMB: i32 = 400; // + index: a part of the path in the address pill

thread_local! {
    static CRUMBS: [RefCell<Vec<(RECT, PathBuf)>>; 2] = Default::default(); // where each path part was painted
    static SEARCHING: [RefCell<Option<String>>; 2] = Default::default(); // the list shows hits for this query
}

/// The list shows search hits for `q` (None: a folder again); the pill says so instead of showing the path.
pub fn set_search(q: Option<String>) { SEARCHING.with(|s| s[PANE.get()].replace(q)); }
pub fn search_text() -> Option<String> { SEARCHING.with(|s| s[PANE.get()].borrow().clone()) }
fn searching() -> bool { SEARCHING.with(|s| s[PANE.get()].borrow().is_some()) }

/// Folder of the path part `i` of the address pill.
pub fn crumb_path(i: usize) -> Option<PathBuf> { CRUMBS.with(|c| c[PANE.get()].borrow().get(i).map(|x| x.1.clone())) }

fn crumb_at(x: i32, y: i32) -> Option<usize> { CRUMBS.with(|c| c[PANE.get()].borrow().iter().position(|(r, _)| inside(r, x, y))) }

/// Path parts with the folder each one opens: C:\Users\me -> [("C:", C:\), ("Users", C:\Users), ("me", C:\Users\me)].
fn crumbs_of(dir: &Path) -> Vec<(String, PathBuf)> {
    if is_pc(dir) { return vec![("此电脑".into(), PathBuf::from(THIS_PC))]; }
    let mut acc = PathBuf::new();
    dir.components().filter_map(|c| {
        acc.push(c.as_os_str());
        match c {
            std::path::Component::RootDir => None, // folded into the drive part
            std::path::Component::Prefix(p) => { acc.push("\\"); Some((p.as_os_str().to_string_lossy().into_owned(), acc.clone())) }
            _ => Some((c.as_os_str().to_string_lossy().into_owned(), acc.clone())),
        }
    }).collect()
}

thread_local! {
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static HV: [RefCell<HashMap<i32, (f32, u64)>>; 2] = Default::default(); // eased hover per element: (0..1, last update)
    static BUSY: [Cell<bool>; 2] = const { [Cell::new(false), Cell::new(false)] }; // something is still easing: paint another frame
    static HOT: [Cell<i32>; 2] = const { [Cell::new(NONE), Cell::new(NONE)] };
    static PRESS: [Cell<(i32, u64)>; 2] = const { [Cell::new((i32::MIN, 0)), Cell::new((i32::MIN, 0))] };
    static BRUSH: Cell<isize> = const { Cell::new(0) }; // address box background
}

pub fn init_scale() {
    unsafe {
        let dc = GetDC(ptr::null_mut());
        SCALE.set(GetDeviceCaps(dc, LOGPIXELSX as i32) as f32 / 96.0);
        ReleaseDC(ptr::null_mut(), dc);
    }
}

pub fn sc(v: i32) -> i32 { (v as f32 * SCALE.get()).round() as i32 }

fn now() -> u64 { unsafe { GetTickCount64() } }

fn ease(t: f32) -> f32 { t * t * (3.0 - 2.0 * t) }

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 255) as f32, ((b >> s) & 255) as f32);
        (x + (y - x) * t) as u32
    };
    ch(0) | ch(8) << 8 | ch(16) << 16
}

/// Eased 0..1 hover value of one element; keeps the painter running while it moves.
fn hv(key: i32, on: bool) -> f32 {
    let t = now();
    let target = if on { 1.0 } else { 0.0 };
    let v = HV.with(|items| {
        let mut m = items[PANE.get()].borrow_mut();
        let e = m.entry(key).or_insert((0.0, t));
        let dt = t.saturating_sub(e.1).min(50) as f32;
        e.1 = t;
        e.0 = if e.0 < target { (e.0 + dt / 120.0).min(target) } else { (e.0 - dt / 200.0).max(target) };
        e.0
    });
    if v != target { BUSY.with(|b| b[PANE.get()].set(true)); }
    ease(v)
}

/// 1.0 right after a click, easing to 0 over 320 ms.
fn press_t(key: i32) -> f32 {
    let (k, t0) = PRESS.with(|p| p[PANE.get()].get());
    let t = now().saturating_sub(t0) as f32 / 320.0;
    if k != key || t >= 1.0 { return 0.0; }
    BUSY.with(|b| b[PANE.get()].set(true));
    (1.0 - t) * (1.0 - t)
}

pub fn font(px: i32, weight: i32, face: &str) -> isize {
    unsafe { CreateFontW(-sc(px), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, w(face).as_ptr()) as isize }
}

// ---------- window frame ----------

/// Dark title bar in the bar's colours, rounded corners.
pub unsafe fn caption_hit(h: HWND, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let native = DefWindowProcW(h, WM_NCHITTEST, wp, lp);
    if matches!(native as u32, HTLEFT | HTRIGHT | HTTOP | HTBOTTOM | HTTOPLEFT | HTTOPRIGHT | HTBOTTOMLEFT | HTBOTTOMRIGHT |
        HTMINBUTTON | HTMAXBUTTON | HTCLOSE | HTSYSMENU)
    {
        return native;
    }
    let mut pt = POINT { x: lp as i16 as i32, y: (lp >> 16) as i16 as i32 };
    ScreenToClient(h, &mut pt);
    if pt.y >= 0 && pt.y < sc(TITLE_H) {
        return HTCAPTION as LRESULT;
    }
    HTCLIENT as LRESULT
}

pub fn dark_title(h: HWND) {
    unsafe {
        let set = |attr: u32, v: i32| { DwmSetWindowAttribute(h, attr, &v as *const _ as _, 4); };
        set(20, !winrust_common::style::style().light() as i32); // immersive dark mode, except on the light style
        set(33, if winrust_common::style::style().square() { 1 } else { 2 }); // round corners, square in the terminal and tiling styles
        set(35, pal().bg as i32); // caption
        set(36, pal().text as i32); // caption text
        set(34, pal().line as i32); // border
    }
}

/// Dark context menus / scrollbars for the whole process (uxtheme's unnamed exports 135 and 136). Missing = stays light.
pub fn dark_mode() {
    unsafe {
        let m = LoadLibraryW(w("uxtheme.dll").as_ptr());
        if m.is_null() { return; }
        if let Some(f) = GetProcAddress(m, 135usize as *const u8) { std::mem::transmute::<_, extern "system" fn(i32) -> i32>(f)(2); } // SetPreferredAppMode(ForceDark)
        if let Some(f) = GetProcAddress(m, 136usize as *const u8) { std::mem::transmute::<_, extern "system" fn()>(f)(); } // FlushMenuThemes
    }
}

/// The WinRust style changed (the topbar's broadcast): the lists take the new colours and font, everything repaints.
pub unsafe fn restyle(h: HWND) {
    unsafe extern "system" fn each(c: HWND, _: LPARAM) -> i32 {
        let mut cls = [0u16; 32];
        let n = GetClassNameW(c, cls.as_mut_ptr(), 32).max(0) as usize;
        if String::from_utf16_lossy(&cls[..n]) == "SysListView32" {
            style_list(c);
        }
        1
    }
    EnumChildWindows(h, Some(each), 0);
    // the list rows' cached fonts and the title bar follow too
    let (a, b) = FONTS.replace((0, 0));
    for f in [a, b].into_iter().filter(|&f| f != 0) {
        DeleteObject(f as HGDIOBJ);
    }
    dark_title(h);
    RedrawWindow(h, ptr::null(), ptr::null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_FRAME);
}

/// Dark list: themed scrollbars and header, own colours and font, taller rows.
pub fn style_list(list: HWND) {
    unsafe {
        SetWindowTheme(list, w("DarkMode_Explorer").as_ptr(), ptr::null());
        let hdr = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
        SetWindowTheme(hdr, w("DarkMode_ItemsView").as_ptr(), ptr::null());
        for (m, c) in [(LVM_SETBKCOLOR, listbg()), (LVM_SETTEXTBKCOLOR, listbg()), (LVM_SETTEXTCOLOR, pal().text)] { SendMessageW(list, m, 0, c as isize); }
        SendMessageW(list, WM_SETFONT, font(14, 400, ui_face()) as usize, 1);
        row_height(list, true);
        if !desk() { prepare_name_tail(list); }
        SetWindowSubclass(list, Some(list_sub), 1, 0); // paints the column header (the theme alone leaves it dim)
    }
}

pub const ROW_H: i32 = 36;

/// Details rows get ROW_H tall through an empty 1 px wide state image list (a row is as tall as its tallest image).
/// Off for the thumbnail view, where a state image would take room next to every thumbnail.
pub fn row_height(list: HWND, on: bool) {
    unsafe {
        let il = if on { ImageList_Create(1, sc(ROW_H), ILC_COLOR32, 1, 1) as isize } else { 0 };
        let old = SendMessageW(list, LVM_SETIMAGELIST, LVSIL_STATE as usize, il);
        if old != 0 { ImageList_Destroy(old as _); }
    }
}

thread_local! {
    static NAMEHOVER: [Cell<Option<usize>>; 2] = const { [Cell::new(None), Cell::new(None)] };
    static NAME_REGIONS: std::cell::RefCell<[HashMap<usize, RECT>; 2]> = Default::default();
    static ROWHOT: [Cell<isize>; 2] = const { [Cell::new(-1), Cell::new(-1)] }; // list row under the pointer
    static FONTS: Cell<(isize, isize)> = const { Cell::new((0, 0)) }; // (name, details) fonts of the list rows
}

/// "Today, 09:48" / "Yesterday, 21:50" for recent files, the plain date otherwise.
pub(crate) fn friendly_date(ft: u64) -> String {
    let s = date_text(ft);
    let mut now: windows_sys::Win32::Foundation::FILETIME = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime(&mut now) };
    let now = (now.dwHighDateTime as u64) << 32 | now.dwLowDateTime as u64;
    let (today, yest) = (date_text(now), date_text(now.saturating_sub(864_000_000_000))); // 24 h in 100 ns ticks
    match s.get(..10) {
        Some(d) if s.len() >= 16 && today.get(..10) == Some(d) => tf!("Сегодня, {}", "Today, {}", ja: "今日 {}", pt: "Hoje, {}", zh: "今天 {}", &s[11..]),
        Some(d) if s.len() >= 16 && yest.get(..10) == Some(d) => tf!("Вчера, {}", "Yesterday, {}", ja: "昨日 {}", pt: "Ontem, {}", zh: "昨天 {}", &s[11..]),
        _ => s,
    }
}

/// "3 items" with the right plural: the status line counts rows and the selection.
fn items_text(k: usize) -> String {
    match lang!() {
        Lang::Ru => match (k % 10, k % 100) {
            (1, x) if x != 11 => format!("{k} объект"),
            (2..=4, x) if !(12..=14).contains(&x) => format!("{k} объекта"),
            _ => format!("{k} объектов"),
        },
        Lang::Ja => format!("{k} 個の項目"),
        Lang::Pt => format!("{k} ite{}", if k == 1 { "m" } else { "ns" }),
        Lang::Zh => format!("{k} 个项目"),
        Lang::En => format!("{k} item{}", if k == 1 { "" } else { "s" }),
    }
}

/// The details rows, painted by hand (NM_CUSTOMDRAW of the list): a rounded accent pill with a marker for the selection,
/// a soft one under the pointer, the name bright and the rest dimmed. The thumbnail view keeps the list's own drawing.
pub unsafe fn list_draw(lp: LPARAM) -> LRESULT {
    let cd = &*(lp as *const NMLVCUSTOMDRAW);
    let list = cd.nmcd.hdr.hwndFrom;
    if (pane_for_list(list).is_some() && SendMessageW(list, LVM_GETVIEW, 0, 0) != LV_VIEW_DETAILS as isize)
        || (!searching() && ST.with(|c| c.try_borrow().map_or(true, |s| s.thumbs))) { return CDRF_DODEFAULT as isize; }
    let dc = cd.nmcd.hdc;
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(list, &mut cr);
    match cd.nmcd.dwDrawStage {
        CDDS_PREPAINT => (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as isize,
        CDDS_POSTPAINT => {
            let n = SendMessageW(list, LVM_GETITEMCOUNT, 0, 0);
            paint_list_background(list, dc, listbg(), true);
            if n == 0 {
                // an empty folder says so instead of showing a blank list
                let (f_big, f_txt) = (font(40, 400, winrust_common::style::icon_face()) as HFONT, font(14, 400, ui_face()) as HFONT);
                SetBkMode(dc, TRANSPARENT as i32);
                let mid = cr.bottom / 3;
                let of = SelectObject(dc, f_big);
                text(dc, "\u{E8B7}", rc(0, mid - sc(40), cr.right, mid + sc(10)), mix(listbg(), pal().dim, 0.5), DT_CENTER);
                SelectObject(dc, f_txt);
                let msg = if SEARCHING.with(|s| s[PANE.get()].borrow().is_some()) { t!("Ничего не найдено", "Nothing found", ja: "何も見つかりません", pt: "Nada encontrado", zh: "未找到任何内容") } else { t!("Эта папка пуста", "This folder is empty", ja: "このフォルダーは空です", pt: "Esta pasta está vazia", zh: "此文件夹为空") };
                text(dc, msg, rc(0, mid + sc(14), cr.right, mid + sc(40)), pal().dim, DT_CENTER);
                SelectObject(dc, of);
                DeleteObject(f_big);
                DeleteObject(f_txt);
            }
            CDRF_DODEFAULT as isize
        }
        CDDS_ITEMPREPAINT => {
            let i = cd.nmcd.dwItemSpec;
            #[cfg(debug_assertions)]
            name_qa("paint-file", i);
            let row = ST.with(|c| {
                let mut st = c.try_borrow_mut().ok()?;
                let Pane { dir, rows, .. } = &mut *st;
                let r = rows.get_mut(i)?;
                if r.icon < 0 && !r.hdr { r.icon = icon_of(&dir.join(&r.name), r.dir); }
                Some((r.name.clone(), r.dir, r.time, r.size, r.icon, r.hdr))
            });
            let Some((name, is_dir, time, size, icon, hdr)) = row else { return CDRF_DODEFAULT as isize };
            let mut r = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
            SendMessageW(list, LVM_GETITEMRECT, i, &mut r as *mut _ as isize);
            let row_r = rc(0, r.top, cr.right, r.bottom);
            let b = CreateSolidBrush(listbg());
            FillRect(dc, &row_r, b);
            DeleteObject(b);
            if hdr {
                // a date heading: only its name, in the accent colour, never highlighted
                let x0 = r.left;
                if FONTS.get().0 == 0 { FONTS.set((font(14, 400, ui_face()), font(13, 400, ui_face()))); }
                SetBkMode(dc, TRANSPARENT as i32);
                let of = SelectObject(dc, FONTS.get().0 as HFONT);
                text(dc, &name[1..], rc(x0 + sc(16), r.top + sc(8), cr.right, r.bottom), pal().accent, DT_LEFT);
                fill(dc, rc(sc(16), r.bottom - 1, cr.right - sc(16), r.bottom), pal().line, 0);
                SelectObject(dc, of);
                return CDRF_SKIPDEFAULT as isize;
            }
            let sel = SendMessageW(list, LVM_GETITEMSTATE, i, (LVIS_SELECTED | LVIS_DROPHILITED) as isize) as u32 & (LVIS_SELECTED | LVIS_DROPHILITED) != 0; // or a drag is over it
            let hot = row_hot() == i as isize;
            let focus = GetFocus() == list;
            // columns from the header widths (left of the row = minus the horizontal scroll)
            let head = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
            let cols: [RECT; 5] = std::array::from_fn(|k| {
                let mut cell: RECT = std::mem::zeroed();
                SendMessageW(head, HDM_GETITEMRECT, k, &mut cell as *mut _ as isize);
                rc(cell.left + r.left, r.top, cell.right + r.left, r.bottom)
            });
            let himl = SendMessageW(list, LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0);
            let (mut iw, mut ih) = (0, 0);
            ImageList_GetIconSize(himl as _, &mut iw, &mut ih);
            if FONTS.get().0 == 0 { FONTS.set((font(14, 400, ui_face()), font(13, 400, ui_face()))); }
            let (f_name, f_det) = FONTS.get();
            SetBkMode(dc, TRANSPARENT as i32);
            let of = SelectObject(dc, f_name as HFONT);
            let p = Path::new(&name);
            let shown = list_filename(&name);
            let content = rc(cols[0].left + sc(16) + iw + sc(12), r.top, cols[0].right - sc(8), r.bottom);
            if sel || hot {
                let end = name_hit_end(dc, shown, content.left, cols[0].right);
                let color = match (sel, focus) {
                    (true, true) => mix(listbg(), pal().accent, 0.22),
                    (true, false) => mix(listbg(), pal().text, 0.10),
                    _ => mix(listbg(), pal().text, 0.055),
                };
                fill(dc, rc(cols[0].left + sc(7), r.top + sc(2), end, r.bottom - sc(2)), color, sc(7));
            }
            if icon >= 0 { ImageList_Draw(himl as _, icon, dc, cols[0].left + sc(16), (r.top + r.bottom - ih) / 2, ILD_TRANSPARENT); }
            let mut measure: RECT = std::mem::zeroed();
            DrawTextW(dc, w(shown).as_ptr(), -1, &mut measure, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
            let clipped = measure.right > content.right - content.left;
            NAME_REGIONS.with_borrow_mut(|regions| {
                let regions = &mut regions[PANE.get()];
                if clipped {
                    if regions.len() >= 512 { regions.clear(); }
                    regions.insert(i, RECT { left: cols[0].left + sc(16), ..content });
                } else {
                    regions.remove(&i);
                }
            });
            let reveal = clipped && NAMEHOVER.with(|hover| hover[PANE.get()].get().is_some())
                && WRAPPED_NAMES.get().0 != list;
            if reveal {
                show_row_name_tail(list, i, shown, content, cr.right, content.left + measure.right, f_name as HFONT, pal().text, listbg());
            }
            let saved_dc = if reveal {
                SetTextColor(dc, pal().text);
                let end = (content.left + measure.right).min(cr.right);
                DrawTextW(dc, w(shown).as_ptr(), -1, &mut rc(content.left, content.top, end, content.bottom),
                    DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
                let saved = SaveDC(dc);
                if saved != 0 { IntersectClipRect(dc, end, content.top, cr.right, content.bottom); }
                saved
            } else {
                text(dc, shown, content, pal().text, DT_LEFT);
                0
            };
            let dir = cur_dir();
            if !searching() && is_pc(&dir) {
                SelectObject(dc, f_det as HFONT);
                paint_drive_space(dc, GetParent(list), p, rc(cols[3].left + sc(6), r.top, cr.right - sc(20), r.bottom));
                if saved_dc != 0 { RestoreDC(dc, saved_dc); }
                SelectObject(dc, of);
                return CDRF_SKIPDEFAULT as isize;
            }
            SelectObject(dc, f_det as HFONT);
            let dim = pal().dim;
            text(dc, &friendly_date(time), rc(cols[1].left + sc(9), r.top, cols[1].right - sc(5), r.bottom), dim, DT_LEFT);
            let bytes = if searching() {
                if size==0 { "0 B".into() } else { size_text(size) }
            } else if is_dir {
                folder_sizes::folder_text(GetParent(list), PANE.get(), &dir, &name, time)
            } else { size_text(size) };
            text(dc, &bytes, rc(cols[3].left, r.top, cols[3].right - sc(9), r.bottom), dim, DT_RIGHT);
            if searching() && cols[4].right > cols[4].left + sc(14) {
                SetTextColor(dc, dim);
                let mut rect = rc(cols[4].left + sc(9), r.top, cols[4].right - sc(5), r.bottom);
                DrawTextW(dc, w(&dir.join(&name).to_string_lossy()).as_ptr(), -1, &mut rect,
                    DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_PATH_ELLIPSIS | DT_NOPREFIX);
            }
            if saved_dc != 0 { RestoreDC(dc, saved_dc); }
            SelectObject(dc, of);
            CDRF_SKIPDEFAULT as isize
        }
        _ => CDRF_DODEFAULT as isize,
    }
}

unsafe fn paint_drive_space(dc: HDC, hwnd: HWND, root: &Path, area: RECT) {
    use folder_sizes::{DriveSpace, drive_space};
    let space = drive_space(hwnd, root);
    let width = area.right - area.left;
    if width < sc(26) { return; }
    let top = area.top + sc(7);
    let bar = rc(area.left, top, area.right, top + sc(7));
    fill(dc, bar, pal().line, sc(4));
    let caption = match space {
        DriveSpace::Ready { total, free } => {
            let used = total - free;
            let used_width = (used as u128 * width as u128 / total as u128) as i32;
            let color = if free <= total / 10 { winrust_common::style::rgb(224, 82, 83) } else { pal().accent };
            if used_width > 0 { fill(dc, rc(bar.left, bar.top, bar.left + used_width, bar.bottom), color, sc(4)); }
            format!("可用 {} / {}", size_text(free), size_text(total))
        }
        DriveSpace::Loading => "正在读取容量…".into(),
        DriveSpace::Unavailable => "容量不可用".into(),
    };
    text(dc, &caption, rc(area.left, bar.bottom + sc(1), area.right, area.bottom - sc(2)), pal().dim, DT_LEFT);
}

/// Paint the report view's unused area after the native control has drawn its column edges.
pub unsafe fn paint_list_background(list: HWND, dc: HDC, background: u32, header_visible: bool) {
    let mut client: RECT = std::mem::zeroed();
    if GetClientRect(list, &mut client) == 0 { return; }
    let count = SendMessageW(list, LVM_GETITEMCOUNT, 0, 0);
    let mut last: RECT = std::mem::zeroed();
    if count > 0 {
        last.left = LVIR_BOUNDS as i32;
        if SendMessageW(list, LVM_GETITEMRECT, count as usize - 1, &mut last as *mut _ as isize) == 0 { return; }
    } else if header_visible {
        let header = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
        GetClientRect(header, &mut last);
    }
    let top = last.bottom.max(0);
    if top < client.bottom {
        let brush = CreateSolidBrush(background);
        FillRect(dc, &rc(0, top, client.right, client.bottom), brush);
        DeleteObject(brush);
    }
}

pub unsafe fn fit_rail_columns(list: HWND) {
    let mut r: RECT = std::mem::zeroed();
    GetClientRect(list, &mut r);
    let width = r.right.max(0) as isize;
    if SendMessageW(list, LVM_GETCOLUMNWIDTH, 0, 0) != width {
        SendMessageW(list, LVM_SETCOLUMNWIDTH, 0, width);
    }
}

pub unsafe fn compact_columns(list: HWND) {
    col(list, 4, t!("Путь к файлу", "File path", ja: "ファイルパス", pt: "Caminho do arquivo", zh: "文件地址"), 0, false);
    let order = [0i32, 3, 1, 2, 4];
    SendMessageW(list, LVM_SETCOLUMNORDERARRAY, order.len(), order.as_ptr() as isize);
    fit_columns(list);
}

/// Fit the visible columns inside the client, reserving room for the vertical scrollbar.
pub unsafe fn fit_columns(list: HWND) {
    fit_columns_for_layout(list, true);
}

pub unsafe fn fit_columns_for_layout(list: HWND, redraw: bool) {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(list, &mut cr);
    let width = (cr.right - sc(16)).max(0);
    let search = pane_for_list(list).is_some_and(|pane| workspace::search_pane() == Some(pane));
    let size = (width / 5).min(sc(84));
    let date = (width * 31 / 100).min(sc(155));
    let path = if search { (width - size - date) * 5 / 8 } else { 0 };
    let widths = [(0, width - size - date - path), (1, date), (2, 0), (3, size), (4, path)];
    let changed = widths.map(|(col, width)| SendMessageW(list, LVM_GETCOLUMNWIDTH, col, 0) != width as isize);
    if !changed.contains(&true) { return; }
    let visible = GetWindowLongW(list, GWL_STYLE) as u32 & WS_VISIBLE != 0;
    RedrawWindow(GetParent(list), ptr::null(), ptr::null_mut(), RDW_NOERASE | RDW_NOCHILDREN);
    if visible { SendMessageW(list, WM_SETREDRAW, 0, 0); }
    for ((col, width), changed) in widths.into_iter().zip(changed) {
        if changed {
            #[cfg(debug_assertions)] name_qa("split-column", col);
            SendMessageW(list, LVM_SETCOLUMNWIDTH, col, width as isize);
        }
    }
    if visible { SendMessageW(list, WM_SETREDRAW, 1, 0); }
    RedrawWindow(GetParent(list), ptr::null(), ptr::null_mut(), RDW_NOERASE | RDW_NOCHILDREN);
    if redraw {
        RedrawWindow(list, ptr::null(), ptr::null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_NOERASE);
    }
}


/// The list row under the pointer (-1: none), kept by the list's subclass.
pub fn row_hot() -> isize { ROWHOT.with(|r| r[PANE.get()].get()) }

/// Repaints one row (hover moved on or off it).
unsafe fn redraw_row(list: HWND, i: isize) {
    if i < 0 { return; }
    let mut r = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    if SendMessageW(list, LVM_GETITEMRECT, i as usize, &mut r as *mut _ as isize) != 0 {
        let mut cr: RECT = std::mem::zeroed();
        GetClientRect(list, &mut cr);
        InvalidateRect(list, &rc(0, r.top, cr.right, r.bottom), 0);
    }
}

fn list_filename(name: &str) -> &str {
    let path = Path::new(name);
    if path.is_absolute() {
        path.file_name().and_then(|part| part.to_str()).unwrap_or(name)
    } else {
        name
    }
}

// The list can paint through its own columns. Only the tail beyond its clipping edge needs a popup.
#[derive(PartialEq)]
struct NameTail {
    list: isize,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    offset: i32,
    name: String,
    ink: u32,
    background: u32,
}
thread_local! {
    static NAME_TAILS: std::cell::RefCell<HashMap<(isize, usize), (HWND, NameTail)>> = Default::default();
}

thread_local! {
    static WRAPPED_NAMES: Cell<(HWND, HWND)> = const { Cell::new((ptr::null_mut(), ptr::null_mut())) };
}

unsafe extern "system" fn wrapped_names_sub(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    if msg == WM_NCHITTEST { return HTTRANSPARENT as LRESULT; }
    DefSubclassProc(hwnd, msg, wp, lp)
}

unsafe fn wrapped_names(list: HWND, pane: usize, hover: usize) {
    #[cfg(debug_assertions)]
    name_qa("wrap-start", hover);
    let parent = GetAncestor(list, GA_ROOT);
    let mut client: RECT = std::mem::zeroed();
    let mut viewport: RECT = std::mem::zeroed();
    if GetClientRect(parent, &mut client) == 0 || GetClientRect(list, &mut viewport) == 0 { return; }
    let mut origin = POINT { x: 0, y: 0 };
    let mut edge = POINT { x: client.right, y: client.bottom };
    ClientToScreen(parent, &mut origin);
    ClientToScreen(parent, &mut edge);
    let mut list_origin = POINT { x: 0, y: 0 };
    ClientToScreen(list, &mut list_origin);
    let mut visible = NAME_REGIONS.with_borrow(|regions| regions[pane].iter()
        .filter(|(_, r)| r.bottom > 0 && r.top < viewport.bottom)
        .map(|(&row, &rect)| (row, rect)).collect::<Vec<_>>());
    visible.sort_unstable_by_key(|(row, _)| *row);
    let Some((_, anchor)) = visible.iter().find(|(row, _)| *row == hover).copied() else { return };
    let dc = GetDC(list);
    if dc.is_null() { return; }
    let font = FONTS.get().0 as HFONT;
    let old = SelectObject(dc, font);
    let (overflow, names) = in_pane(pane, || ST.with_borrow(|st| {
        let mut overflow = false;
        let names = visible.iter().filter_map(|&(row, rect)| {
            let name = list_filename(&st.rows.get(row)?.name);
            let mut extent: RECT = std::mem::zeroed();
            DrawTextW(dc, w(name).as_ptr(), -1, &mut extent, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
            overflow |= list_origin.x + rect.left + extent.right > edge.x;
            Some(name)
        }).collect::<Vec<_>>().join("\r\n");
        (overflow, names)
    }));
    SelectObject(dc, old);
    ReleaseDC(list, dc);
    if !overflow { return; }
    #[cfg(debug_assertions)]
    name_qa("wrap-overflow", names.len());
    let pad = sc(8).max(1);
    let width = (edge.x - origin.x - 2 * pad).min(sc(690));
    let above = list_origin.y + anchor.top - origin.y - 2 * pad;
    let below = edge.y - list_origin.y - anchor.bottom - 2 * pad;
    let height = above.max(below).min(sc(320));
    if width < sc(70) || height < sc(28) { return; }
    let x = (list_origin.x + anchor.left).clamp(origin.x + pad, edge.x - width - pad);
    let y = if below >= above { list_origin.y + anchor.bottom + pad } else { list_origin.y + anchor.top - pad - height };
    hide_name_tail(list);
    let popup = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w("EDIT").as_ptr(), w(&names).as_ptr(),
        WS_POPUP | WS_BORDER | WS_VSCROLL | ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOVSCROLL as u32,
        x, y, width, height, parent, ptr::null_mut(), GetModuleHandleW(ptr::null()), ptr::null());
    if popup.is_null() { return; }
    put(popup, WM_SETFONT, font as usize, 0);
    put(popup, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, (pad | (pad << 16)) as isize);
    SetWindowSubclass(popup, Some(wrapped_names_sub), 6, 0);
    WRAPPED_NAMES.set((list, popup));
    #[cfg(debug_assertions)]
    name_qa("wrap-show", hover);
    ShowWindow(popup, SW_SHOWNOACTIVATE);
}

pub(crate) unsafe fn hide_name_tail(list: HWND) {
    let (owner, popup) = WRAPPED_NAMES.get();
    if owner == list {
        WRAPPED_NAMES.set((ptr::null_mut(), ptr::null_mut()));
        DestroyWindow(popup);
    }
    let removed = NAME_TAILS.with_borrow_mut(|tails| {
        let keys: Vec<_> = tails.keys().filter(|(owner, _)| *owner == list as isize).copied().collect();
        keys.into_iter().filter_map(|key| tails.remove(&key).map(|(hwnd, _)| hwnd)).collect::<Vec<_>>()
    });
    for hwnd in removed { DestroyWindow(hwnd); }
}

pub(crate) unsafe fn show_name_tail(list: HWND, name: &str, area: RECT, client_right: i32, full_right: i32, font: HFONT, ink: u32, background: u32) {
    show_row_name_tail(list, usize::MAX, name, area, client_right, full_right, font, ink, background);
}

unsafe fn show_row_name_tail(list: HWND, row: usize, name: &str, area: RECT, client_right: i32, full_right: i32, font: HFONT, ink: u32, background: u32) {
    let key = (list as isize, row);
    let previous = NAME_TAILS.with_borrow(|tails| tails.get(&key).map(|(hwnd, _)| *hwnd));
    if full_right <= client_right || area.bottom <= area.top {
        if let Some((hwnd, _)) = NAME_TAILS.with_borrow_mut(|tails| tails.remove(&key)) { DestroyWindow(hwnd); }
        return;
    }
    let mut point = POINT { x: client_right, y: area.top };
    ClientToScreen(list, &mut point);
    let tail = NameTail {
        list: list as isize, x: point.x, y: point.y, width: full_right - client_right,
        height: area.bottom - area.top, offset: area.left - client_right, name: name.to_owned(), ink, background,
    };
    if NAME_TAILS.with_borrow(|tails| tails.get(&key).is_some_and(|(_, value)| value == &tail)) { return; }
    let hwnd = previous.unwrap_or_else(|| prepare_name_tail(list));
    if hwnd.is_null() { return; }
    #[cfg(debug_assertions)]
    name_qa("tail-upload-start", row);
    if upload_name_tail(hwnd, &tail, font) {
        #[cfg(debug_assertions)]
        name_qa("tail-upload-end", row);
        NAME_TAILS.with_borrow_mut(|tails| tails.insert(key, (hwnd, tail)));
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        #[cfg(debug_assertions)]
        name_qa("tail-show-end", row);
    } else {
        NAME_TAILS.with_borrow_mut(|tails| tails.remove(&key));
        DestroyWindow(hwnd);
    }
}

unsafe fn prepare_name_tail(list: HWND) -> HWND {
    let instance = GetModuleHandleW(ptr::null());
    let class = w("RxNameTail");
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(name_tail_proc), hInstance: instance, lpszClassName: class.as_ptr(), ..std::mem::zeroed()
    });
    CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
        class.as_ptr(), ptr::null(), WS_POPUP, 0, 0, 0, 0, GetParent(list), ptr::null_mut(), instance, ptr::null())
}

/// Owner-drawn lists may paint into a row buffer. `dx/dy` locate that buffer in the client area.
pub(crate) unsafe fn inline_name(list: HWND, dc: HDC, name: &str, area: RECT, color: u32,
    flags: u32, hot: bool, dx: i32, dy: i32, background: u32) {
    let mut bounds: RECT = std::mem::zeroed();
    DrawTextW(dc, w(name).as_ptr(), -1, &mut bounds, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    if !hot || bounds.right <= area.right - area.left {
        if hot { hide_name_tail(list); }
        let align = if bounds.right > area.right - area.left { DT_LEFT } else { flags };
        text(dc, name, area, color, align);
        return;
    }
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(list, &mut client);
    let full_right = dx + area.left + bounds.right;
    let font = GetCurrentObject(dc, OBJ_FONT as u32) as HFONT;
    let anchor = rc(area.left + dx, area.top + dy, area.right + dx, area.bottom + dy);
    show_name_tail(list, name, anchor, client.right, full_right, font, color, background);
    SetTextColor(dc, color);
    DrawTextW(dc, w(name).as_ptr(), -1, &mut rc(area.left, area.top, client.right - dx, area.bottom),
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
}

fn opaque_tail() -> bool {
    static MODE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !cfg!(debug_assertions) || *MODE.get_or_init(|| std::env::var_os("WINRUST_NAME_TAIL").is_none_or(|mode| mode != "B"))
}

fn premultiply_mask(pixels: &mut [u32], width: usize, ink: u32, background: u32, opaque: bool) {
    let coverage: Vec<u32> = pixels.iter().map(|value| value & 255).collect();
    let (r, g, b) = (ink & 255, (ink >> 8) & 255, (ink >> 16) & 255);
    let (br, bg, bb) = (background & 255, (background >> 8) & 255, (background >> 16) & 255);
    let height = pixels.len() / width;
    for (i, pixel) in pixels.iter_mut().enumerate() {
        let (x, y) = (i % width, i / width);
        let alpha = coverage[i];
        let mut outline = if opaque { 255 } else { alpha };
        if !opaque {
            for row in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for col in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    outline = outline.max(coverage[row * width + col]);
                }
            }
        }
        let back = outline - alpha;
        let channel = |fg, bg| (fg * alpha + bg * back + 127) / 255;
        *pixel = (outline << 24) | (channel(r, br) << 16) | (channel(g, bg) << 8) | channel(b, bb);
    }
}

unsafe fn upload_name_tail(hwnd: HWND, tail: &NameTail, font: HFONT) -> bool {
    if tail.width <= 0 || tail.height <= 0 { return false; }
    let dc = CreateCompatibleDC(ptr::null_mut());
    if dc.is_null() { return false; }
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: tail.width,
        biHeight: -tail.height, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    let mut bits = ptr::null_mut();
    let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
    if bitmap.is_null() || bits.is_null() { DeleteDC(dc); return false; }
    let old_bitmap = SelectObject(dc, bitmap);
    let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), tail.width as usize * tail.height as usize);
    pixels.fill(0);
    let mut lf: LOGFONTW = std::mem::zeroed();
    GetObjectW(font, size_of::<LOGFONTW>() as i32, (&mut lf as *mut LOGFONTW).cast());
    lf.lfQuality = ANTIALIASED_QUALITY as u8;
    let gray_font = CreateFontIndirectW(&lf);
    let old_font = SelectObject(dc, if gray_font.is_null() { font } else { gray_font });
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0xffffff);
    DrawTextW(dc, w(&tail.name).as_ptr(), -1, &mut rc(tail.offset, 0, tail.width, tail.height),
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
    GdiFlush();
    premultiply_mask(pixels, tail.width as usize, tail.ink, tail.background, opaque_tail());
    let destination = POINT { x: tail.x, y: tail.y };
    let source = POINT { x: 0, y: 0 };
    let size = SIZE { cx: tail.width, cy: tail.height };
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
    let ok = UpdateLayeredWindow(hwnd, ptr::null_mut(), &destination, &size, dc, &source, 0, &blend, ULW_ALPHA) != 0;
    SelectObject(dc, old_font);
    if !gray_font.is_null() { DeleteObject(gray_font); }
    SelectObject(dc, old_bitmap);
    DeleteObject(bitmap);
    DeleteDC(dc);
    ok
}

unsafe extern "system" fn name_tail_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as isize,
        WM_ERASEBKGND => 1,
        WM_NCDESTROY => {
            NAME_TAILS.with_borrow_mut(|tails| tails.retain(|_, (window, _)| *window != hwnd));
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// The right edge of the clickable name must match the painted highlight.
unsafe fn name_hit_end(dc: HDC, name: &str, text_x: i32, column_end: i32) -> i32 {
    let mut bounds: RECT = std::mem::zeroed();
    DrawTextW(dc, w(name).as_ptr(), -1, &mut bounds, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    (text_x + bounds.right + sc(2)).min(column_end)
}

unsafe fn hits_row_whitespace(list: HWND, pane: usize, lp: LPARAM) -> bool {
    let mut hit = LVHITTESTINFO {
        pt: POINT { x: (lp & 0xffff) as i16 as i32, y: ((lp >> 16) & 0xffff) as i16 as i32 },
        ..std::mem::zeroed()
    };
    let row = put(list, LVM_SUBITEMHITTEST, 0, &mut hit as *mut _ as isize);
    let Ok(row) = usize::try_from(row) else { return true };
    let name = in_pane(pane, || ST.with(|p| {
        let p = p.try_borrow().ok()?;
        p.rows.get(row).map(|r| (!r.hdr).then(|| r.name.clone()))
    }));
    let Some(name) = name else { return true };
    let Some(name) = name else { return true };
    let mut bounds = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    if put(list, LVM_GETITEMRECT, row, &mut bounds as *mut _ as isize) == 0 { return true; }
    let head = put(list, LVM_GETHEADER, 0, 0) as HWND;
    let mut column: RECT = std::mem::zeroed();
    if put(head, HDM_GETITEMRECT, 0, &mut column as *mut _ as isize) == 0 { return true; }
    let left = bounds.left + column.left;
    let right = bounds.left + column.right;
    let icon_left = left + sc(16);
    if hit.pt.x < icon_left || hit.pt.x >= right { return true; }
    let images = put(list, LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0);
    let (mut iw, mut ih) = (0, 0);
    ImageList_GetIconSize(images as _, &mut iw, &mut ih);
    let icon_end = icon_left + iw;
    if hit.pt.x < icon_end {
        let top = (bounds.top + bounds.bottom - ih) / 2;
        return !(top..top + ih).contains(&hit.pt.y);
    }
    let text_x = icon_end + sc(12);
    // A painted selection has padding around the icon and the name, but the gap is background.
    if hit.pt.x < text_x { return true; }
    if FONTS.get().0 == 0 { FONTS.set((font(14, 400, ui_face()), font(13, 400, ui_face()))); }
    let dc = GetDC(list);
    if dc.is_null() { return true; }
    let old = SelectObject(dc, FONTS.get().0 as HFONT);
    let end = name_hit_end(dc, list_filename(&name), text_x, right);
    let mut metrics: TEXTMETRICW = std::mem::zeroed();
    let text_height = if GetTextMetricsW(dc, &mut metrics) != 0 { metrics.tmHeight } else { bounds.bottom - bounds.top };
    SelectObject(dc, old);
    ReleaseDC(list, dc);
    let text_top = (bounds.top + bounds.bottom - text_height) / 2;
    hit.pt.x >= end || !(text_top..text_top + text_height).contains(&hit.pt.y)
}

/// Column header, drawn by hand: bar colour, white / dim title, a sort arrow on the sorted column. The header reports its
/// custom draw to its parent, the list, so the hook sits on the list.
unsafe extern "system" fn list_sub(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    #[cfg(debug_assertions)]
    if m == WM_MOUSELEAVE && wp == 0 && std::env::var_os("WINRUST_NAME_QA_DIRECT").is_some() { return 0; }
    if matches!(m, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP)
        && !desk() && put(h, LVM_GETVIEW, 0, 0) == LV_VIEW_DETAILS as isize
        && let Some(pane) = pane_for_list(h)
        && hits_row_whitespace(h, pane, lp)
    {
        let parent = GetParent(h);
        if matches!(m, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_LBUTTONDBLCLK) {
            SetFocus(h);
            let mut state: LVITEMW = std::mem::zeroed();
            state.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
            put(h, LVM_SETITEMSTATE, usize::MAX, &state as *const _ as isize);
            redraw_row(h, ROWHOT.with(|hot| hot[pane].replace(-1)));
            if NAMEHOVER.with(|hover| hover[pane].replace(None).is_some()) {
                hide_name_tail(h);
                InvalidateRect(h, ptr::null(), 0);
            }
        }
        if m == WM_LBUTTONDBLCLK { PostMessageW(parent, WM_NAV, 4 | (pane << 16), 0); }
        if m == WM_RBUTTONUP { in_pane(pane, || if !is_pc(&cur_dir()) { bg_menu(parent); }); }
        return 0;
    }
    if matches!(m, WM_CHAR | WM_IME_CHAR) && wp >= 33 && wp != 127
        && GetKeyState(0x11) >= 0 && GetKeyState(0x12) >= 0 && !desk() {
        let right = workspace::is_right(h);
        if (right || ST.with_borrow(|st| st.list == h)) && workspace::start_type(GetParent(h), usize::from(right), wp) {
            return 0;
        }
    }
    if m == WM_MOUSEMOVE {
        // hover row for list_draw
        let mut ht: LVHITTESTINFO = std::mem::zeroed();
        ht.pt = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
        let mut i = SendMessageW(h, LVM_HITTEST, 0, &mut ht as *mut _ as isize);
        let pane = usize::from(workspace::is_right(h));
        if i >= 0 && !desk() && put(h, LVM_GETVIEW, 0, 0) == LV_VIEW_DETAILS as isize
            && pane_for_list(h).is_some() && hits_row_whitespace(h, pane, lp)
        {
            i = -1;
        }
        let hint = usize::try_from(i).ok().filter(|row| !desk()
            && NAME_REGIONS.with_borrow(|regions| regions[pane].get(row).is_some_and(|r|
                (r.left..r.right).contains(&ht.pt.x) && (r.top..r.bottom).contains(&ht.pt.y))));
        let previous = NAMEHOVER.with(|hover| hover[pane].replace(hint));
        let old = ROWHOT.with(|r| r[pane].replace(i));
        let reveal_changed = previous.is_some() != hint.is_some();
        if reveal_changed || (previous != hint && WRAPPED_NAMES.get().0 == h) {
            hide_name_tail(h);
            if let Some(row) = hint { wrapped_names(h, pane, row); }
            InvalidateRect(h, ptr::null(), 0);
        }
        if old != i {
            redraw_row(h, old);
            redraw_row(h, i);
            if old < 0 && i >= 0 {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                if !(cfg!(debug_assertions) && std::env::var_os("WINRUST_NAME_QA_DIRECT").is_some()) {
                    TrackMouseEvent(&mut tme);
                }
            }
        }
        if reveal_changed {
            #[cfg(debug_assertions)]
            name_qa(if hint.is_some() { "enter-file" } else { "leave-file" }, i as usize);
            UpdateWindow(h);
            #[cfg(debug_assertions)]
            if name_qa("paint-returned", i as usize) && hint.is_some() {
                let result = windows_sys::Win32::Graphics::Dwm::DwmFlush();
                if result >= 0 { name_qa("dwm-frame-file", i as usize); }
            }
        }
    } else if m == WM_MOUSEWHEEL && WRAPPED_NAMES.get().0 == h {
        let (_, popup) = WRAPPED_NAMES.get();
        let delta = (wp >> 16) as i16;
        put(popup, EM_LINESCROLL, 0, (-i32::from(delta.signum()) * 3) as isize);
        return 0;
    } else if matches!(m, WM_MOUSELEAVE | WM_MOUSEWHEEL | WM_HSCROLL | WM_VSCROLL | LVM_SETITEMCOUNT |
        LVM_SETVIEW | LVM_SETCOLUMNWIDTH | WM_SIZE | WM_KILLFOCUS | WM_NCDESTROY) {
        #[cfg(debug_assertions)]
        if WRAPPED_NAMES.get().0 == h { name_qa("wrap-close-message", m as usize); }
        hide_name_tail(h);
        let pane = usize::from(workspace::is_right(h));
        if NAMEHOVER.with(|hover| hover[pane].replace(None).is_some()) { InvalidateRect(h, ptr::null(), 0); }
        if !matches!(m, WM_MOUSELEAVE | WM_KILLFOCUS) {
            NAME_REGIONS.with_borrow_mut(|regions| regions[pane].clear());
        }
        redraw_row(h, ROWHOT.with(|r| r[pane].replace(-1)));
    }
    if m == WM_SETFOCUS || m == WM_KILLFOCUS {
        InvalidateRect(h, ptr::null(), 0); // the selection is accent-coloured only while the list has the focus
        if m == WM_SETFOCUS && (workspace::is_right(h) || ST.with_borrow(|st| st.list == h)) { workspace::focus_pane(GetParent(h), workspace::is_right(h)); }
    }
    if m == WM_NOTIFY {
        let nm = &*(lp as *const NMCUSTOMDRAW);
        let hdr = SendMessageW(h, LVM_GETHEADER, 0, 0) as HWND;
        if nm.hdr.hwndFrom == hdr && nm.hdr.code == NM_CUSTOMDRAW {
            return match nm.dwDrawStage {
                CDDS_PREPAINT => {
                    let b = CreateSolidBrush(pal().bg); // the bar behind the columns too
                    FillRect(nm.hdc, &nm.rc, b);
                    DeleteObject(b);
                    CDRF_NOTIFYITEMDRAW as isize
                }
                CDDS_ITEMPREPAINT => {
                    let (dc, r, i) = (nm.hdc, nm.rc, nm.dwItemSpec);
                    let b = CreateSolidBrush(pal().bg);
                    FillRect(dc, &r, b);
                    DeleteObject(b);
                    fill(dc, rc(r.right - 1, r.top + sc(8), r.right, r.bottom - sc(8)), pal().line, 0);
                    let mut buf = [0u16; 128];
                    let mut it: HDITEMW = std::mem::zeroed();
                    it.mask = HDI_TEXT;
                    it.pszText = buf.as_mut_ptr();
                    it.cchTextMax = 128;
                    SendMessageW(hdr, HDM_GETITEMW, i, &mut it as *mut _ as isize);
                    let (col, asc) = in_pane(usize::from(workspace::is_right(h)), sort_order);
                    let sorted = col == i;
                    let arrow = if !sorted { "" } else if asc { "  \u{2191}" } else { "  \u{2193}" };
                    let f = font(13, if sorted { 600 } else { 400 }, ui_face()) as HFONT;
                    let of = SelectObject(dc, f);
                    SetBkMode(dc, TRANSPARENT as i32);
                    let align = if i == 3 { DT_RIGHT } else { DT_LEFT }; // the size column is right-aligned like its numbers
                    text(dc, &format!("{}{arrow}", wstr(buf.as_ptr())), rc(r.left + sc(10), r.top, r.right - sc(12), r.bottom), if sorted { pal().text } else { pal().dim }, align);
                    SelectObject(dc, of);
                    DeleteObject(f);
                    CDRF_SKIPDEFAULT as isize
                }
                _ => 0,
            };
        }
    }
    DefSubclassProc(h, m, wp, lp)
}

// ---------- layout and hit testing ----------

const TOOLBAR_ITEMS: [(i32, &str); 6] = [
    (BACK, "后退"), (FWD, "前进"), (RELOAD, "刷新"), (SEARCH, "搜索"), (VIEW, "视图"), (MORE, "更多"),
];
const TOOLBAR_MENU_BASE: usize = 4250;

thread_local! {
    static TOOLBAR_MASK: Cell<u8> = Cell::new(workspace::pref("toolbar-buttons.txt")
        .and_then(|s| s.trim().parse().ok()).unwrap_or(1));
}

unsafe fn toolbar_menu(chrome: HWND) {
    let h = GetParent(chrome);
    let m = CreatePopupMenu();
    if m.is_null() { return; }
    AppendMenuW(m, MF_STRING | MF_DISABLED, 0, w("自定义工具栏").as_ptr());
    AppendMenuW(m, MF_SEPARATOR, 0, ptr::null());
    let mask = TOOLBAR_MASK.get();
    for (i, (_, label)) in TOOLBAR_ITEMS.iter().enumerate() {
        let checked = if mask & (1 << i) != 0 { MF_CHECKED } else { 0 };
        AppendMenuW(m, MF_STRING | checked, TOOLBAR_MENU_BASE + i, w(label).as_ptr());
    }
    AppendMenuW(m, MF_SEPARATOR, 0, ptr::null());
    AppendMenuW(m, MF_STRING | MF_DISABLED, 0, w("默认排序（两栏）").as_ptr());
    let (column, asc) = workspace::default_sort();
    for (id, value, label) in [(4260, 0, "名称"), (4261, 1, "修改日期"), (4262, 3, "大小")] {
        AppendMenuW(m, MF_STRING | if column == value { MF_CHECKED } else { 0 }, id, w(label).as_ptr());
    }
    for (id, value, label) in [(4263, true, "升序"), (4264, false, "降序")] {
        AppendMenuW(m, MF_STRING | if asc == value { MF_CHECKED } else { 0 }, id, w(label).as_ptr());
    }
    let mut point: POINT = std::mem::zeroed();
    GetCursorPos(&mut point);
    let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NOANIMATION, point.x, point.y, 0, h, ptr::null()) as usize;
    DestroyMenu(m);
    if let Some((col, asc)) = match id {
        4260 => Some((0, asc)), 4261 => Some((1, asc)), 4262 => Some((3, asc)),
        4263 => Some((column, true)), 4264 => Some((column, false)), _ => None,
    } {
        workspace::set_default_sort(h, col, asc);
        return;
    }
    if let Some(i) = id.checked_sub(TOOLBAR_MENU_BASE).filter(|&i| i < TOOLBAR_ITEMS.len()) {
        let next = mask ^ (1 << i);
        if workspace::save_pref(h, "toolbar-buttons.txt", &next.to_string()) {
            TOOLBAR_MASK.set(next);
            workspace::relayout(h);
            let left = ST.with_borrow(|st| st.tab);
            place_edit(left);
            InvalidateRect(left, ptr::null(), 0);
            workspace::redraw_chrome();
        }
    }
}

struct Layout { back: RECT, fwd: RECT, up: RECT, reload: RECT, pill: RECT, find: RECT, cancel_search: RECT, search: RECT, view: RECT, more: RECT, cmds: Vec<RECT> }

fn rc(l: i32, t: i32, r: i32, b: i32) -> RECT { RECT { left: l, top: t, right: r, bottom: b } }

fn layout(cw: i32, filtering: bool, full_search: bool) -> Layout {
    let (by0, by1, bs) = (sc(5), sc(33), sc(28));
    let hidden = rc(0, 0, 0, 0);
    let mask = TOOLBAR_MASK.get();
    let back = if mask & 1 != 0 { rc(sc(12), by0, sc(12) + bs, by1) } else { hidden };
    let up_x = if back.right > back.left { back.right + sc(4) } else { sc(12) };
    let up = rc(up_x, by0, up_x + bs, by1);
    let mut tools = [hidden; TOOLBAR_ITEMS.len()];
    let mut pos = cw - sc(12);
    for i in (1..tools.len()).rev() {
        if mask & (1 << i) != 0 {
            tools[i] = rc(pos - bs, by0, pos, by1);
            pos -= bs + sc(4);
        }
    }
    let cancel_search = if full_search {
        let button = rc(pos - sc(88), by0, pos, by1);
        pos = button.left - sc(4);
        button
    } else { hidden };
    let find = if filtering {
        let space = (pos - up.right - sc(12)).max(0);
        let width = (space * 2 / 5).clamp(sc(85).min(space), sc(235));
        let result = rc(pos - width, by0, pos, by1);
        pos -= width + sc(7);
        result
    } else { hidden };
    let pill = rc(up.right + sc(7), by0, pos.max(up.right + sc(7)), by1);
    let [_, fwd, reload, search, view, more] = tools;
    Layout { back, fwd, up, reload, pill, find, cancel_search, search, view, more, cmds: Vec::new() }
}

fn inside(r: &RECT, x: i32, y: i32) -> bool { x >= r.left && x < r.right && y >= r.top && y < r.bottom }

fn hit(l: &Layout, x: i32, y: i32) -> i32 {
    for (k, r) in [(BACK, &l.back), (FWD, &l.fwd), (UP, &l.up), (RELOAD, &l.reload), (SEARCH, &l.search), (CANCEL_SEARCH, &l.cancel_search), (VIEW, &l.view), (MORE, &l.more)] {
        if inside(r, x, y) { return k; }
    }
    for (i, r) in l.cmds.iter().enumerate() { if inside(r, x, y) { return CMD + i as i32; } }
    NONE
}

/// Puts the address box inside the pill.
pub fn place_edit(chrome: HWND) {
    unsafe {
        let edit = in_pane(usize::from(workspace::is_chrome(chrome)), || ST.with(|c| c.try_borrow().map_or(ptr::null_mut(), |s| s.edit)));
        if edit.is_null() { return; }
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(chrome, &mut r);
        let input = workspace::type_edit(chrome);
        let layout = layout(r.right, input.is_some(), workspace::search_pane() == Some(usize::from(workspace::is_chrome(chrome))));
        if let Some(input) = input {
            let f = layout.find;
            let ht = sc(20);
            MoveWindow(input, f.left + sc(25), (f.top + f.bottom - ht) / 2,
                (f.right - f.left - sc(47)).max(0), ht, 1);
        }
        let p = layout.pill;
        let eh = sc(20);
        MoveWindow(edit, p.left + sc(40), (p.top + p.bottom - eh) / 2, (p.right - p.left - sc(40) - sc(16)).max(0), eh, 1);
        if GetFocus() != edit { ShowWindow(edit, SW_HIDE); } // the path parts are painted instead until the pill is clicked
    }
}

// ---------- painting ----------

/// GDI+ for anti-aliased rounded shapes (started once in main); fill() falls back to plain GDI without it.
pub fn gdiplus_start() {
    use windows_sys::Win32::Graphics::GdiPlus::{GdiplusStartup, GdiplusStartupInput};
    unsafe {
        let (mut tok, mut inp): (usize, GdiplusStartupInput) = (0, std::mem::zeroed());
        inp.GdiplusVersion = 1;
        GdiplusStartup(&mut tok, &inp, ptr::null_mut());
    }
}

/// Fills `r` (right / bottom exclusive) in `c`; `rad` > 0 rounds the corners (rad = corner diameter), anti-aliased.
pub(crate) unsafe fn fill(dc: HDC, r: RECT, c: u32, rad: i32) {
    let rad = if winrust_common::style::style().square() { 0 } else { rad };
    use windows_sys::Win32::Graphics::GdiPlus::*;
    let (wd, ht) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
    if wd <= 0.0 || ht <= 0.0 { return; }
    let mut g: *mut GpGraphics = ptr::null_mut();
    if rad <= 0 || GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() {
        let b = CreateSolidBrush(c);
        if rad <= 0 {
            FillRect(dc, &r, b);
        } else {
            let (ob, op) = (SelectObject(dc, b), SelectObject(dc, GetStockObject(NULL_PEN)));
            RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, rad, rad);
            SelectObject(dc, ob);
            SelectObject(dc, op);
        }
        DeleteObject(b);
        return;
    }
    GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
    GdipSetPixelOffsetMode(g, PixelOffsetModeHalf); // pixel i spans [i, i+1): straight edges stay crisp
    let (x, y, d) = (r.left as f32, r.top as f32, (rad as f32).min(wd).min(ht));
    let mut path: *mut GpPath = ptr::null_mut();
    GdipCreatePath(FillModeAlternate, &mut path);
    GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(path, x + wd - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(path, x + wd - d, y + ht - d, d, d, 0.0, 90.0);
    GdipAddPathArc(path, x, y + ht - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(path);
    let mut br: *mut GpSolidFill = ptr::null_mut();
    GdipCreateSolidFill(0xFF00_0000 | (c & 255) << 16 | (c & 0xFF00) | (c >> 16 & 255), &mut br); // COLORREF -> ARGB
    GdipFillPath(g, br as *mut GpBrush, path);
    GdipDeleteBrush(br as *mut GpBrush);
    GdipDeletePath(path);
    GdipDeleteGraphics(g);
}

pub(crate) unsafe fn text(dc: HDC, s: &str, mut r: RECT, c: u32, flags: u32) {
    SetTextColor(dc, c);
    DrawTextW(dc, w(s).as_ptr(), -1, &mut r, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
}

/// A rounded highlight that eases in on hover and flashes in the accent colour on click; `base` is what it sits on.
unsafe fn glow(dc: HDC, key: i32, r: RECT, base: u32, to: u32, rad: i32, on: bool) {
    let (t, p) = (hv(key, on), press_t(key));
    if t > 0.01 || p > 0.0 { fill(dc, r, mix(mix(base, to, t), pal().accent, 0.45 * p), rad); }
}

unsafe fn paint_chrome(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let wdc = BeginPaint(hwnd, &mut ps);
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut cr);
    // everything painting needs from the window state, copied out so nothing is borrowed while drawing
    if cr.right <= 0 || cr.bottom <= 0 { EndPaint(hwnd, &ps); return; }
    let snap = ST.with(|c| c.try_borrow().ok().map(|s| (s.hist.pos > 0, s.hist.pos + 1 < s.hist.v.len(), s.thumbs, s.edit, s.dir.clone())));
    let Some((can_back, can_fwd, thumbs, edit, dir)) = snap else { EndPaint(hwnd, &ps); return };
    BUSY.with(|b| b[PANE.get()].set(false));
    let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, cr.right, cr.bottom));
    let old = SelectObject(dc, bmp);
    let bg = CreateSolidBrush(pal().bg);
    FillRect(dc, &cr, bg);
    DeleteObject(bg);
    winrust_common::style::backdrop(dc, cr, sc(100) as f32 / 100.0);
    SetBkMode(dc, TRANSPARENT as i32);
    let typing = workspace::type_edit(hwnd);
    let l = layout(cr.right, typing.is_some(), workspace::search_pane() == Some(PANE.get()));
    let hot = HOT.with(|h| h[PANE.get()].get());
    let hover = hv;
    let light = glow;
    let (f_txt, f_glyph, f_small) = (font(13, 400, ui_face()) as HFONT, font(16, 400, winrust_common::style::icon_face()) as HFONT, font(12, 400, winrust_common::style::icon_face()) as HFONT);
    let of = SelectObject(dc, f_txt);


    // toolbar buttons
    SelectObject(dc, f_glyph);
    for (k, r, g, enabled) in [(BACK, l.back, "\u{E72B}", can_back), (FWD, l.fwd, "\u{E72A}", can_fwd), (UP, l.up, "\u{E74A}", true), (RELOAD, l.reload, "\u{E72C}", true), (SEARCH, l.search, "\u{E721}", true), (VIEW, l.view, if thumbs { "\u{E8FD}" } else { "\u{E80A}" }, true), (MORE, l.more, "\u{E712}", true)] {
        if r.right <= r.left { continue; }
        if enabled { light(dc, k, r, pal().bg, pal().hover, sc(8), hot == k); }
        text(dc, g, r, if enabled { pal().text } else { off() }, DT_CENTER);
    }

    for (i, r) in l.cmds.iter().enumerate() {
        light(dc, CMD + i as i32, *r, pal().bg, pal().hover, sc(8), hot == CMD + i as i32);
        text(dc, CMD_GLYPHS[i], *r, pal().text, DT_CENTER);
    }

    if l.cancel_search.right > l.cancel_search.left {
        light(dc, CANCEL_SEARCH, l.cancel_search, pill(), pal().hover, sc(8), hot == CANCEL_SEARCH);
        SelectObject(dc, f_txt);
        text(dc, t!("Отменить поиск", "Cancel search", ja: "検索を終了", pt: "Cancelar busca", zh: "取消搜索"),
            l.cancel_search, pal().text, DT_CENTER);
    }

    if let Some(input) = typing {
        let r = l.find;
        fill(dc, r, if GetFocus() == input { pal().accent } else { pal().line }, sc(8));
        fill(dc, rc(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1), pill(), sc(7));
        SelectObject(dc, f_small);
        text(dc, "\u{E721}", rc(r.left, r.top, r.left + sc(24), r.bottom), pal().dim, DT_CENTER);
        text(dc, "\u{E711}", rc(r.right - sc(22), r.top, r.right, r.bottom), pal().dim, DT_CENTER);
    }

    // address pill: accent outline while it is being edited
    let focused = !edit.is_null() && GetFocus() == edit;
    let f = hover(2000, focused);
    fill(dc, l.pill, mix(pal().line, pal().accent, f), sc(9));
    fill(dc, rc(l.pill.left + 1, l.pill.top + 1, l.pill.right - 1, l.pill.bottom - 1), pill(), sc(8));
    SelectObject(dc, f_glyph);
    let searching = SEARCHING.with(|s| s[PANE.get()].borrow().clone());
    text(dc, if searching.is_some() { "\u{E721}" } else { "\u{E838}" }, rc(l.pill.left + sc(10), l.pill.top, l.pill.left + sc(38), l.pill.bottom), mix(pal().dim, pal().accent, f), DT_CENTER);
    // not being edited: the path as clickable parts, like Windows 11 Explorer ("C: > Users > me"); the edit box is hidden
    let mut crumbs = vec![];
    if !focused {
        let (x0, x1) = (l.pill.left + sc(40), l.pill.right - sc(12));
        let (t, b) = (l.pill.top + sc(5), l.pill.bottom - sc(5));
        if let Some(q) = &searching {
            SelectObject(dc, f_txt);
            text(dc, &format!("Results for \u{201C}{q}\u{201D}"), rc(x0 + sc(6), l.pill.top, x1, l.pill.bottom), pal().accent, DT_LEFT);
        } else {
            let parts = crumbs_of(&dir);
            let width = |s: &str| { let mut r = rc(0, 0, 0, 0); DrawTextW(dc, w(s).as_ptr(), -1, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX); r.right + sc(16) };
            let chev = sc(18);
            SelectObject(dc, f_txt);
            let ws: Vec<i32> = parts.iter().map(|p| width(&p.0)).collect();
            // too long: drop parts from the left; a "..." part then opens the last one dropped
            let mut first = 0;
            while first + 1 < parts.len() && ws[first..].iter().sum::<i32>() + chev * (parts.len() - first) as i32 + width("\u{2026}") > x1 - x0 { first += 1; }
            let mut shown: Vec<(String, PathBuf, i32)> = vec![];
            if first > 0 { shown.push(("\u{2026}".into(), parts[first - 1].1.clone(), width("\u{2026}"))); }
            shown.extend(parts[first..].iter().zip(&ws[first..]).map(|(p, &wd)| (p.0.clone(), p.1.clone(), wd)));
            let mut x = x0;
            let last = shown.len().saturating_sub(1);
            for (i, (label, path, wd)) in shown.into_iter().enumerate() {
                let r = rc(x, t, (x + wd).min(x1), b);
                light(dc, CRUMB + i as i32, r, pill(), pal().hover, sc(8), hot == CRUMB + i as i32);
                SelectObject(dc, f_txt);
                text(dc, &label, r, if i == last { pal().text } else { mix(pal().dim, pal().text, if hot == CRUMB + i as i32 { 1.0 } else { 0.35 }) }, DT_CENTER);
                crumbs.push((r, path));
                x = r.right;
                if i < last {
                    SelectObject(dc, f_small);
                    text(dc, "\u{E76C}", rc(x, t, x + chev, b), mix(pal().dim, pill(), 0.3), DT_CENTER);
                    x += chev;
                }
            }
        }
    }
    CRUMBS.with(|c| c[PANE.get()].replace(crumbs));

    fill(dc, rc(0, cr.bottom - 1, cr.right, cr.bottom), pal().line, 0); // hairline under the chrome
    BitBlt(wdc, 0, 0, cr.right, cr.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, of);
    for f in [f_txt, f_glyph, f_small] { DeleteObject(f); }
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    if BUSY.with(|b| b[PANE.get()].get()) { SetTimer(hwnd, 4, 16, None); } else { KillTimer(hwnd, 4); }
    EndPaint(hwnd, &ps);
}

struct FrameBuffer {
    size: (i32, i32),
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}

impl Drop for FrameBuffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

thread_local! {
    static FRAME_BUFFER: std::cell::RefCell<Option<FrameBuffer>> = const { std::cell::RefCell::new(None) };
}

pub unsafe fn release_frame_buffer() {
    FRAME_BUFFER.with_borrow_mut(|cache| *cache = None);
}

unsafe fn frame_buffer(screen: HDC, width: i32, height: i32) -> Option<HDC> {
    FRAME_BUFFER.with_borrow_mut(|cache| {
        if let Some(buffer) = cache.as_ref().filter(|b| b.size == (width, height)) { return Some(buffer.dc); }
        let dc = CreateCompatibleDC(screen);
        if dc.is_null() { return None; }
        let bitmap = CreateCompatibleBitmap(screen, width.max(1), height.max(1));
        if bitmap.is_null() { DeleteDC(dc); return None; }
        let previous = SelectObject(dc, bitmap);
        *cache = Some(FrameBuffer { size: (width, height), dc, bitmap, previous });
        Some(dc)
    })
}

/// Item / selection counts and the sort order, along the bottom edge.
pub unsafe fn paint_status(h: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let screen = BeginPaint(h, &mut ps);
    #[cfg(debug_assertions)] name_qa("split-paint", 0);
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(h, &mut cr);
    let dc = frame_buffer(screen, cr.right, cr.bottom).unwrap_or(screen);
    let _ = SaveDC(dc);
    IntersectClipRect(dc, ps.rcPaint.left, ps.rcPaint.top, ps.rcPaint.right, ps.rcPaint.bottom);
    fill(dc, ps.rcPaint, pal().bg, 0);
    workspace::paint_frames(dc);
    let strip = rc(0, cr.bottom - sc(STATUS_H), cr.right, cr.bottom);
    let bg = CreateSolidBrush(pal().bg);
    FillRect(dc, &strip, bg);
    DeleteObject(bg);
    winrust_common::style::backdrop(dc, strip, sc(100) as f32 / 100.0);
    fill(dc, rc(0, strip.top, cr.right, strip.top + 1), pal().line, 0); // hairline above the status line
    let snap = in_pane(workspace::active_pane(), || ST.with(|c| {
        c.try_borrow().ok().map(|s| {
            // selected count and the total size of the selected files
            let (mut n, mut bytes, mut i) = (0usize, 0u64, -1isize);
            let mut folder = None;
            loop {
                i = SendMessageW(s.list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
                let Some(r) = usize::try_from(i).ok().and_then(|i| s.rows.get(i)) else { break };
                if r.hdr { continue; }
                n += 1;
                if r.dir && n == 1 { folder = folder_sizes::details(&s.dir.join(&r.name), r.time); }
                if !r.dir { bytes += r.size; }
            }
            (s.rows.iter().filter(|r| !r.hdr).count(), n, bytes, folder.filter(|_| n == 1))
        })
    }));
    if let Some((n, sel, bytes, folder)) = snap {
        let selected = |s: usize| tf!("выбрано: {}", "{} selected", ja: "{} 個選択", pt: "{} selecionado(s)", zh: "已选择 {} 项", s);
        let left = match (sel, bytes) {
            (0, _) => items_text(n),
            (s, 0) => format!("{}  \u{00B7}  {}", items_text(n), selected(s)),
            (s, b) => format!("{}  \u{00B7}  {}  \u{00B7}  {}", items_text(n), selected(s), size_text(b)),
        };
        let left = crate::jobs::status_text().or(folder).unwrap_or(left); // a copy, packing or unpacking in progress
        let by = [
            t!("Имя", "Name", ja: "名前", pt: "Nome", zh: "名称"),
            t!("Дата", "Date", ja: "日付", pt: "Data", zh: "日期"),
            t!("Тип", "Type", ja: "種類", pt: "Tipo", zh: "类型"),
            t!("Размер", "Size", ja: "サイズ", pt: "Tamanho", zh: "大小"),
        ][sort_order().0.min(3)];
        let right = format!("{by} {}", if sort_order().1 { "\u{2191}" } else { "\u{2193}" });
        let f = font(12, 400, ui_face()) as HFONT;
        let of = SelectObject(dc, f);
        SetBkMode(dc, TRANSPARENT as i32);
        text(dc, &left, rc(strip.left + sc(14), strip.top, strip.right / 2, strip.bottom), pal().dim, DT_LEFT);
        text(dc, &right, rc(strip.right / 2, strip.top, strip.right - sc(14), strip.bottom), pal().dim, DT_RIGHT);
        SelectObject(dc, of);
        DeleteObject(f);
    }
    RestoreDC(dc, -1);
    if dc != screen {
        let r = ps.rcPaint;
        BitBlt(screen, r.left, r.top, r.right - r.left, r.bottom - r.top, dc, r.left, r.top, SRCCOPY);
    }
    EndPaint(h, &ps);
}

pub unsafe fn status_dirty(h: HWND) {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(h, &mut cr);
    let strip = rc(0, cr.bottom - sc(STATUS_H), cr.right, cr.bottom);
    InvalidateRect(h, &strip, 0);
}

// ---------- chrome window ----------

pub unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let right = workspace::is_chrome(h);
    in_pane(usize::from(right), || chrome_proc(h, m, wp, lp, right))
}

unsafe fn chrome_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, right: bool) -> LRESULT {
    let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
    let layout_now = || {
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(h, &mut r);
        layout(r.right, workspace::type_edit(h).is_some(), workspace::search_pane() == Some(PANE.get()))
    };
    match m {
        WM_PAINT => paint_chrome(h),
        WM_ERASEBKGND => return 1,
        WM_SIZE => { place_edit(h); InvalidateRect(h, ptr::null(), 0); } // the pill and the tabs re-flow: repaint it all
        WM_TIMER if wp == 4 => { InvalidateRect(h, ptr::null(), 0); }
        WM_MOUSEMOVE => {
            let k = match hit(&layout_now(), x, y) { NONE => crumb_at(x, y).map_or(NONE, |i| CRUMB + i as i32), k => k };
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if HOT.with(|hot| hot[PANE.get()].replace(k)) != k { InvalidateRect(h, ptr::null(), 0); }
        }
        WM_MOUSELEAVE => {
            HOT.with(|hot| hot[PANE.get()].set(NONE));
            InvalidateRect(h, ptr::null(), 0);
        }
        WM_LBUTTONDOWN | WM_MBUTTONDOWN => {
            workspace::focus_pane(GetParent(h), right);
            let l = layout_now();
            if inside(&l.find, x, y) {
                if x >= l.find.right - sc(22) { workspace::close_type_filter(usize::from(right)); }
                else if let Some(input) = workspace::type_edit(h) { SetFocus(input); }
                return 0;
            }
            let k = hit(&l, x, y);
            if k == CANCEL_SEARCH {
                workspace::cancel_search(GetParent(h));
                return 0;
            }
            if k == NONE {
                if let Some(i) = crumb_at(x, y) {
                    PRESS.with(|p| p[PANE.get()].set((CRUMB + i as i32, now())));
                    PostMessageW(GetParent(h), WM_UI, 21 | (PANE.get() << 16), i as isize);
                } else if inside(&l.pill, x, y) {
                    // the rest of the pill: type a path
                    let edit = ST.with(|c| c.try_borrow().map_or(ptr::null_mut(), |s| s.edit));
                    SetFocus(edit);
                    SendMessageW(edit, EM_SETSEL, 0, -1);
                }
                InvalidateRect(h, ptr::null(), 0);
                return 0;
            }
            PRESS.with(|p| p[PANE.get()].set((k, now())));
            InvalidateRect(h, ptr::null(), 0);
            let (act, idx) = match k {
                k if (CMD..CMD + 5).contains(&k) => (k as usize - CMD as usize + 10, 0), BACK => (4, 0), FWD => (5, 0), UP => (6, 0), RELOAD => (7, 0), SEARCH => (9, 0), VIEW => (8, 0), MORE => (23, 0),
                _ => return 0,
            };
            PostMessageW(GetParent(h), WM_UI, act | (usize::from(right) << 16), idx);
        }
        WM_COMMAND if workspace::filter_command(lp as HWND, (wp >> 16) as u16) => { InvalidateRect(h, ptr::null(), 0); }
        WM_COMMAND if (wp >> 16) == EN_CHANGE as usize => {
            full_search::input(GetParent(h),lp as HWND);
            InvalidateRect(h,ptr::null(),0);
        }
        WM_COMMAND if (wp >> 16) == 0x0100 || (wp >> 16) == 0x0200 => {
            // edit got / lost focus: shown only while typing (the path parts otherwise), outline colour
            ShowWindow(lp as HWND, if (wp >> 16) == 0x0100 { SW_SHOW } else { SW_HIDE });
            InvalidateRect(h, ptr::null(), 0);
        }
        WM_CTLCOLOREDIT => {
            // the address box: white text on the pill's colour
            let dc = wp as HDC;
            SetTextColor(dc, pal().text);
            SetBkColor(dc, pill());
            if BRUSH.get() == 0 { BRUSH.set(CreateSolidBrush(pill()) as isize); }
            return BRUSH.get();
        }
        WM_RBUTTONUP => toolbar_menu(h),
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    0
}


// ---------- navigation pane (left): quick access folders and the drives, like Explorer's ----------

pub const NAV_W: i32 = 232;
const NAV_ROW: i32 = 34;
const NAV_HEAD: i32 = 32;

struct NavItem { title: String, path: PathBuf, glyph: &'static str, cap: Option<(u64, u64)> } // empty path = section heading; cap = (free, total) bytes of a drive

const NAV_DRIVE: i32 = 52; // a drive row also shows how full it is

fn nav_h(it: &NavItem) -> i32 {
    sc(if it.path.as_os_str().is_empty() { NAV_HEAD } else if it.cap.is_some() { NAV_DRIVE } else { NAV_ROW })
}

thread_local! {
    static NAV: RefCell<Vec<NavItem>> = const { RefCell::new(Vec::new()) };
    static NAVWND: Cell<isize> = const { Cell::new(0) };
    static NAVHOT: Cell<i32> = const { Cell::new(-1) };
    static NAVSCROLL: Cell<i32> = const { Cell::new(0) }; // px the pane is scrolled down (many drives, #326)
}

/// Folders the user pinned to Quick access: %APPDATA%\WinRust\rust-explorer-pins.txt, one path per line.
fn pins_file() -> Option<PathBuf> { env::var_os("APPDATA").map(|a| PathBuf::from(a).join("WinRust").join("rust-explorer-pins.txt")) }

pub fn pins() -> Vec<PathBuf> {
    pins_file().and_then(|f| fs::read_to_string(f).ok()).map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect()).unwrap_or_default()
}

/// Pins `p` (or unpins it when already pinned) and rebuilds the left pane.
pub fn toggle_pin(p: &Path) {
    let mut v = pins();
    if let Some(i) = v.iter().position(|x| x == p) { v.remove(i); } else { v.push(p.to_path_buf()); }
    if let Some(f) = pins_file() {
        if let Some(d) = f.parent() { let _ = fs::create_dir_all(d); }
        let _ = fs::write(f, v.iter().map(|x| x.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n"));
    }
    let h = NAVWND.get() as HWND;
    if !h.is_null() { nav_init(h); nav_dirty(); }
}

/// Reads the drives again: one was plugged in or removed (#186).
pub fn nav_refresh() {
    let h = NAVWND.get() as HWND;
    if !h.is_null() { nav_init(h); nav_dirty(); }
}

pub fn nav_window() -> isize { NAVWND.get() }

/// The pane's item at height `y` and the folder it opens (for a drop onto it).
pub fn nav_at(y: i32) -> Option<(usize, PathBuf)> { nav_hit(y).and_then(|i| nav_path(i).map(|p| (i, p))) }

/// Lights the item a drag is over (-1: none).
pub fn nav_hot(i: i32) {
    if NAVHOT.replace(i) != i { nav_dirty(); }
}

/// The installed Linux distributions, from the registry: asking the \\wsl.localhost share would start them.
fn wsl_distros() -> Vec<String> {
    use windows_sys::Win32::System::Registry::*;
    const LXSS: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";
    let (mut out, mut k) = (vec![], ptr::null_mut());
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, w(LXSS).as_ptr(), 0, KEY_READ, &mut k) != 0 { return out; }
        for i in 0.. {
            let (mut name, mut n) = ([0u16; 64], 64u32);
            if RegEnumKeyExW(k, i, name.as_mut_ptr(), &mut n, ptr::null(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) != 0 { break; }
            let key = format!(r"HKCU\{LXSS}\{}", String::from_utf16_lossy(&name[..n as usize]));
            out.extend(winrust_common::reg::get_text(&key, "DistributionName").filter(|d| !d.starts_with("docker-desktop")));
        }
        RegCloseKey(k);
    }
    out
}

pub fn nav_init(h: HWND) {
    NAVWND.set(h as isize);
    let home = PathBuf::from(env::var_os("USERPROFILE").unwrap_or_default());
    let head = |lbl: &str| NavItem { title: lbl.into(), path: PathBuf::new(), glyph: "", cap: None };
    let mut v = vec![head(t!("Быстрый доступ", "Quick access", ja: "クイック アクセス", pt: "Acesso rápido", zh: "快速访问")), NavItem { title: t!("Главная", "Home", ja: "ホーム", pt: "Início", zh: "主页").into(), path: home.clone(), glyph: "\u{E80F}", cap: None }];
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos};
    let known = [
        (t!("Рабочий стол", "Desktop", ja: "デスクトップ", pt: "Área de Trabalho", zh: "桌面"), &FOLDERID_Desktop, "\u{E7F4}"),
        (t!("Загрузки", "Downloads", ja: "ダウンロード", pt: "Downloads", zh: "下载"), &FOLDERID_Downloads, "\u{E896}"),
        (t!("Документы", "Documents", ja: "ドキュメント", pt: "Documentos", zh: "文档"), &FOLDERID_Documents, "\u{E8A5}"),
        (t!("Изображения", "Pictures", ja: "ピクチャ", pt: "Imagens", zh: "图片"), &FOLDERID_Pictures, "\u{E91B}"),
        (t!("Музыка", "Music", ja: "ミュージック", pt: "Música", zh: "音乐"), &FOLDERID_Music, "\u{E8D6}"),
        (t!("Видео", "Videos", ja: "ビデオ", pt: "Vídeos", zh: "视频"), &FOLDERID_Videos, "\u{E714}"),
    ];
    for (lbl, id, g) in known {
        let Some(p) = crate::sh::known_dir(id).filter(|p| p.is_dir()) else { continue };
        v.push(NavItem { title: lbl.into(), path: p, glyph: g, cap: None });
    }
    if let Some(p) = env::var_os("OneDrive").map(PathBuf::from).filter(|p| p.is_dir()) {
        v.push(NavItem { title: "OneDrive".into(), path: p, glyph: "\u{E753}", cap: None });
    }
    v.push(NavItem { title: t!("Корзина", "Recycle Bin", ja: "ごみ箱", pt: "Lixeira", zh: "回收站").into(), path: PathBuf::from(crate::BIN), glyph: "\u{E74D}", cap: None });
    for p in pins() {
        if p.is_dir() { v.push(NavItem { title: p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned()), path: p, glyph: "\u{E718}", cap: None }); }
    }
    v.push(head(t!("Этот компьютер", "This PC", ja: "PC", pt: "Este Computador", zh: "此电脑")));
    unsafe {
        use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
        let mask = GetLogicalDrives();
        for i in 0..26u32 {
            if mask & (1 << i) == 0 { continue; }
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            // fixed and removable disks only: asking a dead network share for its label would stall the window
            let ty = GetDriveTypeW(w(&root).as_ptr());
            if ty == 4 {
                // a mapped network drive: listed without label and size, they would stall the window while a share is down
                v.push(NavItem { title: tf!("Сетевой диск ({}:)", "Network Drive ({}:)", ja: "ネットワーク ドライブ ({}:)", pt: "Unidade de rede ({}:)", zh: "网络驱动器（{}:）", letter), path: PathBuf::from(root), glyph: "\u{E8CE}", cap: None });
                continue;
            }
            if !matches!(ty, 2 | 3) { continue; }
            let mut label = [0u16; 64];
            let ok = GetVolumeInformationW(w(&root).as_ptr(), label.as_mut_ptr(), 64, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0);
            let name = if ok != 0 { wstr(label.as_ptr()) } else { String::new() };
            let (mut free, mut total) = (0u64, 0u64);
            let cap = (GetDiskFreeSpaceExW(w(&root).as_ptr(), &mut free, &mut total, ptr::null_mut()) != 0 && total > 0).then_some((free, total));
            let base = if name.is_empty() { t!("Локальный диск", "Local Disk", ja: "ローカル ディスク", pt: "Disco local", zh: "本地磁盘") } else { &name };
            v.push(NavItem { title: format!("{base} ({letter}:)"), path: PathBuf::from(root), glyph: "\u{EDA2}", cap });
        }
    }
    for d in wsl_distros() {
        v.push(NavItem { path: PathBuf::from(format!(r"\\wsl.localhost\{d}\")), title: d, glyph: "\u{E756}", cap: None });
    }
    if !crate::sh::portable_devices().is_empty() {
        v.push(NavItem { title: crate::sh::PORTABLE.into(), path: PathBuf::from(crate::sh::PORTABLE), glyph: "\u{E8EA}", cap: None }); // cell phone glyph
    }
    NAV.with_borrow_mut(|n| *n = v);
}

pub fn nav_wnd() -> HWND { NAVWND.get() as HWND }

pub fn nav_path(i: usize) -> Option<PathBuf> {
    NAV.with_borrow(|n| n.get(i).map(|x| x.path.clone()).filter(|p| !p.as_os_str().is_empty()))
}

pub fn nav_dirty() {
    let h = NAVWND.get() as HWND;
    if !h.is_null() { unsafe { InvalidateRect(h, ptr::null(), 0) }; }
}

/// Chrome on top, the pane on the left (hidden when the window is narrow), the list takes the rest.
pub unsafe fn layout_children(cw: i32, ch: i32) {
    layout_children_at(0, 0, cw, ch - sc(STATUS_H), true);
}

pub unsafe fn layout_children_at(x: i32, y: i32, cw: i32, ch: i32, show_nav: bool) {
    let (chrome, list) = ST.with(|c| c.try_borrow().map_or((ptr::null_mut(), ptr::null_mut()), |s| (s.tab, s.list)));
    let nav = NAVWND.get() as HWND;
    let top = sc(CHROME_H);
    let nw = if show_nav && cw > sc(760) { sc(NAV_W) } else { 0 };
    let h = (ch - top).max(0);
    let flags = SWP_NOACTIVATE | SWP_NOZORDER;
    SetWindowPos(chrome, ptr::null_mut(), x, y, cw.max(0), top, flags);
    SetWindowPos(nav, ptr::null_mut(), x, y + top, nw, h, flags);
    SetWindowPos(list, ptr::null_mut(), x + nw, y + top, (cw - nw).max(0), h, flags);
    fit_columns(list);
}

/// The pane's scroll offset after moving by `by` px: never past the first or the last item.
fn nav_clamp(cur: i32, by: i32, content: i32, view: i32) -> i32 {
    (cur + by).min(content - view).max(0)
}

unsafe fn nav_scroll(hwnd: HWND, by: i32) {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut cr);
    let content = NAV.with_borrow(|n| n.iter().map(nav_h).sum::<i32>()) + sc(16);
    let s = nav_clamp(NAVSCROLL.get(), by, content, cr.bottom);
    if NAVSCROLL.replace(s) != s { InvalidateRect(hwnd, ptr::null(), 0); }
}

/// Item under y (None over headings or empty space).
fn nav_hit(y: i32) -> Option<usize> {
    let mut top = sc(8) - NAVSCROLL.get();
    NAV.with_borrow(|n| {
        for (i, it) in n.iter().enumerate() {
            let hgt = nav_h(it);
            if y >= top && y < top + hgt { return (!it.path.as_os_str().is_empty()).then_some(i); }
            top += hgt;
        }
        None
    })
}

unsafe fn paint_nav(hwnd: HWND) {
    nav_scroll(hwnd, 0); // the window grew or a drive left: back inside the list
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let wdc = BeginPaint(hwnd, &mut ps);
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut cr);
    BUSY.with(|b| b[PANE.get()].set(false));
    let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, cr.right.max(1), cr.bottom.max(1)));
    let old = SelectObject(dc, bmp);
    let bg = CreateSolidBrush(pal().bg);
    FillRect(dc, &cr, bg);
    DeleteObject(bg);
    winrust_common::style::backdrop(dc, cr, sc(100) as f32 / 100.0);
    SetBkMode(dc, TRANSPARENT as i32);
    let (f_txt, f_head, f_glyph, f_small) = (font(13, 400, ui_face()) as HFONT, font(12, 600, ui_face()) as HFONT, font(16, 400, winrust_common::style::icon_face()) as HFONT, font(11, 400, ui_face()) as HFONT);
    let of = SelectObject(dc, f_txt);
    // where we are = the deepest item that contains the current folder
    let cur = ST.with(|c| c.try_borrow().ok().map(|s| s.dir.to_string_lossy().to_lowercase())).unwrap_or_default();
    let hot = NAVHOT.get();
    NAV.with_borrow(|n| {
        let here = n.iter().enumerate().filter(|(_, it)| !it.path.as_os_str().is_empty() && cur.starts_with(&it.path.to_string_lossy().to_lowercase())).max_by_key(|(_, it)| it.path.as_os_str().len()).map(|(i, _)| i);
        let mut y = sc(8) - NAVSCROLL.get();
        for (i, it) in n.iter().enumerate() {
            if it.path.as_os_str().is_empty() {
                SelectObject(dc, f_head);
                text(dc, &it.title.to_uppercase(), rc(sc(18), y + sc(6), cr.right - sc(8), y + sc(NAV_HEAD)), pal().dim, DT_LEFT);
                y += sc(NAV_HEAD);
                continue;
            }
            let hgt = nav_h(it);
            let r = rc(sc(8), y, cr.right - sc(8), y + hgt);
            let (th, ta) = (hv(5000 + i as i32, hot == i as i32), hv(6000 + i as i32, here == Some(i)));
            let p = press_t(5000 + i as i32);
            if th.max(ta) > 0.01 || p > 0.0 { fill(dc, r, mix(mix(mix(pal().bg, pal().hover, th), pal().active, ta), pal().accent, 0.3 * p), sc(10)); }
            if ta > 0.01 { fill(dc, rc(r.left, y + sc(10), r.left + sc(3), y + hgt - sc(10)), mix(pal().active, pal().accent, ta), sc(3)); }
            let line = rc(r.left, y, r.right, y + sc(NAV_ROW)); // the title line (a drive has its usage bar below it)
            SelectObject(dc, f_glyph);
            text(dc, it.glyph, rc(r.left + sc(10), line.top, r.left + sc(40), line.bottom), mix(pal().dim, pal().accent, ta), DT_CENTER);
            SelectObject(dc, f_txt);
            text(dc, &it.title, rc(r.left + sc(48), line.top, r.right - sc(8), line.bottom), mix(pal().dim, pal().text, ta.max(th)), DT_LEFT);
            if let Some((free, total)) = it.cap {
                // usage bar like Windows' "This PC": accent, red once the drive is more than 90 % full
                let used = 1.0 - free as f32 / total as f32;
                let bar = rc(r.left + sc(48), y + sc(30), r.right - sc(14), y + sc(34));
                fill(dc, bar, mix(pal().bg, pal().text, 0.12), sc(4));
                let fw = ((bar.right - bar.left) as f32 * used) as i32;
                fill(dc, rc(bar.left, bar.top, bar.left + fw.max(sc(4)), bar.bottom), if used > 0.9 { winrust_common::style::BAD } else { pal().accent }, sc(4));
                SelectObject(dc, f_small);
                let gb = |b: u64| b as f64 / 1_073_741_824.0;
                text(dc, &format!("{:.0} GB free of {:.0} GB", gb(free), gb(total)), rc(bar.left, bar.bottom + sc(1), r.right - sc(8), y + hgt - sc(2)), pal().dim, DT_LEFT);
            }
            y += hgt;
        }
    });
    fill(dc, rc(cr.right - 1, 0, cr.right, cr.bottom), pal().line, 0); // hairline between the pane and the list
    BitBlt(wdc, 0, 0, cr.right, cr.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, of);
    for f in [f_txt, f_head, f_glyph, f_small] { DeleteObject(f); }
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    if BUSY.with(|b| b[PANE.get()].get()) { SetTimer(hwnd, 4, 16, None); } else { KillTimer(hwnd, 4); }
    EndPaint(hwnd, &ps);
}

pub unsafe extern "system" fn nav_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
    match m {
        WM_PAINT => paint_nav(h),
        WM_ERASEBKGND => return 1,
        WM_TIMER if wp == 4 => { InvalidateRect(h, ptr::null(), 0); }
        WM_MOUSEMOVE => {
            let k = nav_hit(y).map_or(-1, |i| i as i32);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if NAVHOT.replace(k) != k { InvalidateRect(h, ptr::null(), 0); }
        }
        WM_MOUSELEAVE => { NAVHOT.set(-1); InvalidateRect(h, ptr::null(), 0); }
        // one wheel notch (120) = two rows
        WM_MOUSEWHEEL => nav_scroll(h, -i32::from((wp >> 16) as u16 as i16) * sc(NAV_ROW * 2) / 120),
        WM_RBUTTONUP => {
            if let Some(i) = nav_hit(y) { PostMessageW(GetParent(h), WM_UI, 22, i as isize); }
        }
        WM_LBUTTONDOWN => {
            if let Some(i) = nav_hit(y) {
                PRESS.with(|p| p[0].set((5000 + i as i32, now())));
                InvalidateRect(h, ptr::null(), 0);
                PostMessageW(GetParent(h), WM_UI, 20, i as isize);
            }
        }
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    0
}

#[cfg(test)]
mod nav_tests {
    #[test]
    fn pane_scroll_stays_inside_the_list() {
        use super::nav_clamp;
        assert_eq!(nav_clamp(0, -50, 900, 400), 0);
        assert_eq!(nav_clamp(0, 50, 900, 400), 50);
        assert_eq!(nav_clamp(480, 50, 900, 400), 500);
        assert_eq!(nav_clamp(500, 0, 300, 400), 0); // everything fits
    }
}

#[cfg(test)]
mod name_tail_tests {
    use super::premultiply_mask;

    #[test]
    fn alpha_tail_keeps_rgb_premultiplied() {
        let mut outlined = [0, 0x80, 0, 0];
        premultiply_mask(&mut outlined, 4, 0x00ffffff, 0, false);
        assert_eq!(outlined, [0x80000000, 0x80808080, 0x80000000, 0]);
        let mut opaque = [0, 0x80];
        premultiply_mask(&mut opaque, 2, 0x00ffffff, 0, true);
        assert_eq!(opaque, [0xff000000, 0xff808080]);
    }
}