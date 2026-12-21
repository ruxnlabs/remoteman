//! What a host does about a client's loss reports, apart from any one encoder: which frames to
//! keep as long-term ones, and how to answer a loss without a keyframe (and so without a burst)
//! whenever the encoder still holds a frame the client has.
//!
//! This is the loop of the Linux agent's pipeline, taken out so that the Windows host follows
//! the same rules. The Linux agent still carries its own copy and is the one to move here next.
//!
//! For each frame: [`Recovery::plan`] before encoding, then [`Recovery::made`] with what the
//! encoder did.

use anyhow::Result;

use crate::How;

/// Maximum number of long-term reference slots tracked by [`Recovery`].
const MAX_LTR_SLOTS: usize = 4;

/// RTT threshold (in microseconds) at or above which [`Recovery`] treats the link as WAN.
pub const WAN_RTT_THRESHOLD_US: u64 = 6_000;

/// Recommended `(short_term, long_term)` reference counts for the requested picture profile.
///
/// - AV1 (8 DPB slots): `(4, 3)` for gaming, `(4, 2)` for desktop.
/// - HEVC at or below 1440p (`width * height <= 4_200_000`): `(4, 3)` for gaming (fits within
///   Level 5.1's DPB budget), `(4, 2)` for desktop.
/// - HEVC above 6.68M pixels (e.g. 4K, `> 6_680_000`): `(3, 2)` to stay within Level 5.1's
///   6-frame DPB cap.
/// - HEVC between 4.2M and 6.68M pixels (e.g. 3440x1440): `(4, 2)`.
pub fn recommended_dpb(codec_is_av1: bool, width: u32, height: u32, gaming: bool) -> (u32, u32) {
    if codec_is_av1 {
        return if gaming { (4, 3) } else { (4, 2) };
    }
    let pixels = width as u64 * height as u64;
    if pixels > 6_680_000 {
        (3, 2)
    } else if gaming && pixels <= 4_200_000 {
        (4, 3)
    } else {
        (4, 2)
    }
}

/// How to encode the next frame, and what it is to the client.
#[derive(Debug, Clone, Copy)]
pub struct Plan {
    pub how: How,
    /// It answers a loss report without being a keyframe: it leans on nothing the client missed.
    pub recovery: bool,
    /// Per-frame VBV budget multiplier for the encoder:
    /// - `1.0` for normal P-frames and short-term recoveries
    /// - `1.75` for LTR recovery frames (`how.refer != 0`)
    /// - `2.0` (gaming) or `4.0` (desktop) for the stream's first IDR (`how.first`)
    /// - `1.25` (gaming) or `1.0` (desktop) for mid-stream IDRs (`how.idr && !how.first`)
    pub vbv_scale: f32,
}

/// What an encoded frame is sent as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    Key,
    /// Not a keyframe, but the client can pick the picture up again at it.
    Recovery,
    Delta,
}

fn compute_every(fps: u32, slots: usize, rtt_us: u64, wan_mode: bool) -> u64 {
    let lan_every = (fps as u64 / if slots > 1 { 4 } else { 2 }).max(8);
    if !wan_mode && rtt_us < WAN_RTT_THRESHOLD_US {
        return lan_every;
    }
    let target_ms = (rtt_us as f64 / 1000.0 * 1.6).clamp(60.0, 180.0);
    let upper = (fps / 4).max(8);
    ((fps as f64 * target_ms / 1000.0).ceil() as u32).clamp(6, upper) as u64
}

pub struct Recovery {
    /// Recent frames the encoder can fall back on.
    short: u64,
    /// Long-term frames in use: frames the encoder keeps when told, so that a loss reported
    /// too late for the recent ones still doesn't cost a keyframe.
    slots: usize,
    /// Stream frame rate in frames per second.
    fps: u32,
    /// Smoothed link RTT in microseconds (0 until reported).
    rtt_us: u64,
    /// Explicit WAN mode override.
    wan_mode: bool,
    /// The long-term frames the client holds too, by frame number.
    kept: [Option<u64>; MAX_LTR_SLOTS],
    kept_last: u64,
    /// A new long-term frame this often, in frames.
    every: u64,
    /// The number of the next frame.
    n: u64,
    /// The last frame sent that a client can restart from (a keyframe or recovery point).
    answer: Option<u64>,
    pub tally: Tally,
}

impl Recovery {
    /// For an encoder that keeps this many recent and long-term frames, at `fps` frames a second.
    pub fn new(short_term: u32, long_term: u32, fps: u32) -> Self {
        let slots = (long_term as usize).min(MAX_LTR_SLOTS);
        // On LAN, a new long-term frame four times a second: with two or more, one is always older
        // than any loss reported within a quarter of a second. With room for only one, twice a
        // second: a late report then finds it too new now and then, and gets a keyframe.
        let every = compute_every(fps, slots, 0, false);
        Self {
            short: short_term as u64,
            slots,
            fps,
            rtt_us: 0,
            wan_mode: false,
            kept: [None; MAX_LTR_SLOTS],
            kept_last: 0,
            every,
            n: 0,
            answer: None,
            tally: Tally::default(),
        }
    }

    /// Update the link RTT estimate (in microseconds) and adjust the LTR refresh cadence.
    pub fn set_rtt_us(&mut self, rtt_us: u64) {
        self.rtt_us = rtt_us;
        self.every = compute_every(self.fps, self.slots, self.rtt_us, self.wan_mode);
    }

    /// Enable the gaming keyframe budgets and force the shorter recovery cadence.
    pub fn set_wan_mode(&mut self, wan: bool) {
        self.wan_mode = wan;
        self.every = compute_every(self.fps, self.slots, self.rtt_us, self.wan_mode);
    }

    /// Whether WAN recovery cadence is currently active.
    pub fn is_wan(&self) -> bool {
        self.wan_mode || self.rtt_us >= WAN_RTT_THRESHOLD_US
    }

    /// Current spacing between long-term reference refreshes, in frames.
    pub fn ltr_interval(&self) -> u64 {
        self.every
    }

    /// Another encoder takes over the same stream (opened again, as at another rate where the
    /// encoder can't change it live): its own recent and long-term frames, none kept yet, and the
    /// stream's frame numbers, last answer, RTT/WAN mode and tally carried on, since the client's
    /// are. Its first frame has to be a keyframe.
    pub fn renewed(&mut self, short_term: u32, long_term: u32, fps: u32) {
        let (n, answer, tally, rtt_us, wan_mode) =
            (self.n, self.answer, std::mem::take(&mut self.tally), self.rtt_us, self.wan_mode);
        let mut next = Self::new(short_term, long_term, fps);
        next.n = n;
        next.answer = answer;
        next.tally = tally;
        next.rtt_us = rtt_us;
        next.wan_mode = wan_mode;
        next.every = compute_every(fps, next.slots, rtt_us, wan_mode);
        *self = next;
    }

    /// The number of the next frame: its timestamp for the encoder.
    pub fn number(&self) -> u64 {
        self.n
    }

    /// Decide how the next frame is encoded. `idr`: a keyframe was asked for. `lost`: a loss
    /// report not yet acted on, as the first frame the client missed and the newest it had seen
    /// when it said so. `invalidate` tells the encoder to stop referring to one frame.
    pub fn plan(&mut self, idr: bool, lost: Option<(u32, u32)>, invalidate: &mut dyn FnMut(u64) -> Result<()>) -> Plan {
        let n = self.n;
        // The stream's first frame (as after `renewed` before any frame went): nothing of it is on
        // the client's screen yet, so its keyframe may take its time.
        let mut how = How { idr, first: n == 0, ..How::default() };
        let mut recovery = false;
        if let (Some((first, last)), false) = (lost, how.idr) {
            // The client missed frames from `first` on, and nothing sent since is any use to
            // it either.
            let (first, last) = (first as u64, last as u64);
            let behind = n.saturating_sub(first);
            self.tally.reports += 1;
            self.tally.behind[(behind as usize).min(self.tally.behind.len() - 1)] += 1;
            if self.answer.is_some_and(|a| last < a) {
                // Said before the answer already sent could have reached the client.
                self.tally.early += 1;
            } else {
                // Stop referring to anything from the loss on, long-term frames included. Then
                // carry on from the newest frame the client does have: a recent one if the
                // encoder still holds it, else a long-term one. No keyframe, so no burst.
                // Failing both, start afresh.
                let dropped = first < n && (first..n).try_for_each(&mut *invalidate).is_ok();
                for k in &mut self.kept[..self.slots] {
                    if k.is_some_and(|f| f >= first) {
                        *k = None;
                    }
                }
                let old = (0..self.slots).filter(|&i| self.kept[i].is_some()).max_by_key(|&i| self.kept[i]);
                if !dropped {
                    how.idr = true;
                    self.tally.refused += 1;
                } else if behind < self.short {
                    recovery = true;
                    self.tally.recovered += 1;
                } else if let Some(slot) = old {
                    how.refer = 1u32 << slot;
                    recovery = true;
                    self.tally.long_term += 1;
                } else {
                    how.idr = true;
                    self.tally.too_old += 1;
                }
            }
        }
        if how.idr {
            // A keyframe empties the encoder's store.
            self.kept = [None; MAX_LTR_SLOTS];
        }
        if self.slots > 0 && how.refer == 0 && (self.kept[..self.slots].contains(&None) || n.saturating_sub(self.kept_last) >= self.every) {
            // Replace the older one (or fill an empty place).
            how.mark = (0..self.slots).min_by_key(|&i| self.kept[i]).map(|i| i as u32);
        }
        // RTT may change the spacing of references. Only gaming changes the picture budget.
        let vbv_scale = if how.first {
            if self.wan_mode { 2.0 } else { 4.0 }
        } else if how.idr {
            if self.wan_mode { 1.25 } else { 1.0 }
        } else if how.refer != 0 {
            1.75
        } else {
            1.0
        };
        Plan { how, recovery, vbv_scale }
    }

    /// The frame planned was encoded: `key`, `marked` and `referred` are what the encoder says
    /// it made. Returns what to send it as, and counts it.
    pub fn made(&mut self, plan: &Plan, key: bool, marked: Option<u32>, referred: u32) -> Sent {
        let n = self.n;
        if key && !plan.how.idr {
            self.kept = [None; MAX_LTR_SLOTS];
            if n > 0 {
                self.tally.unasked += 1;
            }
        }
        if let Some(slot) = marked.filter(|s| (*s as usize) < self.slots) {
            self.kept[slot as usize] = Some(n);
            self.kept_last = n;
        }
        if plan.how.refer != 0 && !key && referred != 0 && referred != plan.how.refer {
            // Built from another long-term frame than the one asked for (the HEVC encoder
            // doesn't say which it used, so nothing to compare there): it may lean on
            // something the client lacks.
            self.tally.unsure += 1;
        }
        if key || plan.recovery {
            self.answer = Some(n);
        }
        self.n += 1;
        if key {
            Sent::Key
        } else if plan.recovery {
            Sent::Recovery
        } else {
            Sent::Delta
        }
    }
}

/// What became of the client's loss reports, for the log.
#[derive(Debug, Default)]
pub struct Tally {
    pub reports: u32,
    /// Answered from a recent frame, and from a long-term frame.
    pub recovered: u32,
    pub long_term: u32,
    /// Came before the last answer could have arrived.
    pub early: u32,
    /// Too old for anything the encoder holds (keyframe), and refused by the encoder (keyframe).
    pub too_old: u32,
    pub refused: u32,
    /// Keyframes the encoder made unasked.
    pub unasked: u32,
    /// Long-term answers built from another frame than asked.
    pub unsure: u32,
    /// How many frames had been encoded since the lost one when each report came (the last
    /// entry: that many or more).
    pub behind: [u32; 12],
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encode `count` frames with nothing lost, as an encoder that does what it is told.
    fn run(r: &mut Recovery, count: u32) {
        for _ in 0..count {
            let idr = r.number() == 0;
            let plan = r.plan(idr, None, &mut |_| Ok(()));
            r.made(&plan, plan.how.idr, plan.how.mark, 0);
        }
    }

    #[test]
    fn a_recent_loss_is_answered_from_a_recent_frame() {
        let mut r = Recovery::new(4, 2, 120);
        run(&mut r, 100);
        let mut dropped = Vec::new();
        let plan = r.plan(false, Some((98, 99)), &mut |t| {
            dropped.push(t);
            Ok(())
        });
        assert_eq!(dropped, [98, 99]);
        assert!(plan.recovery && !plan.how.idr && plan.how.refer == 0);
        assert_eq!(r.made(&plan, false, None, 0), Sent::Recovery);
        // The same loss said again, by a client that hadn't seen the answer yet: nothing new.
        let again = r.plan(false, Some((98, 99)), &mut |_| panic!("already answered"));
        assert!(!again.recovery && !again.how.idr);
        assert_eq!(r.tally.early, 1);
    }

    #[test]
    fn an_old_loss_is_answered_from_a_long_term_frame() {
        let mut r = Recovery::new(4, 2, 120);
        run(&mut r, 100);
        // Long-term frames are marked every 30 frames from the first two on: 0, 1, 31, 61, 91.
        let plan = r.plan(false, Some((80, 99)), &mut |_| Ok(()));
        assert!(plan.recovery && !plan.how.idr);
        assert_ne!(plan.how.refer, 0, "built from the long-term frame kept before the loss");
        assert_eq!(plan.how.mark, None);
        assert_eq!(r.tally.long_term, 1);
    }

    #[test]
    fn with_nothing_left_it_is_a_keyframe() {
        // No long-term frames at all, and the loss is older than the recent ones.
        let mut r = Recovery::new(4, 0, 60);
        run(&mut r, 50);
        let plan = r.plan(false, Some((10, 49)), &mut |_| Ok(()));
        assert!(plan.how.idr && !plan.recovery);
        assert_eq!(r.made(&plan, true, None, 0), Sent::Key);
        // An encoder that refuses to drop its references: a keyframe as well.
        let mut r = Recovery::new(4, 2, 60);
        run(&mut r, 50);
        let plan = r.plan(false, Some((48, 49)), &mut |_| anyhow::bail!("no"));
        assert!(plan.how.idr);
        assert_eq!(r.tally.refused, 1);
    }

    #[test]
    fn another_encoder_carries_the_stream_on() {
        let mut r = Recovery::new(4, 2, 120);
        run(&mut r, 100);
        assert!(r.kept[..r.slots].iter().all(Option::is_some));
        r.renewed(1 << 20, 0, 120);
        // The frame numbers go on, nothing is kept from the old encoder, the tally stays.
        assert_eq!(r.number(), 100);
        assert_eq!((r.slots, r.kept, r.short), (0, [None; MAX_LTR_SLOTS], 1 << 20));
        let plan = r.plan(true, None, &mut |_| Ok(()));
        // The client has the stream's picture on screen: the new encoder's keyframe keeps to a
        // frame's worth.
        assert!(!plan.how.first);
        assert_eq!(r.made(&plan, true, None, 0), Sent::Key);
        assert_eq!(r.number(), 101);
        // A loss reported from before the new encoder's keyframe could have arrived is early.
        let plan = r.plan(false, Some((95, 99)), &mut |_| Ok(()));
        assert!(!plan.how.idr && !plan.recovery);
        assert_eq!((r.tally.reports, r.tally.early), (1, 1));
    }

    #[test]
    fn only_the_streams_first_keyframe_has_room() {
        let mut r = Recovery::new(4, 2, 60);
        let plan = r.plan(true, None, &mut |_| Ok(()));
        assert!(plan.how.idr && plan.how.first);
        r.made(&plan, true, plan.how.mark, 0);
        run(&mut r, 50);
        // A keyframe asked for (a decoder starting over), and one a loss comes to: frames follow.
        let plan = r.plan(true, None, &mut |_| Ok(()));
        assert!(plan.how.idr && !plan.how.first);
        r.made(&plan, true, None, 0);
        let mut r = Recovery::new(4, 0, 60);
        run(&mut r, 50);
        let plan = r.plan(false, Some((10, 49)), &mut |_| Ok(()));
        assert!(plan.how.idr && !plan.how.first);
        // Another encoder before anything was sent: still the stream's first frame.
        let mut r = Recovery::new(4, 2, 60);
        r.renewed(1 << 20, 0, 60);
        assert!(r.plan(true, None, &mut |_| Ok(())).how.first);
    }

    #[test]
    fn wan_rtt_adaptive_ltr_cadence() {
        // LAN stays at 250 ms spacing.
        let mut r60 = Recovery::new(4, 3, 60);
        assert_eq!(r60.ltr_interval(), 15);
        r60.set_rtt_us(2_000);
        assert!(!r60.is_wan());
        assert_eq!(r60.ltr_interval(), 15);

        // 32 ms WAN RTT: 32 * 1.6 = 51.2 ms -> clamped to 60 ms target.
        // 60 fps -> ceil(3.6) = 4 -> clamped to 6 frames (100 ms).
        r60.set_rtt_us(32_000);
        assert!(r60.is_wan());
        assert_eq!(r60.ltr_interval(), 6);

        // 120 fps -> ceil(7.2) = 8 frames (~67 ms instead of 250 ms).
        let mut r120 = Recovery::new(4, 3, 120);
        assert_eq!(r120.ltr_interval(), 30);
        r120.set_rtt_us(32_000);
        assert_eq!(r120.ltr_interval(), 8);

        // 240 fps -> ceil(14.4) = 15 frames (62.5 ms instead of 250 ms).
        let mut r240 = Recovery::new(4, 3, 240);
        assert_eq!(r240.ltr_interval(), 60);
        r240.set_rtt_us(32_000);
        assert_eq!(r240.ltr_interval(), 15);

        // Higher RTT scales proportionally up to 180 ms cap.
        r120.set_rtt_us(80_000); // 128 ms -> ceil(15.36) = 16 frames
        assert_eq!(r120.ltr_interval(), 16);
        r120.set_rtt_us(200_000); // clamped to 180 ms -> ceil(21.6) = 22 frames
        assert_eq!(r120.ltr_interval(), 22);

        // Dropping back below 6 ms RTT without explicit WAN flag returns to LAN spacing.
        r120.set_rtt_us(1_500);
        assert!(!r120.is_wan());
        assert_eq!(r120.ltr_interval(), 30);

        // Explicit WAN flag forces WAN cadence even before RTT is measured.
        r120.set_wan_mode(true);
        assert!(r120.is_wan());
        assert_eq!(r120.ltr_interval(), 8);

        // Renewing the encoder preserves WAN mode and RTT cadence.
        r120.renewed(4, 3, 120);
        assert!(r120.is_wan());
        assert_eq!(r120.ltr_interval(), 8);
    }

    #[test]
    fn three_ltr_slots_rotate_and_recover() {
        let mut r = Recovery::new(4, 3, 120);
        r.set_rtt_us(32_000);
        assert_eq!(r.slots, 3);
        assert_eq!(r.ltr_interval(), 8);

        // Track every LTR mark (frame, slot) over 35 frames:
        // Initial fill at frames 0, 1, 2 (slots 0, 1, 2), then every 8 frames:
        // frame 10 -> slot 0, frame 18 -> slot 1, frame 26 -> slot 2, frame 34 -> slot 0.
        let mut marks = Vec::new();
        for _ in 0..35 {
            let idr = r.number() == 0;
            let plan = r.plan(idr, None, &mut |_| Ok(()));
            if let Some(slot) = plan.how.mark {
                marks.push((r.number(), slot));
            }
            r.made(&plan, plan.how.idr, plan.how.mark, 0);
        }
        assert_eq!(marks, vec![(0, 0), (1, 1), (2, 2), (10, 0), (18, 1), (26, 2), (34, 0)]);
        assert_eq!(&r.kept[..3], &[Some(34), Some(18), Some(26)]);

        // At frame 35, a 7-frame-old loss (frames 28..35) invalidates slot 0 (frame 34),
        // leaving slot 1 (18) and slot 2 (26): must pick the newest surviving anchor, slot 2 (bit 2 = 4).
        let plan = r.plan(false, Some((28, 34)), &mut |_| Ok(()));
        assert!(plan.recovery && !plan.how.idr);
        assert_eq!(plan.how.refer, 1 << 2);
        assert_eq!(plan.how.mark, None);
        assert_eq!(plan.vbv_scale, 1.75);
        assert_eq!(r.made(&plan, false, None, 1 << 2), Sent::Recovery);
        assert_eq!(r.tally.unsure, 0);
        assert_eq!(r.tally.long_term, 1);

        // Next frame (36) immediately refills the invalidated slot 0.
        let refill = r.plan(false, None, &mut |_| Ok(()));
        assert_eq!(refill.how.mark, Some(0));
        assert_eq!(refill.vbv_scale, 1.0);
        r.made(&refill, false, refill.how.mark, 0);

        // Deep loss (frames 20..37) invalidates BOTH slot 0 (36) and slot 2 (26),
        // yet slot 1 (18) survives so recovery still avoids an IDR keyframe.
        let deep = r.plan(false, Some((20, 36)), &mut |_| Ok(()));
        assert!(deep.recovery && !deep.how.idr);
        assert_eq!(deep.how.refer, 1 << 1);
        assert_eq!(deep.vbv_scale, 1.75);
    }

    #[test]
    fn vbv_scale_policy_desktop_vs_gaming() {
        // LAN first IDR -> 4.0, normal P -> 1.0, mid-stream IDR -> 1.0, LTR recovery -> 1.75.
        let mut lan = Recovery::new(4, 2, 120);
        let first = lan.plan(true, None, &mut |_| Ok(()));
        assert_eq!(first.vbv_scale, 4.0);
        lan.made(&first, true, first.how.mark, 0);

        let delta = lan.plan(false, None, &mut |_| Ok(()));
        assert_eq!(delta.vbv_scale, 1.0);
        lan.made(&delta, false, delta.how.mark, 0);

        run(&mut lan, 40);
        // Short-term recovery P-frame -> 1.0.
        let st = lan.plan(false, Some((40, 41)), &mut |_| Ok(()));
        assert!(st.recovery && st.how.refer == 0);
        assert_eq!(st.vbv_scale, 1.0);
        lan.made(&st, false, st.how.mark, 0);

        // LTR recovery P-frame -> 1.75.
        run(&mut lan, 20);
        let ltr = lan.plan(false, Some((50, 62)), &mut |_| Ok(()));
        assert!(ltr.recovery && ltr.how.refer != 0);
        assert_eq!(ltr.vbv_scale, 1.75);
        lan.made(&ltr, false, None, ltr.how.refer);

        // Mid-stream IDR on LAN -> 1.0.
        let mid_lan = lan.plan(true, None, &mut |_| Ok(()));
        assert!(mid_lan.how.idr && !mid_lan.how.first);
        assert_eq!(mid_lan.vbv_scale, 1.0);

        // Gaming first IDR -> 2.0, mid-stream IDR -> 1.25, LTR recovery -> 1.75, normal P -> 1.0.
        let mut wan = Recovery::new(4, 3, 120);
        wan.set_wan_mode(true);
        wan.set_rtt_us(32_000);
        let first_wan = wan.plan(true, None, &mut |_| Ok(()));
        assert!(first_wan.how.first);
        assert_eq!(first_wan.vbv_scale, 2.0);
        wan.made(&first_wan, true, first_wan.how.mark, 0);

        let delta_wan = wan.plan(false, None, &mut |_| Ok(()));
        assert_eq!(delta_wan.vbv_scale, 1.0);
        wan.made(&delta_wan, false, delta_wan.how.mark, 0);

        run(&mut wan, 20);
        let ltr_wan = wan.plan(false, Some((12, 21)), &mut |_| Ok(()));
        assert!(ltr_wan.recovery && ltr_wan.how.refer != 0);
        assert_eq!(ltr_wan.vbv_scale, 1.75);
        wan.made(&ltr_wan, false, None, ltr_wan.how.refer);

        let mid_wan = wan.plan(true, None, &mut |_| Ok(()));
        assert!(mid_wan.how.idr && !mid_wan.how.first);
        assert_eq!(mid_wan.vbv_scale, 1.25);
        wan.made(&mid_wan, true, mid_wan.how.mark, 0);
        wan.set_wan_mode(false);
        assert!(wan.is_wan(), "reference cadence still follows the link");
        assert_eq!(wan.plan(true, None, &mut |_| Ok(())).vbv_scale, 1.0);
    }

    #[test]
    fn desktop_keyframes_keep_their_budget_at_high_rtt() {
        let mut r = Recovery::new(4, 2, 240);
        r.set_rtt_us(8_938);
        assert!(r.is_wan());
        let first = r.plan(true, None, &mut |_| Ok(()));
        assert_eq!(first.vbv_scale, 4.0);
        r.made(&first, true, first.how.mark, 0);
        for rtt in [2_896, 6_000, 7_076, 32_000] {
            r.set_rtt_us(rtt);
            let mid = r.plan(true, None, &mut |_| Ok(()));
            assert_eq!(mid.vbv_scale, 1.0);
            r.made(&mid, true, mid.how.mark, 0);
        }
    }

    #[test]
    fn recommended_dpb_by_codec_resolution_and_link() {
        // AV1 always fits 8 DPB slots: (4, 3) on WAN, (4, 2) on LAN.
        assert_eq!(recommended_dpb(true, 1920, 1080, true), (4, 3));
        assert_eq!(recommended_dpb(true, 2560, 1440, true), (4, 3));
        assert_eq!(recommended_dpb(true, 3840, 2160, true), (4, 3));
        assert_eq!(recommended_dpb(true, 1920, 1080, false), (4, 2));
        assert_eq!(recommended_dpb(true, 3840, 2160, false), (4, 2));

        // HEVC <= 1440p (<= 4.2M pixels): (4, 3) on WAN, (4, 2) on LAN.
        assert_eq!(recommended_dpb(false, 1920, 1080, true), (4, 3));
        assert_eq!(recommended_dpb(false, 2560, 1440, true), (4, 3));
        assert_eq!(recommended_dpb(false, 2560, 1600, true), (4, 3));
        assert_eq!(recommended_dpb(false, 1920, 1080, false), (4, 2));
        assert_eq!(recommended_dpb(false, 2560, 1440, false), (4, 2));

        // HEVC ultrawide 3440x1440 (4.95M pixels, between 4.2M and 6.68M): (4, 2).
        assert_eq!(recommended_dpb(false, 3440, 1440, true), (4, 2));
        assert_eq!(recommended_dpb(false, 3440, 1440, false), (4, 2));

        // HEVC 4K (> 6.68M pixels): (3, 2) on both WAN and LAN to respect Level 5.1 DPB cap.
        assert_eq!(recommended_dpb(false, 3840, 2160, true), (3, 2));
        assert_eq!(recommended_dpb(false, 3840, 2160, false), (3, 2));
        assert_eq!(recommended_dpb(false, 3200, 2400, true), (3, 2));
    }
}
