//! Persistent QUIC session wrapper around `remoteman_core::Client`.

use std::collections::VecDeque;
use std::net::ToSocketAddrs;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine;
use remoteman_core::media::{BLOB_CLIPBOARD, ClipboardHeader};
use remoteman_core::{
    Client, Codec, Display, Frame, Given, Handler, Message, Options, StreamInfo, WanRelay,
};
use serde_json::{Value, json};

use crate::decode::{DecodedSnapshot, LatestFrameSlot, VideoDecoder, encode_frame};
use crate::input::dispatch_action;
use crate::protocol::{
    CoordSpace, ImageFormat, InputAction, MAX_ACTIONS, MAX_TEXT_BYTES, parse_decoders,
    parse_placement, validate_display,
};

const CONNECT_FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(5);
const NEW_FRAME_TIMEOUT: Duration = Duration::from_secs(2);
const RESIZE_STREAM_TIMEOUT: Duration = Duration::from_secs(5);

struct SharedState {
    connected: bool,
    closed_reason: Option<String>,
    stream: Option<StreamInfo>,
    stream_seq: u64,
    decoder: Option<VideoDecoder>,
    latest: LatestFrameSlot,
    arrivals: VecDeque<Instant>,
    error: Option<String>,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            connected: true,
            closed_reason: None,
            stream: None,
            stream_seq: 0,
            decoder: None,
            latest: LatestFrameSlot::default(),
            arrivals: VecDeque::with_capacity(64),
            error: None,
        }
    }
}

struct CtlHandler {
    sync: Arc<(Mutex<SharedState>, Condvar)>,
}

impl Handler for CtlHandler {
    fn stream(&mut self, info: &StreamInfo) {
        let dec = VideoDecoder::new(info.mode.codec);
        let (lock, cv) = &*self.sync;
        let mut s = lock.lock().unwrap();
        s.stream = Some(info.clone());
        s.stream_seq += 1;
        match dec {
            Ok(d) => {
                s.decoder = Some(d);
                s.error = None;
            }
            Err(e) => {
                s.decoder = None;
                s.error = Some(format!("{e:#}"));
            }
        }
        cv.notify_all();
    }

    fn frame(&mut self, frame: &Frame, _age_us: Option<i64>) {
        let (lock, cv) = &*self.sync;
        let mut s = lock.lock().unwrap();
        let Some(decoder) = s.decoder.as_mut() else {
            return;
        };
        match decoder.decode(&frame.data) {
            Ok(Some(owned)) => {
                s.latest.store(DecodedSnapshot {
                    frame: owned,
                    frame_number: frame.number,
                    capture_us: frame.capture_us,
                });
                let now = Instant::now();
                if s.arrivals.len() >= 60 {
                    s.arrivals.pop_front();
                }
                s.arrivals.push_back(now);
                cv.notify_all();
            }
            Ok(None) => {}
            Err(e) => {
                s.error = Some(format!("{e:#}"));
            }
        }
    }

    fn pairing(&mut self, code: &str, seconds: u32) {
        eprintln!("remoteman-ctl: pairing code {code} ({seconds}s to confirm on host)");
    }

    fn closed(&mut self, reason: &str) {
        let (lock, cv) = &*self.sync;
        let mut s = lock.lock().unwrap();
        s.connected = false;
        s.closed_reason = Some(reason.to_owned());
        cv.notify_all();
    }
}

pub struct ConnectArgs {
    pub addr: String,
    pub fingerprint: Option<String>,
    pub pair: bool,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub refresh: u32,
    pub placement: Option<String>,
    pub decoders: Option<String>,
    pub totp: Option<String>,
    pub relay: Option<String>,
    pub relay_token: Option<String>,
    pub relay_tls: Option<String>,
    pub relay_tls_fp: Option<String>,
}

pub struct Session {
    state_dir: PathBuf,
    default_relay: Option<String>,
    default_relay_token: Option<String>,
    default_relay_tls: Option<String>,
    default_relay_tls_fp: Option<String>,
    active: Option<ActiveConnection>,
}

struct ActiveConnection {
    client: Client,
    sync: Arc<(Mutex<SharedState>, Condvar)>,
    display: Display,
    clipboard_enabled: bool,
    clipboard_seq: u32,
}

impl Session {
    #[allow(dead_code)]
    pub fn new(state_dir: PathBuf) -> Self {
        Self::with_relay(state_dir, None, None, None, None)
    }

    pub fn with_relay(
        state_dir: PathBuf,
        default_relay: Option<String>,
        default_relay_token: Option<String>,
        default_relay_tls: Option<String>,
        default_relay_tls_fp: Option<String>,
    ) -> Self {
        Self {
            state_dir,
            default_relay,
            default_relay_token,
            default_relay_tls,
            default_relay_tls_fp,
            active: None,
        }
    }

    pub fn connect(&mut self, args: ConnectArgs) -> Result<Value> {
        self.disconnect();
        validate_display(args.width, args.height, args.scale, args.refresh)?;
        let placement = parse_placement(args.placement.as_deref())?;
        let decoders = parse_decoders(args.decoders.as_deref())?;
        let display = Display {
            width: args.width,
            height: args.height,
            scale: args.scale,
            refresh: args.refresh,
            placement,
            hdr: false,
            headroom: 0.0,
        };
        let relay_spec = args.relay.or_else(|| self.default_relay.clone());
        let relay_token = args
            .relay_token
            .or_else(|| self.default_relay_token.clone());
        let relay_tls = args.relay_tls.or_else(|| self.default_relay_tls.clone());
        let relay_tls_fp = args
            .relay_tls_fp
            .or_else(|| self.default_relay_tls_fp.clone());
        let wan_relay = resolve_relay_spec(relay_spec, relay_token, relay_tls, relay_tls_fp)?;
        let sync = Arc::new((Mutex::new(SharedState::default()), Condvar::new()));
        let options = Options {
            host: args.addr,
            state: self.state_dir.clone(),
            name: "remoteman-ctl".into(),
            pair: args.pair,
            display,
            decoders,
            input_mode: Default::default(),
            test_drop_one_in: None,
            test_delay_lost_ms: None,
            cursor: false,
            unlock: None,
            attach_only: false,
            wan_relay,
        };
        let given = Given {
            identity: None,
            expect: args.fingerprint,
        };
        let client = Client::connect_given(options, given, CtlHandler { sync: sync.clone() })?;
        if client.host_second_factor {
            let Some(code) = args.totp else {
                client.close();
                bail!("host requires a second-factor TOTP code");
            };
            client.second_factor(&code, true);
        }

        // Wait briefly for initial stream metadata so width/height/codec are known immediately.
        let (lock, cv) = &*sync;
        let deadline = Instant::now() + CONNECT_FIRST_FRAME_TIMEOUT;
        let mut guard = lock.lock().unwrap();
        while guard.stream.is_none() && guard.connected {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (g, _) = cv.wait_timeout(guard, rem).unwrap();
            guard = g;
        }
        let stream_info = guard.stream.clone();
        drop(guard);

        let info = json!({
            "fingerprint": client.host_fingerprint,
            "host_name": client.host_name,
            "host_os": client.host_os,
            "width": stream_info.as_ref().map_or(args.width, |s| s.width),
            "height": stream_info.as_ref().map_or(args.height, |s| s.height),
            "codec": stream_info.as_ref().map(|s| match s.mode.codec {
                Codec::Av1 => "av1",
                Codec::Hevc => "hevc",
            }),
            "features": client.host_features,
        });
        self.active = Some(ActiveConnection {
            client,
            sync,
            display,
            clipboard_enabled: false,
            clipboard_seq: 0,
        });
        Ok(info)
    }

    pub fn screenshot(
        &mut self,
        format: ImageFormat,
        quality: Option<u8>,
        max_width: Option<u32>,
        out_path: Option<String>,
        wait_new_frame: bool,
    ) -> Result<Value> {
        let conn = self.active.as_mut().context("not connected")?;
        let (lock, cv) = &*conn.sync;
        let mut guard = lock.lock().unwrap();
        let prev_num = guard.latest.latest().map(|f| f.frame_number);
        let timeout = if prev_num.is_none() {
            CONNECT_FIRST_FRAME_TIMEOUT
        } else {
            NEW_FRAME_TIMEOUT
        };
        let deadline = Instant::now() + timeout;
        loop {
            if !guard.connected {
                let reason = guard.closed_reason.as_deref().unwrap_or("closed");
                bail!("connection closed ({reason})");
            }
            if let Some(snap) = guard.latest.latest()
                && (!wait_new_frame || prev_num.is_none_or(|p| snap.frame_number != p))
            {
                break;
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                if guard.latest.latest().is_some() {
                    break;
                }
                if let Some(err) = &guard.error {
                    bail!("no decoded frame available: {err}");
                }
                bail!("timed out waiting for video frame");
            }
            let (g, _) = cv.wait_timeout(guard, rem).unwrap();
            guard = g;
        }
        let snap = guard.latest.latest().context("no decoded frame")?;
        let frame_number = snap.frame_number;
        let capture_us = snap.capture_us;
        let encoded = encode_frame(&snap.frame, format, quality, max_width)?;
        drop(guard);

        let byte_len = encoded.bytes.len();
        if let Some(path) = out_path {
            std::fs::write(&path, &encoded.bytes).with_context(|| format!("write {path}"))?;
            Ok(json!({
                "out_path": path,
                "width": encoded.width,
                "height": encoded.height,
                "frame_number": frame_number,
                "capture_us": capture_us,
                "bytes": byte_len,
            }))
        } else {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&encoded.bytes);
            Ok(json!({
                "data_base64": b64,
                "width": encoded.width,
                "height": encoded.height,
                "frame_number": frame_number,
                "capture_us": capture_us,
                "bytes": byte_len,
            }))
        }
    }

    pub fn input(&mut self, coord_space: CoordSpace, actions: Vec<InputAction>) -> Result<Value> {
        let conn = self.active.as_mut().context("not connected")?;
        if actions.is_empty() || actions.len() > MAX_ACTIONS {
            bail!(
                "actions count {} must be in 1..={MAX_ACTIONS}",
                actions.len()
            );
        }
        let (disp_w, disp_h) = {
            let s = conn.sync.0.lock().unwrap();
            if !s.connected {
                bail!("connection closed");
            }
            s.stream
                .as_ref()
                .map_or((conn.display.width, conn.display.height), |st| {
                    (st.width, st.height)
                })
        };
        let mut dispatched = 0usize;
        for action in actions {
            dispatch_action(&conn.client, coord_space, disp_w, disp_h, action)?;
            dispatched += 1;
        }
        Ok(json!({ "dispatched": dispatched }))
    }

    pub fn resize(
        &mut self,
        width: u32,
        height: u32,
        scale: Option<f32>,
        refresh: Option<u32>,
        placement: Option<String>,
    ) -> Result<Value> {
        let conn = self.active.as_mut().context("not connected")?;
        let new_scale = scale.unwrap_or(conn.display.scale);
        let new_refresh = refresh.unwrap_or(conn.display.refresh);
        let new_placement = match placement.as_deref() {
            Some(p) => parse_placement(Some(p))?,
            None => conn.display.placement,
        };
        validate_display(width, height, new_scale, new_refresh)?;
        let display = Display {
            width,
            height,
            scale: new_scale,
            refresh: new_refresh,
            placement: new_placement,
            hdr: false,
            headroom: 0.0,
        };
        let prev_seq = conn.sync.0.lock().unwrap().stream_seq;
        conn.client.send_message(Message::Configure {
            display: Some(display),
            bitrate: None,
            decoders: None,
            adapt: None,
            gaming: None,
        });
        conn.display = display;

        let (lock, cv) = &*conn.sync;
        let deadline = Instant::now() + RESIZE_STREAM_TIMEOUT;
        let mut guard = lock.lock().unwrap();
        while !resize_stream_ready(
            guard.stream_seq,
            prev_seq,
            guard.stream.as_ref(),
            width,
            height,
        ) && guard.connected
        {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (g, _) = cv.wait_timeout(guard, rem).unwrap();
            guard = g;
        }
        let actual = guard
            .stream
            .as_ref()
            .map_or((width, height), |s| (s.width, s.height));
        Ok(json!({ "width": actual.0, "height": actual.1 }))
    }

    pub fn clipboard(&mut self, op: &str, text: &str) -> Result<Value> {
        let conn = self.active.as_mut().context("not connected")?;
        if op != "set" {
            bail!("unsupported clipboard op '{op}'");
        }
        if text.len() > MAX_TEXT_BYTES {
            bail!("clipboard text exceeds {MAX_TEXT_BYTES} bytes");
        }
        if !conn.clipboard_enabled {
            conn.client.send_message(Message::Clipboard { on: true });
            conn.clipboard_enabled = true;
        }
        conn.clipboard_seq = conn.clipboard_seq.wrapping_add(1);
        let header = ClipboardHeader {
            seq: conn.clipboard_seq,
            mime: "text/plain;charset=utf-8".into(),
            size: text.len() as u64,
        };
        let blob = conn
            .client
            .open_blob(BLOB_CLIPBOARD, serde_json::to_string(&header)?);
        blob.write(text.as_bytes());
        blob.finish();
        Ok(json!({ "bytes": text.len() }))
    }

    pub fn status(&self) -> Value {
        let Some(conn) = &self.active else {
            return json!({ "connected": false });
        };
        let s = conn.sync.0.lock().unwrap();
        let (w, h) = s.stream.as_ref().map_or((0, 0), |st| (st.width, st.height));
        let fps = if s.arrivals.len() >= 2 {
            let span = (s
                .arrivals
                .back()
                .unwrap()
                .duration_since(*s.arrivals.front().unwrap()))
            .as_secs_f64();
            if span > 0.0 {
                (s.arrivals.len() - 1) as f64 / span
            } else {
                0.0
            }
        } else {
            0.0
        };
        json!({
            "connected": s.connected,
            "width": w,
            "height": h,
            "fps": (fps * 10.0).round() / 10.0,
            "last_frame_number": s.latest.latest().map(|f| f.frame_number),
        })
    }

    pub fn disconnect(&mut self) -> Value {
        if let Some(conn) = self.active.take() {
            conn.client.close();
        }
        json!({ "connected": false })
    }
}

fn resolve_addr(raw: &str, label: &str) -> Result<std::net::SocketAddr> {
    let addrs: Vec<_> = raw
        .to_socket_addrs()
        .with_context(|| format!("resolve {label} '{raw}'"))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .copied()
        .or_else(|| addrs.into_iter().next())
        .with_context(|| format!("{label} '{raw}' resolved to no addresses"))
}

fn resolve_relay_spec(
    relay_spec: Option<String>,
    token: Option<String>,
    relay_tls: Option<String>,
    relay_tls_fp: Option<String>,
) -> Result<Option<WanRelay>> {
    if let Some(raw) = relay_spec.as_deref()
        && let Some(host_port) = raw.strip_prefix("tls://")
    {
        let tls_addr = resolve_addr(host_port, "relay")?;
        return Ok(Some(WanRelay {
            addr: tls_addr,
            token,
            tls_addr: Some(tls_addr),
            tls_server_name: host_port.split(':').next().map(str::to_owned),
            tls_cert_fp: relay_tls_fp,
            tls_only: true,
        }));
    }
    let Some(udp_raw) = relay_spec else {
        if let Some(tls_raw) = relay_tls {
            let tls_addr = resolve_addr(&tls_raw, "relay_tls")?;
            return Ok(Some(WanRelay {
                addr: tls_addr,
                token,
                tls_addr: Some(tls_addr),
                tls_server_name: tls_raw.split(':').next().map(str::to_owned),
                tls_cert_fp: relay_tls_fp,
                tls_only: true,
            }));
        }
        return Ok(None);
    };
    let addr = resolve_addr(&udp_raw, "relay")?;
    let (tls_addr, tls_server_name) = match relay_tls {
        Some(tls_raw) => {
            let clean = tls_raw.strip_prefix("tls://").unwrap_or(&tls_raw);
            let a = resolve_addr(clean, "relay_tls")?;
            let name = clean.split(':').next().map(str::to_owned);
            (Some(a), name)
        }
        None => (None, None),
    };
    Ok(Some(WanRelay {
        addr,
        token,
        tls_addr,
        tls_server_name,
        tls_cert_fp: relay_tls_fp,
        tls_only: false,
    }))
}

fn resize_stream_ready(
    stream_seq: u64,
    prev_seq: u64,
    stream: Option<&StreamInfo>,
    req_w: u32,
    req_h: u32,
) -> bool {
    stream_seq > prev_seq && stream.is_some_and(|s| s.width == req_w && s.height == req_h)
}

#[cfg(test)]
mod tests {
    use super::resize_stream_ready;
    use remoteman_core::{Chroma, Codec, Mode, StreamInfo};

    fn info(w: u32, h: u32) -> StreamInfo {
        StreamInfo {
            epoch: 1,
            mode: Mode {
                codec: Codec::Av1,
                chroma: Chroma::C420,
                depth: 10,
            },
            width: w,
            height: h,
            refresh: 60,
            colour: "bt709".into(),
            sdr_white: 203,
            peak: 1000,
        }
    }

    #[test]
    fn resize_waits_for_requested_dimensions() {
        let old = info(1280, 800);
        assert!(!resize_stream_ready(0, 0, Some(&old), 1024, 640));
        assert!(!resize_stream_ready(1, 0, Some(&old), 1024, 640));
        let next = info(1024, 640);
        assert!(resize_stream_ready(2, 0, Some(&next), 1024, 640));
    }
}
