//! One opt-in capture per host. Only the input consumer fills the buffer. The
//! reader threads share just the system-wide performance counter.
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;

use remoteman_core::host::InputStamp;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

const LIMIT: usize = u16::MAX as usize;
const POINTS: &str = ",target_x,target_y,area_left,area_top,area_width,area_height,clock_qpc,clock_us,clock_span";
const COLUMNS: &str = "id,kind,route,seq,recv,queued,dequeued,desk_start,desk_end,desktop,before_start,before_end,send_start,send_end,after_start,after_end,done,requested,accepted,tagged,worker,desk_path";

pub(crate) fn qpc() -> i64 {
    let mut ticks = 0;
    // SAFETY: one writable LARGE_INTEGER.
    unsafe { QueryPerformanceCounter(&mut ticks) }.map_or(0, |_| ticks)
}

#[derive(Default)]
pub struct Interval {
    start: i64,
    end: i64,
}

/// No clock reads on the ordinary input path. Never time a skipped probe.
#[inline]
pub fn measure<T>(interval: Option<&mut Interval>, call: impl FnOnce() -> T) -> T {
    let Some(interval) = interval else { return call() };
    interval.start = qpc();
    let result = call();
    interval.end = qpc();
    result
}

#[derive(Default)]
pub struct Injection {
    pub desk: Interval,
    pub desktop: bool,
    pub desk_path: Option<&'static str>,
    pub before: Interval,
    pub send: Interval,
    pub after: Interval,
    pub requested: u32,
    pub accepted: u32,
    /// Available for a single packet. A fractional move may never use it.
    pub tag: usize,
    pub target: Option<[i64; 6]>,
    pub points: bool,
}

impl Injection {
    pub fn record_target(&mut self, pixel: windows::Win32::Foundation::POINT, area: crate::display::Area) {
        if self.points {
            self.target = Some([pixel.x.into(), pixel.y.into(), area.left.into(), area.top.into(), area.width.into(), area.height.into()]);
        }
    }
}

struct Row {
    stamp: InputStamp,
    worker: bool,
    injection: Injection,
    done: i64,
    clock: (i64, u64, i64),
}

impl Row {
    fn write(&self, out: &mut impl Write, id: usize) -> io::Result<()> {
        let InputStamp { kind, route, seq, recv, queued, dequeued } = self.stamp;
        let i = &self.injection;
        let tagged = i.tag != 0 && i.requested != 0;
        write!(
            out,
            "{id},{kind},{route},{seq},{recv},{queued},{dequeued},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            i.desk.start,
            i.desk.end,
            u8::from(i.desktop),
            i.before.start,
            i.before.end,
            i.send.start,
            i.send.end,
            i.after.start,
            i.after.end,
            self.done,
            i.requested,
            i.accepted,
            u8::from(tagged),
            u8::from(self.worker),
            i.desk_path.unwrap_or("none")
        )?;
        if i.points {
            if let Some([x, y, left, top, width, height]) = i.target {
                write!(out, ",{x},{y},{left},{top},{width},{height}")?;
            } else {
                write!(out, ",,,,,,")?;
            }
            let (qpc, us, span) = self.clock;
            write!(out, ",{qpc},{us},{span}")?;
        }
        writeln!(out)
    }
}

struct Config {
    path: PathBuf,
    run: u8,
    tag: bool,
    points: bool,
}

impl Config {
    fn parse(path: PathBuf, run: &str, tag: bool) -> Option<Self> {
        if !path.is_absolute() || !run.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let run = run.parse::<u8>().ok()?;
        (run != 0).then_some(Self { path, run, tag, points: false })
    }
}

struct Capture {
    file: File,
    prefix: usize,
    rows: Vec<Row>,
    dropped: u64,
    open: bool,
    points: bool,
}

impl Capture {
    fn create(config: Config) -> io::Result<Self> {
        let mut frequency = 0;
        // SAFETY: one writable LARGE_INTEGER.
        if unsafe { QueryPerformanceFrequency(&mut frequency) }.is_err() || frequency <= 0 || qpc() == 0 {
            return Err(io::Error::other("performance counter unavailable"));
        }
        let mut rows = Vec::new();
        rows.try_reserve_exact(LIMIT).map_err(io::Error::other)?;
        let mut file = File::create_new(config.path)?;
        let (version, extra) = if config.points { (3, POINTS) } else { (2, "") };
        writeln!(file, "#rm-input-v{version},host,{},{}\n{COLUMNS}{extra}", config.run, frequency)?;
        let prefix = if config.tag { 0x5200_0000 | (usize::from(config.run) << 16) } else { 0 };
        Ok(Self { file, prefix, rows, dropped: 0, open: false, points: config.points })
    }

    fn finish(self) -> io::Result<()> {
        // An interrupted handler must never produce a complete-looking file.
        if self.open {
            return Err(io::Error::other("unfinished input"));
        }
        let mut out = BufWriter::new(self.file);
        let (mut skipped, mut refused, mut desktop_failed) = (0, 0, 0);
        for (index, row) in self.rows.iter().enumerate() {
            let i = &row.injection;
            if i.requested == 0 {
                skipped += 1;
            } else {
                refused += usize::from(i.accepted != i.requested);
                desktop_failed += usize::from(!i.desktop);
            }
            row.write(&mut out, index + 1)?;
        }
        let rows = self.rows.len();
        writeln!(out, "#end,{rows},{}", self.dropped)?;
        out.flush()?;
        out.get_ref().sync_all()?;
        tracing::info!(rows, dropped = self.dropped, skipped, refused, desktop_failed, "input timing complete");
        Ok(())
    }
}

#[derive(Default)]
pub struct Timing {
    pending: Option<Config>,
    active: Option<Capture>,
}

impl Timing {
    pub fn from_env() -> Self {
        let Some(path) = std::env::var_os("RM_INPUT_TIMING") else { return Self::default() };
        let run = std::env::var("RM_INPUT_RUN").unwrap_or_default();
        let tag = std::env::var("RM_INPUT_TAG").as_deref() == Ok("1");
        let mut pending = Config::parse(path.into(), &run, tag);
        if let Some(config) = &mut pending {
            config.points = std::env::var("RM_INPUT_POINTS").as_deref() == Ok("1");
        }
        if pending.is_none() {
            tracing::warn!("input timing needs an absolute path and RM_INPUT_RUN in 1..255");
        }
        Self { pending, active: None }
    }

    pub fn clock(&self) -> Option<fn() -> i64> {
        self.pending.is_some().then_some(qpc)
    }

    /// Consume the request only after the picture started. A file error must
    /// neither break the session nor silently record the next client instead.
    pub fn connected(&mut self) {
        let Some(config) = self.pending.take() else { return };
        match Capture::create(config) {
            Ok(capture) => self.active = Some(capture),
            Err(error) => tracing::warn!(%error, "could not start input timing"),
        }
    }

    pub fn begin(&mut self, stamp: InputStamp, worker: bool) {
        let Some(c) = &mut self.active else { return };
        debug_assert!(!c.open);
        if c.rows.len() == LIMIT {
            c.dropped = c.dropped.saturating_add(1);
            return;
        }
        let id = c.rows.len() + 1;
        let tag = if c.prefix != 0 { c.prefix | id } else { 0 };
        let injection = Injection { tag, points: c.points, ..Default::default() };
        c.rows.push(Row { stamp, worker, injection, done: 0, clock: (0, 0, 0) });
        c.open = true;
    }

    pub fn current(&mut self) -> Option<&mut Injection> {
        let c = self.active.as_mut().filter(|c| c.open)?;
        Some(&mut c.rows.last_mut()?.injection)
    }

    #[cfg(test)]
    fn end(&mut self) {
        self.end_with_clock(|| None);
    }

    pub fn end_with_clock(&mut self, session_us: impl FnOnce() -> Option<u64>) {
        if let Some(c) = self.active.as_mut().filter(|c| c.open) {
            let row = c.rows.last_mut().unwrap();
            row.done = qpc();
            if c.points && let Some(us) = session_us().filter(|&us| us > 0) {
                let after = qpc();
                if after >= row.done && row.done > 0 {
                    let span = after - row.done;
                    row.clock = (row.done + span / 2, us, span);
                }
            }
            c.open = false;
        }
    }

    pub fn disconnect(&mut self) {
        if let Some(c) = self.active.take()
            && let Err(error) = c.finish()
        {
            tracing::warn!(%error, "could not finish input timing");
        }
    }
}

impl Drop for Timing {
    fn drop(&mut self) {
        // The core can shut down without a final left() call.
        if !std::thread::panicking() {
            self.disconnect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const STAMP: InputStamp = InputStamp { kind: "rel", route: "preview", seq: 42, recv: 10, queued: 11, dequeued: 12 };

    fn capture(name: &str, tag: bool) -> (Timing, PathBuf) {
        let path = std::env::temp_dir().join(format!("rm-{name}-{}-{}.csv", std::process::id(), qpc()));
        let mut timing = Timing::default();
        assert!(timing.clock().is_none());
        timing.pending = Config::parse(path.clone(), "255", tag);
        assert!(timing.clock().is_some());
        // A failed attempt can end before connected() gets called.
        timing.disconnect();
        assert!(!path.exists());
        timing.connected();
        assert!(timing.active.is_some());
        (timing, path)
    }

    #[test]
    fn config_requires_absolute_path_and_decimal_nonzero_byte() {
        let path = std::env::temp_dir().join("input.csv");
        assert!(Config::parse("relative.csv".into(), "1", false).is_none());
        for run in ["", "+1", "-1", " 1", "1 ", "0", "256", "0xff"] {
            assert!(Config::parse(path.clone(), run, true).is_none());
        }
        assert!(!Config::parse(path, "1", false).unwrap().tag);
    }

    #[test]
    fn capture_is_exclusive_has_one_footer_and_no_tag_on_skips() {
        let (mut timing, path) = capture("once", true);
        let header = fs::read_to_string(&path).unwrap();
        assert!(header.starts_with("#rm-input-v2,host,255,"));
        assert!(header.lines().next().unwrap().split(',').next_back().unwrap().parse::<i64>().unwrap() > 0);
        assert_eq!(header.lines().nth(1), Some(COLUMNS));
        timing.begin(STAMP, true);
        assert_eq!(timing.current().unwrap().tag, 0x52ff_0001);
        timing.end();
        assert!(timing.current().is_none());
        timing.begin(InputStamp { kind: "key_up", route: "datagram", seq: 0, ..STAMP }, true);
        let i = timing.current().unwrap();
        assert_eq!(i.tag, 0x52ff_0002);
        i.desktop = measure(Some(&mut i.desk), || true);
        i.desk_path = Some("fallback");
        i.requested = 1;
        i.accepted = measure(Some(&mut i.send), || 0);
        assert!(i.desk.start > 0 && i.desk.start <= i.desk.end);
        assert!(i.desk.end <= i.send.start && i.send.start <= i.send.end);
        timing.end();
        assert_eq!(fs::read_to_string(&path).unwrap(), header);
        timing.disconnect();
        let data = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = data.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[2].starts_with("1,rel,preview,42,10,11,12,0,0,0,0,0,0,0,0,0,"));
        assert!(lines[2].ends_with(",0,0,0,1,none"));
        assert!(lines[3].starts_with("2,key_up,datagram,0,10,11,12,"));
        assert!(lines[3].ends_with(",1,0,1,1,fallback"));
        for line in &lines[2..4] {
            let fields: Vec<_> = line.split(',').collect();
            assert_eq!(fields.len(), 22);
            assert!(fields[16].parse::<i64>().unwrap() > 0);
        }
        assert_eq!(lines[4], "#end,2,0");
        assert!(Capture::create(Config::parse(path.clone(), "2", false).unwrap()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), data);
        fs::remove_file(&path).unwrap();
        timing.connected();
        timing.begin(STAMP, false);
        assert!(timing.current().is_none());
        assert!(!path.exists());
    }

    #[test]
    fn probes_keep_their_own_columns_even_when_they_return_no_position() {
        let stamp = InputStamp { kind: "button_down", route: "stream", ..STAMP };
        let mut i = Injection { requested: 1, accepted: 1, desk_path: Some("fast"), ..Default::default() };
        i.desktop = measure(Some(&mut i.desk), || true);
        let before = measure(Some(&mut i.before), || None::<()>);
        measure(Some(&mut i.send), || ());
        measure(Some(&mut i.after), || ());
        assert!(before.is_none());
        let row = Row { stamp, worker: false, injection: i, done: qpc(), clock: (0, 0, 0) };
        let mut csv = Vec::new();
        row.write(&mut csv, 1).unwrap();
        let csv = String::from_utf8(csv).unwrap();
        let fields: Vec<_> = csv.trim_end().split(',').collect();
        let times: Vec<i64> = fields[7..17]
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != 2)
            .map(|(_, value)| value.parse().unwrap())
            .collect();
        assert_eq!(times.len(), 9);
        assert!(times[0] > 0 && times.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(fields[9], "1");
        assert_eq!(&fields[17..], ["1", "1", "0", "0", "fast"]);
    }

    #[test]
    fn points_capture_uses_signed_desktop_targets_and_explicit_missing_samples() {
        let path = std::env::temp_dir().join(format!("rm-points-{}-{}.csv", std::process::id(), qpc()));
        let mut config = Config::parse(path.clone(), "42", true).unwrap();
        config.points = true;
        let mut timing = Timing { pending: Some(config), active: None };
        timing.connected();
        timing.begin(InputStamp { kind: "button_down", ..STAMP }, true);
        timing.current().unwrap().record_target(
            windows::Win32::Foundation::POINT { x: -1857, y: 120 },
            crate::display::Area { left: -1920, top: -20, width: 1920, height: 1080 },
        );
        timing.end_with_clock(|| Some(12345));
        timing.begin(InputStamp { kind: "key_up", ..STAMP }, false);
        timing.end_with_clock(|| None);
        timing.disconnect();
        let data = fs::read_to_string(&path).unwrap();
        fs::remove_file(path).unwrap();
        let lines: Vec<_> = data.lines().collect();
        assert!(lines[0].starts_with("#rm-input-v3,host,42,"));
        assert_eq!(lines[1], format!("{COLUMNS}{POINTS}"));
        let fields: Vec<_> = lines[2].split(',').collect();
        assert_eq!(fields.len(), 31);
        assert_eq!(&fields[22..28], ["-1857", "120", "-1920", "-20", "1920", "1080"]);
        assert_eq!(fields[29], "12345");
        assert!(lines[3].ends_with("none,,,,,,,0,0,0"));
    }

    #[test]
    fn full_buffer_never_wraps_ids_or_reuses_the_last_packet() {
        let (mut timing, path) = capture("full", true);
        for id in 1..=LIMIT {
            timing.begin(STAMP, false);
            assert_eq!(timing.current().unwrap().tag, 0x52ff_0000 | id);
            timing.end();
        }
        for _ in 0..2 {
            timing.begin(STAMP, false);
            assert!(timing.current().is_none());
            timing.end();
        }
        drop(timing);
        let data = fs::read_to_string(&path).unwrap();
        assert_eq!(data.lines().count(), LIMIT + 3);
        assert!(data.ends_with("#end,65535,2\n"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn incomplete_event_never_writes_a_footer() {
        let (mut timing, path) = capture("partial", false);
        timing.begin(STAMP, false);
        assert_eq!(timing.current().unwrap().tag, 0);
        drop(timing);
        assert!(!fs::read_to_string(&path).unwrap().contains("#end"));
        fs::remove_file(path).unwrap();
    }
}
