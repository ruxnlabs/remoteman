//! Fetching releases on Linux: with the system's curl, over HTTPS only (on redirects too), from
//! remoteman's own downloads. The whole-computer host's daemon (crates/remoteman-daemon/src/
//! updater.rs) and the AppImages that update themselves (appimage.rs) both fetch this way.

use std::path::Path;
use std::process::{Command, Stdio};

/// Where releases are read from, and what vouches for them.
#[derive(Clone, Debug)]
pub struct Source {
    pub page: String,
    pub files: String,
    /// The release key; empty while remoteman's releases aren't signed.
    pub key: String,
    /// Plain HTTP may be used: a test's server on this computer.
    pub http: bool,
}

impl Source {
    /// remoteman's own, or (in tests / `test-env` builds only) overridden by
    /// `REMOTEMAN_UPDATE_PAGE`, `REMOTEMAN_UPDATE_FILES` and `REMOTEMAN_UPDATE_KEY`.
    /// Plain HTTP is allowed only to this computer itself.
    pub fn from_env() -> Source {
        #[cfg(any(test, feature = "test-env"))]
        {
            let said = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
            let page = said("REMOTEMAN_UPDATE_PAGE").unwrap_or_else(|| crate::PAGE.into());
            let files = said("REMOTEMAN_UPDATE_FILES").unwrap_or_else(|| crate::FILES.into());
            let key = said("REMOTEMAN_UPDATE_KEY").unwrap_or_else(|| crate::RELEASE_KEY.into());
            let http = [&page, &files].iter().all(|u| u.starts_with("https://") || local_http(u));
            return Source { page, files, key, http };
        }
        #[cfg(not(any(test, feature = "test-env")))]
        {
            Source { page: crate::PAGE.into(), files: crate::FILES.into(), key: crate::RELEASE_KEY.into(), http: false }
        }
    }
}

/// An `http://` address on this computer itself.
pub fn local_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    let host = host.rsplit_once(':').map_or(host, |(h, port)| if port.bytes().all(|b| b.is_ascii_digit()) { h } else { host });
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// Fetch `url` with the system's curl (HTTPS only, on redirects too): into `out`, or returned.
/// At most `max` bytes and `seconds` long.
pub fn fetch(source: &Source, url: &str, out: Option<&Path>, max: u64, seconds: u64) -> Result<Vec<u8>, String> {
    let http = source.http && local_http(url);
    if !url.starts_with("https://") && !http {
        return Err(format!("{url}: only HTTPS is used"));
    }
    let curl = ["/usr/bin/curl", "/bin/curl"].into_iter().map(Path::new).find(|p| p.exists()).ok_or("curl isn't installed (/usr/bin/curl)")?;
    let mut command = Command::new(curl);
    let proto = if http { "=http" } else { "=https" };
    // `-q` must be the very first argument so curl ignores `~/.curlrc` (e.g. `insecure` / proxy).
    command
        .arg("-q")
        .args(["--silent", "--show-error", "--fail", "--location", "--max-redirs", "5", "--proto", proto, "--proto-redir", proto])
        .args(["--max-filesize", &max.to_string(), "--max-time", &seconds.to_string()])
        .stdin(Stdio::null());
    // An AppImage's own libraries are no business of the system's curl.
    for name in ["LD_LIBRARY_PATH", "LD_PRELOAD"] {
        command.env_remove(name);
    }
    if !http {
        command.arg("--tlsv1.2");
    }
    if let Some(out) = out {
        command.arg("--output").arg(out);
    }
    let said = command.arg(url).output().map_err(|e| format!("{} couldn't be run: {e}", curl.display()))?;
    if !said.status.success() {
        let why = String::from_utf8_lossy(&said.stderr).trim().to_string();
        return Err(format!("{url}: {} (curl ended with {})", if why.is_empty() { "no answer" } else { &why }, said.status.code().unwrap_or(-1)));
    }
    if let Some(out) = out {
        let size = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
        if size > max {
            let _ = std::fs::remove_file(out);
            return Err(format!("{url}: more than {max} bytes"));
        }
    } else if said.stdout.len() as u64 > max {
        return Err(format!("{url}: more than {max} bytes"));
    }
    Ok(said.stdout)
}

pub fn fetch_text(source: &Source, url: &str, max: u64, seconds: u64) -> Result<String, String> {
    String::from_utf8(fetch(source, url, None, max, seconds)?).map_err(|_| format!("{url}: not text"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_http_only_to_this_computer() {
        assert!(local_http("http://127.0.0.1:8000/"));
        assert!(local_http("http://localhost/x"));
        assert!(local_http("http://[::1]:9/"));
        assert!(!local_http("http://example.com/"));
        assert!(!local_http("http://127.0.0.1.example.com/"));
        assert!(!local_http("https://127.0.0.1/"));
    }
}
