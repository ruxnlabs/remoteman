//! input-receiver.exe RUN NEW.csv [SECONDS] [--positions] — local test window for tagged input.
//! --positions opts into app v2 with physical desktop pixels and Shift on button messages only.

#[cfg(not(windows))]
fn main() {
    eprintln!("input-receiver requires Windows.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    app::run()
}

#[cfg(any(windows, test))]
mod measurement {
    use std::io::{self, Write};
    use std::num::NonZeroU8;

    pub fn marker(extra: usize, run: NonZeroU8) -> Option<u16> {
        let id = extra as u16;
        // Compare the entire pointer-sized value, including the high half on x64.
        (id != 0 && extra >> 16 == (0x5200 | usize::from(run.get()))).then_some(id)
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    pub struct Button {
        pub desktop_x: i32,
        pub desktop_y: i32,
        pub shift: bool,
    }

    impl Button {
        pub fn from_message(l: isize, w: usize, to_screen: impl FnOnce(i32, i32) -> Option<(i32, i32)>) -> Option<Self> {
            // GET_X_LPARAM and GET_Y_LPARAM sign-extend each word independently.
            const MK_SHIFT: usize = 0x0004;
            let (desktop_x, desktop_y) = to_screen(i32::from(l as i16), i32::from((l >> 16) as i16))?;
            Some(Self {
                desktop_x,
                desktop_y,
                shift: w & MK_SHIFT != 0,
            })
        }
    }

    #[derive(Clone, Copy, Default, PartialEq, Debug)]
    pub enum Dispatch {
        #[default]
        Idle,
        Pending {
            window: usize,
            message: u32,
            measure_button: bool,
        },
        Entered(Option<i64>, Option<Button>),
    }

    impl Dispatch {
        // Only the first entry can claim the dispatch. A mismatch invalidates it,
        // and a nested call cannot replace the original timestamp.
        pub fn enter(self, window: usize, message: u32, sent: bool, tick: Option<i64>, button: impl FnOnce() -> Option<Button>) -> Self {
            match self {
                Self::Pending {
                    window: w,
                    message: m,
                    measure_button,
                } if !sent && w == window && m == message => Self::Entered(tick, if measure_button { button() } else { None }),
                Self::Pending { .. } => Self::Idle,
                other => other,
            }
        }
    }

    pub struct Row {
        pub id: u16,
        pub kind: &'static str,
        pub get: i64,
        pub dispatch: i64,
        pub button: Option<Button>,
    }

    pub struct Capture {
        rows: Vec<Row>,
        dropped: u64,
        positions: bool,
    }

    impl Capture {
        pub fn new(positions: bool) -> Self {
            Self {
                rows: Vec::with_capacity(u16::MAX as usize),
                dropped: 0,
                positions,
            }
        }

        pub fn record(&mut self, row: Row) {
            if self.rows.len() < u16::MAX as usize {
                self.rows.push(row);
            } else {
                self.dropped += 1;
            }
        }

        pub fn finish(self, mut out: impl Write, run: NonZeroU8, frequency: i64) -> io::Result<()> {
            let (version, columns) = if self.positions {
                (2, ",desktop_x,desktop_y,shift")
            } else {
                (1, "")
            };
            writeln!(out, "#rm-input-v{version},app,{run},{frequency}")?;
            writeln!(out, "id,kind,get,dispatch{columns}")?;
            for row in &self.rows {
                write!(out, "{},{},{},{}", row.id, row.kind, row.get, row.dispatch)?;
                if self.positions {
                    if let Some(b) = row.button {
                        write!(out, ",{},{},{}", b.desktop_x, b.desktop_y, u8::from(b.shift))?;
                    } else {
                        write!(out, ",,,")?;
                    }
                }
                writeln!(out)?;
            }
            writeln!(out, "#end,{},{}", self.rows.len(), self.dropped)?;
            out.flush()
        }
    }
}

#[cfg(windows)]
mod app {
    use super::measurement::{Button, Capture, Dispatch, Row, marker};
    use anyhow::{Context, Result, ensure};
    use std::{cell::Cell, fs::File, io::BufWriter, num::NonZeroU8, path::PathBuf};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, ClientToScreen, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DrawTextW, EndPaint,
        GetSysColor, GetSysColorBrush, PAINTSTRUCT, SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{Error, HSTRING, w};

    const CLOSE_TIMER: usize = 1;

    thread_local! {
        static DISPATCH: Cell<Dispatch> = const { Cell::new(Dispatch::Idle) };
    }

    fn qpc() -> Option<i64> {
        let mut tick = 0;
        // SAFETY: the counter is written to a live i64.
        unsafe { QueryPerformanceCounter(&mut tick) }.ok().map(|_| tick)
    }

    fn kind(message: u32) -> Option<&'static str> {
        match message {
            WM_MOUSEMOVE => Some("move"),
            WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN | WM_XBUTTONDOWN => Some("button_down"),
            WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP | WM_XBUTTONUP => Some("button_up"),
            WM_KEYDOWN | WM_SYSKEYDOWN => Some("key_down"),
            WM_KEYUP | WM_SYSKEYUP => Some("key_up"),
            _ => None,
        }
    }

    unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        let tick = qpc();
        // SAFETY: the system invokes this procedure on the window's owning thread.
        unsafe {
            if matches!(DISPATCH.get(), Dispatch::Pending { .. }) {
                // Claim the slot before calling Windows again. Map the point at
                // procedure entry, after the timing sample and before default handling.
                let pending = DISPATCH.take();
                let sent = InSendMessageEx(None) != ISMEX_NOSEND;
                DISPATCH.set(pending.enter(window.0 as usize, message, sent, tick, || {
                    Button::from_message(l.0, w.0, |x, y| {
                        let mut point = POINT { x, y };
                        ClientToScreen(window, &mut point).as_bool().then_some((point.x, point.y))
                    })
                }));
            }
            match message {
                WM_PAINT => {
                    let mut paint = PAINTSTRUCT::default();
                    let dc = BeginPaint(window, &mut paint);
                    let mut rect = RECT::default();
                    if GetClientRect(window, &mut rect).is_ok() {
                        SetBkMode(dc, TRANSPARENT);
                        SetTextColor(dc, COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT)));
                        let mut label: Vec<_> = "REMOTEMAN   |   Maus hier bewegen und klicken".encode_utf16().collect();
                        DrawTextW(dc, &mut label, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    }
                    let _ = EndPaint(window, &paint);
                    LRESULT(0)
                }
                WM_TIMER if w.0 == CLOSE_TIMER => {
                    let _ = DestroyWindow(window);
                    LRESULT(0)
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    LRESULT(0)
                }
                // Do not turn extra mouse buttons into navigation commands.
                WM_XBUTTONDOWN | WM_XBUTTONUP => LRESULT(1),
                WM_RBUTTONUP | WM_CONTEXTMENU => LRESULT(0),
                _ => DefWindowProcW(window, message, w, l),
            }
        }
    }

    fn collect(run: NonZeroU8, seconds: Option<u32>, frequency: i64, positions: bool) -> Result<Capture> {
        let mut capture = Capture::new(positions);
        // SAFETY: class, window, message loop and dispatch slot belong to this thread.
        // The title lives through CreateWindowExW. No Rust borrow crosses a callback.
        unsafe {
            let class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(procedure),
                hInstance: GetModuleHandleW(None)?.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hbrBackground: GetSysColorBrush(COLOR_HIGHLIGHT),
                lpszClassName: w!("RemotemanInputReceiver"),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(Error::from_thread().into());
            }
            let title = HSTRING::from(format!("Remoteman – Eingabetest – Lauf {run}"));
            let window = CreateWindowExW(
                Default::default(),
                class.lpszClassName,
                &title,
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                900,
                560,
                None,
                None,
                Some(class.hInstance),
                None,
            )?;
            let _ = ShowWindow(window, SW_SHOW);
            let start = qpc().context("QueryPerformanceCounter")?;
            if let Some(s) = seconds {
                // Wake an idle GetMessage. Check elapsed ticks as well under heavy input.
                ensure!(SetTimer(Some(window), CLOSE_TIMER, s * 1000, None) != 0, "SetTimer failed");
            }

            let mut msg = MSG::default();
            loop {
                let status = GetMessageW(&mut msg, None, 0, 0);
                let get = qpc().context("QueryPerformanceCounter")?;
                match status.0 {
                    -1 => return Err(Error::from_thread().into()),
                    0 => return Ok(capture),
                    _ => {}
                }
                if seconds.is_some_and(|s| get - start >= i64::from(s) * frequency) {
                    DestroyWindow(window)?;
                    return Ok(capture);
                }
                if msg.hwnd == window
                    && let Some(kind) = kind(msg.message)
                    && let Some(id) = marker(GetMessageExtraInfo().0 as usize, run)
                {
                    let measure_button = positions && matches!(kind, "button_down" | "button_up");
                    DISPATCH.set(Dispatch::Pending {
                        window: window.0 as usize,
                        message: msg.message,
                        measure_button,
                    });
                    DispatchMessageW(&msg);
                    if let Dispatch::Entered(tick, button) = DISPATCH.take() {
                        let dispatch = tick.context("QueryPerformanceCounter in window procedure")?;
                        ensure!(!measure_button || button.is_some(), "ClientToScreen failed for id {id}");
                        capture.record(Row {
                            id,
                            kind,
                            get,
                            dispatch,
                            button,
                        });
                    }
                } else {
                    DispatchMessageW(&msg);
                }
            }
        }
    }

    pub fn run() -> Result<()> {
        const USAGE: &str = "Usage: input-receiver.exe RUN(1..255) NEW.csv [SECONDS] [--positions]";
        let mut args = std::env::args_os().skip(1).peekable();
        let run: NonZeroU8 = args.next().context(USAGE)?.to_str().context(USAGE)?.parse().context(USAGE)?;
        let path = PathBuf::from(args.next().context(USAGE)?);
        let seconds = args
            .next_if(|s| s != "--positions")
            .map(|s| s.to_string_lossy().parse::<u32>())
            .transpose()
            .context(USAGE)?;
        let positions = args.next_if(|s| s == "--positions").is_some();
        ensure!(
            args.next().is_none() && seconds.is_none_or(|s| (1..=USER_TIMER_MAXIMUM / 1000).contains(&s)),
            USAGE
        );

        let mut frequency = 0;
        // SAFETY: the frequency is written to a live i64.
        unsafe { QueryPerformanceFrequency(&mut frequency)? };
        ensure!(frequency > 0, "invalid QPC frequency");
        if positions {
            // SAFETY: this dedicated UI thread creates its only window below and
            // stays per-monitor aware until exit. Never emit virtualized pixels.
            let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            ensure!(!previous.0.is_null(), "per-monitor DPI awareness v2 required for --positions");
        }
        let file = File::create_new(path).context("a new, writable CSV is required")?;
        let capture = collect(run, seconds, frequency, positions)?;
        capture.finish(BufWriter::new(file), run, frequency)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::measurement::{Button, Capture, Dispatch, Row, marker};
    use std::num::NonZeroU8;

    #[test]
    fn exact_marker_including_upper_bits() {
        let run = NonZeroU8::new(1).unwrap();
        assert_eq!(marker(0x5201_0001, run), Some(1));
        assert_eq!(marker(0x52ff_ffff, NonZeroU8::MAX), Some(u16::MAX));
        for other in [0, 0x5201_0000, 0x5200_0001, 0x5202_0001, 0x5301_0001] {
            assert_eq!(marker(other, run), None);
        }
        #[cfg(target_pointer_width = "64")]
        assert_eq!(marker(0x0001_5201_0001, run), None);
    }

    #[test]
    fn only_first_matching_window_entry_counts() {
        let pending = Dispatch::Pending {
            window: 4,
            message: 9,
            measure_button: true,
        };
        let unexpected = || panic!("unexpected button capture");
        let button = Button {
            desktop_x: -1,
            desktop_y: 0,
            shift: true,
        };
        let entered = pending.enter(4, 9, false, Some(11), || Some(button));
        assert_eq!(entered, Dispatch::Entered(Some(11), Some(button)));
        assert_eq!(entered.enter(4, 9, false, Some(12), unexpected), entered);
        let timing = Dispatch::Pending {
            window: 4,
            message: 9,
            measure_button: false,
        };
        assert_eq!(timing.enter(4, 9, false, Some(11), unexpected), Dispatch::Entered(Some(11), None));
        for rejected in [
            pending.enter(3, 9, false, Some(11), unexpected),
            pending.enter(4, 8, false, Some(11), unexpected),
            pending.enter(4, 9, true, Some(11), unexpected),
        ] {
            assert_eq!(rejected.enter(4, 9, false, Some(12), unexpected), Dispatch::Idle);
        }
    }

    #[test]
    fn signed_message_words_and_only_shift_from_mouse_flags() {
        let screen = |x, y| Some((x - 1920, y - 100));
        let press = Button::from_message(0xfffe_ffffu32 as isize, 0x0002_0005, screen).unwrap();
        assert_eq!(
            press,
            Button {
                desktop_x: -1921,
                desktop_y: -102,
                shift: true
            }
        );
        let release = Button::from_message(0x7fff_8000, 0x0001_0008, screen).unwrap();
        assert_eq!(
            release,
            Button {
                desktop_x: -34688,
                desktop_y: 32667,
                shift: false
            }
        );
        assert!(Button::from_message(0, 4, |_, _| None).is_none());
    }

    #[test]
    fn positions_csv_leaves_non_button_fields_empty() {
        let mut capture = Capture::new(true);
        let button = Some(Button {
            desktop_x: -1921,
            desktop_y: 0,
            shift: true,
        });
        capture.record(Row {
            id: 1,
            kind: "key_down",
            get: 10,
            dispatch: 11,
            button: None,
        });
        capture.record(Row {
            id: 2,
            kind: "button_down",
            get: 12,
            dispatch: 13,
            button,
        });
        let mut csv = Vec::new();
        capture.finish(&mut csv, NonZeroU8::MIN, 10_000_000).unwrap();
        assert_eq!(
            csv,
            b"#rm-input-v2,app,1,10000000\nid,kind,get,dispatch,desktop_x,desktop_y,shift\n\
              1,key_down,10,11,,,\n2,button_down,12,13,-1921,0,1\n#end,2,0\n"
        );
    }

    #[test]
    fn csv_preserves_duplicate_ids_in_order() {
        let mut capture = Capture::new(false);
        for get in [100, 102] {
            capture.record(Row {
                id: 5,
                kind: "move",
                get,
                dispatch: get + 1,
                button: None,
            });
        }
        let mut csv = Vec::new();
        capture.finish(&mut csv, NonZeroU8::MIN, 10_000_000).unwrap();
        assert_eq!(
            csv,
            b"#rm-input-v1,app,1,10000000\nid,kind,get,dispatch\n5,move,100,101\n5,move,102,103\n#end,2,0\n"
        );
    }

    #[test]
    fn full_buffer_counts_drops() {
        let mut capture = Capture::new(false);
        for get in 1..=65537 {
            capture.record(Row {
                id: 1,
                kind: "button_down",
                get,
                dispatch: get,
                button: None,
            });
        }
        let mut csv = Vec::new();
        capture.finish(&mut csv, NonZeroU8::MAX, 10_000_000).unwrap();
        assert!(csv.ends_with(b"1,button_down,65535,65535\n#end,65535,2\n"));
    }
}
