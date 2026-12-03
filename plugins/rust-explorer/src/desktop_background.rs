//! Solid-color presets for the WinRust desktop. With no override, follow Windows wallpaper.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use std::cell::Cell;
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, HDC};
use windows_sys::Win32::UI::Controls::Dialogs::{CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW};

const SYSTEM: usize = 4600;
const CUSTOM: usize = 4607;
const PRESETS: [(&str, u32); 6] = [
    ("纯黑", 0x000000), ("深灰", 0x272421), ("深蓝", 0x54321a),
    ("墨绿", 0x355029), ("暖米色", 0xbfd4ec), ("浅灰", 0xd8d8d8),
];
const KEY: &str = "desktop-color.txt";

fn parse(text: &str) -> Option<u32> {
    let value = u32::from_str_radix(text.trim(), 16).ok()?;
    (value <= 0x00ff_ffff).then_some(value)
}

thread_local! {
    static CHOICE: Cell<Option<u32>> = Cell::new(workspace::pref(KEY).and_then(|s| parse(&s)));
    static PALETTE: RefCell<[u32; 16]> = const { RefCell::new([0; 16]) };
}

pub(crate) fn solid() -> Option<u32> { CHOICE.get() }

pub(crate) unsafe fn wallpaper_menu(parent: HMENU) {
    let m = CreatePopupMenu();
    let chosen = solid();
    menu::item(m, SYSTEM, "\u{E8B9}", "跟随系统壁纸", chosen.is_none());
    menu::sep(m);
    for (i, &(label, color)) in PRESETS.iter().enumerate() {
        menu::item(m, SYSTEM + i + 1, "\u{E91F}", label, chosen == Some(color));
    }
    menu::item(m, CUSTOM, "\u{E790}", "自定义颜色…", chosen.is_some_and(|c| !PRESETS.iter().any(|(_, p)| *p == c)));
    menu::submenu(parent, "\u{E91B}", "桌面背景", m);
}

pub(crate) unsafe fn choose(h: HWND, id: usize) -> bool {
    let next = match id {
        SYSTEM => None,
        4601..=4606 => Some(PRESETS[id - SYSTEM - 1].1),
        CUSTOM => {
            let mut colors = PALETTE.with_borrow(|p| *p);
            let mut cc: CHOOSECOLORW = std::mem::zeroed();
            cc.lStructSize = size_of::<CHOOSECOLORW>() as u32;
            cc.hwndOwner = h;
            cc.rgbResult = solid().unwrap_or_default();
            cc.lpCustColors = colors.as_mut_ptr();
            cc.Flags = CC_RGBINIT | CC_FULLOPEN;
            if ChooseColorW(&mut cc) == 0 { return true; }
            PALETTE.set(colors);
            Some(cc.rgbResult)
        }
        _ => return false,
    };
    let text = next.map_or_else(|| "system".into(), |c| format!("{c:06x}"));
    if workspace::save_pref(h, KEY, &text) {
        CHOICE.set(next);
        desk::background_changed(h);
    }
    true
}

pub(crate) unsafe fn paint(dc: HDC, h: HWND) -> bool {
    let Some(color) = solid() else { return false };
    let mut r: RECT = std::mem::zeroed();
    GetClientRect(h, &mut r);
    let brush = CreateSolidBrush(color);
    FillRect(dc, &r, brush);
    DeleteObject(brush);
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn solid_black_is_distinct_from_following_system() {
        assert_eq!(super::parse("000000"), Some(0));
        assert_eq!(super::parse("system"), None);
        assert_eq!(super::parse("1000000"), None);
    }
}
