//! The icon in the notification area: its picture and tooltip, its menu, and the notifications it
//! shows (balloons, which Windows 10 and 11 show as notifications under the app's name).
//!
//! Windows' own Shell_NotifyIcon with a hidden window of ours for its callbacks, on the UI thread,
//! as Reactor's notify icon was (the window is still called "windows-notifyicon" and the callback
//! is still WM_USER+1 in NOTIFYICON_VERSION_4's form, which the tests post to). A click on the icon
//! and a pick from its menu go to the app through `events`; the menu is Windows' own popup menu,
//! from the items the app last gave (`set_menu`), so it shows at once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_USER, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, GetCursorPos,
    GetSystemMetrics, HICON, IMAGE_ICON, LR_LOADFROMFILE, LoadImageW, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSGFLT_ALLOW,
    PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SetForegroundWindow, TPM_BOTTOMALIGN,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CONTEXTMENU, WM_NULL, WM_USER,
    WNDCLASSW,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::app::Event;

const CLASS: PCWSTR = w!("remoteman-host-app-notifyicon");
const CALLBACK: u32 = WM_USER + 1;
const ID: u32 = 1;
/// The icon chosen with the keyboard (NIN_SELECT | NINF_KEY).
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

/// An item of the icon's menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// A line that can be chosen, and the key the app gets for it.
    Action { key: &'static str, text: String },
    /// A line of words that can't be chosen.
    Line(String),
    Separator,
}

struct Tray {
    hwnd: HWND,
    events: Sender<Event>,
    menu: Vec<Item>,
    /// What the icon shows: the picture's file and the tooltip, kept to show again when Explorer
    /// restarts.
    icon: String,
    tip: String,
    icons: HashMap<String, HICON>,
    taskbar_created: u32,
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// Puts the icon in the notification area, with this picture (an .ico file) and tooltip.
pub fn start(icon: &str, tip: &str, events: Sender<Event>) {
    // SAFETY: a window class and a hidden window of this module, on this (the UI) thread.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance.into(), lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&class);
        match CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, w!("windows-notifyicon"), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(instance.into()), None) {
            Ok(hwnd) => hwnd,
            Err(e) => {
                crate::log::say(&format!("no notification icon ({e})"));
                return;
            }
        }
    };
    // SAFETY: plain calls on our window.
    let taskbar_created = unsafe {
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        // So Explorer (and a test) may reach it from another integrity level.
        let _ = ChangeWindowMessageFilterEx(hwnd, CALLBACK, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None);
        taskbar_created
    };
    TRAY.with(|t| {
        *t.borrow_mut() = Some(Tray { hwnd, events, menu: Vec::new(), icon: icon.to_owned(), tip: tip.to_owned(), icons: HashMap::new(), taskbar_created });
    });
    add();
}

/// The icon in the notification area, as the app last said.
fn add() {
    TRAY.with(|t| {
        let mut t = t.borrow_mut();
        let Some(t) = t.as_mut() else { return };
        let mut data = t.data(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        // SAFETY: plain calls with data that lives through them.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
                crate::log::say("the notification icon couldn't be added");
            }
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
        }
    });
}

/// A new picture or tooltip.
pub fn set(icon: &str, tip: &str) {
    TRAY.with(|t| {
        let mut t = t.borrow_mut();
        let Some(t) = t.as_mut() else { return };
        if t.icon == icon && t.tip == tip {
            return;
        }
        t.icon = icon.to_owned();
        t.tip = tip.to_owned();
        let data = t.data(NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        // SAFETY: plain call.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    });
}

/// The menu to show the next time the icon is right-clicked.
pub fn set_menu(items: Vec<Item>) {
    TRAY.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            t.menu = items;
        }
    });
}

/// A notification from the icon. The title is cut to 63 UTF-16 units, the text to 255.
pub fn notify(title: &str, text: &str) {
    TRAY.with(|t| {
        let mut t = t.borrow_mut();
        let Some(t) = t.as_mut() else { return };
        let mut data = t.data(NIF_INFO);
        fill(&mut data.szInfoTitle, title);
        fill(&mut data.szInfo, text);
        // The app's own icon, at notification size (the exe's).
        data.dwInfoFlags = NIIF_USER;
        // SAFETY: plain call.
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool() {
            crate::log::say("the notification wasn't shown");
        }
    });
}

/// Takes the icon away (as the app ends).
pub fn remove() {
    TRAY.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            let data = t.data(Default::default());
            // SAFETY: plain call.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            }
        }
    });
}

impl Tray {
    fn data(&mut self, flags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        let icon = self.hicon();
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ID,
            uFlags: flags,
            uCallbackMessage: CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        fill(&mut data.szTip, &self.tip);
        data
    }

    /// The picture's icon, loaded once a file.
    fn hicon(&mut self) -> HICON {
        if let Some(icon) = self.icons.get(&self.icon) {
            return *icon;
        }
        // SAFETY: plain calls; the icon is kept for as long as the app runs.
        let icon = unsafe {
            LoadImageW(None, &HSTRING::from(self.icon.as_str()), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_LOADFROMFILE)
                .map(|h| HICON(h.0))
                .unwrap_or_default()
        };
        if icon.is_invalid() {
            crate::log::say(&format!("couldn't load the icon {}", self.icon));
        }
        self.icons.insert(self.icon.clone(), icon);
        icon
    }
}

/// `text` into a null-terminated buffer, cut to fit, without null characters or half a pair.
fn fill<const N: usize>(buffer: &mut [u16; N], text: &str) {
    let units: Vec<u16> = text.encode_utf16().filter(|u| *u != 0).collect();
    let mut length = units.len().min(N - 1);
    if length < units.len() && length > 0 && (0xD800..0xDC00).contains(&units[length - 1]) {
        length -= 1;
    }
    buffer[..length].copy_from_slice(&units[..length]);
    buffer[length] = 0;
}

fn send(event: Event) {
    TRAY.with(|t| {
        // (Not while the app's own call into Windows is under way and holds it.)
        if let Ok(t) = t.try_borrow()
            && let Some(t) = t.as_ref()
        {
            let _ = t.events.send(event);
        }
    });
}

/// The menu at the pointer (or where the icon said), and what was picked from it.
fn show_menu(hwnd: HWND, at: Option<POINT>) {
    let items = TRAY.with(|t| t.borrow().as_ref().map(|t| t.menu.clone()).unwrap_or_default());
    if items.is_empty() {
        return;
    }
    let mut keys = Vec::new();
    // SAFETY: a menu of ours, shown and destroyed here; TrackPopupMenuEx runs its own loop, which
    // dispatches the app's messages meanwhile (nothing of the app is borrowed here).
    let picked = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for item in &items {
            match item {
                Item::Action { key, text } => {
                    keys.push(*key);
                    let _ = AppendMenuW(menu, MF_STRING, keys.len(), &HSTRING::from(text.as_str()));
                }
                Item::Line(text) => {
                    let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(text.as_str()));
                }
                Item::Separator => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
            }
        }
        let at = at.unwrap_or_else(|| {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            p
        });
        // So the menu goes when the owner clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN).0, at.x, at.y, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        picked.0 as usize
    };
    if picked > 0
        && let Some(key) = keys.get(picked - 1)
    {
        send(Event::Menu(key));
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let taskbar_created = TRAY.with(|t| t.try_borrow().ok().and_then(|t| t.as_ref().map(|t| t.taskbar_created))).unwrap_or(u32::MAX);
    if message == taskbar_created {
        // Explorer restarted: the icon again.
        add();
        return LRESULT(0);
    }
    if message == CALLBACK {
        // Version 4: the event in lParam's low word, the anchor in wParam.
        let event = (lparam.0 as u32) & 0xFFFF;
        let at = POINT { x: wparam.0 as u16 as i16 as i32, y: (wparam.0 >> 16) as u16 as i16 as i32 };
        match event {
            e if e == NIN_SELECT || e == NIN_KEYSELECT => send(Event::Open(None)),
            WM_CONTEXTMENU => show_menu(hwnd, (at.x != 0 || at.y != 0).then_some(at)),
            _ => {}
        }
        return LRESULT(0);
    }
    // SAFETY: the default for everything else.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
