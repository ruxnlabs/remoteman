//! Versioned stdio JSON-lines protocol (v1) for `remoteman-ctl`.

use anyhow::{Result, bail};
use remoteman_core::{Button, Chroma, Codec, Mode, Placement};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_ACTIONS: usize = 64;
pub const MAX_TEXT_BYTES: usize = 65_535;
pub const MAX_WAIT_MS: u64 = 10_000;
pub const MAX_DIM: u32 = 8192;
pub const MIN_DIM: u32 = 64;

#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub op: RequestOp,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RequestOp {
    Connect {
        addr: String,
        #[serde(default)]
        fingerprint: Option<String>,
        #[serde(default)]
        pair: bool,
        #[serde(default = "default_width")]
        width: u32,
        #[serde(default = "default_height")]
        height: u32,
        #[serde(default = "default_scale")]
        scale: f32,
        #[serde(default = "default_refresh")]
        refresh: u32,
        #[serde(default)]
        placement: Option<String>,
        #[serde(default)]
        decoders: Option<String>,
        #[serde(default)]
        totp: Option<String>,
        #[serde(default)]
        relay: Option<String>,
        #[serde(default)]
        relay_token: Option<String>,
        #[serde(default)]
        relay_tls: Option<String>,
        #[serde(default)]
        relay_tls_fp: Option<String>,
    },
    Screenshot {
        #[serde(default)]
        format: ImageFormat,
        #[serde(default)]
        quality: Option<u8>,
        #[serde(default)]
        max_width: Option<u32>,
        #[serde(default)]
        out_path: Option<String>,
        #[serde(default)]
        wait_new_frame: bool,
    },
    Input {
        #[serde(default)]
        coord_space: CoordSpace,
        actions: Vec<InputAction>,
    },
    Resize {
        width: u32,
        height: u32,
        #[serde(default)]
        scale: Option<f32>,
        #[serde(default)]
        refresh: Option<u32>,
        #[serde(default)]
        placement: Option<String>,
    },
    Clipboard {
        #[serde(default = "default_clipboard_action")]
        action: String,
        text: String,
    },
    Status {},
    Disconnect {},
}

fn default_width() -> u32 {
    1280
}
fn default_height() -> u32 {
    800
}
fn default_scale() -> f32 {
    1.0
}
fn default_refresh() -> u32 {
    60
}
fn default_clipboard_action() -> String {
    "set".to_owned()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    #[default]
    Jpeg,
    Png,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CoordSpace {
    #[default]
    Pixels,
    Normalized,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl From<MouseButton> for Button {
    fn from(b: MouseButton) -> Self {
        match b {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
            MouseButton::Back => Button::Back,
            MouseButton::Forward => Button::Forward,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputAction {
    Move {
        x: f32,
        y: f32,
    },
    Click {
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
        #[serde(default)]
        button: MouseButton,
    },
    DoubleClick {
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
        #[serde(default)]
        button: MouseButton,
    },
    MouseDown {
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
        #[serde(default)]
        button: MouseButton,
    },
    MouseUp {
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
        #[serde(default)]
        button: MouseButton,
    },
    Drag {
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        steps: Option<u32>,
    },
    Scroll {
        #[serde(default)]
        dx: f32,
        #[serde(default)]
        dy: f32,
    },
    Key {
        key: String,
    },
    Hotkey {
        keys: Vec<String>,
    },
    Text {
        text: String,
    },
    WaitMs {
        ms: u64,
    },
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Response {
    Ok {
        id: u64,
        ok: bool,
        #[serde(flatten)]
        data: Value,
    },
    Err {
        id: u64,
        ok: bool,
        code: &'static str,
        message: String,
    },
}

impl Response {
    pub fn ok(id: u64, data: Value) -> Self {
        Self::Ok { id, ok: true, data }
    }

    pub fn err(id: u64, code: &'static str, message: impl Into<String>) -> Self {
        Self::Err {
            id,
            ok: false,
            code,
            message: message.into(),
        }
    }
}

pub fn parse_placement(raw: Option<&str>) -> Result<Placement> {
    match raw.unwrap_or("extend") {
        "extend" => Ok(Placement::Extend),
        "main" => Ok(Placement::Main),
        "only" => Ok(Placement::Only),
        "mirror" => Ok(Placement::Mirror),
        other => bail!("unknown placement '{other}'"),
    }
}

pub fn parse_decoders(raw: Option<&str>) -> Result<Vec<Mode>> {
    let spec = raw.unwrap_or("av1,hevc444,hevc");
    spec.split(',')
        .map(|d| {
            Ok(match d.trim() {
                "av1" => Mode {
                    codec: Codec::Av1,
                    chroma: Chroma::C420,
                    depth: 10,
                },
                "hevc444" => Mode {
                    codec: Codec::Hevc,
                    chroma: Chroma::C444,
                    depth: 10,
                },
                "hevc" => Mode {
                    codec: Codec::Hevc,
                    chroma: Chroma::C420,
                    depth: 10,
                },
                other => bail!("unknown decoder '{other}'"),
            })
        })
        .collect()
}

pub fn validate_display(width: u32, height: u32, scale: f32, refresh: u32) -> Result<()> {
    if !(MIN_DIM..=MAX_DIM).contains(&width) || !(MIN_DIM..=MAX_DIM).contains(&height) {
        bail!("display dimensions {width}x{height} out of range ({MIN_DIM}..={MAX_DIM})");
    }
    if !scale.is_finite() || !(0.5..=4.0).contains(&scale) {
        bail!("display scale {scale} out of range (0.5..=4.0)");
    }
    if !(15..=360).contains(&refresh) {
        bail!("display refresh {refresh} out of range (15..=360)");
    }
    Ok(())
}

/// Converts `(x, y)` in either `Pixels` or `Normalized` space into normalized `[0.0, 1.0]` coordinates.
pub fn normalize_coord(
    x: f32,
    y: f32,
    space: CoordSpace,
    width: u32,
    height: u32,
) -> Result<(f32, f32)> {
    if !x.is_finite() || !y.is_finite() {
        bail!("non-finite coordinate ({x}, {y})");
    }
    match space {
        CoordSpace::Normalized => Ok((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))),
        CoordSpace::Pixels => {
            if width == 0 || height == 0 {
                bail!("display dimensions unknown; cannot normalize pixel coordinates");
            }
            let nx = (x / width as f32).clamp(0.0, 1.0);
            let ny = (y / height as f32).clamp(0.0, 1.0);
            Ok((nx, ny))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip_and_defaults() {
        let req: Request =
            serde_json::from_str(r#"{"id":7,"op":"connect","addr":"127.0.0.1:7791"}"#).unwrap();
        assert_eq!(req.id, 7);
        match req.op {
            RequestOp::Connect {
                addr,
                width,
                height,
                scale,
                refresh,
                ..
            } => {
                assert_eq!(addr, "127.0.0.1:7791");
                assert_eq!((width, height, scale, refresh), (1280, 800, 1.0, 60));
            }
            _ => panic!("unexpected op"),
        }

        let relay_req: Request = serde_json::from_str(
            r#"{"id":8,"op":"connect","addr":"127.0.0.1:1","fingerprint":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","relay":"127.0.0.1:3478","relay_token":"sec"}"#,
        )
        .unwrap();
        match relay_req.op {
            RequestOp::Connect {
                fingerprint,
                relay,
                relay_token,
                ..
            } => {
                assert_eq!(
                    fingerprint.as_deref(),
                    Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
                );
                assert_eq!(relay.as_deref(), Some("127.0.0.1:3478"));
                assert_eq!(relay_token.as_deref(), Some("sec"));
            }
            _ => panic!("unexpected op"),
        }

        let shot: Request =
            serde_json::from_str(r#"{"id":2,"op":"screenshot","format":"png"}"#).unwrap();
        assert!(matches!(
            shot.op,
            RequestOp::Screenshot {
                format: ImageFormat::Png,
                ..
            }
        ));
    }

    #[test]
    fn coord_normalization_clamps_and_validates() {
        assert_eq!(
            normalize_coord(640.0, 400.0, CoordSpace::Pixels, 1280, 800).unwrap(),
            (0.5, 0.5)
        );
        assert_eq!(
            normalize_coord(-5.0, 9999.0, CoordSpace::Pixels, 1280, 800).unwrap(),
            (0.0, 1.0)
        );
        assert_eq!(
            normalize_coord(1.5, -0.2, CoordSpace::Normalized, 0, 0).unwrap(),
            (1.0, 0.0)
        );
        assert!(normalize_coord(10.0, 10.0, CoordSpace::Pixels, 0, 0).is_err());
        assert!(normalize_coord(f32::NAN, 0.0, CoordSpace::Normalized, 1280, 800).is_err());
    }

    #[test]
    fn response_serialization_shape() {
        let ok =
            serde_json::to_string(&Response::ok(1, serde_json::json!({"width": 1280}))).unwrap();
        assert!(
            ok.contains(r#""id":1"#)
                && ok.contains(r#""ok":true"#)
                && ok.contains(r#""width":1280"#)
        );
        let err = serde_json::to_string(&Response::err(2, "invalid", "bad arg")).unwrap();
        assert!(err.contains(r#""ok":false"#) && err.contains(r#""code":"invalid""#));
    }
}
