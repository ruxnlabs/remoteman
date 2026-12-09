//! Notifications: a device connected, one wants to pair, a file reached the device, an update. Each
//! goes to the desktop's notification service on the session bus (`org.freedesktop.Notifications`),
//! and a click on one asks for the window. GTK's `gio::Notification` did this before.
//!
//! The bus is spoken to on a thread of its own, so a slow or missing service holds up nothing.
//! (Guesthouse's Linux app's `shell/notify.rs`.)

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::Value;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
/// The action a click on the notification itself sends.
const DEFAULT_ACTION: &str = "default";
/// The service decides how long one shows.
const ITS_OWN_TIME: i32 = -1;
const APP_ID: &str = "dev.remoteman.Host";

struct Note {
    /// What it's about, so a newer one about the same thing takes the place of the older.
    about: String,
    title: String,
    body: String,
}

/// Sends notifications, and says when one is clicked.
#[derive(Clone)]
pub struct Notifier(Sender<Note>);

impl Notifier {
    /// `clicked` is called, from the bus's thread, when a notification of this app's is clicked.
    pub fn start(clicked: impl Fn() + Send + 'static) -> Self {
        let (send, notes) = mpsc::channel::<Note>();
        let spawned = std::thread::Builder::new().name("notify".into()).spawn(move || {
            let Ok(bus) = Connection::session() else { return };
            let Ok(proxy) = Proxy::new(&bus, SERVICE, PATH, SERVICE) else { return };
            let ours: Arc<Mutex<BTreeSet<u32>>> = Arc::default();
            listen_for_clicks(&proxy, ours.clone(), clicked);
            let mut shown: BTreeMap<String, u32> = BTreeMap::new();
            for note in notes {
                let replaces = shown.get(&note.about).copied().unwrap_or(0);
                let hints: HashMap<&str, Value> = HashMap::from([("desktop-entry", Value::from(APP_ID))]);
                let actions = [DEFAULT_ACTION, "Open Remoteman Host"];
                let body = ("remoteman", replaces, APP_ID, &note.title, &note.body, &actions[..], hints, ITS_OWN_TIME);
                if let Ok(id) = proxy.call::<_, _, u32>("Notify", &body) {
                    shown.insert(note.about, id);
                    if let Ok(mut ours) = ours.lock() {
                        ours.insert(id);
                    }
                }
            }
        });
        if let Err(e) = spawned {
            crate::system::say_err(format_args!("remoteman-tray: no notifications ({e})"));
        }
        Self(send)
    }

    pub fn send(&self, about: &str, title: &str, body: &str) {
        let _ = self.0.send(Note { about: about.to_owned(), title: title.to_owned(), body: body.to_owned() });
    }
}

fn listen_for_clicks(proxy: &Proxy<'static>, ours: Arc<Mutex<BTreeSet<u32>>>, clicked: impl Fn() + Send + 'static) {
    let Ok(signals) = proxy.receive_signal("ActionInvoked") else { return };
    let _ = std::thread::Builder::new().name("notify-clicks".into()).spawn(move || {
        for signal in signals {
            let Ok((id, action)) = signal.body().deserialize::<(u32, String)>() else { continue };
            if action == DEFAULT_ACTION && ours.lock().is_ok_and(|ours| ours.contains(&id)) {
                clicked();
            }
        }
    });
}
