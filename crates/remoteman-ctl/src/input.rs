//! Input action dispatch onto `remoteman_core::Client`.

use std::time::Duration;

use anyhow::{Result, bail};
use remoteman_core::{Client, Event};

use crate::keys::parse_key;
use crate::protocol::{CoordSpace, InputAction, MAX_TEXT_BYTES, MAX_WAIT_MS, normalize_coord};

pub fn dispatch_action(
    client: &Client,
    space: CoordSpace,
    w: u32,
    h: u32,
    action: InputAction,
) -> Result<()> {
    match action {
        InputAction::Move { x, y } => {
            let (nx, ny) = normalize_coord(x, y, space, w, h)?;
            client.send(Event::PointerTo { x: nx, y: ny });
        }
        InputAction::Click { x, y, button } => {
            move_opt(client, x, y, space, w, h)?;
            client.send(Event::Button {
                button: button.into(),
                down: true,
            });
            std::thread::sleep(Duration::from_millis(25));
            client.send(Event::Button {
                button: button.into(),
                down: false,
            });
        }
        InputAction::DoubleClick { x, y, button } => {
            move_opt(client, x, y, space, w, h)?;
            for _ in 0..2 {
                client.send(Event::Button {
                    button: button.into(),
                    down: true,
                });
                std::thread::sleep(Duration::from_millis(20));
                client.send(Event::Button {
                    button: button.into(),
                    down: false,
                });
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        InputAction::MouseDown { x, y, button } => {
            move_opt(client, x, y, space, w, h)?;
            client.send(Event::Button {
                button: button.into(),
                down: true,
            });
        }
        InputAction::MouseUp { x, y, button } => {
            move_opt(client, x, y, space, w, h)?;
            client.send(Event::Button {
                button: button.into(),
                down: false,
            });
        }
        InputAction::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            button,
            steps,
        } => {
            let (sx, sy) = normalize_coord(from_x, from_y, space, w, h)?;
            let (ex, ey) = normalize_coord(to_x, to_y, space, w, h)?;
            client.send(Event::PointerTo { x: sx, y: sy });
            std::thread::sleep(Duration::from_millis(20));
            client.send(Event::Button {
                button: button.into(),
                down: true,
            });
            let n = steps.unwrap_or(8).clamp(1, 32);
            for i in 1..=n {
                let t = i as f32 / n as f32;
                client.send(Event::PointerTo {
                    x: sx + (ex - sx) * t,
                    y: sy + (ey - sy) * t,
                });
                std::thread::sleep(Duration::from_millis(10));
            }
            client.send(Event::Button {
                button: button.into(),
                down: false,
            });
        }
        InputAction::Scroll { dx, dy } => {
            if !dx.is_finite() || !dy.is_finite() {
                bail!("non-finite scroll delta");
            }
            client.send(Event::Scroll { dx, dy });
        }
        InputAction::Key { key } => {
            let usage = parse_key(&key)?;
            client.send(Event::Key { usage, down: true });
            std::thread::sleep(Duration::from_millis(25));
            client.send(Event::Key { usage, down: false });
        }
        InputAction::Hotkey { keys } => {
            anyhow::ensure!(
                !keys.is_empty() && keys.len() <= 8,
                "hotkey must have 1..=8 keys"
            );
            let usages: Vec<u16> = keys.iter().map(|k| parse_key(k)).collect::<Result<_>>()?;
            for &u in &usages {
                client.send(Event::Key {
                    usage: u,
                    down: true,
                });
                std::thread::sleep(Duration::from_millis(12));
            }
            std::thread::sleep(Duration::from_millis(30));
            for &u in usages.iter().rev() {
                client.send(Event::Key {
                    usage: u,
                    down: false,
                });
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        InputAction::Text { text } => {
            anyhow::ensure!(
                text.len() <= MAX_TEXT_BYTES,
                "text exceeds {MAX_TEXT_BYTES} bytes"
            );
            client.send(Event::Text(text));
        }
        InputAction::WaitMs { ms } => {
            std::thread::sleep(Duration::from_millis(ms.min(MAX_WAIT_MS)));
        }
    }
    Ok(())
}

fn move_opt(
    client: &Client,
    x: Option<f32>,
    y: Option<f32>,
    space: CoordSpace,
    w: u32,
    h: u32,
) -> Result<()> {
    if let (Some(px), Some(py)) = (x, y) {
        let (nx, ny) = normalize_coord(px, py, space, w, h)?;
        client.send(Event::PointerTo { x: nx, y: ny });
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}
