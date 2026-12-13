//! Driving a window from a test script, with nobody at the keyboard.
//!
//! GPUI's windows have no UI Automation (what screen readers use, and what the WinUI apps' test
//! scripts pressed buttons through), so the windows drive themselves instead, only when
//! `REMOTEMAN_UI_DRIVE` names a file:
//!
//! - after each frame the window writes what it shows to `FILE.PID.state` (PID: this process's
//!   id): a line for each piece of text (`text: ...`) and each control (`button: LABEL` or
//!   `button (off): LABEL`), in the order they are drawn; a switch is `switch: LABEL = on` (or
//!   `off`), a text field `field: LABEL = TEXT`, and `(off)` marks one that can't be used now;
//! - every 100 ms it reads `FILE.PID` and does what each new line says: `press LABEL` presses the
//!   first enabled control of that label, as a click would. The file is read from where it was
//!   last read, so a script only appends to it. Pressing a switch flips it; `set LABEL = TEXT`
//!   puts TEXT into the field of that label.
//!
//! The parts in this crate (`setup`, `components`) say what they draw here themselves; an app's
//! root view calls [`begin_frame`] first and [`end_frame`] last in its `render`, and [`attach`]
//! once its window is open. With no `REMOTEMAN_UI_DRIVE` all of it does nothing.
//! (`crates/remoteman-host-installer-windows/test/ui.ps1` is the scripts' side.)

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use gpui::{App, ClickEvent, Entity, Window};

type Press = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type Set = Rc<dyn Fn(&str, &mut Window, &mut App)>;

struct Control {
    label: String,
    press: Option<Press>,
    set: Option<Set>,
}

#[derive(Default)]
struct Frame {
    lines: Vec<String>,
    controls: Vec<Control>,
    /// The last state written, so an unchanged frame writes nothing.
    written: String,
}

thread_local! {
    static FRAME: RefCell<Frame> = RefCell::new(Frame::default());
}

/// This process's commands file, `FILE.PID` for the FILE `REMOTEMAN_UI_DRIVE` names, if any.
fn file() -> Option<&'static PathBuf> {
    static FILE: OnceLock<Option<PathBuf>> = OnceLock::new();
    FILE.get_or_init(|| {
        let mut file = std::env::var_os("REMOTEMAN_UI_DRIVE").filter(|v| !v.is_empty())?;
        file.push(format!(".{}", std::process::id()));
        Some(PathBuf::from(file))
    })
    .as_ref()
}

/// Whether a script drives this window.
pub fn on() -> bool {
    file().is_some()
}

#[cfg(target_os = "macos")]
thread_local! {
    static RECORD_FRAME: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static FRAME_WINDOW: std::cell::Cell<Option<gpui::WindowId>> = const { std::cell::Cell::new(None) };
}

fn recording() -> bool {
    #[cfg(target_os = "macos")]
    if !RECORD_FRAME.get() { return false; }
    on()
}

/// The macOS viewer can have a launcher and a session. Only the key window publishes
/// its controls to the process-wide test script.
#[cfg(target_os = "macos")]
pub fn begin_window_frame(window: &Window) {
    if !on() { return; }
    let id = window.window_handle().window_id();
    let record = window.is_window_active() || FRAME_WINDOW.get().is_none_or(|cur| cur == id);
    RECORD_FRAME.set(record);
    if record {
        FRAME_WINDOW.set(Some(id));
        begin_frame();
    }
}

/// A frame begins: what the last one showed is forgotten.
pub fn begin_frame() {
    if on() {
        FRAME.with(|f| {
            let mut f = f.borrow_mut();
            f.lines.clear();
            f.controls.clear();
        });
    }
}

/// The frame is drawn: what it shows goes to `FILE.state`, if it changed.
pub fn end_frame() {
    #[cfg(target_os = "macos")]
    if !RECORD_FRAME.get() { return; }
    let Some(file) = file() else { return };
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        let state = f.lines.join("\n") + "\n";
        if state != f.written {
            let mut path = file.clone().into_os_string();
            path.push(".state");
            // Written whole, then put in place, so a script never reads half of it.
            let mut part = path.clone();
            part.push(".part");
            if std::fs::write(&part, &state).is_ok() && std::fs::rename(&part, &path).is_ok() {
                f.written = state;
            }
        }
    });
}

/// Some text on the window.
pub fn text(text: &str) {
    if recording() && !text.is_empty() {
        FRAME.with(|f| f.borrow_mut().lines.push(format!("text: {text}")));
    }
}

/// A control on the window, and what pressing it does (`None`: it can't be pressed now).
pub fn control(label: &str, press: Option<Press>) {
    if recording() {
        FRAME.with(|f| {
            let mut f = f.borrow_mut();
            f.lines.push(if press.is_some() { format!("button: {label}") } else { format!("button (off): {label}") });
            f.controls.push(Control { label: label.to_owned(), press, set: None });
        });
    }
}

/// A switch on the window: whether it is on, and what pressing it does (`None`: it can't be
/// changed now).
pub fn switch(label: &str, is_on: bool, press: Option<Press>) {
    if recording() {
        let state = if is_on { "on" } else { "off" };
        FRAME.with(|f| {
            let mut f = f.borrow_mut();
            f.lines.push(if press.is_some() { format!("switch: {label} = {state}") } else { format!("switch (off): {label} = {state}") });
            f.controls.push(Control { label: label.to_owned(), press, set: None });
        });
    }
}

/// A text field on the window holding `text`, and how a script sets what is in it.
pub fn field(label: &str, text: &str, set: impl Fn(&str, &mut Window, &mut App) + 'static) {
    if recording() {
        FRAME.with(|f| {
            let mut f = f.borrow_mut();
            f.lines.push(format!("field: {label} = {text}"));
            f.controls.push(Control { label: label.to_owned(), press: None, set: Some(Rc::new(set)) });
        });
    }
}

/// Starts reading the script's file for the window of `view`.
pub fn attach<V: 'static>(view: &Entity<V>, window: &mut Window, cx: &mut App) {
    let Some(file) = file().cloned() else { return };
    let _ = view;
    window
        .spawn(cx, async move |cx| {
            // Where the file was read to, for the whole process: a window opened anew (Linux opens
            // one each time it is wanted) must not do again what an earlier one did.
            static READ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                #[cfg(target_os = "macos")]
                if let Some(target) = FRAME_WINDOW.get() {
                    match cx.update(|window, _| window.window_handle().window_id() == target) {
                        Ok(true) => {}
                        Ok(false) => continue,
                        Err(_) => return,
                    }
                }
                let mut read = READ.load(std::sync::atomic::Ordering::Relaxed);
                let Ok(all) = std::fs::read_to_string(&file) else { continue };
                if all.len() < read {
                    read = 0;
                }
                // Only whole lines.
                let Some(end) = all[read..].rfind('\n').map(|n| read + n + 1) else { continue };
                let lines: Vec<String> = all[read..end].lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
                read = end;
                READ.store(read, std::sync::atomic::Ordering::Relaxed);
                for line in lines {
                    if let Some((label, value)) = line.strip_prefix("set ").and_then(|l| l.split_once(" = ")) {
                        let set = FRAME.with(|f| f.borrow().controls.iter().find(|c| c.label == label && c.set.is_some()).and_then(|c| c.set.clone()));
                        match set {
                            Some(set) => {
                                let _ = cx.update(|window, app| {
                                    set(value, window, app);
                                    window.refresh();
                                });
                            }
                            None => eprintln!("drive: no field called {label}"),
                        }
                        continue;
                    }
                    let Some(label) = line.strip_prefix("press ") else { continue };
                    let press = FRAME.with(|f| f.borrow().controls.iter().find(|c| c.label == label && c.press.is_some()).and_then(|c| c.press.clone()));
                    match press {
                        Some(press) => {
                            let _ = cx.update(|window, app| {
                                press(&ClickEvent::default(), window, app);
                                window.refresh();
                            });
                        }
                        None => eprintln!("drive: nothing to press called {label}"),
                    }
                }
            }
        })
        .detach();
}

/// `on_press` as the window calls it, kept for the script too when it drives the window.
pub fn pressable(label: &str, enabled: bool, on_press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Press {
    let press: Press = Rc::new(on_press);
    control(label, enabled.then(|| press.clone()));
    press
}
