//! The desktop's keyring, for the one secret this program may keep: the password of a
//! computer's user, which that computer asks for when it is locked. It is kept only if the
//! person says so, under the computer's key, by the keyring service every desktop has (the
//! Secret Service on the session bus: GNOME Keyring, KWallet), which protects it with the
//! login password. Nothing is ever written to this program's own files.
//!
//! Every call gives up quietly if there is no such service: the password is then simply asked
//! for each time.

use std::collections::HashMap;

use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SERVICE: &str = "org.freedesktop.secrets";
const PATH: &str = "/org/freedesktop/secrets";
const IFACE: &str = "org.freedesktop.Secret.Service";

fn bus() -> Option<Connection> {
    Connection::session().ok()
}

/// What an entry is filed under: this program's name, and the computer's key.
fn attributes(computer: &str) -> HashMap<String, String> {
    HashMap::from([("application".to_owned(), "dev.remoteman.Viewer".to_owned()), ("computer".to_owned(), computer.to_ascii_lowercase())])
}

/// A session with the service: secrets pass as they are (the bus is this user's own).
fn session(bus: &Connection) -> Option<OwnedObjectPath> {
    let reply = bus.call_method(Some(SERVICE), PATH, Some(IFACE), "OpenSession", &("plain", Value::from(""))).ok()?;
    let (_, path): (OwnedValue, OwnedObjectPath) = reply.body().deserialize().ok()?;
    Some(path)
}

/// The entries for this computer that can be read now (a locked keyring's are asked to be
/// unlocked, which the desktop may do with a question of its own).
fn items(bus: &Connection, computer: &str) -> Vec<OwnedObjectPath> {
    let Ok(reply) = bus.call_method(Some(SERVICE), PATH, Some(IFACE), "SearchItems", &(attributes(computer),)) else { return Vec::new() };
    let Ok((mut open, locked)): Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), _> = reply.body().deserialize() else { return Vec::new() };
    if open.is_empty() && !locked.is_empty()
        && let Ok(reply) = bus.call_method(Some(SERVICE), PATH, Some(IFACE), "Unlock", &(locked,))
        && let Ok((unlocked, _)) = reply.body().deserialize::<(Vec<OwnedObjectPath>, OwnedObjectPath)>()
    {
        open = unlocked;
    }
    open
}

/// The password kept for the computer with this key, if one is.
pub fn find(computer: &str) -> Option<String> {
    let bus = bus()?;
    let item = items(&bus, computer).into_iter().next()?;
    let session = session(&bus)?;
    let reply = bus.call_method(Some(SERVICE), item.as_str(), Some("org.freedesktop.Secret.Item"), "GetSecret", &(session,)).ok()?;
    // ((session, parameters, value, content type),)
    let ((_, _, value, _),): ((OwnedObjectPath, Vec<u8>, Vec<u8>, String),) = reply.body().deserialize().ok()?;
    String::from_utf8(value).ok().filter(|p| !p.is_empty())
}

/// Keep the password for the computer with this key (replacing one kept before). `name` is for
/// the keyring's own list. Says whether it was kept.
pub fn keep(computer: &str, name: &str, password: &str) -> bool {
    let kept = || -> Option<()> {
        let bus = bus()?;
        let session = session(&bus)?;
        let label = format!("remoteman: the password of {name}'s user");
        let properties: HashMap<&str, Value> = HashMap::from([
            ("org.freedesktop.Secret.Item.Label", Value::from(label.as_str())),
            ("org.freedesktop.Secret.Item.Attributes", Value::from(attributes(computer))),
        ]);
        let secret = (session, Vec::<u8>::new(), password.as_bytes().to_vec(), "text/plain");
        let reply = bus.call_method(Some(SERVICE), "/org/freedesktop/secrets/aliases/default", Some("org.freedesktop.Secret.Collection"), "CreateItem", &(properties, secret, true)).ok()?;
        // An item, or "/" and a question the desktop has to ask first (not waited for).
        let (item, _): (OwnedObjectPath, OwnedObjectPath) = reply.body().deserialize().ok()?;
        (item.as_str() != "/").then_some(())
    };
    kept().is_some()
}

/// Throw away what is kept for the computer with this key.
pub fn forget(computer: &str) {
    let Some(bus) = bus() else { return };
    for item in items(&bus, computer) {
        let _ = bus.call_method(Some(SERVICE), item.as_str(), Some("org.freedesktop.Secret.Item"), "Delete", &());
    }
}
