//! macOS GPUI preview of `remoteman-viewer-app` with mock computers and nearby hosts.
//!
//! Run with:
//! `cargo run -p remoteman-viewer-app --example viewer_preview -- --dark`
//! `cargo run -p remoteman-viewer-app --example viewer_preview -- --light --all`
//! `cargo run -p remoteman-viewer-app --example viewer_preview -- --dark --overview`
//! `cargo run -p remoteman-viewer-app --example viewer_preview -- --light --settings`

#[cfg(target_os = "macos")]
fn main() {
    preview::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod preview {
    use std::path::PathBuf;

    use gpui::Window;
    use remoteman_ui::ThemeFlavor;
    use remoteman_viewer_app::{J, Notify, Options, Platform, SIZE};
    use serde_json::{Value, json};

    const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

    struct MockPlatform {
        state: Value,
        dirty: bool,
        notify: Option<Notify>,
    }

    impl MockPlatform {
        fn new(initial_screen: &str, theme_key: &str) -> Self {
            let screen = match initial_screen {
                "overview" => json!({ "kind": "overview", "address": "studio-mac.local:7791" }),
                "computer" => json!({ "kind": "computer", "address": "studio-mac.local:7791" }),
                "settings" => json!({ "kind": "settings" }),
                _ => json!({ "kind": "computers" }),
            };
            let state = json!({
                "screen": screen,
                "discovery": "ready",
                "computers": [
                    {
                        "id": "studio-mac",
                        "name": "Studio Mac",
                        "address": "studio-mac.local:7791",
                        "short": "studio-mac.local",
                        "os": "macos",
                        "os_name": "macOS",
                        "reach": "online",
                        "connected": false,
                        "last": "2 min ago",
                        "paired": "May 12",
                        "key": "4F9A · 21C8 · B7E0 · 11D3",
                        "placement": "extend",
                        "wake": true,
                        "wakeable": true,
                        "sound": true,
                        "clipboard": true,
                    },
                    {
                        "id": "workstation",
                        "name": "Workstation",
                        "address": "workstation.local:7791",
                        "short": "workstation.local",
                        "os": "windows",
                        "os_name": "Windows",
                        "reach": "online",
                        "connected": true,
                        "last": "now",
                        "paired": "Apr 3",
                        "key": "8A2E · 54D1 · C903 · 77FA",
                        "placement": "extend",
                        "wake": true,
                        "wakeable": true,
                        "sound": true,
                        "clipboard": true,
                    },
                    {
                        "id": "linux-dev",
                        "name": "Linux Dev",
                        "address": "linux-dev.local:7791",
                        "short": "linux-dev.local",
                        "os": "linux",
                        "os_name": "Linux",
                        "reach": "online",
                        "connected": false,
                        "last": "yesterday",
                        "paired": "Mar 19",
                        "key": "1D7C · 90B4 · E3F2 · 66A8",
                        "placement": "only",
                        "wake": false,
                        "wakeable": true,
                        "sound": true,
                        "clipboard": true,
                    },
                    {
                        "id": "living-room-pc",
                        "name": "Living Room PC",
                        "address": "living-room.local:7791",
                        "short": "living-room.local",
                        "os": "windows",
                        "os_name": "Windows",
                        "reach": "asleep",
                        "connected": false,
                        "last": "3 days ago",
                        "paired": "Feb 8",
                        "key": "C3B1 · 44E9 · 22D7 · 88F0",
                        "placement": "extend",
                        "wake": true,
                        "wakeable": true,
                        "sound": true,
                        "clipboard": true,
                    }
                ],
                "nearby": [
                    {
                        "name": "Workshop Mini",
                        "address": "workshop-mini.local:7791",
                        "os": "macos",
                        "os_name": "macOS",
                    },
                    {
                        "name": "Media Server",
                        "address": "media-server.local:7791",
                        "os": "linux",
                        "os_name": "Linux",
                    }
                ],
                "features": {
                    "refresh_choice": true,
                    "hdr": true,
                    "variable_refresh": true,
                    "system_shortcuts": true,
                    "release_shortcut": true,
                    "ctrl_as_command": true,
                    "key_mapping": true,
                    "pointer_capture": true,
                    "scroll_direction": true,
                    "gamepad": true,
                    "touch": true,
                    "sound": true,
                    "microphone": true,
                    "camera": true,
                    "clipboard": true,
                    "folder_choice": true,
                    "wake": true,
                    "way_in": true,
                    "follow_window": true,
                    "second_display": true,
                    "files": true,
                },
                "settings": {
                    "look": { "theme": theme_key, "backdrop": "frosted-glass", "accent": "blue" },
                    "theme": { "items": [{ "text": "System" }, { "text": "Light" }, { "text": "Dark" }], "at": match theme_key { "light" => 1, "dark" => 2, _ => 0 } },
                    "backdrop": { "items": [{ "text": "Frosted glass" }, { "text": "Subtle" }, { "text": "Solid" }], "at": 0 },
                    "accent": { "items": [{ "text": "Blue" }, { "text": "Mauve" }, { "text": "Lavender" }], "at": 0 },
                    "controls": { "items": [{ "text": "Show at top edge" }, { "text": "Always show" }], "at": 0 },
                    "fullscreen": false,
                    "show_figures": false,
                    "default_quality": { "items": [{ "text": "Automatic" }, { "text": "AV1 4:2:0" }, { "text": "HEVC 4:2:0" }], "at": 0 },
                    "match_refresh": true,
                    "hdr": false,
                    "variable_refresh": true,
                    "shortcuts": true,
                    "ctrl_as_command": false,
                    "windows_key": { "items": [{ "text": "Command" }, { "text": "Control" }], "at": 0 },
                    "pointer": { "items": [{ "text": "Normal" }, { "text": "Captured" }], "at": 0 },
                    "scroll": { "items": [{ "text": "Natural" }, { "text": "Traditional" }], "at": 0 },
                    "gamepad": true,
                    "touch": true,
                    "sound": true,
                    "allow_microphone": true,
                    "allow_camera": false,
                    "clipboard": true,
                    "folder": "~/Downloads",
                    "updates": {
                        "version": APP_VERSION,
                        "newer": "",
                        "mode": "auto",
                        "words": "Up to date.",
                        "can": true,
                        "mac": true,
                        "sidebar_notice": false,
                        "look": true,
                        "auto": true,
                        "busy": false,
                    }
                },
                "computer": {
                    "way_in": { "items": [{ "text": "Join session" }, { "text": "Login screen" }], "at": 0 },
                    "placement": { "items": [{ "text": "Extra display" }, { "text": "Main display" }, { "text": "Only display" }, { "text": "Mirror" }], "at": 0 },
                    "size": { "items": [{ "text": "Match window" }, { "text": "1920 × 1080" }, { "text": "2560 × 1440" }], "at": 0 },
                    "side": { "items": [{ "text": "Right" }, { "text": "Left" }], "at": 0 },
                    "quality": { "items": [{ "text": "Automatic" }, { "text": "Sharp Text" }], "at": 0 },
                    "bitrate": { "items": [{ "text": "Automatic" }, { "text": "100 Mb/s" }, { "text": "150 Mb/s" }], "at": 0 },
                }
            });
            Self { state, dirty: true, notify: None }
        }

        fn mark_dirty(&mut self) {
            self.dirty = true;
            if let Some(notify) = &self.notify {
                notify();
            }
        }
    }

    impl Platform for MockPlatform {
        fn start(&mut self, notify: Notify) -> Result<(), String> {
            self.notify = Some(notify);
            Ok(())
        }

        fn state(&mut self) -> Option<Value> {
            if self.dirty {
                self.dirty = false;
                Some(self.state.clone())
            } else {
                None
            }
        }

        fn command(&mut self, v: &Value) -> bool {
            match v.s("do") {
                "dark" => return true,
                "settings" => self.state["screen"] = json!({ "kind": "settings" }),
                "computers" | "back" | "cancel-connect" => self.state["screen"] = json!({ "kind": "computers" }),
                "computer" => self.state["screen"] = json!({ "kind": "computer", "address": v.s("address") }),
                "connect" | "wake" => {
                    let addr = v.s("address");
                    let name = self.state.a("computers").iter().find(|c| c.s("address") == addr).map(|c| c.s("name").to_owned()).unwrap_or_else(|| addr.to_owned());
                    let msg = if v.s("do") == "wake" { "Sending wake signal…" } else { "Asking for display…" };
                    self.state["screen"] = json!({ "kind": "connecting", "address": addr, "name": name, "message": msg });
                }
                "choose" => {
                    let idx = v.n("index") as usize;
                    match v.s("choice") {
                        "theme" => {
                            self.state["settings"]["theme"]["at"] = json!(idx);
                            let key = ["system", "light", "dark"].get(idx).copied().unwrap_or("system");
                            self.state["settings"]["look"]["theme"] = json!(key);
                        }
                        "backdrop" => {
                            self.state["settings"]["backdrop"]["at"] = json!(idx);
                            let key = ["frosted-glass", "subtle", "solid"].get(idx).copied().unwrap_or("frosted-glass");
                            self.state["settings"]["look"]["backdrop"] = json!(key);
                        }
                        "accent" => {
                            self.state["settings"]["accent"]["at"] = json!(idx);
                            let key = ["blue", "mauve", "lavender"].get(idx).copied().unwrap_or("blue");
                            self.state["settings"]["look"]["accent"] = json!(key);
                        }
                        "controls" => self.state["settings"]["controls"]["at"] = json!(idx),
                        "default-quality" => self.state["settings"]["default_quality"]["at"] = json!(idx),
                        "windows-key" => self.state["settings"]["windows_key"]["at"] = json!(idx),
                        "pointer" => self.state["settings"]["pointer"]["at"] = json!(idx),
                        "scroll" => self.state["settings"]["scroll"]["at"] = json!(idx),
                        key @ ("way-in" | "placement" | "size" | "side" | "quality" | "bitrate") => {
                            let field = key.replace('-', "_");
                            self.state["computer"][field]["at"] = json!(idx);
                        }
                        _ => {}
                    }
                }
                "pair" => self.state["dialog"] = json!({ "kind": "pair", "address": v.s("address") }),
                "edit-address" => self.state["dialog"] = json!({ "kind": "address", "address": v.s("address") }),
                "forget" => {
                    let addr = v.s("address");
                    let name = self.state.a("computers").iter().find(|c| c.s("address") == addr).map(|c| c.s("name").to_owned()).unwrap_or_else(|| addr.to_owned());
                    self.state["dialog"] = json!({ "kind": "forget", "name": name });
                }
                "about" => self.state["dialog"] = json!({ "kind": "about", "version": APP_VERSION }),
                "cancel" | "ok" => self.state["dialog"] = Value::Null,
                "update-later" => self.state["settings"]["updates"]["sidebar_notice"] = json!(false),
                "update-check" => self.state["toast"] = json!(format!("remoteman {APP_VERSION} is up to date.")),
                _ => self.state["toast"] = json!(format!("Preview command: {}", v.s("do"))),
            }
            self.mark_dirty();
            true
        }

        fn say(&self, _line: &str) {}
        fn shown(&mut self, _window: &mut Window) -> Result<(), String> { Ok(()) }
        fn close(&mut self, _window: &Window, _cx: &gpui::App) -> i32 { 0 }
        fn as_any(&mut self) -> &mut dyn std::any::Any { self }
    }

    pub fn run() {
        remoteman_viewer_app::run(
            Options {
                theme: parse_theme(),
                window: Some(SIZE),
                engine: Vec::new(),
                state: PathBuf::from("."),
                app_id: None,
                session: None,
            },
            Box::new(MockPlatform::new(parse_screen(), parse_theme_key())),
        );
    }

    fn parse_theme() -> ThemeFlavor {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--dark") {
            ThemeFlavor::Dark
        } else if args.iter().any(|a| a == "--light") {
            ThemeFlavor::Light
        } else {
            ThemeFlavor::System
        }
    }

    fn parse_theme_key() -> &'static str {
        match parse_theme() {
            ThemeFlavor::Dark => "dark",
            ThemeFlavor::Light => "light",
            _ => "system",
        }
    }

    fn parse_screen() -> &'static str {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--settings") {
            "settings"
        } else if args.iter().any(|a| a == "--overview") {
            "overview"
        } else if args.iter().any(|a| a == "--computer") {
            "computer"
        } else {
            "computers"
        }
    }
}
