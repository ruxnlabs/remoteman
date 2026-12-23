//! WAN relay configuration resolution and optional JNI string extraction for Android.

use remoteman_core::{RelayConfig, WanRelay};

pub(crate) fn resolve_relay(
    addr: Option<String>,
    tls_addr: Option<String>,
    tls_cert_fp: Option<String>,
    token: Option<String>,
) -> Option<WanRelay> {
    let cfg = RelayConfig {
        addr: addr.unwrap_or_default(),
        tls_addr,
        tls_cert_fp,
        token,
    }
    .normalized();
    if !cfg.is_configured() {
        return None;
    }
    match cfg.resolve() {
        Ok(r) => r,
        Err(_e) => {
            #[cfg(target_os = "android")]
            log::warn!("WAN relay config ignored: {_e:#}");
            None
        }
    }
}

pub(crate) fn clean_expect_fp(raw: Option<String>) -> Option<String> {
    let s = raw?.trim().to_ascii_lowercase();
    (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(s)
}

#[cfg(target_os = "android")]
pub(crate) fn opt_text(env: &mut jni::JNIEnv<'_>, s: &jni::objects::JString<'_>) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let val: String = env.get_string(s).ok()?.into();
    let trimmed = val.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_expect_fp_validates_64_hex() {
        assert!(clean_expect_fp(None).is_none());
        assert!(clean_expect_fp(Some("  ".into())).is_none());
        assert!(clean_expect_fp(Some("abcd".into())).is_none());
        let valid = "A".repeat(64);
        assert_eq!(clean_expect_fp(Some(valid)), Some("a".repeat(64)));
    }

    #[test]
    fn resolve_relay_handles_empty_and_udp() {
        assert!(resolve_relay(None, None, None, None).is_none());
        let r = resolve_relay(Some("127.0.0.1:3478".into()), None, None, None);
        assert!(r.is_some());
    }
}
