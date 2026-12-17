//! The client's input, put into the desktop with `SendInput` (and touches with
//! `InjectTouchInput`).
//!
//! Where this works and where it doesn't. `SendInput` reaches the desktop of the session the
//! calling process is in, and only the input desktop of that session. So this host must run in
//! the console's session, not in session 0. The sign-in screen, the lock screen and Windows'
//! own permission prompts are on the Winlogon desktop, which only a SYSTEM process attached to
//! that desktop may put input into: the service (`service.rs`) starts this host as SYSTEM in
//! the console's session, and each injection first follows the input desktop
//! (`crate::desk::follow`). A host started any other way reaches the user's desktop only.
//! Windows also drops input meant for a window of a more privileged process, which doesn't
//! arise here because the display driver already makes this host run elevated.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use remoteman_core::{Button, Event, PenPhase, TouchPhase};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_PAUSE,
};
use windows::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectSyntheticPointerInput, InjectTouchInput, POINTER_FLAG_FIRSTBUTTON, POINTER_FLAG_NEW, POINTER_FLAG_SECONDBUTTON, POINTER_PEN_INFO, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_FLAGS, POINTER_INFO, POINTER_TOUCH_INFO,
    TOUCH_FEEDBACK_NONE,
};
use windows::Win32::UI::Controls::{CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_DEFAULT, POINTER_TYPE_INFO};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_MASK_PRESSURE, PEN_MASK_ROTATION, PEN_MASK_TILT_X, PEN_MASK_TILT_Y, PT_PEN, PT_TOUCH, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TOUCH_MASK_CONTACTAREA, XBUTTON1, XBUTTON2};

use crate::display::Area;
use crate::input_timing::{Injection, measure};

mod click;
pub(crate) mod coordinates;

static CLICK_MODE: std::sync::LazyLock<click::Mode> = std::sync::LazyLock::new(|| {
    click::Mode::parse(std::env::var("RM_INPUT_CLICK").ok().as_deref())
});

pub(crate) fn supports_button_at() -> bool {
    *CLICK_MODE != click::Mode::Legacy
}

/// The dedicated worker and fast desktop check run unless explicitly
/// disabled. Keep malformed overrides on the conservative path.
pub(crate) fn default_on(value: Option<&str>) -> bool {
    matches!(value, None | Some("1"))
}

/// A synthetic pen device (`CreateSyntheticPointerDevice`), destroyed when dropped.
struct PenDevice(HSYNTHETICPOINTERDEVICE);

// SAFETY: the handle is only used through `&mut self` of the injector that owns it, and
// Windows lets any thread of the process use it.
unsafe impl Send for PenDevice {}

impl PenDevice {
    fn create() -> windows::core::Result<Self> {
        // SAFETY: plain call: one pen, with Windows' own feedback (the pen cursor).
        unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) }.map(Self)
    }
}

impl Drop for PenDevice {
    fn drop(&mut self) {
        // SAFETY: a device `create` made, destroyed once.
        unsafe { DestroySyntheticPointerDevice(self.0) };
    }
}

/// Where the pen is, as far as Windows has been told.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PenState {
    /// Not in range of the screen.
    Away,
    Hovering,
    Down,
}

/// How a key is given to Windows.
#[derive(Clone, Copy)]
enum Key {
    /// A scancode of the PC keyboard (set 1), and whether it is one of the "extended" keys
    /// (sent with an E0 prefix: the arrows, the right-hand modifiers, the keypad's Enter...).
    Scan(u16, bool),
    /// By its virtual key: Pause, whose scancode is a sequence `SendInput` can't express.
    Virtual(VIRTUAL_KEY),
}

/// A USB HID usage (page 7, the key's physical position) as Windows wants the same key. By
/// scancode, so that the desktop's own keyboard layout decides what the key types, as it does
/// for a keyboard plugged into the PC.
fn key(usage: u16) -> Option<Key> {
    const fn s(code: u16) -> Option<Key> {
        Some(Key::Scan(code, false))
    }
    const fn e(code: u16) -> Option<Key> {
        Some(Key::Scan(code, true))
    }
    // Letters, in the usages' alphabetical order.
    const LETTERS: [u16; 26] = [0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C];
    match usage {
        0x04..=0x1D => s(LETTERS[(usage - 0x04) as usize]),
        // 1 to 9, then 0.
        0x1E..=0x27 => s(usage - 0x1E + 0x02),
        0x28 => s(0x1C), // Enter
        0x29 => s(0x01), // Escape
        0x2A => s(0x0E), // Backspace
        0x2B => s(0x0F), // Tab
        0x2C => s(0x39), // Space
        0x2D => s(0x0C), // -
        0x2E => s(0x0D), // =
        0x2F => s(0x1A), // [
        0x30 => s(0x1B), // ]
        0x31 | 0x32 => s(0x2B), // \ and the ISO key beside Enter
        0x33 => s(0x27), // ;
        0x34 => s(0x28), // '
        0x35 => s(0x29), // `
        0x36 => s(0x33), // ,
        0x37 => s(0x34), // .
        0x38 => s(0x35), // /
        0x39 => s(0x3A), // Caps Lock
        0x3A..=0x43 => s(usage - 0x3A + 0x3B), // F1 to F10
        0x44 => s(0x57), // F11
        0x45 => s(0x58), // F12
        0x46 => e(0x37), // Print Screen
        0x47 => s(0x46), // Scroll Lock
        0x48 => Some(Key::Virtual(VK_PAUSE)),
        0x49 => e(0x52), // Insert
        0x4A => e(0x47), // Home
        0x4B => e(0x49), // Page Up
        0x4C => e(0x53), // Delete
        0x4D => e(0x4F), // End
        0x4E => e(0x51), // Page Down
        0x4F => e(0x4D), // Right
        0x50 => e(0x4B), // Left
        0x51 => e(0x50), // Down
        0x52 => e(0x48), // Up
        0x53 => e(0x45), // Num Lock (extended 0x45; non-extended 0x45 is Pause)
        0x54 => e(0x35), // Keypad /
        0x55 => s(0x37), // Keypad *
        0x56 => s(0x4A), // Keypad -
        0x57 => s(0x4E), // Keypad +
        0x58 => e(0x1C), // Keypad Enter
        0x59 => s(0x4F), // Keypad 1 to 9, 0, .
        0x5A => s(0x50),
        0x5B => s(0x51),
        0x5C => s(0x4B),
        0x5D => s(0x4C),
        0x5E => s(0x4D),
        0x5F => s(0x47),
        0x60 => s(0x48),
        0x61 => s(0x49),
        0x62 => s(0x52),
        0x63 => s(0x53),
        0x64 => s(0x56), // the ISO key beside the left Shift
        0x65 => e(0x5D), // Menu
        0x68..=0x72 => s(usage - 0x68 + 0x64), // F13 to F23
        0x73 => s(0x76), // F24
        0x7F => e(0x20), // Mute
        0x80 => e(0x30), // Volume up
        0x81 => e(0x2E), // Volume down
        0x87 => s(0x73), // International 1 to 5 (Japanese keyboards)
        0x88 => s(0x70),
        0x89 => s(0x7D),
        0x8A => s(0x79),
        0x8B => s(0x7B),
        0xE0 => s(0x1D), // Left Control
        0xE1 => s(0x2A), // Left Shift
        0xE2 => s(0x38), // Left Alt
        0xE3 => e(0x5B), // Left Windows
        0xE4 => e(0x1D), // Right Control
        0xE5 => s(0x36), // Right Shift
        0xE6 => e(0x38), // Right Alt
        0xE7 => e(0x5C), // Right Windows
        _ => None,
    }
}

fn key_input(key: Key, down: bool) -> INPUT {
    let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    let ki = match key {
        Key::Scan(code, extended) => KEYBDINPUT { wScan: code, dwFlags: KEYEVENTF_SCANCODE | up | if extended { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() },
        Key::Virtual(vk) => KEYBDINPUT { wVk: vk, dwFlags: up, ..Default::default() },
    };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, ..Default::default() } } }
}

/// One notch of a mouse wheel is 120 units to Windows, and scrolls about three lines. The
/// client sends pixels; this many of them are taken for a notch. Programs that scroll smoothly
/// take the units as they come, the others add them up to whole notches.
const PIXELS_PER_NOTCH: f32 = 50.0;

enum Pointer {
    Relative,
    Absolute { pixel: POINT, desktop: String },
    Unconfirmed,
}

#[cfg(test)]
#[derive(Default)]
struct RecordedDesktop {
    name: &'static str,
    cursor: Option<(windows::Win32::UI::WindowsAndMessaging::CURSORINFO_FLAGS, POINT)>,
    checks: usize,
    queries: usize,
    next_taken: Option<u32>,
}

pub struct Injector {
    /// Where the client's display is on the Windows desktop.
    area: Arc<Mutex<Area>>,
    /// What the client holds down, to let go of when it leaves.
    keys: BTreeSet<u16>,
    buttons: Vec<Button>,
    click_mode: click::Mode,
    /// Tests can inspect the Win32 packets without injecting into the desktop.
    #[cfg(test)]
    recorded_inputs: Option<Arc<Mutex<Vec<INPUT>>>>,
    #[cfg(test)]
    pub(crate) recorded_result: (bool, bool), // desktop found, input accepted
    #[cfg(test)]
    recorded_desktop: RecordedDesktop,
    pointer: Pointer,
    /// Parts of a pixel and of a wheel unit not yet passed on.
    moved: (f32, f32),
    scrolled: (f32, f32),
    /// Fingers on the screen, by the client's slot: where each is, in desktop pixels.
    touches: BTreeMap<u8, POINT>,
    /// Whether touch injection could be set up; not tried until the first touch.
    touch: Option<bool>,
    /// The synthetic pen device, made at the first pen event; and whether making it failed.
    pen_device: Option<PenDevice>,
    pen_failed: bool,
    pen_state: PenState,
    /// The virtual game controller (gamepad.rs).
    gamepad: crate::gamepad::Gamepad,
    /// Events Windows didn't take, and whether that has been said.
    refused: u32,
    /// Relative moves since `moves.2`, for the log: how many, and the longest gap between two
    /// (under 100 ms, so pauses don't count), and when the last came.
    moves: (u32, f32, std::time::Instant, Option<std::time::Instant>),
}

impl Injector {
    pub fn new(area: Arc<Mutex<Area>>) -> Self {
        Self::with_rumble(area, None)
    }

    pub fn with_rumble(area: Arc<Mutex<Area>>, rumble: Option<crate::gamepad::RumbleSink>) -> Self {
        Self {
            area,
            keys: BTreeSet::new(),
            buttons: Vec::new(),
            click_mode: *CLICK_MODE,
            #[cfg(test)]
            recorded_inputs: None,
            #[cfg(test)]
            recorded_result: (true, true),
            #[cfg(test)]
            recorded_desktop: RecordedDesktop::default(),
            pointer: Pointer::Relative,
            moved: (0.0, 0.0),
            scrolled: (0.0, 0.0),
            touches: BTreeMap::new(),
            touch: None,
            pen_device: None,
            pen_failed: false,
            pen_state: PenState::Away,
            gamepad: crate::gamepad::Gamepad::with_rumble(rumble),
            refused: 0,
            moves: (0, 0.0, std::time::Instant::now(), None),
        }
    }

    /// Show the pointer if Windows has hidden it (after typing, or after touch or pen input,
    /// Windows keeps it hidden until a mouse moves): one pixel over and back. A device that
    /// draws the pointer itself is told it's hidden while it is, so without this a session
    /// could start with no pointer until someone moved the PC's own mouse.
    pub fn wake_pointer(&mut self) {
        // Moving the mouse to show it would also move whatever the client is dragging.
        if !self.buttons.is_empty() {
            return;
        }
        self.send(&[mouse_input(MOUSEEVENTF_MOVE, 1, 0, 0), mouse_input(MOUSEEVENTF_MOVE, -1, 0, 0)]);
    }
    fn send(&mut self, inputs: &[INPUT]) {
        self.follow(None);
        self.submit(inputs, None);
    }

    fn send_one(&mut self, input: INPUT, mut timing: Option<&mut Injection>) -> bool {
        self.follow(timing.as_deref_mut());
        self.submit_one(input, timing)
    }

    fn follow(&mut self, mut timing: Option<&mut Injection>) -> Option<String> {
        // Started by the service: onto the desktop that takes input now (the sign-in or lock
        // screen's, or the user's).
        let (name, check) = measure(timing.as_deref_mut().map(|t| &mut t.desk), || {
            #[cfg(test)]
            if self.recorded_inputs.is_some() {
                self.recorded_desktop.checks += 1;
                return (self.recorded_result.0.then(|| self.recorded_desktop.name.to_owned()), "full");
            }
            if crate::hid::desktop_enabled() {
                // A native event in this mode must stay on the same user desktop.
                return (crate::hid::default_desktop().then(|| "Default".to_owned()), "fast");
            }
            crate::desk::follow_for_input()
        });
        if let Some(t) = timing {
            t.desktop = name.is_some();
            t.desk_path = Some(check);
        }
        name
    }

    // CSV v2 requires empty injection fields for a skipped packet, even
    // when the decision to skip needed a desktop check.
    fn skipped(timing: Option<&mut Injection>) {
        if let Some(t) = timing {
            // Preserve the target even when the cursor is already there.
            t.desk = Default::default();
            t.desktop = false;
            t.desk_path = None;
        }
    }

    fn submit_one(&mut self, input: INPUT, timing: Option<&mut Injection>) -> bool {
        self.submit_tagged(&mut [input], timing) == 1
    }

    /// Only the last packet carries the event's tag. For a positioned
    /// button that is always the edge, never the preceding move.
    fn submit_tagged(&mut self, inputs: &mut [INPUT], timing: Option<&mut Injection>) -> u32 {
        if let Some(t) = timing.as_ref().filter(|t| t.tag != 0) {
            let input = inputs.last_mut().expect("a tagged event has a packet");
            match input.r#type {
                INPUT_MOUSE => input.Anonymous.mi.dwExtraInfo = t.tag,
                INPUT_KEYBOARD => input.Anonymous.ki.dwExtraInfo = t.tag,
                _ => unreachable!(),
            }
        }
        self.submit(inputs, timing)
    }

    /// The caller has already followed the input desktop for this event.
    fn submit(&mut self, inputs: &[INPUT], mut timing: Option<&mut Injection>) -> u32 {
        let taken = measure(timing.as_deref_mut().map(|t| &mut t.send), || {
            #[cfg(test)]
            if let Some(recorded) = &self.recorded_inputs {
                recorded.lock().unwrap().extend_from_slice(inputs);
                if let Some(taken) = self.recorded_desktop.next_taken.take() {
                    return taken;
                }
                return if self.recorded_result.1 { inputs.len() as u32 } else { 0 };
            }
            if crate::hid::desktop_enabled() && !crate::hid::default_desktop() {
                return 0;
            }
            // SAFETY: a slice of whole INPUTs and their size.
            unsafe { SendInput(inputs, size_of::<INPUT>() as i32) }
        });
        if let Some(t) = timing {
            t.requested = inputs.len() as u32;
            t.accepted = taken;
        }
        if taken as usize != inputs.len() {
            self.refused += 1;
            if self.refused == 1 {
                tracing::warn!("Windows didn't take an input event ({}); is this process in the desktop's session, and is the desktop the user's (not the sign-in or a permission prompt)? Said once.", windows::core::Error::from_thread());
            }
        }
        taken
    }

    fn cursor_info(&mut self) -> Option<CURSORINFO> {
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        #[cfg(test)]
        if self.recorded_inputs.is_some() {
            self.recorded_desktop.queries += 1;
            let (flags, position) = self.recorded_desktop.cursor?;
            return Some(CURSORINFO { flags, ptScreenPos: position, ..info });
        }
        // SAFETY: cbSize describes the writable CURSORINFO on this thread.
        unsafe { GetCursorInfo(&mut info) }.ok()?;
        Some(info)
    }

    fn move_to(&mut self, x: f32, y: f32, mut timing: Option<&mut Injection>) {
        let pixel = self.target(x, y, timing.as_deref_mut());
        self.clear_relative_remainder();
        let name = self.follow(timing.as_deref_mut());
        // A previous target only warrants a fresh query. Windows or a local
        // mouse may have moved or hidden the cursor since the previous send.
        if let Pointer::Absolute { pixel: last, desktop } = &self.pointer
            && *last == pixel && name.as_ref() == Some(desktop)
            && let Some(info) = self.cursor_info()
            && info.flags == CURSOR_SHOWING && info.ptScreenPos == pixel
        {
            Self::skipped(timing);
            return;
        }

        let (dx, dy) = Self::absolute(pixel);
        let input = mouse_input(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, dx, dy, 0);
        self.pointer = match (self.submit_one(input, timing), name) {
            (true, Some(desktop)) => Pointer::Absolute { pixel, desktop },
            _ => Pointer::Unconfirmed,
        };
    }

    fn absolute(pixel: POINT) -> (i32, i32) {
        // Absolute positions are in 65536ths of the whole desktop (all monitors).
        // SAFETY: no arguments to get wrong.
        let (left, top, width, height) = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN)) };
        let dx = coordinates::absolute(pixel.x, left, width);
        let dy = coordinates::absolute(pixel.y, top, height);
        (dx, dy)
    }

    fn target(&self, x: f32, y: f32, timing: Option<&mut Injection>) -> POINT {
        let area = *self.area.lock().unwrap();
        let pixel = Self::pixel_on(area, x, y);
        if let Some(t) = timing {
            t.record_target(pixel, area);
        }
        pixel
    }

    /// A spot on the client's display, as fractions, in desktop pixels.
    fn pixel(&self, x: f32, y: f32) -> POINT {
        Self::pixel_on(*self.area.lock().unwrap(), x, y)
    }

    pub(crate) fn area(&self) -> Area {
        *self.area.lock().unwrap()
    }

    fn pixel_on(a: Area, x: f32, y: f32) -> POINT {
        POINT { x: a.left + coordinates::pixel(x, a.width), y: a.top + coordinates::pixel(y, a.height) }
    }

    pub fn refused_count(&self) -> u32 {
        self.refused
    }

    pub(crate) fn clear_relative_remainder(&mut self) {
        self.moved = (0.0, 0.0);
    }

    /// There is one Windows pointer. A button held on the other display
    /// can route even a repeated down to a different injector than the move.
    pub(crate) fn take_absolute_from(&mut self, other: &mut Self) {
        if !matches!(other.pointer, Pointer::Relative) {
            self.pointer = std::mem::replace(&mut other.pointer, Pointer::Relative);
        }
    }

    pub fn holds_button(&self, button: Button) -> bool {
        self.buttons.contains(&button)
    }

    pub(crate) fn take_button_from(&mut self, other: &mut Self, button: Button) {
        if other.holds_button(button) {
            other.buttons.retain(|&b| b != button);
            if !self.holds_button(button) {
                self.buttons.push(button);
            }
        }
    }

    /// Keep the desktop's pressed keys and buttons live while their picture is being replaced.
    /// The temporary owner releases them on drop if the picture cannot be restarted.
    pub fn take_pressed(&mut self) -> Self {
        let mut pressed = Self::new(self.area.clone());
        #[cfg(test)]
        {
            pressed.recorded_inputs = self.recorded_inputs.clone();
        }
        pressed.move_pressed_from(self);
        pressed
    }

    /// Move only presses. The new injector keeps its own coordinate space and device state.
    pub fn move_pressed_from(&mut self, previous: &mut Self) {
        self.keys.append(&mut previous.keys);
        for button in std::mem::take(&mut previous.buttons) {
            if !self.holds_button(button) {
                self.buttons.push(button);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn recording(area: Area) -> (Self, Arc<Mutex<Vec<INPUT>>>) {
        let mut injector = Self::new(Arc::new(Mutex::new(area)));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        injector.recorded_inputs = Some(recorded.clone());
        injector.click_mode = click::Mode::Array;
        (injector, recorded)
    }

    /// Send the usual down, including repeats. Only a new press accepted by Windows
    /// can anchor a click position.
    pub fn press(&mut self, button: Button, timing: Option<&mut Injection>, before: impl FnOnce(Option<&mut Injection>)) -> bool {
        let held = self.holds_button(button);
        let accepted = self.button(button, true, timing, |timing| {
            if !held { before(timing); }
        });
        !held && accepted
    }

    fn button(&mut self, button: Button, down: bool, mut timing: Option<&mut Injection>, before: impl FnOnce(Option<&mut Injection>)) -> bool {
        // A failed absolute move must never turn into a press at the old
        // position. Keep releases available even during a desktop switch.
        if down && matches!(self.pointer, Pointer::Unconfirmed) {
            return false;
        }
        let name = self.follow(timing.as_deref_mut());
        if down && let Pointer::Absolute { desktop, .. } = &self.pointer && name.as_ref() != Some(desktop) {
            self.pointer = Pointer::Unconfirmed;
            Self::skipped(timing);
            return false;
        }
        let (flags, data) = Self::button_flags(button, down);
        if name.is_some() {
            before(timing.as_deref_mut());
        }
        let accepted = self.submit_one(mouse_input(flags, 0, 0, data), timing);
        // Preserve the legacy repeat policy, but keep a refused release
        // available for the disconnect path.
        if accepted || (down && !crate::hid::desktop_enabled()) {
            self.set_button(button, down);
        }
        accepted
    }

    fn button_flags(button: Button, down: bool) -> (MOUSE_EVENT_FLAGS, i32) {
        let (press, release, data) = match button {
            Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            Button::Back => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, i32::from(XBUTTON1)),
            Button::Forward => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, i32::from(XBUTTON2)),
        };
        (if down { press } else { release }, data)
    }

    fn set_button(&mut self, button: Button, down: bool) {
        if down {
            if !self.buttons.contains(&button) {
                self.buttons.push(button);
            }
        } else {
            self.buttons.retain(|&held| held != button);
        }
    }

    /// One desktop selection for the entire edge, including any release
    /// recovery. A missing display or desktop cannot authorize a press.
    pub(crate) fn button_at(
        &mut self,
        position: Option<(f32, f32)>,
        button: Button,
        down: bool,
        mut timing: Option<&mut Injection>,
        before: impl FnOnce(Option<&mut Injection>),
    ) -> click::Outcome {
        use click::Packet;
        self.clear_relative_remainder();
        let held = self.holds_button(button);
        let pixel = position
            .filter(|(x, y)| (0.0..1.0).contains(x) && (0.0..1.0).contains(y))
            .map(|(x, y)| self.target(x, y, timing.as_deref_mut()));
        let target = self.follow(timing.as_deref_mut()).zip(pixel);
        let (dx, dy) = target.as_ref().map(|&(_, p)| Self::absolute(p)).unwrap_or_default();
        let motion = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        let (flags, data) = Self::button_flags(button, down);
        let edge = mouse_input(flags, 0, 0, data);
        if down && target.is_none() {
            Self::skipped(timing.as_deref_mut());
        } else if down && !held {
            before(timing.as_deref_mut());
        }
        let result = self.click_mode.inject(target.is_some(), down, held, |packet| {
            match packet {
                Packet::Array => self.submit_tagged(&mut [mouse_input(motion, dx, dy, 0), edge], timing.as_deref_mut()),
                Packet::Flags => self.submit_tagged(&mut [mouse_input(motion | flags, dx, dy, data)], timing.as_deref_mut()),
                Packet::Move => self.submit(&[mouse_input(motion, dx, dy, 0)], None),
                Packet::Button => self.submit_tagged(&mut [edge], timing.as_deref_mut()),
                // Preserve both the tag and the counts of the original attempt.
                Packet::RetryUp => self.submit(&[edge], None),
            }
        });
        self.pointer = match target {
            Some((desktop, pixel)) if result.positioned => Pointer::Absolute { pixel, desktop },
            _ => Pointer::Unconfirmed,
        };
        self.set_button(button, result.held);
        result
    }

    fn select_pointer_desktop() -> bool {
        if crate::hid::desktop_enabled() { return crate::hid::default_desktop(); }
        crate::desk::follow();
        true
    }

    pub fn inject(&mut self, event: &Event) {
        self.inject_with_timing(event, None);
    }

    pub fn inject_with_timing(&mut self, event: &Event, timing: Option<&mut Injection>) {
        match event {
            Event::PointerTo { x, y } => self.move_to(*x, *y, timing),
            Event::ButtonAt { x, y, button, down } => {
                self.button_at(Some((*x, *y)), *button, *down, timing, |_| {});
            }
            Event::PointerBy { dx, dy } => {
                self.pointer = Pointer::Relative;
                // How fast relative moves come (a game's mouse): said every ten seconds of them.
                let now = std::time::Instant::now();
                self.moves.0 += 1;
                if let Some(gap) = self.moves.3.map(|last| now.duration_since(last).as_secs_f32() * 1000.0).filter(|g| *g < 100.0) {
                    self.moves.1 = self.moves.1.max(gap);
                }
                self.moves.3 = Some(now);
                let secs = now.duration_since(self.moves.2).as_secs_f32();
                if secs >= 10.0 {
                    tracing::info!(moves = self.moves.0, per_second = format!("{:.0}", self.moves.0 as f32 / secs), longest_gap_ms = format!("{:.1}", self.moves.1), "relative pointer moves since the last such line");
                    self.moves = (0, 0.0, now, Some(now));
                }
                // Whole pixels now, the rest with the next move. (Windows applies the user's
                // pointer speed and acceleration to relative moves, as it does to a mouse.)
                let (x, y) = coordinates::relative(&mut self.moved, *dx, *dy);
                if x != 0 || y != 0 {
                    self.send_one(mouse_input(MOUSEEVENTF_MOVE, x, y, 0), timing);
                }
            }
            Event::Button { button, down } => { self.button(*button, *down, timing, |_| {}); }
            Event::Scroll { dx, dy } => {
                // Towards the end of a document is a negative wheel turn; to the right is a
                // positive one on the other wheel.
                self.scrolled = (self.scrolled.0 + dx * 120.0 / PIXELS_PER_NOTCH, self.scrolled.1 - dy * 120.0 / PIXELS_PER_NOTCH);
                let (x, y) = (self.scrolled.0.trunc(), self.scrolled.1.trunc());
                self.scrolled = (self.scrolled.0 - x, self.scrolled.1 - y);
                if y != 0.0 {
                    self.send(&[mouse_input(MOUSEEVENTF_WHEEL, 0, 0, y as i32)]);
                }
                if x != 0.0 {
                    self.send(&[mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, x as i32)]);
                }
            }
            Event::Key { usage, down } => {
                let Some(k) = key(*usage) else {
                    tracing::debug!(usage, "a key this host has no scancode for");
                    return;
                };
                // Ctrl+Alt+Del (HID Delete with a Ctrl and an Alt held): no program can type it,
                // only the service can make Windows see it.
                let held = |a: u16, b: u16| self.keys.contains(&a) || self.keys.contains(&b);
                if *down && *usage == 0x4C && held(0xE0, 0xE4) && held(0xE2, 0xE6) {
                    if crate::hid::desktop_enabled() { return; }
                    let asked = crate::desk::secure_attention();
                    tracing::info!(asked, "Ctrl+Alt+Del from the device");
                    return;
                }
                let accepted = self.send_one(key_input(k, *down), timing);
                if accepted || !crate::hid::desktop_enabled() {
                    if *down {
                        self.keys.insert(*usage);
                    } else {
                        self.keys.remove(usage);
                    }
                }
            }
            Event::Text(text) => self.text(text, || true),
            Event::Touch { phase, slot, x, y } => self.touch(*phase, *slot, *x, *y),
            Event::Pen { phase, buttons, x, y, pressure, tilt_x, tilt_y, twist } => self.pen(*phase, *buttons, *x, *y, *pressure, *tilt_x, *tilt_y, *twist),
            Event::Gamepad { .. } => self.gamepad.inject(event),
            // This host gives a device one display, so there is nothing to choose between.
            Event::Display(_) => {}
        }
    }

    /// One finger went down, moved or lifted. Windows wants every finger that is down in each
    /// report, so the others are sent along as they were.
    ///
    /// Not seen working yet, and one thing is known to be missing: Windows drops an injected
    /// finger that isn't reported again for a while, so one held still for long is lifted by
    /// Windows unless the client keeps sending moves for it.
    fn touch(&mut self, phase: TouchPhase, slot: u8, x: f32, y: f32) {
        if self.touch.is_none() {
            // SAFETY: plain call. Ten fingers, and no touch marks drawn by Windows.
            let ready = unsafe { InitializeTouchInjection(10, TOUCH_FEEDBACK_NONE) };
            if let Err(e) = &ready {
                tracing::warn!("touches from the client can't be passed on (InitializeTouchInjection: {e})");
            }
            self.touch = Some(ready.is_ok());
        }
        if self.touch != Some(true) {
            return;
        }
        let at = self.pixel(x, y);
        let at = match phase {
            TouchPhase::Up => self.touches.get(&slot).copied().unwrap_or(at),
            _ => at,
        };
        // A move for a finger that never went down, or a second down: make it what it must be.
        let known = self.touches.contains_key(&slot);
        let changed = match (phase, known) {
            (TouchPhase::Up, false) => return,
            (TouchPhase::Up, true) => POINTER_FLAG_UP,
            (_, false) => POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
            (_, true) => POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
        };
        let contact = |id: u8, p: POINT, flags: POINTER_FLAGS| POINTER_TOUCH_INFO {
            pointerInfo: POINTER_INFO { pointerType: PT_TOUCH, pointerId: id as u32, pointerFlags: flags, ptPixelLocation: p, ..Default::default() },
            touchMask: TOUCH_MASK_CONTACTAREA,
            // A fingertip of a few pixels around the spot.
            rcContact: RECT { left: p.x - 2, top: p.y - 2, right: p.x + 2, bottom: p.y + 2 },
            ..Default::default()
        };
        let mut contacts = vec![contact(slot, at, changed)];
        contacts.extend(self.touches.iter().filter(|(id, _)| **id != slot).map(|(id, p)| contact(*id, *p, POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT)));
        if phase == TouchPhase::Up {
            self.touches.remove(&slot);
        } else {
            self.touches.insert(slot, at);
        }
        if !Self::select_pointer_desktop() { return; }
        // SAFETY: a slice of whole contacts.
        if let Err(e) = unsafe { InjectTouchInput(&contacts) } {
            self.refused += 1;
            if self.refused == 1 {
                tracing::warn!("Windows didn't take a touch ({e}). Said once.");
            }
        }
    }


    /// The pen, through a synthetic pen device made at the first event. Hovering is "in range"
    /// without "in contact"; leaving the range is an update without "in range". A lift is
    /// made up when the client goes from down to hovering or away without saying so, and a
    /// contact when a move comes for a pen that isn't down.
    #[allow(clippy::too_many_arguments)]
    fn pen(&mut self, phase: PenPhase, buttons: u8, x: f32, y: f32, pressure: f32, tilt_x: f32, tilt_y: f32, twist: f32) {
        if self.pen_device.is_none() {
            if self.pen_failed {
                return;
            }
            // The desktop the device is made on is the one that takes input now.
            if !Self::select_pointer_desktop() { return; }
            match PenDevice::create() {
                Ok(d) => self.pen_device = Some(d),
                Err(e) => {
                    self.pen_failed = true;
                    tracing::warn!("pen events from the client can't be passed on (CreateSyntheticPointerDevice: {e}). Said once.");
                    return;
                }
            }
        }
        let at = self.pixel(x, y);
        // The steps to get the pen from where it is to where the client says.
        let mut steps: Vec<(PenState, POINTER_FLAGS)> = Vec::new();
        let was = self.pen_state;
        let in_range = POINTER_FLAG_INRANGE;
        let contact = POINTER_FLAG_INCONTACT | POINTER_FLAG_FIRSTBUTTON | POINTER_FLAG_INRANGE;
        let new = if was == PenState::Away { POINTER_FLAG_NEW } else { POINTER_FLAGS(0) };
        match phase {
            PenPhase::Down | PenPhase::Move if was == PenState::Down => steps.push((PenState::Down, POINTER_FLAG_UPDATE | contact)),
            PenPhase::Down | PenPhase::Move => steps.push((PenState::Down, POINTER_FLAG_DOWN | new | contact)),
            PenPhase::Up if was == PenState::Down => steps.push((PenState::Hovering, POINTER_FLAG_UP | in_range)),
            PenPhase::Up => return,
            PenPhase::Hover => {
                if was == PenState::Down {
                    steps.push((PenState::Hovering, POINTER_FLAG_UP | in_range));
                }
                steps.push((PenState::Hovering, POINTER_FLAG_UPDATE | new | in_range));
            }
            PenPhase::Leave => {
                if was == PenState::Away {
                    return;
                }
                if was == PenState::Down {
                    steps.push((PenState::Hovering, POINTER_FLAG_UP | in_range));
                }
                steps.push((PenState::Away, POINTER_FLAG_UPDATE));
            }
        }
        let mut pen_flags = 0;
        if buttons & 1 != 0 {
            pen_flags |= PEN_FLAG_BARREL;
        }
        if buttons & 2 != 0 {
            pen_flags |= PEN_FLAG_ERASER | PEN_FLAG_INVERTED;
        }
        let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
        for (state, flags) in steps {
            let mut flags = flags;
            let touching = state == PenState::Down;
            if buttons & 1 != 0 && touching {
                flags |= POINTER_FLAG_SECONDBUTTON;
            }
            let info = POINTER_PEN_INFO {
                pointerInfo: POINTER_INFO { pointerType: PT_PEN, pointerId: 0, pointerFlags: flags, ptPixelLocation: at, ..Default::default() },
                penFlags: pen_flags,
                penMask: PEN_MASK_PRESSURE | PEN_MASK_ROTATION | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
                pressure: if touching { (finite(pressure).clamp(0.0, 1.0) * 1024.0).round() as u32 } else { 0 },
                rotation: (finite(twist).round() as i32).rem_euclid(360) as u32,
                tiltX: finite(tilt_x).clamp(-90.0, 90.0).round() as i32,
                tiltY: finite(tilt_y).clamp(-90.0, 90.0).round() as i32,
            };
            let mut ti = POINTER_TYPE_INFO { r#type: PT_PEN, ..Default::default() };
            ti.Anonymous.penInfo = info;
            if !Self::select_pointer_desktop() { return; }
            // SAFETY: one whole POINTER_TYPE_INFO, for the device this injector made.
            let result = unsafe { InjectSyntheticPointerInput(self.pen_device.as_ref().unwrap().0, &[ti]) };
            if let Err(e) = result {
                self.refused += 1;
                if self.refused == 1 {
                    tracing::warn!("Windows didn't take a pen event ({e}); it may be on another desktop than the device was made on. Said once.");
                }
                // A new device (on the desktop that takes input now) at the next event.
                self.pen_device = None;
                self.pen_state = PenState::Away;
                return;
            }
            self.pen_state = state;
        }
    }

    pub(crate) fn text(&mut self, text: &str, mut allowed: impl FnMut() -> bool) {
        // Each UTF-16 unit as a key that types it, whatever the keyboard layout.
        let unit = |c: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wScan: c, dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
        };
        // One character (down and up) at a time, as the other hosts do: sent as one batch,
        // Windows' newer text controls (Notepad's, Windows Terminal's) took the first
        // word and then the last character over and over ("remoteman rrrr…" for
        // "remoteman from the Mac viewer", seen 2026-11-19).
        let units: Vec<u16> = text.encode_utf16().collect();
        for (i, &c) in units.iter().enumerate() {
            if !allowed() { return; }
            // (A surrogate pair goes as one: the two halves together.)
            if (0xDC00..0xE000).contains(&c) && i > 0 {
                continue;
            }
            let pair = (0xD800..0xDC00).contains(&c) && units.get(i + 1).is_some_and(|n| (0xDC00..0xE000).contains(n));
            let inputs: Vec<INPUT> = if pair { vec![unit(c, false), unit(c, true), unit(units[i + 1], false), unit(units[i + 1], true)] } else { vec![unit(c, false), unit(c, true)] };
            self.send(&inputs);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// The other display may own this key or button, or the down may have been refused.
    pub fn release_held(&mut self, up: &Event) {
        match up {
            Event::Key { usage, down: false } if self.keys.contains(usage) => self.inject(up),
            Event::Button { button, down: false } if self.holds_button(*button) => self.inject(up),
            _ => {}
        }
    }

    /// Let go of everything the client held down: nothing may stay pressed when it leaves.
    pub fn release_all(&mut self) {
        for usage in self.keys.clone() {
            self.inject(&Event::Key { usage, down: false });
        }
        for button in self.buttons.clone() {
            self.inject(&Event::Button { button, down: false });
        }
        for slot in self.touches.keys().copied().collect::<Vec<_>>() {
            self.touch(TouchPhase::Up, slot, 0.0, 0.0);
        }
        if self.pen_state != PenState::Away {
            self.pen(PenPhase::Leave, 0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        }
        // The device goes with the session.
        self.pen_device = None;
        self.gamepad.release();
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIFT: u16 = 0xe1;

    fn extra_info(input: &INPUT) -> usize {
        // SAFETY: the INPUT discriminant selects the active union field.
        unsafe {
            match input.r#type {
                INPUT_MOUSE => input.Anonymous.mi.dwExtraInfo,
                INPUT_KEYBOARD => input.Anonymous.ki.dwExtraInfo,
                _ => panic!("unexpected packet"),
            }
        }
    }

    #[test]
    fn positioned_button_samples_before_the_whole_send_and_marks_only_the_edge() {
        let area = Area { left: -100, top: 20, width: 100, height: 100 };
        let motion = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        for mode in [click::Mode::Array, click::Mode::Flags, click::Mode::Legacy] {
            let (mut injector, sent) = Injector::recording(area);
            injector.click_mode = mode;
            let mut t = Injection { tag: 0x5201_0001, ..Default::default() };
            let mut sampled = false;
            let result = injector.button_at(Some((0.5, 0.5)), Button::Forward, true, Some(&mut t), |timing| {
                assert!(timing.unwrap().desktop);
                assert!(sent.lock().unwrap().is_empty());
                sampled = true;
            });
            assert!(sampled && result.fresh && result.positioned);
            assert!(injector.holds_button(Button::Forward));
            assert_eq!(injector.recorded_desktop.checks, 1);
            assert!(matches!(injector.pointer, Pointer::Absolute { pixel: POINT { x: -50, y: 70 }, .. }));
            let requested = if mode == click::Mode::Array { 2 } else { 1 };
            assert_eq!((t.requested, t.accepted), (requested, requested));
            let packets = sent.lock().unwrap();
            assert_eq!(extra_info(packets.last().unwrap()), t.tag);
            if mode != click::Mode::Flags {
                assert_eq!(extra_info(&packets[0]), 0);
            }
            drop(packets);
            let data = u32::from(XBUTTON2);
            if mode == click::Mode::Flags {
                assert_eq!(mouse_packets(&sent), [(motion | MOUSEEVENTF_XDOWN, data)]);
            } else {
                assert_eq!(mouse_packets(&sent), [(motion, 0), (MOUSEEVENTF_XDOWN, data)]);
            }
            let repeat = injector.button_at(Some((0.5, 0.5)), Button::Forward, true, None, |_| panic!("repeat"));
            assert!(!repeat.fresh);
            let up = injector.button_at(Some((0.6, 0.6)), Button::Forward, false, None, |_| panic!("up"));
            assert!(!up.fresh && up.positioned);
            assert!(!injector.holds_button(Button::Forward));
            assert_eq!(injector.recorded_desktop.checks, 3);
        }
    }

    #[test]
    fn short_array_invalidates_position_and_only_retries_an_untagged_up() {
        let (mut injector, sent) = Injector::recording(Area { left: 0, top: 0, width: 100, height: 100 });
        let at = Some((0.5, 0.5));
        injector.recorded_desktop.next_taken = Some(1);
        let short = injector.button_at(at, Button::Left, true, None, |_| {});
        assert!(!short.positioned && !short.fresh && !injector.holds_button(Button::Left));
        assert!(!injector.press(Button::Right, None, |_| panic!("unconfirmed position")));
        assert_eq!(sent.lock().unwrap().len(), 2);
        assert!(injector.button_at(at, Button::Left, true, None, |_| {}).fresh);
        sent.lock().unwrap().clear();
        injector.recorded_desktop.next_taken = Some(1);
        let mut t = Injection { tag: 0x5201_0002, ..Default::default() };
        let up = injector.button_at(at, Button::Left, false, Some(&mut t), |_| panic!("up"));
        assert!(!up.positioned && !injector.holds_button(Button::Left));
        assert_eq!(injector.recorded_desktop.checks, 3);
        assert_eq!((t.requested, t.accepted), (2, 1));
        assert_eq!(sent.lock().unwrap().iter().map(extra_info).collect::<Vec<_>>(), [0, t.tag, 0]);
        assert_eq!(mouse_packets(&sent)[1..], [(MOUSEEVENTF_LEFTUP, 0), (MOUSEEVENTF_LEFTUP, 0)]);
    }

    #[test]
    fn missing_desktop_blocks_down_and_a_failed_up_survives_until_cleanup() {
        let (mut injector, sent) = Injector::recording(Area { left: 0, top: 0, width: 100, height: 100 });
        let at = Some((0.2, 0.3));
        injector.recorded_result = (false, true);
        let blocked = injector.button_at(at, Button::Left, true, None, |_| panic!("no desktop"));
        assert!(!blocked.fresh && !blocked.positioned);
        assert!(sent.lock().unwrap().is_empty());
        injector.recorded_result = (true, true);
        assert!(injector.button_at(at, Button::Left, true, None, |_| {}).fresh);
        injector.recorded_desktop.name = "Winlogon";
        assert!(!injector.press(Button::Right, None, |_| panic!("desktop changed")));
        injector.recorded_result = (true, false);
        injector.button_at(at, Button::Left, false, None, |_| panic!("up"));
        assert!(injector.holds_button(Button::Left));
        sent.lock().unwrap().clear();
        injector.recorded_result = (false, true);
        injector.release_all();
        assert_eq!(mouse_packets(&sent), [(MOUSEEVENTF_LEFTUP, 0)]);
        assert!(!injector.holds_button(Button::Left));
    }

    #[test]
    fn timing_only_marks_submitted_packets_for_this_event() {
        let (mut injector, recorded) = Injector::recording(Area { left: 0, top: 0, width: 100, height: 100 });
        let mut fraction = Injection { tag: 0x5201_0001, ..Default::default() };
        let half = Event::PointerBy { dx: 0.5, dy: 0.0 };
        injector.inject_with_timing(&half, Some(&mut fraction));
        assert_eq!((fraction.desktop, fraction.requested, fraction.accepted), (false, 0, 0));
        assert!(recorded.lock().unwrap().is_empty());

        for (index, event) in [
            half,
            Event::PointerTo { x: 0.2, y: 0.5 },
            Event::Button { button: Button::Back, down: true },
            Event::Button { button: Button::Back, down: false },
            Event::Key { usage: SHIFT, down: true },
            Event::Key { usage: SHIFT, down: false },
        ].iter().enumerate() {
            let tag = 0x5201_0002 + index;
            let mut timing = Injection { tag, ..Default::default() };
            injector.inject_with_timing(event, Some(&mut timing));
            assert_eq!((timing.desktop, timing.requested, timing.accepted), (true, 1, 1));
            let sent = recorded.lock().unwrap();
            assert_eq!(sent.len(), index + 1);
            assert_eq!(extra_info(&sent[index]), tag);
        }

        recorded.lock().unwrap().clear();
        let mut untagged = Injection::default();
        injector.inject_with_timing(&Event::Key { usage: SHIFT, down: true }, Some(&mut untagged));
        let mut press = Injection { tag: 0x5201_0008, ..Default::default() };
        injector.inject_with_timing(&Event::Button { button: Button::Back, down: true }, Some(&mut press));
        injector.release_all();
        injector.wake_pointer();
        injector.inject(&Event::Text("x".into()));
        injector.inject(&Event::Scroll { dx: 0.0, dy: 50.0 });
        let sent = recorded.lock().unwrap();
        assert_eq!(sent.len(), 9);
        assert_eq!(extra_info(&sent[0]), 0);
        assert_eq!(extra_info(&sent[1]), press.tag);
        assert!(sent[2..].iter().all(|i| extra_info(i) == 0));
    }

    #[test]
    fn only_a_fresh_visible_hotspot_on_the_same_desktop_skips_an_absolute_packet() {
        use windows::Win32::UI::WindowsAndMessaging::CURSOR_SUPPRESSED;
        let (mut injector, sent) = Injector::recording(Area { left: -100, top: 20, width: 100, height: 100 });
        let pixel = POINT { x: -50, y: 70 };
        let here = Some((CURSOR_SHOWING, pixel));
        let target = Event::PointerTo { x: 0.5, y: 0.5 };
        injector.recorded_desktop.cursor = here;
        injector.inject(&Event::PointerTo { x: 0.4, y: 0.5 });
        injector.inject(&target);
        assert_eq!(injector.recorded_desktop.queries, 0);
        assert_eq!(sent.lock().unwrap().len(), 2);

        let mut skipped = Injection { tag: 0x5201_0003, ..Default::default() };
        injector.inject_with_timing(&Event::PointerTo { x: 0.505, y: 0.5 }, Some(&mut skipped));
        assert_eq!((skipped.desktop, skipped.desk_path, skipped.requested, skipped.accepted), (false, None, 0, 0));
        assert_eq!(sent.lock().unwrap().len(), 2);
        assert_eq!((injector.recorded_desktop.checks, injector.recorded_desktop.queries), (3, 1));

        for cursor in [
            Some((CURSOR_SHOWING, POINT { x: -49, ..pixel })),
            Some((CURSOR_SHOWING, POINT { y: 69, ..pixel })),
            Some((Default::default(), pixel)),
            Some((CURSOR_SUPPRESSED, pixel)),
            None,
        ] {
            injector.recorded_desktop.cursor = cursor;
            let mut t = Injection { tag: 0x5201_0004, ..Default::default() };
            injector.inject_with_timing(&target, Some(&mut t));
            assert_eq!((t.desktop, t.desk_path, t.requested, t.accepted), (true, Some("full"), 1, 1));
            assert_eq!(extra_info(sent.lock().unwrap().last().unwrap()), t.tag);
        }
        assert_eq!((injector.recorded_desktop.checks, injector.recorded_desktop.queries), (8, 6));
        injector.recorded_desktop.cursor = here;
        injector.recorded_desktop.name = "Winlogon";
        injector.inject(&target);
        injector.recorded_result = (false, true);
        let mut missing = Injection::default();
        injector.inject_with_timing(&target, Some(&mut missing));
        assert_eq!((missing.desktop, missing.requested, missing.accepted), (false, 1, 1));
        injector.recorded_result = (true, true);
        injector.inject(&target);
        assert_eq!((injector.recorded_desktop.checks, injector.recorded_desktop.queries), (11, 6));
        assert_eq!(sent.lock().unwrap().len(), 10);
        assert_eq!(injector.refused_count(), 0);
        injector.inject(&target);
        assert!(injector.press(Button::Left, None, |_| {}));
        assert_eq!(mouse_packets(&sent).last(), Some(&(MOUSEEVENTF_LEFTDOWN, 0)));
        assert_eq!((injector.recorded_desktop.checks, injector.recorded_desktop.queries), (13, 7));
    }

    #[test]
    fn refused_absolute_move_blocks_both_press_paths_and_allows_release() {
        let (mut injector, sent) = Injector::recording(Area { left: 0, top: 0, width: 1, height: 1 });
        let target = Event::PointerTo { x: 0.5, y: 0.5 };
        injector.inject(&Event::Button { button: Button::Left, down: true });
        injector.inject(&target);
        injector.recorded_result = (true, false);
        let mut refused = Injection::default();
        injector.inject_with_timing(&target, Some(&mut refused));
        assert_eq!((refused.desktop, refused.requested, refused.accepted), (true, 1, 0));
        assert_eq!(sent.lock().unwrap().len(), 3);
        injector.recorded_result = (true, true);
        let mut blocked = Injection { tag: 0x5201_0004, ..Default::default() };
        injector.inject_with_timing(&Event::Button { button: Button::Right, down: true }, Some(&mut blocked));
        assert_eq!((blocked.desk_path, blocked.requested, blocked.accepted), (None, 0, 0));
        assert!(!injector.holds_button(Button::Right));
        assert!(!injector.press(Button::Left, None, |_| panic!("repeat")));
        injector.inject(&Event::Button { button: Button::Left, down: false });
        assert!(!injector.holds_button(Button::Left));
        assert!(!injector.press(Button::Right, None, |_| panic!("blocked click sampled")));
        assert!(!injector.holds_button(Button::Right));
        assert_eq!(injector.refused_count(), 1);
        assert_eq!(sent.lock().unwrap().len(), 4);
        assert_eq!(mouse_packets(&sent).last(), Some(&(MOUSEEVENTF_LEFTUP, 0)));

        injector.recorded_desktop.cursor = Some((CURSOR_SHOWING, POINT::default()));
        injector.inject(&target);
        assert!(injector.press(Button::Right, None, |_| {}));
        assert_eq!(sent.lock().unwrap().len(), 2);
        assert_eq!(injector.recorded_desktop.queries, 1);
        injector.recorded_desktop.name = "Winlogon";
        assert!(!injector.press(Button::Left, None, |_| panic!("wrong desktop")));
        injector.release_all();
        assert_eq!(mouse_packets(&sent).last(), Some(&(MOUSEEVENTF_RIGHTUP, 0)));
    }

    #[test]
    fn relative_capture_clears_the_native_remainder_without_sending_a_move() {
        let (mut injector, sent) = Injector::recording(Area { left: 0, top: 0, width: 640, height: 480 });
        let half = Event::PointerBy { dx: 0.5, dy: -0.5 };
        injector.inject(&half);
        injector.inject(&Event::PointerBy { dx: 0.0, dy: 0.0 });
        injector.inject(&half);
        assert!(sent.lock().unwrap().is_empty());
        injector.inject(&half);
        assert_eq!(mouse_packets(&sent), [(MOUSEEVENTF_MOVE, 0)]);
    }

    #[test]
    fn absolute_position_resets_fractions_and_even_a_fractional_relative_move_allows_clicks() {
        let (mut injector, sent) = Injector::recording(Area { left: 0, top: 0, width: 1, height: 1 });
        let half = Event::PointerBy { dx: 0.5, dy: -0.5 };
        let target = Event::PointerTo { x: 0.0, y: 0.0 };
        injector.inject(&half);
        injector.inject(&target);
        injector.inject(&half);
        assert_eq!(sent.lock().unwrap().len(), 1);
        injector.recorded_result = (true, false);
        injector.inject(&target);
        injector.recorded_result = (true, true);
        injector.inject(&half);
        assert_eq!(sent.lock().unwrap().len(), 2);
        assert!(injector.press(Button::Left, None, |_| {}));
        injector.inject(&half);
        assert_eq!(mouse_packets(&sent)[2..], [(MOUSEEVENTF_LEFTDOWN, 0), (MOUSEEVENTF_MOVE, 0)]);
        assert_eq!(injector.recorded_desktop.queries, 0);
    }

    #[test]
    fn desktop_and_send_failures_are_independent_and_repeats_never_probe() {
        let (mut injector, sent) = Injector::recording(Area { left: 0, top: 0, width: 1, height: 1 });
        let mut t = Injection::default();
        injector.recorded_result = (false, true);
        assert!(injector.press(Button::Left, Some(&mut t), |_| panic!("no desktop")));
        assert_eq!((t.desktop, t.requested, t.accepted), (false, 1, 1));
        injector.recorded_result = (true, false);
        let mut refused = Injection { tag: 0x52ff_ffff, ..Default::default() };
        assert!(!injector.press(Button::Right, Some(&mut refused), |timing| {
            assert!(timing.is_some());
            assert_eq!(sent.lock().unwrap().len(), 1);
        }));
        assert_eq!((refused.desktop, refused.requested, refused.accepted), (true, 1, 0));
        assert_eq!(extra_info(&sent.lock().unwrap()[1]), refused.tag);
        assert_eq!(injector.refused_count(), 1);
        injector.recorded_result = (true, true);
        assert!(!injector.press(Button::Right, None, |_| panic!("repeat")));
        assert_eq!(sent.lock().unwrap().len(), 3);
    }

    fn shift_and_back(injector: &mut Injector) {
        injector.inject(&Event::Key { usage: SHIFT, down: true });
        injector.inject(&Event::Button { button: Button::Back, down: true });
    }

    fn assert_shift(input: INPUT, down: bool) {
        assert_eq!(input.r#type, INPUT_KEYBOARD);
        // SAFETY: the keyboard tag selects the ki union field.
        let key = unsafe { input.Anonymous.ki };
        assert_eq!(key.wScan, 0x2a);
        assert_eq!(key.dwFlags, if down { KEYEVENTF_SCANCODE } else { KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP });
    }

    fn assert_back(input: INPUT, down: bool) {
        assert_eq!(input.r#type, INPUT_MOUSE);
        // SAFETY: the mouse tag selects the mi union field.
        let mouse = unsafe { input.Anonymous.mi };
        assert_eq!(mouse.mouseData, u32::from(XBUTTON1));
        assert_eq!(mouse.dwFlags, if down { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP });
    }

    #[test]
    fn permission_cleanup_only_releases_held_inputs_once() {
        let (mut owner, sent) = Injector::recording(Area { left: 0, top: 0, width: 640, height: 480 });
        shift_and_back(&mut owner);
        for _ in 0..2 {
            owner.release_held(&Event::Key { usage: SHIFT, down: false });
            owner.release_held(&Event::Button { button: Button::Left, down: false });
            owner.release_held(&Event::Button { button: Button::Back, down: false });
        }
        owner.release_all();
        let packets = sent.lock().unwrap();
        assert_eq!(packets.len(), 4);
        assert_shift(packets[2], false);
        assert_back(packets[3], false);
    }

    #[test]
    fn pressed_inputs_survive_picture_replacement_without_injected_transitions() {
        let old_area = Area { left: 0, top: 0, width: 1280, height: 720 };
        let new_area = Area { left: -1920, top: -50, width: 1920, height: 1080 };
        let (mut old, sent_before) = Injector::recording(old_area);
        shift_and_back(&mut old);
        let mut pressed = old.take_pressed();
        old.release_all();
        drop(old);
        let before = sent_before.lock().unwrap();
        assert_eq!(before.len(), 2);
        assert_shift(before[0], true);
        assert_back(before[1], true);
        drop(before);

        let (mut new, sent_after) = Injector::recording(new_area);
        new.move_pressed_from(&mut pressed);
        drop(pressed);
        new.wake_pointer();
        assert!(sent_after.lock().unwrap().is_empty());
        assert_eq!((new.pixel(0.0, 0.0).x, new.pixel(1.0, 1.0).y), (-1920, 1029));

        // A genuine repeat and the client's explicit releases still reach Windows.
        new.inject(&Event::Key { usage: SHIFT, down: true });
        new.inject(&Event::Key { usage: SHIFT, down: false });
        new.inject(&Event::Button { button: Button::Back, down: false });
        new.release_all();
        drop(new);
        let after = sent_after.lock().unwrap();
        assert_eq!(after.len(), 3);
        assert_shift(after[0], true);
        assert_shift(after[1], false);
        assert_back(after[2], false);
        assert_eq!(sent_before.lock().unwrap().len(), 2);
    }

    #[test]
    fn picture_rollback_then_disconnect_releases_each_press_once() {
        let area = Area { left: 0, top: 0, width: 1280, height: 720 };
        let (mut old, sent_before) = Injector::recording(area);
        shift_and_back(&mut old);
        let mut pressed = old.take_pressed();
        drop(old);
        // The requested picture failed before creating its injector. The original size returns.
        let (mut restored, sent_after) = Injector::recording(area);
        restored.move_pressed_from(&mut pressed);
        drop(pressed);
        assert!(sent_after.lock().unwrap().is_empty());
        restored.release_all();
        drop(restored);
        let after = sent_after.lock().unwrap();
        assert_eq!(after.len(), 2);
        assert_shift(after[0], false);
        assert_back(after[1], false);
        assert_eq!(sent_before.lock().unwrap().len(), 2);
    }

    #[test]
    fn abandoning_picture_restart_releases_pending_presses() {
        let (mut old, sent) = Injector::recording(Area { left: 0, top: 0, width: 1280, height: 720 });
        shift_and_back(&mut old);
        let pressed = old.take_pressed();
        drop(old);
        assert_eq!(sent.lock().unwrap().len(), 2);
        drop(pressed);
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 4);
        assert_shift(sent[2], false);
        assert_back(sent[3], false);
    }

    #[test]
    fn numbered_presses_send_one_packet_each_but_only_fresh_presses_qualify() {
        let (mut injector, recorded) = Injector::recording(Area { left: 0, top: 0, width: 1, height: 1 });
        let mut probes = Vec::new();
        let mut probe = || probes.push(recorded.lock().unwrap().len());
        assert!(injector.press(Button::Left, None, |_| probe()));
        assert!(!injector.press(Button::Left, None, |_| probe()));
        injector.inject(&Event::Button { button: Button::Left, down: false });
        assert!(injector.press(Button::Left, None, |_| probe()));
        assert_eq!(probes, [0, 3]);
        assert_eq!(mouse_packets(&recorded), [
            (MOUSEEVENTF_LEFTDOWN, 0), (MOUSEEVENTF_LEFTDOWN, 0),
            (MOUSEEVENTF_LEFTUP, 0), (MOUSEEVENTF_LEFTDOWN, 0),
        ]);
    }

    #[test]
    fn mouse_buttons_send_their_own_press_and_release() {
        let area = Area { left: 0, top: 0, width: 1, height: 1 };
        let (mut injector, recorded) = Injector::recording(area);
        let buttons = [
            (Button::Left, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            (Button::Right, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            (Button::Middle, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            (Button::Back, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
            (Button::Forward, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
        ];
        for (button, press, release, data) in buttons {
            injector.inject(&Event::Button { button, down: true });
            injector.inject(&Event::Button { button, down: false });
            injector.release_all();
            assert_eq!(mouse_packets(&recorded), [(press, data), (release, data)]);
        }

        // All five held together, with a repeated Back press and an explicit Middle release.
        for (button, ..) in buttons {
            injector.inject(&Event::Button { button, down: true });
        }
        injector.inject(&Event::Button { button: Button::Back, down: true });
        injector.inject(&Event::Button { button: Button::Middle, down: false });
        recorded.lock().unwrap().clear();
        injector.release_all();
        injector.release_all();
        assert_eq!(mouse_packets(&recorded), [
            (MOUSEEVENTF_LEFTUP, 0), (MOUSEEVENTF_RIGHTUP, 0),
            (MOUSEEVENTF_XUP, u32::from(XBUTTON1)), (MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
        ]);
    }

    fn mouse_packets(recorded: &Mutex<Vec<INPUT>>) -> Vec<(MOUSE_EVENT_FLAGS, u32)> {
        recorded.lock().unwrap().drain(..).map(|input| {
            assert_eq!(input.r#type, INPUT_MOUSE);
            // SAFETY: the mouse tag selects the mi union field.
            let mouse = unsafe { input.Anonymous.mi };
            (mouse.dwFlags, mouse.mouseData)
        }).collect()
    }

    /// A device's fractions land in the rectangle of the screen it is shown (a mirrored screen
    /// that isn't at the desktop's origin included), and never outside it.
    #[test]
    fn fractions_map_into_the_screens_rectangle() {
        let area = Arc::new(Mutex::new(Area { left: -2560, top: 300, width: 2560, height: 1440 }));
        let injector = Injector::new(area.clone());
        let p = injector.pixel(0.0, 0.0);
        assert_eq!((p.x, p.y), (-2560, 300));
        let p = injector.pixel(0.5, 0.5);
        assert_eq!((p.x, p.y), (-1280, 1020));
        let p = injector.pixel(1.0, 1.0);
        assert_eq!((p.x, p.y), (-1, 1739));
        let p = injector.pixel(7.0, -3.0);
        assert_eq!((p.x, p.y), (-1, 300));
        // The screen changing size under the stream: the next event follows it.
        *area.lock().unwrap() = Area { left: 0, top: 0, width: 1920, height: 1080 };
        let p = injector.pixel(0.5, 0.5);
        assert_eq!((p.x, p.y), (960, 540));
    }

    /// Makes and destroys the synthetic pen device, and injects nothing.
    #[test]
    fn a_synthetic_pen_device_can_be_made_and_destroyed() {
        let device = PenDevice::create().expect("CreateSyntheticPointerDevice(PT_PEN)");
        assert!(!device.0.0.is_null());
        drop(device);
    }
}
