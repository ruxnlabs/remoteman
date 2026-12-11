//! Capture a Wayland output for a few seconds and count its frames:
//!     cargo run -p remoteman-capture --example wl_capture -- OUTPUT SECONDS [MODIFIER...]
//! (modifiers in hex; LINEAR when none are given; CURSOR=1 reports the cursor apart). Checks `wayland.rs` without the encoder.
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let output = args.first().cloned().unwrap_or_else(|| "HEADLESS-1".into());
    let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(3);
    let mut mods: Vec<u64> = args.iter().skip(2).filter_map(|m| u64::from_str_radix(m.trim_start_matches("0x"), 16).ok()).collect();
    if mods.is_empty() {
        mods.push(0);
    }
    let (tx, rx) = remoteman_capture::quit_channel();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(secs));
        let _ = tx.send(());
    });
    let start = Instant::now();
    let mut frames = 0u32;
    let on_event = Box::new(move |e: remoteman_capture::Event| match e {
        remoteman_capture::Event::Format { width, height, modifier } => println!("format {width}x{height} modifier {modifier:#x}"),
        remoteman_capture::Event::Frame(f) => {
            frames += 1;
            if frames == 1 || frames % 60 == 0 {
                println!("frame {frames} at {:.2}s fd {} stride {}", start.elapsed().as_secs_f32(), f.fd, f.stride);
            }
        }
        remoteman_capture::Event::Cursor(c) => println!(
            "{:.3} cursor on {} at {},{}{}",
            start.elapsed().as_secs_f32(),
            c.on_screen,
            c.x,
            c.y,
            c.shape
                .map(|s| {
                    let px = s.rgba.chunks(4);
                    let (a, rgb, clear) = px.fold((0u64, 0u64, 0u32), |(a, rgb, clear), p| (a + p[3] as u64, rgb + p[0] as u64 + p[1] as u64 + p[2] as u64, clear + (p[3] == 0) as u32));
                    format!(" shape {}x{} hot {},{} alpha-sum {a} rgb-sum {rgb} clear-pixels {clear}", s.width, s.height, s.hot_x, s.hot_y)
                })
                .unwrap_or_default()
        ),
        _ => {}
    });
    let cursor = std::env::var_os("CURSOR").is_some();
    remoteman_capture::wayland::run(&output, cursor, &mods, on_event, rx)?;
    println!("ended after {:.1}s", start.elapsed().as_secs_f32());
    Ok(())
}
