use std::ffi::OsString;
use std::io::{self, Write};

// Use the same pixel centre as the host for both coordinate resolutions.
#[allow(
    dead_code,
    reason = "The standalone sequence starts with integer pixels and has no wire fractions."
)]
mod coordinates {
    include!("../../src/input/coordinates.rs");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Separate,
    Array,
    Combined,
    Hid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packet {
    Single,
    Array { motion: Step },
    Combined { at: Pixel },
}

impl Mode {
    pub fn parse(arg: &str) -> Option<Self> {
        match arg {
            "separate" => Some(Self::Separate),
            "array" => Some(Self::Array),
            "combined" => Some(Self::Combined),
            "hid" => Some(Self::Hid),
            _ => None,
        }
    }

    pub fn calls(self) -> &'static [Step] {
        use Step::*;
        match self {
            Self::Separate => &[ShiftDown, Position, Press, Drag, Release, ShiftUp],
            _ => &[ShiftDown, Press, Drag, Release, ShiftUp],
        }
    }

    // Mirror ButtonAt on both edges. A recovery up must never move the
    // pointer, even if a positioned release was only partially accepted.
    pub fn packet(self, step: Step, cleanup: bool) -> Option<Packet> {
        use Step::*;
        match (self, step, cleanup) {
            (Self::Hid, _, _) => None,
            (_, Release | ShiftUp, true) => Some(Packet::Single),
            (_, _, true) => None,
            (Self::Array, Press, false) => Some(Packet::Array { motion: Position }),
            (Self::Array, Release, false) => Some(Packet::Array { motion: Drag }),
            (Self::Combined, Press, false) => Some(Packet::Combined { at: A }),
            (Self::Combined, Release, false) => Some(Packet::Combined { at: B }),
            _ => Some(Packet::Single),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub mode: Mode,
    pub number: usize,
    pub total: usize,
}

impl Run {
    pub fn viewer_compare(mut args: impl Iterator<Item = OsString>) -> Option<Vec<Self>> {
        if args.next()?.to_str()? != "abba" || args.next().is_some() {
            return None;
        }
        Self::schedule(["abba", "3"].into_iter().map(OsString::from))
    }

    pub fn viewer_once(mut args: impl Iterator<Item = OsString>) -> Option<Self> {
        (args.next()?.to_str()? == "once" && args.next().is_none()).then_some(Self {
            mode: Mode::Hid,
            number: 1,
            total: 1,
        })
    }

    pub fn needs_hid_probe(self) -> bool {
        self.total > 1 && self.number == 1
    }

    pub fn schedule(mut args: impl Iterator<Item = OsString>) -> Option<Vec<Self>> {
        let name = args.next()?;
        let modes = match name.to_str()? {
            "abba" => {
                let blocks = match args.next() {
                    None => 1,
                    Some(n) => match n.to_str()? {
                        "1" => 1,
                        "2" => 2,
                        "3" => 3,
                        _ => return None,
                    },
                };
                [Mode::Array, Mode::Hid, Mode::Hid, Mode::Array].repeat(blocks)
            }
            other => vec![Mode::parse(other)?],
        };
        let total = modes.len();
        args.next().is_none().then(|| {
            modes
                .into_iter()
                .enumerate()
                .map(|(i, mode)| Self {
                    mode,
                    number: i + 1,
                    total,
                })
                .collect()
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    ConfirmDown,
    Confirmed,
    SpaceDown,
    Started,
    Releasing,
    Stop,
}

impl State {
    // Both gestures must come from the Viewer test's foreground prompt.
    // Do not turn a single space, an autorepeat or mixed sources into consent.
    pub fn viewer(self, enter: bool, down: bool, focused: bool, repeat: bool) -> Self {
        if !focused || repeat {
            return Self::Stop;
        }
        match (self, enter, down) {
            (Self::Idle, true, true) => Self::ConfirmDown,
            (Self::ConfirmDown, true, false) => Self::Confirmed,
            (Self::Confirmed, false, true) => Self::SpaceDown,
            (Self::SpaceDown, false, false) => Self::Started,
            _ => Self::Stop,
        }
    }

    pub fn space(self, down: bool, local_start: bool, repeat: bool) -> Self {
        match (self, down, local_start, repeat) {
            (Self::Idle, true, true, false) => Self::SpaceDown,
            (Self::SpaceDown, false, true, false) => Self::Started,
            _ => Self::Stop,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pixel(pub i32, pub i32);

pub const A: Pixel = Pixel(160, 140);
pub const B: Pixel = Pixel(480, 190);
pub const START: Pixel = Pixel(320, 290);

impl Pixel {
    pub fn safe_in_trial(self, mode: Mode, step: Step, from_b: bool) -> bool {
        if from_b && matches!(step, Step::ShiftDown | Step::Press) {
            return self == B;
        }
        self.safe_before(mode, step)
    }

    pub fn safe_before(self, mode: Mode, step: Step) -> bool {
        match step {
            Step::Press if mode == Mode::Separate => self == A,
            Step::Drag => self == A,
            Step::Release | Step::ShiftUp => self == B,
            _ => self.0.abs_diff(START.0) <= 68 && self.1.abs_diff(START.1) <= 20,
        }
    }

    pub fn from_message(lparam: isize) -> Self {
        Self(lparam as i16 as i32, (lparam >> 16) as i16 as i32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Screen {
    pub size: Pixel,
    pub origin: Pixel,
}

impl Screen {
    pub fn absolute(self, Pixel(x, y): Pixel) -> (i32, i32) {
        (
            coordinates::absolute(self.origin.0 + x, 0, self.size.0),
            coordinates::absolute(self.origin.1 + y, 0, self.size.1),
        )
    }

    pub fn report(self, step: Step, held: Held) -> [u8; 9] {
        use Step::*;
        match step {
            // Keyboard modifier bit 1 is usage E1 (left Shift).
            ShiftDown | ShiftUp => [
                2,
                if step == ShiftDown { 2 } else { 0 },
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ],
            Press | Drag | Release => {
                let pixel = match step {
                    Press => A,
                    Drag => B,
                    _ => held.left.unwrap_or(B),
                };
                let (x, y) = self.absolute(pixel);
                let [xl, xh] = ((x / 2) as u16).to_le_bytes();
                let [yl, yh] = ((y / 2) as u16).to_le_bytes();
                [1, u8::from(step != Release), xl, xh, yl, yh, 0, 0, 0]
            }
            Position => unreachable!("the HID press includes the position"),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub struct Held {
    pub left: Option<Pixel>,
    pub shift: bool,
}

impl Held {
    pub fn apply(&mut self, step: Step) {
        match step {
            Step::ShiftDown => self.shift = true,
            Step::Press => self.left = Some(A),
            Step::Drag => self.left = Some(B),
            Step::Release => self.left = None,
            Step::ShiftUp => self.shift = false,
            Step::Position => {}
        }
    }

    pub fn releases(self) -> impl Iterator<Item = Step> {
        [
            self.left.map(|_| Step::Release),
            self.shift.then_some(Step::ShiftUp),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Step {
    ShiftDown,
    Position,
    Press,
    Drag,
    Release,
    ShiftUp,
}

const ORDER: [Step; 6] = [
    Step::ShiftDown,
    Step::Position,
    Step::Press,
    Step::Drag,
    Step::Release,
    Step::ShiftUp,
];

impl Step {
    fn pixel(self) -> Option<Pixel> {
        match self {
            Self::Position | Self::Press => Some(A),
            Self::Drag | Self::Release => Some(B),
            Self::ShiftDown | Self::ShiftUp => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    pub submit: i64,
    pub returned: i64,
    pub complete: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Message {
    pub step: Step,
    pub at: i64,
    pub dispatch: i64,
    pub pixel: Option<Pixel>,
    pub shift: bool,
    pub left: bool,
    pub repeat: bool,
}

impl Message {
    fn matches(self) -> bool {
        use Step::*;
        self.pixel == self.step.pixel()
            && self.shift == (self.step != ShiftUp)
            && (self.step == Position || self.left == matches!(self.step, Press | Drag))
            && !self.repeat
    }
}

pub struct Trace {
    run: Run,
    calls: [Option<Call>; ORDER.len()],
    seen: [usize; ORDER.len()],
    matched: [bool; ORDER.len()],
    rows: Vec<Message>,
    last_qpc: i64,
    failed: bool,
}

impl Trace {
    pub fn new(run: Run) -> Self {
        Self {
            run,
            calls: [None; ORDER.len()],
            seen: [0; ORDER.len()],
            matched: [false; ORDER.len()],
            rows: Vec::with_capacity(32),
            last_qpc: 0,
            failed: false,
        }
    }

    fn fail(&mut self, reason: &'static str) -> Result<(), &'static str> {
        self.failed = true;
        Err(reason)
    }

    fn next(&self) -> Option<Step> {
        self.run
            .mode
            .calls()
            .iter()
            .copied()
            .find(|&s| !self.received(s))
    }

    // Position at A may share the press call. It never creates a second
    // submission, nor do we manufacture a move if Windows coalesced it.
    fn call(&self, step: Step) -> Option<Call> {
        let owner = if step == Step::Position && self.run.mode != Mode::Separate {
            Step::Press
        } else {
            step
        };
        self.calls[owner as usize]
    }

    pub fn submit(&mut self, step: Step, call: Call) -> Result<(), &'static str> {
        if self.next() != Some(step) || self.call(step).is_some() {
            return self.fail("unexpected or repeated submission");
        }
        self.calls[step as usize] = Some(call);
        if call.submit <= 0
            || call.submit < self.last_qpc
            || call.returned < call.submit
            || call.complete < call.returned
            || (self.run.mode != Mode::Hid && call.complete != call.returned)
        {
            return self.fail("invalid call timing");
        }
        self.last_qpc = call.complete;
        Ok(())
    }

    pub fn received(&self, step: Step) -> bool {
        self.matched[step as usize]
    }

    pub fn complete(&self) -> bool {
        !self.failed && self.next().is_none()
    }

    pub fn movement(&self, at: Pixel) -> Step {
        if at == B || (at != A && self.call(Step::Drag).is_some()) {
            Step::Drag
        } else {
            Step::Position
        }
    }

    pub fn observe(&mut self, msg: Message) -> Result<(), &'static str> {
        use Step::*;
        if self.rows.len() == 32 {
            return self.fail("message limit");
        }
        self.rows.push(msg);
        let id = msg.step as usize;
        self.seen[id] += 1;
        if self.call(msg.step).is_none() {
            return self.fail("unsolicited message");
        }
        // The API and pump share a thread. We cannot dequeue while still
        // in a call, or dispatch a message before removing it from the queue.
        if msg.at < self.last_qpc || msg.dispatch < msg.at {
            return self.fail("invalid message timing");
        }
        self.last_qpc = msg.dispatch;
        // An absolute report can repeat the position when it changes the
        // button state. Count that move, but never let it advance the run.
        if self.seen[id] != 1 || msg.repeat {
            if self.received(msg.step)
                && msg.shift
                && !msg.repeat
                && msg.step.pixel() == msg.pixel
                && match msg.step {
                    Position => !self.received(Drag) && (!msg.left || self.call(Press).is_some()),
                    Drag => !self.received(ShiftUp) && (msg.left || self.call(Release).is_some()),
                    _ => false,
                }
            {
                return Ok(());
            }
            return self.fail("duplicate message");
        }
        if self.next() != Some(msg.step)
            && !(msg.step == Position
                && self.next() == Some(Press)
                && self.run.mode != Mode::Separate)
        {
            return self.fail("out-of-order message");
        }
        if !msg.matches() || (msg.step == Position && self.run.mode == Mode::Separate && msg.left) {
            return self.fail("unexpected coordinates or key/button state");
        }
        self.matched[id] = true;
        Ok(())
    }

    pub fn write(
        &self,
        mut out: impl Write,
        frequency: i64,
        screen: Screen,
        abort: Option<&str>,
    ) -> io::Result<()> {
        let Run {
            mode,
            number,
            total,
        } = self.run;
        write!(
            out,
            "#mode={mode:?},qpc_hz={frequency},screen={}x{},client_origin_x={},client_origin_y={}",
            screen.size.0, screen.size.1, screen.origin.0, screen.origin.1
        )?;
        if total > 1 {
            write!(out, ",trial={number},trials={total}")?;
        }
        writeln!(out)?;
        writeln!(
            out,
            "number,event,submit_qpc,message_qpc,us,target_x,target_y,client_x,client_y,shift,left,repeat,match,extra,return_qpc,dispatch_qpc"
        )?;
        let xy = |point: Option<Pixel>| {
            point.map_or_else(|| ",".to_owned(), |Pixel(x, y)| format!("{x},{y}"))
        };
        let mut reported = [false; ORDER.len()];
        let mut previous = None;
        let mut ordered = true;
        for (i, row) in self.rows.iter().enumerate() {
            let index = row.step as usize;
            let extra = std::mem::replace(&mut reported[index], true);
            if !extra {
                ordered &= previous.is_none_or(|last| last < index);
                previous = Some(index);
            }
            let (submit, returned, us) = self
                .call(row.step)
                .filter(|c| !extra && c.submit > 0 && c.submit <= row.at)
                .map_or_else(Default::default, |c| {
                    (
                        c.submit.to_string(),
                        c.returned.to_string(),
                        format!(
                            "{:.3}",
                            (row.at - c.submit) as f64 * 1_000_000.0 / frequency as f64
                        ),
                    )
                });
            writeln!(
                out,
                "{},{:?},{submit},{},{us},{},{},{},{},{},{},{extra},{returned},{}",
                i + 1,
                row.step,
                row.at,
                xy(row.step.pixel()),
                xy(row.pixel),
                row.shift,
                row.left,
                row.repeat,
                row.matches(),
                row.dispatch
            )?;
        }
        for &step in mode.calls() {
            if let Some(Call {
                submit,
                returned,
                complete,
            }) = self.calls[step as usize]
            {
                writeln!(out, "#call,{step:?},{submit},{returned},{complete}")?;
            }
        }
        let mut missing = 0;
        let mut duplicates = 0;
        let mut unsent = 0;
        if let Some(first) = self.call(Step::Position).map(|c| c.submit)
            && self.received(Step::Press)
            && let Some(press) = self.rows.iter().find(|row| row.step == Step::Press)
        {
            if mode == Mode::Separate
                && let Some(sent) = self.call(Step::Press).map(|c| c.submit)
            {
                writeln!(
                    out,
                    "#position_to_press_submit_us={:.3}",
                    (sent - first) as f64 * 1_000_000.0 / frequency as f64
                )?;
            }
            writeln!(
                out,
                "#position_to_press_us={:.3}",
                (press.at - first) as f64 * 1_000_000.0 / frequency as f64
            )?;
        }
        for step in ORDER {
            let i = step as usize;
            match self.call(step) {
                None => unsent += 1,
                Some(call) if self.seen[i] == 0 => {
                    missing += 1;
                    writeln!(out, "#missing,{step:?},{}", call.submit)?;
                }
                _ => {}
            }
            duplicates += self.seen[i].saturating_sub(1);
        }
        let valid = abort.is_none() && ordered && self.complete() && unsent == 0 && frequency > 0;
        if let Some(reason) = abort {
            writeln!(out, "#aborted={}", reason.replace(['\r', '\n', ','], " "))?;
        }
        writeln!(out, "#valid={valid}")?;
        writeln!(
            out,
            "#ordered={ordered},missing={missing},duplicates={duplicates},unsent={unsent}"
        )?;
        out.flush()
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
