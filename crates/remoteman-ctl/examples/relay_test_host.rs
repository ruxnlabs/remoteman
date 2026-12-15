//! Minimal headless remoteman host for testing WAN relay streaming and input end-to-end.

use std::net::ToSocketAddrs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use remoteman_core::host::{Accept, ClientInfo, Host, HostHandler, HostOptions, Link};
use remoteman_core::{Chroma, Codec, Event, Mode, WanRelay};

fn generate_hevc_frame(color: &str) -> Result<Vec<u8>> {
    let out = Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={color}:s=1280x800:d=0.1"),
            "-pix_fmt",
            "yuv420p10le",
            "-vframes",
            "1",
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=none:repeat-headers=1",
            "-f",
            "hevc",
            "-",
        ])
        .output()
        .context("run ffmpeg to generate test HEVC keyframe")?;
    if !out.status.success() || out.stdout.is_empty() {
        bail!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

struct TestHost {
    frames: Arc<[Vec<u8>; 2]>,
    active_frame: Arc<AtomicUsize>,
    connected: Arc<AtomicBool>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl HostHandler for TestHost {
    fn connected(&mut self, _client: &ClientInfo, link: Link) -> Result<Accept, String> {
        self.active_frame.store(0, Ordering::SeqCst);
        self.connected.store(true, Ordering::SeqCst);
        let frames = self.frames.clone();
        let active = self.active_frame.clone();
        let connected = self.connected.clone();
        let handle = std::thread::spawn(move || {
            while connected.load(Ordering::SeqCst) {
                let idx = active.load(Ordering::SeqCst) % 2;
                if !link.send_frame(&frames[idx], true, link.now_us()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(16));
            }
        });
        *self.worker.lock().unwrap() = Some(handle);
        Ok(Accept {
            mode: Mode {
                codec: Codec::Hevc,
                chroma: Chroma::C420,
                depth: 10,
            },
            width: 1280,
            height: 800,
            refresh: 60,
            colour: "bt709".into(),
            sdr_white: 0,
            peak: 0,
        })
    }

    fn keyframe(&mut self) {}

    fn input(&mut self, _event: Event) {
        self.active_frame.store(1, Ordering::SeqCst);
    }

    fn left(&mut self) {
        self.connected.store(false, Ordering::SeqCst);
        if let Some(h) = self.worker.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

fn main() -> Result<()> {
    let mut listen = "127.0.0.1:0".to_owned();
    let mut state = std::env::temp_dir().join("remoteman-relay-test-host");
    let mut relay: Option<String> = None;
    let mut relay_token: Option<String> = None;
    let mut relay_tls: Option<String> = None;
    let mut relay_tls_fp: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut val = || args.next().with_context(|| format!("{arg} requires value"));
        match arg.as_str() {
            "--listen" => listen = val()?,
            "--state" => state = PathBuf::from(val()?),
            "--relay" => relay = Some(val()?),
            "--relay-token" => relay_token = Some(val()?),
            "--relay-tls" => relay_tls = Some(val()?),
            "--relay-tls-fp" => relay_tls_fp = Some(val()?),
            other => bail!("unknown argument {other}"),
        }
    }

    let resolve = |raw: &str| -> Result<std::net::SocketAddr> {
        let addrs: Vec<_> = raw.to_socket_addrs()?.collect();
        addrs
            .iter()
            .find(|a| a.is_ipv4())
            .copied()
            .or_else(|| addrs.into_iter().next())
            .context("relay resolved to no address")
    };

    let wan_relay = match (relay, relay_tls) {
        (Some(raw), tls_opt) => {
            if let Some(host_port) = raw.strip_prefix("tls://") {
                let tls_addr = resolve(host_port)?;
                Some(WanRelay {
                    addr: tls_addr,
                    token: relay_token,
                    tls_addr: Some(tls_addr),
                    tls_server_name: host_port.split(':').next().map(str::to_owned),
                    tls_cert_fp: relay_tls_fp,
                    tls_only: true,
                })
            } else {
                let addr = resolve(&raw)?;
                let (tls_addr, tls_server_name) = match tls_opt {
                    Some(t) => {
                        let clean = t.strip_prefix("tls://").unwrap_or(&t);
                        (
                            Some(resolve(clean)?),
                            clean.split(':').next().map(str::to_owned),
                        )
                    }
                    None => (None, None),
                };
                Some(WanRelay {
                    addr,
                    token: relay_token,
                    tls_addr,
                    tls_server_name,
                    tls_cert_fp: relay_tls_fp,
                    tls_only: false,
                })
            }
        }
        (None, Some(t)) => {
            let clean = t.strip_prefix("tls://").unwrap_or(&t);
            let tls_addr = resolve(clean)?;
            Some(WanRelay {
                addr: tls_addr,
                token: relay_token,
                tls_addr: Some(tls_addr),
                tls_server_name: clean.split(':').next().map(str::to_owned),
                tls_cert_fp: relay_tls_fp,
                tls_only: true,
            })
        }
        (None, None) => None,
    };

    let frames = Arc::new([
        generate_hevc_frame("0x1e3a8a")?,
        generate_hevc_frame("0xd97706")?,
    ]);
    let handler = TestHost {
        frames,
        active_frame: Arc::new(AtomicUsize::new(0)),
        connected: Arc::new(AtomicBool::new(false)),
        worker: Mutex::default(),
    };
    let host = Host::start(
        HostOptions {
            listen: listen.parse()?,
            state,
            name: "relay-test-host".into(),
            os: "macos".into(),
            features: vec!["video".into(), "input".into()],
            pair: true,
            input_mode: Default::default(),
            test_drop_one_in: None,
            wan_relay: wan_relay.clone(),
        },
        handler,
    )?;

    println!(
        "{{\"listen\":\"{}\",\"fingerprint\":\"{}\",\"relay\":\"{}\"}}",
        host.address,
        host.fingerprint,
        wan_relay.map_or_else(String::new, |r| r.addr.to_string())
    );
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
