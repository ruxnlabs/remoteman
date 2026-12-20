//! Sound for the Linux host and the Linux viewer: Opus packets on one side, PipeWire nodes on the
//! other.
//!
//! The host's speaker is a sink node that desktop sound is sent to and that hands it on as
//! packets (`SpeakerSink`); its microphone is a source node fed from packets
//! (`MicSource`). A viewer plays packets on its own output (`Player`) and turns its own
//! microphone into packets (`MicCapture`). `DefaultSink` makes the host's sink the one the
//! desktop plays to while a client is connected.
//!
//! Everything is 48 kHz in 10 ms frames: stereo for the speaker, mono for the microphone. Each
//! node runs a PipeWire loop on a thread of its own, and is gone from the graph when it is
//! dropped.
//!
//! On Windows and Android there is no PipeWire: only the Opus half builds ([`Encoder`],
//! [`Decoder`], [`Framer`], [`JitterBuffer`]), which the Windows viewer feeds from WASAPI and
//! the Android viewer plays through AAudio.

#[cfg(not(any(feature = "c-opus", feature = "ropus")))]
compile_error!("remoteman-audio requires an Opus backend: enable the c-opus or ropus feature");

#[cfg(any(feature = "c-opus", feature = "ropus"))]
mod codec;
#[cfg(all(feature = "pipewire", any(feature = "c-opus", feature = "ropus"), not(any(windows, target_os = "android"))))]
mod default;
#[cfg(any(feature = "c-opus", feature = "ropus"))]
mod frame;
#[cfg(any(feature = "c-opus", feature = "ropus"))]
mod jitter;
#[cfg(all(feature = "pipewire", any(feature = "c-opus", feature = "ropus"), not(any(windows, target_os = "android"))))]
mod node;
pub mod red;
#[doc(hidden)]
pub mod testing;

#[cfg(any(feature = "c-opus", feature = "ropus"))]
pub use {
    codec::{Decoder, Encoder},
    frame::Framer,
    jitter::{JITTER_FRAMES, JitterBuffer, JitterStats},
};
#[cfg(all(feature = "pipewire", any(feature = "c-opus", feature = "ropus"), not(any(windows, target_os = "android"))))]
pub use default::{DefaultSink, default_sink};
#[cfg(all(feature = "pipewire", any(feature = "c-opus", feature = "ropus"), not(any(windows, target_os = "android"))))]
pub use node::{MicCapture, MicSource, Node, Player, SpeakerSink};

/// Samples per second, the only rate used.
pub const SAMPLE_RATE: u32 = 48_000;

/// Samples of one channel in a frame: 10 ms. One packet is one frame.
pub const FRAME_SAMPLES: usize = 480;

/// How long a frame lasts, in microseconds.
pub const FRAME_US: u64 = 10_000;

/// One frame of sound as it crosses the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// Counts the packets of one sender, wrapping around. It has no hole where the sender
    /// paused, so a hole always means packets were lost.
    pub seq: u32,
    /// When the first sample of the frame was captured, in microseconds on the clock the
    /// capturing side was given.
    pub capture_us: u64,
    /// One Opus packet.
    pub data: Vec<u8>,
}

/// What is carried: the speaker in stereo, 5.1 or 7.1, the microphone in mono.
///
/// Surround is interleaved in the order Windows (`WAVEFORMATEXTENSIBLE`) and Apple's WAVE layouts
/// use: front left, front right, centre, LFE, back left, back right, then for 7.1 side left and
/// side right. On the wire it is Opus multistream laid out as RFC 7845's channel mapping family
/// 1 ([`Channels::streams`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channels {
    Mono,
    Stereo,
    Surround51,
    Surround71,
}

impl Channels {
    pub fn count(self) -> usize {
        match self {
            Channels::Mono => 1,
            Channels::Stereo => 2,
            Channels::Surround51 => 6,
            Channels::Surround71 => 8,
        }
    }

    /// The layout for a count of channels: 1, 2, 6 or 8.
    pub fn from_count(count: usize) -> Option<Self> {
        match count {
            1 => Some(Channels::Mono),
            2 => Some(Channels::Stereo),
            6 => Some(Channels::Surround51),
            8 => Some(Channels::Surround71),
            _ => None,
        }
    }

    /// The most of the speaker's layouts that fits both a device that plays `wanted` channels
    /// and a sound output that has `available`: 7.1, 5.1 or stereo.
    pub fn speaker(wanted: usize, available: usize) -> Self {
        match wanted.min(available) {
            8.. => Channels::Surround71,
            6 | 7 => Channels::Surround51,
            _ => Channels::Stereo,
        }
    }

    /// For surround, the Opus multistream layout: streams, of which coupled (stereo) ones, and
    /// for each channel in the order above the decoded channel of the streams it is. The
    /// streams are those of RFC 7845's family 1 (for 5.1: front pair, back pair, centre, LFE;
    /// for 7.1: front, side and back pairs, centre, LFE), so a decoder given family 1's own
    /// mapping (Vorbis order) reads the same packets.
    pub fn streams(self) -> Option<(u8, u8, &'static [u8])> {
        match self {
            Channels::Mono | Channels::Stereo => None,
            Channels::Surround51 => Some((4, 2, &[0, 1, 4, 5, 2, 3])),
            Channels::Surround71 => Some((5, 3, &[0, 1, 6, 7, 4, 5, 2, 3])),
        }
    }

    /// The bitrate an [`Encoder`] starts at, in bits per second.
    pub fn default_bitrate(self) -> u32 {
        match self {
            Channels::Mono => 48_000,
            Channels::Stereo => 128_000,
            Channels::Surround51 => 320_000,
            Channels::Surround71 => 448_000,
        }
    }
}
