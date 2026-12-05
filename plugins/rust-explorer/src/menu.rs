//! The folder's own menu, painted in the window's palette (glyph, label, check mark, submenus) instead of the grey system one.
//! Each owner-drawn item starts with an MSAAMENUINFO, so screen readers still read its label.
#![allow(unsafe_op_in_unsafe_fn)]
use crate::ui::{fill, font, pal, sc, text, ui_face};
use winrust_common::style::mix;
use std::cell::{Cell, RefCell};
use windows_sys::Win32::{Foundation::*, Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*}, System::Threading::GetCurrentThreadId, UI::{Controls::*, Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass}, WindowsAndMessaging::*}};

#[repr(C)]
struct Entry {
    msaa_sig: u32, // MSAAMENUINFO: signature, length, text
    msaa_len: u32,
    msaa_text: *const u16,
    label: Vec<u16>,
    glyph: &'static str,
    checked: bool,
    sep: bool,
    sub: bool,
    disabled: bool,
}


thread_local! {
    static ITEMS: RefCell<Vec<Box<Entry>>> = const { RefCell::new(Vec::new()) }; // alive while the menu is open
    static OPEN: Cell<(HHOOK, i32)> = const { Cell::new((std::ptr::null_mut(), 0)) }; // window hook, menu animation to give back
}

/// The menu's panel: a step up from the window's background, like a card.
fn panel() -> u32 {
    winrust_common::style::card()
}

unsafe fn is_menu(w: HWND) -> bool {
    let mut class = [0u16; 8];
    let n = GetClassNameW(w, class.as_mut_ptr(), class.len() as i32);
    class[..n.max(0) as usize] == [35, 51, 50, 55, 54, 56] // "#32768"
}

/// While one of our menus is up, each menu window it opens (submenus too) gets round corners, a hairline border in
/// the palette and a frame painted like its panel, instead of the system's square light one.
unsafe extern "system" fn on_call(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let c = &*(lp as *const CWPSTRUCT);
        if c.message == WM_CREATE && is_menu(c.hwnd) {
            let round: u32 = 2; // DWMWCP_ROUND
            DwmSetWindowAttribute(c.hwnd, 33, &round as *const u32 as _, 4); // DWMWA_WINDOW_CORNER_PREFERENCE
            let border = mix(panel(), pal().text, 0.16);
            DwmSetWindowAttribute(c.hwnd, 34, &border as *const u32 as _, 4); // DWMWA_BORDER_COLOR
            SetWindowSubclass(c.hwnd, Some(frame_proc), 7, 0);
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wp, lp)
}

unsafe extern "system" fn frame_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    match m {
        WM_NCPAINT => {
            let mut wr: RECT = std::mem::zeroed();
            let mut cr: RECT = std::mem::zeroed();
            GetWindowRect(h, &mut wr);
            GetClientRect(h, &mut cr);
            MapWindowPoints(h, std::ptr::null_mut(), &mut cr as *mut RECT as *mut POINT, 2);
            let dc = GetWindowDC(h);
            ExcludeClipRect(dc, cr.left - wr.left, cr.top - wr.top, cr.right - wr.left, cr.bottom - wr.top);
            fill(dc, RECT { left: 0, top: 0, right: wr.right - wr.left, bottom: wr.bottom - wr.top }, panel(), 0);
            ReleaseDC(h, dc);
            0
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(h, Some(frame_proc), 7);
            DefSubclassProc(h, m, wp, lp)
        }
        _ => DefSubclassProc(h, m, wp, lp),
    }
}
unsafe fn insert(m: HMENU, id: usize, label: &str, glyph: &'static str, checked: bool, sep: bool, sub: HMENU) {
    insert_ex(m, id, label, glyph, checked, sep, sub, false);
}

unsafe fn insert_ex(m: HMENU, id: usize, label: &str, glyph: &'static str, checked: bool, sep: bool, sub: HMENU, disabled: bool) {
    let label: Vec<u16> = label.encode_utf16().chain([0]).collect();
    let mut e = Box::new(Entry { msaa_sig: 0xAA0D_F00D, msaa_len: label.len() as u32 - 1, msaa_text: std::ptr::null(), label, glyph, checked, sep, sub: !sub.is_null(), disabled });
    e.msaa_text = e.label.as_ptr();
    let mut mi: MENUITEMINFOW = std::mem::zeroed();
    mi.cbSize = size_of::<MENUITEMINFOW>() as u32;
    mi.fMask = MIIM_FTYPE | MIIM_ID | MIIM_DATA | MIIM_STATE | if sub.is_null() { 0 } else { MIIM_SUBMENU };
    mi.fType = MFT_OWNERDRAW | if sep { MFT_SEPARATOR } else { 0 };
    mi.fState = if checked { MFS_CHECKED } else { 0 } | if disabled { MFS_DISABLED } else { 0 };
    mi.wID = id as u32;
    mi.hSubMenu = sub;
    mi.dwItemData = &*e as *const Entry as usize;
    InsertMenuItemW(m, GetMenuItemCount(m) as u32, 1, &mi);
    ITEMS.with_borrow_mut(|v| v.push(e));
}

pub unsafe fn item(m: HMENU, id: usize, glyph: &'static str, label: &str, checked: bool) {
    insert(m, id, label, glyph, checked, false, std::ptr::null_mut());
}

pub unsafe fn sep(m: HMENU) {
    insert(m, 0, "", "", false, true, std::ptr::null_mut());
}

pub unsafe fn submenu(m: HMENU, glyph: &'static str, label: &str, sub: HMENU) {
    insert(m, 0, label, glyph, false, false, sub);
}

/// A grey line that cannot be picked (a heading, or "empty" in a submenu).
pub unsafe fn note(m: HMENU, label: &str) {
    insert_ex(m, 0, label, "", false, false, std::ptr::null_mut(), true);
}


/// Paints `m` and its submenus as our panel; give the brush to `release` once the menu is closed.
/// Menu animation is off meanwhile: a window that fades in shows the system's white first frame, not our items.
pub unsafe fn theme(m: HMENU) -> HBRUSH {
    let bg = CreateSolidBrush(panel());
    let mut info: MENUINFO = std::mem::zeroed();
    info.cbSize = size_of::<MENUINFO>() as u32;
    info.fMask = MIM_BACKGROUND | MIM_APPLYTOSUBMENUS;
    info.hbrBack = bg;
    SetMenuInfo(m, &info);
    if OPEN.get().0.is_null() {
        let hook = SetWindowsHookExW(WH_CALLWNDPROC, Some(on_call), std::ptr::null_mut(), GetCurrentThreadId());
        let mut animated = 0i32;
        SystemParametersInfoW(SPI_GETMENUANIMATION, 0, &mut animated as *mut i32 as _, 0);
        if animated != 0 {
            SystemParametersInfoW(SPI_SETMENUANIMATION, 0, std::ptr::null_mut(), 0);
        }
        OPEN.set((hook, animated));
    }
    bg
}

pub unsafe fn release(bg: HBRUSH) {
    let (hook, animated) = OPEN.replace((std::ptr::null_mut(), 0));
    if !hook.is_null() {
        UnhookWindowsHookEx(hook);
    }
    if animated != 0 {
        SystemParametersInfoW(SPI_SETMENUANIMATION, 0, 1 as _, 0);
    }
    DeleteObject(bg as _);
}
/// Forgets the items of a menu that was shown with its own TrackPopupMenu (after it is closed).
pub fn clear() {
    ITEMS.with_borrow_mut(|v| v.clear());
}

/// Shows the menu at the pointer and returns the picked id (0: none). Destroys the menu.
pub unsafe fn track(h: HWND, m: HMENU) -> i32 {
    let bg = theme(m);
    let mut pt: POINT = std::mem::zeroed();
    GetCursorPos(&mut pt);
    let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NOANIMATION, pt.x, pt.y, 0, h, std::ptr::null());
    DestroyMenu(m);
    release(bg);
    clear();
    id
}

/// The entry behind a menu message's item data, if it is one of ours (the shell's context menu draws its own).
fn ours<'a>(ctl: u32, data: usize) -> Option<&'a Entry> {
    if ctl != ODT_MENU {
        return None;
    }
    let p = ITEMS.with_borrow(|v| v.iter().map(|e| &**e as *const Entry).find(|&p| p as usize == data))?;
    Some(unsafe { &*p }) // boxed: stays put until `track` clears the list, after the menu is gone
}

/// WM_MEASUREITEM / WM_DRAWITEM for our items; false: not ours.
pub unsafe fn message(h: HWND, msg: u32, lp: LPARAM) -> bool {
    if msg == WM_MEASUREITEM {
        let mi = &mut *(lp as *mut MEASUREITEMSTRUCT);
        let Some(e) = ours(mi.CtlType, mi.itemData) else { return false };
        if e.sep {
            (mi.itemWidth, mi.itemHeight) = (0, sc(9) as u32);
            return true;
        }
        let dc = GetDC(h);
        let f = font(14, 400, ui_face()) as HFONT;
        let old = SelectObject(dc, f as _);
        let mut size: SIZE = std::mem::zeroed();
        GetTextExtentPoint32W(dc, e.label.as_ptr(), e.msaa_len as i32, &mut size);
        SelectObject(dc, old);
        DeleteObject(f as _);
        ReleaseDC(h, dc);
        (mi.itemWidth, mi.itemHeight) = ((size.cx + sc(76)) as u32, sc(34) as u32);
        return true;
    }
    let di = &*(lp as *const DRAWITEMSTRUCT);
    let Some(e) = ours(di.CtlType, di.itemData) else { return false };
    let (dc, r) = (di.hDC, di.rcItem);
    fill(dc, r, panel(), 0);
    if e.sep {
        let y = (r.top + r.bottom) / 2;
        fill(dc, RECT { left: r.left + sc(12), top: y, right: r.right - sc(12), bottom: y + 1 }, mix(panel(), pal().text, 0.10), 0);
        return true;
    }
    if di.itemState & ODS_SELECTED != 0 && !e.disabled {
        fill(dc, RECT { left: r.left + sc(4), top: r.top + sc(1), right: r.right - sc(4), bottom: r.bottom - sc(1) }, mix(panel(), pal().text, 0.08), sc(8));
    }
    SetBkMode(dc, TRANSPARENT as i32);
    let (f_txt, f_glyph) = (font(14, 400, ui_face()) as HFONT, font(15, 400, winrust_common::style::icon_face()) as HFONT);
    let old = SelectObject(dc, f_glyph as _);
    text(dc, e.glyph, RECT { left: r.left + sc(12), right: r.left + sc(36), ..r }, pal().dim, DT_CENTER);
    let right = RECT { left: r.right - sc(32), right: r.right - sc(8), ..r };
    if e.checked {
        text(dc, "\u{E73E}", right, pal().accent, DT_CENTER);
    }
    if e.sub {
        text(dc, "\u{E76C}", right, pal().dim, DT_CENTER);
    }
    SelectObject(dc, f_txt as _);
    let label = String::from_utf16_lossy(&e.label[..e.msaa_len as usize]);
    text(dc, &label, RECT { left: r.left + sc(44), right: r.right - sc(30), ..r }, if e.disabled { pal().dim } else { pal().text }, DT_LEFT);
    SelectObject(dc, old);
    DeleteObject(f_txt as _);
    DeleteObject(f_glyph as _);
    if e.sub {
        ExcludeClipRect(dc, r.left, r.top, r.right, r.bottom); // keeps the system from painting its own arrow over ours
    }
    true
}
