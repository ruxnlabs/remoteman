//! input-receiver.exe RUN NEW.csv [SECONDS] — local test window for tagged input.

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

    #[derive(Clone, Copy, Default, PartialEq, Debug)]
    pub enum Dispatch {
        #[default]
        Idle,
        Pending {
            window: usize,
            message: u32,
        },
        Entered(Option<i64>),
    }

    impl Dispatch {
        // Only the first entry can claim the dispatch. A mismatch invalidates it,
        // and a nested call cannot replace the original timestamp.
        pub fn enter(self, window: usize, message: u32, sent: bool, tick: Option<i64>) -> Self {
            match self {
                Self::Pending { window: w, message: m } if !sent && w == window && m == message => Self::Entered(tick),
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
    }

    pub struct Capture {
        rows: Vec<Row>,
        dropped: u64,
    }

    impl Capture {
        pub fn new() -> Self {
            Self {
                rows: Vec::with_capacity(u16::MAX as usize),
                dropped: 0,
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
            writeln!(out, "#rm-input-v1,app,{run},{frequency}")?;
            writeln!(out, "id,kind,get,dispatch")?;
            for Row { id, kind, get, dispatch } in &self.rows {
                writeln!(out, "{id},{kind},{get},{dispatch}")?;
            }
            writeln!(out, "#end,{},{}", self.rows.len(), self.dropped)?;
            out.flush()
        }
    }
}

#[cfg(windows)]
mod app {
    use super::measurement::{Capture, Dispatch, Row, marker};
    use anyhow::{Context, Result, ensure};
    use std::{cell::Cell, fs::File, io::BufWriter, num::NonZeroU8, path::PathBuf};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DrawTextW, EndPaint, GetSysColor,
        GetSysColorBrush, PAINTSTRUCT, SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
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
            if let pending @ Dispatch::Pending { .. } = DISPATCH.get() {
                let sent = InSendMessageEx(None) != ISMEX_NOSEND;
                DISPATCH.set(pending.enter(window.0 as usize, message, sent, tick));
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

    fn collect(run: NonZeroU8, seconds: Option<u32>, frequency: i64) -> Result<Capture> {
        let mut capture = Capture::new();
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
                    DISPATCH.set(Dispatch::Pending {
                        window: window.0 as usize,
                        message: msg.message,
                    });
                    DispatchMessageW(&msg);
                    if let Dispatch::Entered(tick) = DISPATCH.take() {
                        let dispatch = tick.context("QueryPerformanceCounter in window procedure")?;
                        capture.record(Row { id, kind, get, dispatch });
                    }
                } else {
                    DispatchMessageW(&msg);
                }
            }
        }
    }

    pub fn run() -> Result<()> {
        const USAGE: &str = "Usage: input-receiver.exe RUN(1..255) NEW.csv [SECONDS]";
        let mut args = std::env::args_os().skip(1);
        let run: NonZeroU8 = args.next().context(USAGE)?.to_str().context(USAGE)?.parse().context(USAGE)?;
        let path = PathBuf::from(args.next().context(USAGE)?);
        let seconds = args.next().map(|s| s.to_string_lossy().parse::<u32>()).transpose().context(USAGE)?;
        ensure!(
            args.next().is_none() && seconds.is_none_or(|s| (1..=USER_TIMER_MAXIMUM / 1000).contains(&s)),
            USAGE
        );

        let mut frequency = 0;
        // SAFETY: the frequency is written to a live i64.
        unsafe { QueryPerformanceFrequency(&mut frequency)? };
        ensure!(frequency > 0, "invalid QPC frequency");
        let file = File::create_new(path).context("a new, writable CSV is required")?;
        let capture = collect(run, seconds, frequency)?;
        capture.finish(BufWriter::new(file), run, frequency)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::measurement::{Capture, Dispatch, Row, marker};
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
        let pending = Dispatch::Pending { window: 4, message: 9 };
        let entered = pending.enter(4, 9, false, Some(11));
        assert_eq!(entered, Dispatch::Entered(Some(11)));
        assert_eq!(entered.enter(4, 9, false, Some(12)), entered);
        for rejected in [
            pending.enter(3, 9, false, Some(11)),
            pending.enter(4, 8, false, Some(11)),
            pending.enter(4, 9, true, Some(11)),
        ] {
            assert_eq!(rejected.enter(4, 9, false, Some(12)), Dispatch::Idle);
        }
    }

    #[test]
    fn csv_preserves_duplicate_ids_in_order() {
        let mut capture = Capture::new();
        for get in [100, 102] {
            capture.record(Row {
                id: 5,
                kind: "move",
                get,
                dispatch: get + 1,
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
        let mut capture = Capture::new();
        for get in 1..=65537 {
            capture.record(Row {
                id: 1,
                kind: "button_down",
                get,
                dispatch: get,
            });
        }
        let mut csv = Vec::new();
        capture.finish(&mut csv, NonZeroU8::MAX, 10_000_000).unwrap();
        assert!(csv.ends_with(b"1,button_down,65535,65535\n#end,65535,2\n"));
    }
}
