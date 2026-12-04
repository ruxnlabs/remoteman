//! Headless QUIC + software-decode stdio JSON-lines controller for remoteman hosts.

mod decode;
mod input;
mod keys;
mod protocol;
mod session;

use std::io::{BufRead, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::protocol::{Request, RequestOp, Response};
use crate::session::{ConnectArgs, Session};

fn default_state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("REMOTEMAN_STATE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        home.join("Library/Application Support/remoteman")
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        base.join("remoteman")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(xdg).join("remoteman")
        } else {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            home.join(".local/state/remoteman")
        }
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut state = default_state_dir();
    let mut pair_addr: Option<String> = None;
    let mut totp: Option<String> = None;
    let mut fingerprint: Option<String> = None;
    let mut relay: Option<String> = None;
    let mut relay_token: Option<String> = None;
    let mut relay_tls: Option<String> = None;
    let mut relay_tls_fp: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state" => {
                let val = args.next().context("--state requires DIR")?;
                state = PathBuf::from(val);
            }
            "--pair" => {
                pair_addr = Some(args.next().context("--pair requires HOST:PORT")?);
            }
            "--totp" => {
                totp = Some(args.next().context("--totp requires CODE")?);
            }
            "--fingerprint" => {
                fingerprint = Some(args.next().context("--fingerprint requires HEX")?);
            }
            "--relay" => {
                relay = Some(args.next().context("--relay requires HOST:PORT")?);
            }
            "--relay-token" => {
                relay_token = Some(args.next().context("--relay-token requires TOKEN")?);
            }
            "--relay-tls" => {
                relay_tls = Some(args.next().context("--relay-tls requires HOST:PORT")?);
            }
            "--relay-tls-fp" => {
                relay_tls_fp = Some(args.next().context("--relay-tls-fp requires HEX")?);
            }
            "--help" | "-h" => {
                eprintln!(
                    "usage: remoteman-ctl [--state DIR] [--relay HOST:PORT] [--relay-tls HOST:PORT [--relay-tls-fp HEX]] [--relay-token TOKEN] [--pair HOST:PORT [--fingerprint HEX] [--totp CODE]]"
                );
                return Ok(());
            }
            other => bail!("unknown option '{other}'"),
        }
    }

    let mut session = Session::with_relay(state, relay, relay_token, relay_tls, relay_tls_fp);
    if let Some(addr) = pair_addr {
        let info = session.connect(ConnectArgs {
            addr: addr.clone(),
            fingerprint,
            pair: true,
            width: 1280,
            height: 800,
            scale: 1.0,
            refresh: 60,
            placement: None,
            decoders: None,
            totp,
            relay: None,
            relay_token: None,
            relay_tls: None,
            relay_tls_fp: None,
        })?;
        session.disconnect();
        println!(
            "{}",
            serde_json::to_string(
                &json!({ "ok": true, "paired": true, "addr": addr, "host": info })
            )?
        );
        return Ok(());
    }

    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.context("read stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(req) => handle_request(&mut session, req),
            Err(e) => Response::err(0, "bad_json", e.to_string()),
        };
        serde_json::to_writer(&mut stdout, &resp)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
    }
    session.disconnect();
    Ok(())
}

fn handle_request(session: &mut Session, req: Request) -> Response {
    let id = req.id;
    let result = match req.op {
        RequestOp::Connect {
            addr,
            fingerprint,
            pair,
            width,
            height,
            scale,
            refresh,
            placement,
            decoders,
            totp,
            relay,
            relay_token,
            relay_tls,
            relay_tls_fp,
        } => session.connect(ConnectArgs {
            addr,
            fingerprint,
            pair,
            width,
            height,
            scale,
            refresh,
            placement,
            decoders,
            totp,
            relay,
            relay_token,
            relay_tls,
            relay_tls_fp,
        }),
        RequestOp::Screenshot {
            format,
            quality,
            max_width,
            out_path,
            wait_new_frame,
        } => session.screenshot(format, quality, max_width, out_path, wait_new_frame),
        RequestOp::Input {
            coord_space,
            actions,
        } => session.input(coord_space, actions),
        RequestOp::Resize {
            width,
            height,
            scale,
            refresh,
            placement,
        } => session.resize(width, height, scale, refresh, placement),
        RequestOp::Clipboard { action, text } => session.clipboard(&action, &text),
        RequestOp::Status {} => Ok(session.status()),
        RequestOp::Disconnect {} => Ok(session.disconnect()),
    };
    match result {
        Ok(data) => Response::ok(id, data),
        Err(e) => Response::err(id, classify_error(&e), format!("{e:#}")),
    }
}

fn classify_error(err: &anyhow::Error) -> &'static str {
    let msg = format!("{err:#}").to_ascii_lowercase();
    if msg.contains("not connected") || msg.contains("closed") {
        "not_connected"
    } else if msg.contains("pair") {
        "pairing_required"
    } else if msg.contains("timed out") {
        "timeout"
    } else if msg.contains("unknown")
        || msg.contains("out of range")
        || msg.contains("exceeds")
        || msg.contains("must be")
    {
        "invalid_argument"
    } else {
        "internal"
    }
}
