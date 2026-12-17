//! Opus, set up one way for everything remoteman sends: 48 kHz, 10 ms frames, low delay.
//! Mono and stereo are plain Opus; 5.1 and 7.1 are Opus multistream ([`Channels::streams`]).

use anyhow::{Result, anyhow, ensure};
#[cfg(not(feature = "ropus"))]
use opusic_c::{Application, Bitrate, InbandFec, SampleRate, multistream};

use crate::{Channels, FRAME_SAMPLES};

/// The largest packet Opus makes for one frame of one stream.
const MAX_PACKET: usize = 1275;

/// The most a surround packet may take, so that with its header it fits one datagram on any
/// path (QUIC's datagrams are a little under 1200 bytes where a relay is in the way). The
/// encoder makes a frame smaller when it would be larger; at 448 kbit/s the average is 560.
pub const MAX_SURROUND_PACKET: usize = 1000;

/// The share of packets the encoder is told to expect to lose. It makes each frame lean less on
/// the one before, so the decoder recovers faster after a concealed frame.
const EXPECTED_LOSS_PERCENT: u8 = 5;

#[cfg(not(feature = "ropus"))]
fn opus_channels(channels: Channels) -> opusic_c::Channels {
    match channels {
        Channels::Mono => opusic_c::Channels::Mono,
        _ => opusic_c::Channels::Stereo,
    }
}

fn opus_error(what: &str, e: impl std::fmt::Debug) -> anyhow::Error {
    anyhow!("opus {what}: {e:?}")
}

#[cfg(not(feature = "ropus"))]
fn mapping<const CH: usize>(map: &[u8]) -> [u8; CH] {
    let mut m = [0u8; CH];
    m.copy_from_slice(map);
    m
}

/// The multistream layout of a surround `channels` as libopus's configuration.
#[cfg(not(feature = "ropus"))]
macro_rules! with_config {
    ($channels:expr, |$config:ident| $body:expr) => {{
        let (streams, coupled, map) = $channels.streams().expect("surround");
        match $channels.count() {
            6 => {
                let $config = multistream::Config::<6>::try_new(streams, coupled, mapping::<6>(map)).ok_or_else(|| anyhow!("opus surround layout"))?;
                $body
            }
            _ => {
                let $config = multistream::Config::<8>::try_new(streams, coupled, mapping::<8>(map)).ok_or_else(|| anyhow!("opus surround layout"))?;
                $body
            }
        }
    }};
}

#[cfg(not(feature = "ropus"))]
enum EncoderInner {
    Plain(opusic_c::Encoder),
    Multi(multistream::Encoder),
}

#[cfg(feature = "ropus")]
#[allow(clippy::large_enum_variant)] // one per stream of sound, made once
enum EncoderInner {
    Plain(Box<ropus::OpusEncoder>),
    /// With a buffer for the frame as 16-bit samples, which is what this encoder takes.
    Multi(ropus::OpusMSEncoder, Vec<i16>),
}

/// Encodes 10 ms frames of interleaved `f32` samples.
///
/// The application is restricted-lowdelay: Opus then uses only its CELT layer, which looks
/// ahead 2.5 ms instead of 6.5 ms. In-band FEC is switched on as the protocol asks, but it is a
/// feature of the SILK layer, so in this mode the packets carry no redundancy: a lost packet is
/// covered by the decoder's concealment alone ([`Decoder::conceal`]).
pub struct Encoder {
    inner: EncoderInner,
    channels: Channels,
}

impl Encoder {
    /// An encoder at the default bitrate for `channels` ([`Channels::default_bitrate`]).
    pub fn new(channels: Channels) -> Result<Self> {
        #[cfg(not(feature = "ropus"))]
        let inner = if channels.streams().is_some() {
            let mut enc = with_config!(channels, |config| multistream::Encoder::new(config, SampleRate::Hz48000, Application::LowDelay)).map_err(|e| opus_error("surround encoder", e))?;
            enc.set_inband_fec(InbandFec::Mode1).map_err(|e| opus_error("set FEC", e))?;
            enc.set_packet_loss(EXPECTED_LOSS_PERCENT).map_err(|e| opus_error("set expected loss", e))?;
            EncoderInner::Multi(enc)
        } else {
            let mut enc = opusic_c::Encoder::new(opus_channels(channels), SampleRate::Hz48000, Application::LowDelay)
                .map_err(|e| opus_error("encoder", e))?;
            enc.set_inband_fec(InbandFec::Mode1).map_err(|e| opus_error("set FEC", e))?;
            enc.set_packet_loss(EXPECTED_LOSS_PERCENT).map_err(|e| opus_error("set expected loss", e))?;
            EncoderInner::Plain(enc)
        };
        #[cfg(feature = "ropus")]
        let inner = if let Some((streams, coupled, map)) = channels.streams() {
            let mut enc = ropus::OpusMSEncoder::new(crate::SAMPLE_RATE as i32, channels.count() as i32, streams.into(), coupled.into(), map, ropus::OPUS_APPLICATION_RESTRICTED_LOWDELAY)
                .map_err(|e| opus_error("surround encoder", e))?;
            ensure!(enc.set_inband_fec(1) == ropus::OPUS_OK, "opus set FEC");
            ensure!(enc.set_packet_loss_perc(EXPECTED_LOSS_PERCENT.into()) == ropus::OPUS_OK, "opus set expected loss");
            EncoderInner::Multi(enc, vec![0; FRAME_SAMPLES * channels.count()])
        } else {
            let mut enc = ropus::OpusEncoder::new(crate::SAMPLE_RATE as i32, channels.count() as i32, ropus::OPUS_APPLICATION_RESTRICTED_LOWDELAY)
                .map_err(|e| opus_error("encoder", e))?;
            ensure!(enc.set_inband_fec(1) == ropus::OPUS_OK, "opus set FEC");
            ensure!(enc.set_packet_loss_perc(EXPECTED_LOSS_PERCENT.into()) == ropus::OPUS_OK, "opus set expected loss");
            EncoderInner::Plain(Box::new(enc))
        };
        let mut encoder = Self { inner, channels };
        encoder.set_bitrate(channels.default_bitrate())?;
        Ok(encoder)
    }

    pub fn channels(&self) -> Channels {
        self.channels
    }

    #[cfg(all(test, not(feature = "ropus")))]
    fn plain(&mut self) -> &mut opusic_c::Encoder {
        match &mut self.inner {
            EncoderInner::Plain(e) => e,
            EncoderInner::Multi(_) => panic!("a surround encoder"),
        }
    }

    #[cfg(all(test, feature = "ropus"))]
    fn plain(&mut self) -> &mut ropus::OpusEncoder {
        match &mut self.inner {
            EncoderInner::Plain(e) => e,
            EncoderInner::Multi(..) => panic!("a surround encoder"),
        }
    }

    /// The largest packet [`Encoder::encode_to_slice`] can make: the buffer it is given need be
    /// no larger.
    pub fn max_packet(&self) -> usize {
        if self.channels.streams().is_some() { MAX_SURROUND_PACKET } else { MAX_PACKET }
    }

    /// The target in bits per second. The rate is variable: a packet is as large as its 10 ms
    /// of sound needs, and this is the average over busy sound.
    pub fn set_bitrate(&mut self, bits_per_second: u32) -> Result<()> {
        #[cfg(feature = "ropus")]
        {
            let rate = i32::try_from(bits_per_second)?;
            let status = match &mut self.inner {
                EncoderInner::Plain(e) => e.set_bitrate(rate),
                EncoderInner::Multi(e, _) => e.set_bitrate(rate),
            };
            ensure!(status == ropus::OPUS_OK, "opus set bitrate");
            Ok(())
        }
        #[cfg(not(feature = "ropus"))]
        match &mut self.inner {
            EncoderInner::Plain(e) => e.set_bitrate(Bitrate::Value(bits_per_second)),
            EncoderInner::Multi(e) => e.set_bitrate(Bitrate::Value(bits_per_second)),
        }
        .map_err(|e| opus_error("set bitrate", e))
    }

    pub fn bitrate(&mut self) -> Result<u32> {
        #[cfg(feature = "ropus")]
        {
            let rate = match &self.inner {
                EncoderInner::Plain(e) => e.get_bitrate(),
                EncoderInner::Multi(e, _) => e.get_bitrate(),
            };
            Ok(u32::try_from(rate)?)
        }
        #[cfg(not(feature = "ropus"))]
        match match &mut self.inner {
            EncoderInner::Plain(e) => e.get_bitrate(),
            EncoderInner::Multi(e) => e.get_bitrate(),
        }
        .map_err(|e| opus_error("get bitrate", e))?
        {
            Bitrate::Value(v) => Ok(v),
            other => Err(anyhow!("opus bitrate is {other:?}")),
        }
    }

    /// One packet from one frame: `FRAME_SAMPLES` samples for each channel, interleaved.
    pub fn encode(&mut self, frame: &[f32]) -> Result<Vec<u8>> {
        let mut out = [0u8; MAX_PACKET];
        let n = self.encode_to_slice(frame, &mut out)?;
        Ok(out[..n].to_vec())
    }

    /// Encode one frame into a caller-owned packet buffer.
    pub fn encode_to_slice(&mut self, frame: &[f32], out: &mut [u8]) -> Result<usize> {
        ensure!(frame.len() == FRAME_SAMPLES * self.channels.count(), "a frame is {} samples, got {}", FRAME_SAMPLES * self.channels.count(), frame.len());
        // Opus makes the packet fit the room it is given.
        let room = out.len().min(self.max_packet());
        let out = &mut out[..room];
        #[cfg(feature = "ropus")]
        {
            let capacity = i32::try_from(out.len())?;
            let n = match &mut self.inner {
                EncoderInner::Plain(e) => e.encode_float(frame, FRAME_SAMPLES as i32, out, capacity),
                EncoderInner::Multi(e, pcm) => {
                    for (to, from) in pcm.iter_mut().zip(frame) {
                        *to = (from * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                    }
                    e.encode(pcm, FRAME_SAMPLES as i32, out, capacity)
                }
            }
            .map_err(|e| opus_error("encode", e))?;
            Ok(usize::try_from(n)?)
        }
        #[cfg(not(feature = "ropus"))]
        match &mut self.inner {
            EncoderInner::Plain(e) => e.encode_float_to_slice(frame, out),
            EncoderInner::Multi(e) => e.encode_float_to_slice(frame, out),
        }
        .map_err(|e| opus_error("encode", e))
    }
}

#[cfg(not(feature = "ropus"))]
enum DecoderInner {
    Plain(opusic_c::Decoder),
    Multi(multistream::Decoder),
}

#[cfg(feature = "ropus")]
#[allow(clippy::large_enum_variant)] // one per stream of sound, made once
enum DecoderInner {
    Plain(Box<ropus::OpusDecoder>),
    /// With a buffer for the 24-bit samples this decoder gives.
    Multi(ropus::OpusMSDecoder, Vec<i32>),
}

/// Decodes the packets of an [`Encoder`], and fills in for the ones that never came.
pub struct Decoder {
    inner: DecoderInner,
    channels: Channels,
}

// SAFETY: `OpusMSDecoder` / `OpusMSEncoder` hold only owned heap state with no thread affinity,
// and all operations require `&mut self`.
unsafe impl Send for Encoder {}
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new(channels: Channels) -> Result<Self> {
        #[cfg(feature = "ropus")]
        let inner = if let Some((streams, coupled, map)) = channels.streams() {
            let dec = ropus::OpusMSDecoder::new(crate::SAMPLE_RATE as i32, channels.count() as i32, streams.into(), coupled.into(), map).map_err(|e| opus_error("surround decoder", e))?;
            // Room for the longest packet Opus makes (120 ms).
            DecoderInner::Multi(dec, vec![0; 5760 * channels.count()])
        } else {
            DecoderInner::Plain(Box::new(ropus::OpusDecoder::new(crate::SAMPLE_RATE as i32, channels.count() as i32).map_err(|e| opus_error("decoder", e))?))
        };
        #[cfg(not(feature = "ropus"))]
        let inner = if channels.streams().is_some() {
            DecoderInner::Multi(with_config!(channels, |config| multistream::Decoder::new(config, SampleRate::Hz48000)).map_err(|e| opus_error("surround decoder", e))?)
        } else {
            DecoderInner::Plain(opusic_c::Decoder::new(opus_channels(channels), SampleRate::Hz48000).map_err(|e| opus_error("decoder", e))?)
        };
        Ok(Self { inner, channels })
    }

    pub fn channels(&self) -> Channels {
        self.channels
    }

    fn check(&self, out: &[f32]) -> Result<()> {
        ensure!(out.len() == FRAME_SAMPLES * self.channels.count(), "a frame is {} samples, got room for {}", FRAME_SAMPLES * self.channels.count(), out.len());
        Ok(())
    }

    /// Decode one packet into one frame (`FRAME_SAMPLES` samples for each channel, interleaved).
    /// A packet that isn't 10 ms long is refused.
    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<()> {
        self.check(out)?;
        ensure!(!packet.is_empty(), "empty packet");
        let samples = self.packet_samples(packet)?;
        ensure!(samples == FRAME_SAMPLES, "packet holds {samples} samples, not {FRAME_SAMPLES}");
        self.decode_to_slice(packet, out, false).map(|_| ())
    }

    /// How many samples a channel of `packet` holds. In a multistream packet every stream lasts
    /// as long, and the first one's table of contents comes first.
    pub fn packet_samples(&self, packet: &[u8]) -> Result<usize> {
        #[cfg(not(feature = "ropus"))]
        let n = opusic_c::utils::get_nb_samples(packet, SampleRate::Hz48000).map_err(|e| opus_error("packet", e))?;
        #[cfg(feature = "ropus")]
        let n = ropus::opus::decoder::opus_packet_get_nb_samples(packet, crate::SAMPLE_RATE as i32).map_err(|e| opus_error("packet", e))? as usize;
        Ok(n)
    }

    /// Decode into interleaved PCM and return the samples written per channel.
    /// For loss concealment, size the output to the missing frame and pass an empty
    /// packet, or the next packet with `fec` enabled to use its in-band redundancy.
    pub fn decode_to_slice(&mut self, packet: &[u8], out: &mut [f32], fec: bool) -> Result<usize> {
        let count = self.channels.count();
        ensure!(!out.is_empty() && out.len().is_multiple_of(count), "expected whole interleaved samples");
        #[cfg(feature = "ropus")]
        {
            let capacity = i32::try_from(out.len() / count)?;
            let data = (!packet.is_empty()).then_some(packet);
            let n = match &mut self.inner {
                DecoderInner::Plain(d) => d.decode_float(data, out, capacity, fec).map_err(|e| opus_error("decode", e))?,
                DecoderInner::Multi(d, pcm) => {
                    let frames = (out.len() / count).min(pcm.len() / count);
                    let len = i32::try_from(packet.len())?;
                    let n = d.decode24(data, len, &mut pcm[..frames * count], frames as i32, fec).map_err(|e| opus_error("decode", e))?;
                    let made = usize::try_from(n)? * count;
                    for (to, from) in out[..made].iter_mut().zip(&pcm[..made]) {
                        *to = *from as f32 / 8_388_608.0;
                    }
                    n
                }
            };
            Ok(usize::try_from(n)?)
        }
        #[cfg(not(feature = "ropus"))]
        match &mut self.inner {
            DecoderInner::Plain(d) => d.decode_float_to_slice(packet, out, fec),
            DecoderInner::Multi(d) => d.decode_float_to_slice(packet, out, fec),
        }
        .map_err(|e| opus_error("decode", e))
    }

    /// Make up the frame of a packet that is missing, continuing the sound before it and fading
    /// if more are missing. `next` is the packet after the missing one, when it is already
    /// here: if it carries a copy of the missing frame (FEC, from a sender that uses Opus's
    /// voice layer), that copy is decoded instead. Decode `next` itself afterwards as usual.
    pub fn conceal(&mut self, next: Option<&[u8]>, out: &mut [f32]) -> Result<()> {
        self.check(out)?;
        let packet = next.unwrap_or_default();
        self.decode_to_slice(packet, out, !packet.is_empty()).map(|_| ())
    }

    /// Forget the sound so far, as before the first packet.
    pub fn reset(&mut self) -> Result<()> {
        #[cfg(feature = "ropus")]
        {
            match &mut self.inner {
                DecoderInner::Plain(d) => d.reset(),
                DecoderInner::Multi(d, _) => d.reset(),
            }
            Ok(())
        }
        #[cfg(not(feature = "ropus"))]
        match &mut self.inner {
            DecoderInner::Plain(d) => d.reset(),
            DecoderInner::Multi(d) => d.reset(),
        }
        .map_err(|e| opus_error("reset", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{frequency, peak, sine};

    /// Encode `frames` frames of a sine and decode all but those in `drop`, which are concealed.
    fn through(channels: Channels, hz: f32, frames: usize, drop: &[usize]) -> (Vec<f32>, Vec<Vec<u8>>) {
        let n = channels.count();
        let input = sine(hz, 0.5, frames * FRAME_SAMPLES, n);
        let mut encoder = Encoder::new(channels).unwrap();
        let mut decoder = Decoder::new(channels).unwrap();
        let packets: Vec<Vec<u8>> = input.chunks(FRAME_SAMPLES * n).map(|f| encoder.encode(f).unwrap()).collect();
        let mut output = vec![0.0; input.len()];
        for (i, out) in output.chunks_mut(FRAME_SAMPLES * n).enumerate() {
            if drop.contains(&i) {
                decoder.conceal(packets.get(i + 1).map(|p| p.as_slice()), out).unwrap();
            } else {
                decoder.decode(&packets[i], out).unwrap();
            }
        }
        (output, packets)
    }

    fn channel(samples: &[f32], channels: usize, which: usize) -> Vec<f32> {
        samples.iter().skip(which).step_by(channels).copied().collect()
    }

    /// Each channel of a surround frame carries its own tone, from 300 Hz up in steps of 150.
    fn surround_tones(channels: Channels, frames: usize) -> Vec<f32> {
        let n = channels.count();
        let mut out = vec![0.0; frames * FRAME_SAMPLES * n];
        for (i, frame) in out.chunks_mut(n).enumerate() {
            for (c, s) in frame.iter_mut().enumerate() {
                let hz = 300.0 + 150.0 * c as f32;
                *s = 0.4 * (2.0 * std::f32::consts::PI * hz * i as f32 / crate::SAMPLE_RATE as f32).sin();
            }
        }
        out
    }

    #[test]
    fn surround_keeps_every_channel_in_its_place() {
        for channels in [Channels::Surround51, Channels::Surround71] {
            let n = channels.count();
            let frames = 100;
            let input = surround_tones(channels, frames);
            let mut encoder = Encoder::new(channels).unwrap();
            // Multistream shares the rate out between its streams and reports what they took,
            // a little under what was asked (300 of 320 kbit/s, 399 of 448).
            let rate = encoder.bitrate().unwrap();
            assert!(rate <= channels.default_bitrate() && rate >= channels.default_bitrate() * 85 / 100, "{channels:?}: {rate} bit/s");
            let mut decoder = Decoder::new(channels).unwrap();
            let mut out = [0u8; MAX_PACKET];
            let mut output = vec![0.0; input.len()];
            let mut biggest = 0;
            let lost = 60;
            for (i, (frame, decoded)) in input.chunks(FRAME_SAMPLES * n).zip(output.chunks_mut(FRAME_SAMPLES * n)).enumerate() {
                let size = encoder.encode_to_slice(frame, &mut out).unwrap();
                biggest = biggest.max(size);
                if i == lost {
                    decoder.conceal(None, decoded).unwrap();
                } else {
                    assert_eq!(decoder.packet_samples(&out[..size]).unwrap(), FRAME_SAMPLES);
                    decoder.decode(&out[..size], decoded).unwrap();
                }
            }
            assert!(biggest <= MAX_SURROUND_PACKET, "{channels:?}: a packet of {biggest} bytes");
            for c in 0..n {
                let all = channel(&output, n, c);
                let hz = 300.0 + 150.0 * c as f32;
                let before = &all[5 * FRAME_SAMPLES..lost * FRAME_SAMPLES];
                let after = &all[(lost + 3) * FRAME_SAMPLES..];
                for part in [before, after] {
                    let got = frequency(part);
                    assert!((got - hz).abs() < 5.0, "{channels:?} channel {c}: {got} Hz, not {hz}");
                    let level = peak(part);
                    assert!((0.3..0.5).contains(&level), "{channels:?} channel {c}: peak {level}");
                }
                let concealed = &all[lost * FRAME_SAMPLES..(lost + 1) * FRAME_SAMPLES];
                assert!(peak(concealed) < 0.6, "{channels:?} channel {c}: concealed frame peaks at {}", peak(concealed));
            }
            // A decoder starting afresh takes the packets as well.
            decoder.reset().unwrap();
            let size = encoder.encode_to_slice(&input[..FRAME_SAMPLES * n], &mut out).unwrap();
            decoder.decode(&out[..size], &mut output[..FRAME_SAMPLES * n]).unwrap();
        }
    }

    /// The packets are RFC 7845 family 1: a decoder given that family's own mapping, which puts
    /// the channels in Vorbis order, finds each one where Vorbis order says.
    #[cfg(feature = "ropus")]
    #[test]
    fn surround_is_channel_mapping_family_1() {
        // Vorbis order, as positions in our order (front left, front right, centre, LFE, back
        // left, back right, side left, side right).
        let cases: [(Channels, &[u8], &[usize]); 2] = [
            (Channels::Surround51, &[0, 4, 1, 2, 3, 5], &[0, 2, 1, 4, 5, 3]),
            (Channels::Surround71, &[0, 6, 1, 2, 3, 4, 5, 7], &[0, 2, 1, 6, 7, 4, 5, 3]),
        ];
        for (channels, family1, vorbis) in cases {
            let n = channels.count();
            let (streams, coupled, _) = channels.streams().unwrap();
            let input = surround_tones(channels, 50);
            let mut encoder = Encoder::new(channels).unwrap();
            let mut decoder = ropus::OpusMSDecoder::new(48000, n as i32, streams.into(), coupled.into(), family1).unwrap();
            let mut out = [0u8; MAX_PACKET];
            let mut output = vec![0i16; input.len()];
            for (frame, decoded) in input.chunks(FRAME_SAMPLES * n).zip(output.chunks_mut(FRAME_SAMPLES * n)) {
                let size = encoder.encode_to_slice(frame, &mut out).unwrap();
                decoder.decode(Some(&out[..size]), size as i32, decoded, FRAME_SAMPLES as i32, false).unwrap();
            }
            let output: Vec<f32> = output.iter().map(|s| *s as f32 / 32768.0).collect();
            for (position, ours) in vorbis.iter().enumerate() {
                let got = frequency(&channel(&output, n, position)[5 * FRAME_SAMPLES..]);
                let hz = 300.0 + 150.0 * *ours as f32;
                assert!((got - hz).abs() < 5.0, "{channels:?} Vorbis position {position}: {got} Hz, not {hz}");
            }
        }
    }

    #[test]
    fn sine_comes_back_at_its_frequency() {
        for channels in [Channels::Stereo, Channels::Mono] {
            let (output, _) = through(channels, 1000.0, 100, &[]);
            for c in 0..channels.count() {
                // Skip the first frames, where the codec starts from nothing.
                let settled = &channel(&output, channels.count(), c)[5 * FRAME_SAMPLES..];
                let hz = frequency(settled);
                assert!((hz - 1000.0).abs() < 5.0, "{channels:?} channel {c}: {hz} Hz");
                let level = peak(settled);
                assert!((0.4..0.6).contains(&level), "{channels:?} channel {c}: peak {level}");
            }
        }
    }

    #[test]
    fn a_dropped_packet_is_concealed() {
        let lost = 50;
        let (output, _) = through(Channels::Stereo, 1000.0, 100, &[lost]);
        let left = channel(&output, 2, 0);
        let concealed = &left[lost * FRAME_SAMPLES..(lost + 1) * FRAME_SAMPLES];
        // The made-up frame carries on with the tone: it is neither silent nor louder than it.
        let level = peak(concealed);
        assert!((0.1..0.7).contains(&level), "concealed frame peaks at {level}");
        // No click: around the lost frame no step between two samples is much larger than the
        // steepest step of the sine itself (0.5 * 2π * 1000 / 48000 = 0.065).
        let around = &left[(lost - 1) * FRAME_SAMPLES..(lost + 3) * FRAME_SAMPLES];
        let step = around.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(step < 0.2, "a step of {step} between two samples");
        assert!(peak(around) < 0.7, "peak {} around the lost frame", peak(around));
        // And the tone is back afterwards.
        let after = &left[(lost + 3) * FRAME_SAMPLES..];
        assert!((frequency(after) - 1000.0).abs() < 5.0, "{} Hz after the loss", frequency(after));
    }

    #[test]
    fn frames_and_bitrate_are_as_configured() {
        for (channels, bitrate) in [(Channels::Stereo, 128_000), (Channels::Mono, 48_000)] {
            let mut encoder = Encoder::new(channels).unwrap();
            assert_eq!(encoder.bitrate().unwrap(), bitrate);
            #[cfg(not(feature = "ropus"))]
            {
                assert_eq!(encoder.plain().get_application().unwrap(), Application::LowDelay);
                assert_eq!(encoder.plain().get_inband_fec().unwrap(), InbandFec::Mode1);
                assert_eq!(encoder.plain().get_look_ahead().unwrap(), 120);
            }
            #[cfg(feature = "ropus")]
            {
                assert_eq!(encoder.plain().get_application(), ropus::OPUS_APPLICATION_RESTRICTED_LOWDELAY);
                assert_eq!(encoder.plain().get_inband_fec(), 1);
                assert_eq!(encoder.plain().get_lookahead(), 120);
            }

            // Noise fills the bitrate, where a pure tone needs far less.
            let mut seed = 1u32;
            let noise: Vec<f32> = (0..200 * FRAME_SAMPLES * channels.count())
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
                })
                .collect();
            let decoder = Decoder::new(channels).unwrap();
            let mut bytes = 0;
            for frame in noise.chunks(FRAME_SAMPLES * channels.count()) {
                let packet = encoder.encode(frame).unwrap();
                assert_eq!(decoder.packet_samples(&packet).unwrap(), FRAME_SAMPLES);
                // The top five bits of a packet name its mode: 16 and up are CELT only.
                assert!(packet[0] >> 3 >= 16, "packet mode {}", packet[0] >> 3);
                bytes += packet.len();
            }
            let measured = bytes * 8 * 100 / 200;
            assert!((measured as f32 / bitrate as f32 - 1.0).abs() < 0.15, "{channels:?}: {measured} bit/s for {bitrate}");

            encoder.set_bitrate(64_000).unwrap();
            assert_eq!(encoder.bitrate().unwrap(), 64_000);
        }
    }

    #[test]
    fn wrong_sizes_are_refused() {
        let mut encoder = Encoder::new(Channels::Stereo).unwrap();
        assert!(encoder.encode(&[0.0; FRAME_SAMPLES]).is_err());
        let mut decoder = Decoder::new(Channels::Stereo).unwrap();
        let mut out = [0.0; FRAME_SAMPLES * 2];
        assert!(decoder.decode(&[], &mut out).is_err());
        // A 20 ms packet, from an encoder set up some other way.
        #[cfg(not(feature = "ropus"))]
        let mut other = opusic_c::Encoder::new(opusic_c::Channels::Stereo, SampleRate::Hz48000, Application::Audio).unwrap();
        let mut packet = [0u8; MAX_PACKET];
        #[cfg(feature = "ropus")]
        let mut other = ropus::OpusEncoder::new(48_000, 2, ropus::OPUS_APPLICATION_AUDIO).unwrap();
        #[cfg(feature = "ropus")]
        let n = other.encode_float(&[0.1; FRAME_SAMPLES * 4], (2 * FRAME_SAMPLES) as i32, &mut packet, MAX_PACKET as i32).unwrap() as usize;
        #[cfg(not(feature = "ropus"))]
        let n = other.encode_float_to_slice(&[0.1; FRAME_SAMPLES * 4], &mut packet).unwrap();
        assert!(decoder.decode(&packet[..n], &mut out).is_err());
        // The Windows viewer also accepts variable-duration packets.
        let mut pcm = [0.0; FRAME_SAMPLES * 4];
        assert_eq!(decoder.decode_to_slice(&packet[..n], &mut pcm, false).unwrap(), FRAME_SAMPLES * 2);
        assert_eq!(decoder.decode_to_slice(&[], &mut pcm, false).unwrap(), FRAME_SAMPLES * 2);
    }
}
