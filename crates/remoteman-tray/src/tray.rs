//! The icon in the top bar and its menu, over D-Bus (StatusNotifierItem): the desktop draws the
//! menu, so it opens where the icon is. It lives on a thread of its own, as ksni works; what a
//! click asks goes to the controller.

use ksni::blocking::TrayMethods;

use crate::core::Action;
use crate::host::{self, State};

type Ask = Box<dyn Fn(Action) + Send>;

pub struct Icon {
    pub state: State,
    pub name: String,
    ask: Ask,
}

/// What a state is called, and a line or two more: the menu's first lines and the window's
/// status row.
pub fn words(state: &State, name: &str) -> (String, Vec<String>) {
    match state {
        State::Sharing { client: Some(c), relay, .. } => {
            let place = match c.placement.as_str() {
                "main" => "Main display",
                "only" => "Only display",
                "mirror" => "Mirrored display",
                _ => "Extra display",
            };
            let path = relay.path_label().map(|l| format!(" · {l}")).unwrap_or_default();
            (
                "A device is connected".into(),
                vec![
                    format!("{} · connected {}{path}", c.name, host::ago(c.since)),
                    format!("{} × {} at {} Hz · {place}", c.width, c.height, c.refresh),
                    format!("{}{}", c.picture, if c.sound { " · sound on" } else { "" }),
                ],
            )
        }
        State::Sharing { pairing: true, .. } => ("Pairing is open".into(), vec!["The next new device to connect is paired, then pairing closes.".into()]),
        State::Sharing { .. } => ("No device is connected".into(), vec![format!("Paired devices can connect while {name} is on.")]),
        State::Paused => (format!("Not sharing {name}"), vec!["No device can connect until you turn it on. Paired devices stay paired.".into()]),
        State::Failed(why) => ("Sharing couldn't start".into(), vec![why.clone()]),
    }
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "dev.remoteman.Host".into()
    }

    fn title(&self) -> String {
        "remoteman".into()
    }

    /// One shape for each way things can stand: the desktop recolours these icons, so colour
    /// can't tell them apart.
    fn icon_name(&self) -> String {
        match &self.state {
            State::Sharing { client: Some(_), .. } => "dev.remoteman.Host-connected-symbolic",
            State::Sharing { .. } => "dev.remoteman.Host-symbolic",
            State::Paused => "dev.remoteman.Host-paused-symbolic",
            State::Failed(_) => "dev.remoteman.Host-failed-symbolic",
        }
        .into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let (title, lines) = words(&self.state, &self.name);
        ksni::ToolTip { title: format!("remoteman: {title}"), description: lines.join("\n"), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        (self.ask)(Action::Open(None));
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};
        // An underscore in a label marks a key, so one in a device's name is doubled.
        let line = |text: String| MenuItem::Standard(StandardItem { label: text.replace('_', "__"), enabled: false, ..Default::default() });
        let act = |text: &str, action: fn() -> Action| MenuItem::Standard(StandardItem { label: text.into(), activate: Box::new(move |icon: &mut Self| (icon.ask)(action())), ..Default::default() });
        let (title, lines) = words(&self.state, &self.name);
        let mut menu = vec![line(title)];
        menu.extend(lines.into_iter().map(line));
        menu.push(MenuItem::Separator);
        let sharing = matches!(self.state, State::Sharing { .. });
        if matches!(self.state, State::Sharing { client: Some(_), .. }) {
            if matches!(self.state, State::Sharing { files: true, .. }) {
                menu.push(act("Send a File to the Device…", || Action::SendFile));
            }
            menu.push(act("Disconnect", || Action::Tell("drop".into())));
        }
        menu.push(if sharing { act("Pause Sharing", || Action::Share(false)) } else { act("Resume Sharing", || Action::Share(true)) });
        if sharing {
            menu.push(act("Pair a Device…", || Action::Pair));
        }
        menu.push(act("Settings…", || Action::Open(Some(crate::core::Page::Sharing))));
        menu.push(MenuItem::Separator);
        // Said as what it does: with the icon gone nothing would show that the computer is
        // shared, so leaving ends the sharing too.
        menu.push(act(if sharing { "Stop Sharing and Quit" } else { "Quit" }, || Action::Quit));
        menu
    }
}

pub type Handle = ksni::blocking::Handle<Icon>;

/// Puts the icon in the top bar, if the desktop has a place for icons. Started at sign-in, that
/// place may not be up yet: wait for it then, where a start by hand says at once that there is none.
pub fn start(name: String, at_sign_in: bool, ask: impl Fn(Action) + Send + 'static) -> Result<Handle, String> {
    Icon { state: State::Paused, name, ask: Box::new(ask) }.assume_sni_available(at_sign_in).spawn().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;

    #[test]
    fn the_icon_has_a_shape_for_each_state() {
        let mut icon = Icon { state: State::Paused, name: "desk".into(), ask: Box::new(|_| {}) };
        let sharing = |client| State::Sharing { fingerprint: String::new(), port: 7791, pairing: false, clipboard: false, files: false, unlock: String::new(), client, devices: Vec::new(), sent: host::Sent::default(), pending: None, graphics: host::Graphics::default(), relay: host::RelayInfo::default() };
        let device = host::Client { name: "pad".into(), since: 0, width: 1, height: 1, refresh: 60, placement: String::new(), picture: String::new(), sound: false };
        let mut names = Vec::new();
        for state in [State::Paused, State::Failed("why".into()), sharing(None), sharing(Some(device))] {
            icon.state = state;
            names.push(icon.icon_name());
        }
        assert_eq!(names, ["dev.remoteman.Host-paused-symbolic", "dev.remoteman.Host-failed-symbolic", "dev.remoteman.Host-symbolic", "dev.remoteman.Host-connected-symbolic"]);
        // Each has its picture, where the installer takes it from.
        for name in names {
            let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/linux").join(format!("{name}.svg"));
            assert!(file.exists(), "{} is missing", file.display());
        }
    }
}
