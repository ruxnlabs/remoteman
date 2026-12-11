//! Run with both codec features to compare the Rust adapter with the C implementation.

use remoteman_audio::testing::{frequency, sine};
use remoteman_audio::{Channels, Decoder, Encoder, FRAME_SAMPLES};

#[test]
fn libopus_and_ropus_decode_each_others_packets() {
    let mut rust_encoder = Encoder::new(Channels::Mono).unwrap();
    let mut rust_decoder = Decoder::new(Channels::Mono).unwrap();
    let mut c_encoder = opusic_c::Encoder::new(
        opusic_c::Channels::Mono,
        opusic_c::SampleRate::Hz48000,
        opusic_c::Application::LowDelay,
    )
    .unwrap();
    let mut c_decoder =
        opusic_c::Decoder::new(opusic_c::Channels::Mono, opusic_c::SampleRate::Hz48000).unwrap();

    let mut packet = [0; 1275];
    let mut c_output = Vec::new();
    let mut rust_output = Vec::new();
    let mut pcm = [0.0; FRAME_SAMPLES];
    for frame in sine(440.0, 0.4, 50 * FRAME_SAMPLES, 1).chunks(FRAME_SAMPLES) {
        let n = rust_encoder.encode_to_slice(frame, &mut packet).unwrap();
        let samples = c_decoder
            .decode_float_to_slice(&packet[..n], &mut pcm, false)
            .unwrap();
        assert_eq!(samples, FRAME_SAMPLES);
        c_output.extend_from_slice(&pcm);

        let n = c_encoder.encode_float_to_slice(frame, &mut packet).unwrap();
        rust_decoder.decode(&packet[..n], &mut pcm).unwrap();
        rust_output.extend_from_slice(&pcm);
    }

    for output in [c_output, rust_output] {
        assert!((frequency(&output[5 * FRAME_SAMPLES..]) - 440.0).abs() < 2.0);
    }
}
