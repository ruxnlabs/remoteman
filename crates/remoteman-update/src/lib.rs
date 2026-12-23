//! Updates, the part every system shares: where the newest release is read
//! from, how versions compare, the `.sha256` beside each file and the signature over it, which
//! downloads to delete, and how the state is said. Each host does the rest its own way: the
//! Windows host runs its installer (crates/remoteman-host-windows/src/updater.rs), the Linux
//! daemon its AppImage's whole-computer install (crates/remoteman-daemon/src/updater.rs).

// Fetching with the system's curl, and an AppImage that replaces itself.
#[cfg(unix)]
pub mod fetch;
#[cfg(target_os = "linux")]
pub mod appimage;

use std::cmp::Ordering;
use std::fmt;
use std::io::Read;
use std::path::Path;

/// The page remoteman's downloads are on (built from `site/public/index.html`). There is no
/// list of releases to read (no `latest.json`), so the newest host is the file this page links:
/// see [`newest_on_page`].
pub const PAGE: &str = "https://remoteman.ruxn.com/";

/// Where the files are, each with `NAME.sha256` beside it.
pub const FILES: &str = "https://files.ruxn.com/p/remoteman/";

/// The key remoteman's releases are signed with: Ed25519, its 32 bytes in base64. Every
/// `NAME.sha256` is published with `NAME.sha256.sig` beside it (`scripts/sign-release.sh`), and
/// an update without a good one is refused: see [`signed`]. Were it empty, nothing would be
/// checked but TLS to RUXN's two domains and the SHA-256 published beside the file, as before
/// 0.1.25's Windows release. Its private half is not in this repository or on the web server; a
/// new key has to be in a release that the old one signed before it signs anything.
pub const RELEASE_KEY: &str = "+rAo3KNsfOeY365tZ1hpJDQ4KK8+MQRowPEOmCPit74=";

/// A host's downloads: `PREFIX` + `X.Y.Z` + `SUFFIX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    pub prefix: &'static str,
    pub suffix: &'static str,
}

/// The Windows host's installer, `remoteman-host-setup-X.Y.Z.exe`.
pub const WINDOWS_HOST: Kind = Kind { prefix: "remoteman-host-setup-", suffix: ".exe" };

/// The Windows viewer's installer, `remoteman-viewer-setup-X.Y.Z.exe`.
pub const WINDOWS_VIEWER: Kind = Kind { prefix: "remoteman-viewer-setup-", suffix: ".exe" };

/// The Linux host's AppImage, `remoteman-host-X.Y.Z-x86_64.AppImage`.
pub const LINUX_HOST: Kind = Kind { prefix: "remoteman-host-", suffix: "-x86_64.AppImage" };

/// The Linux viewer's AppImage, `remoteman-viewer-X.Y.Z-x86_64.AppImage`.
pub const LINUX_VIEWER: Kind = Kind { prefix: "remoteman-viewer-", suffix: "-x86_64.AppImage" };

impl Kind {
    /// The file of a version.
    pub fn file(&self, version: &Version) -> String {
        format!("{}{version}{}", self.prefix, self.suffix)
    }

    /// The version a file name is of, if it is one of these.
    pub fn version_of(&self, name: &str) -> Option<Version> {
        name.strip_prefix(self.prefix).and_then(|rest| rest.strip_suffix(self.suffix)).and_then(Version::parse)
    }
}

/// Whether the host looks for updates by itself (`--updates`): never, to say when there is one,
/// or to install it too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Check,
    Install,
}

impl Mode {
    pub fn parse(word: &str) -> Option<Mode> {
        match word {
            "off" => Some(Mode::Off),
            "check" => Some(Mode::Check),
            "install" => Some(Mode::Install),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Check => "check",
            Mode::Install => "install",
        }
    }
}

/// A version as remoteman numbers its releases: numbers between dots, compared as numbers
/// (0.1.10 is after 0.1.9), with missing ones as 0 (0.2 is 0.2.0).
#[derive(Clone, Debug)]
pub struct Version(Vec<u64>);

impl Version {
    pub fn parse(text: &str) -> Option<Version> {
        let parts: Vec<&str> = text.split('.').collect();
        if parts.is_empty() || parts.len() > 4 || parts.iter().any(|p| p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit())) {
            return None;
        }
        Some(Version(parts.iter().map(|p| p.parse().unwrap_or(0)).collect()))
    }

    /// The version this program was built as.
    pub fn this() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version(vec![0]))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let n = self.0.len().max(other.0.len());
        let at = |v: &Version, i: usize| v.0.get(i).copied().unwrap_or(0);
        (0..n).map(|i| at(self, i).cmp(&at(other, i))).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let words: Vec<String> = self.0.iter().map(u64::to_string).collect();
        f.write_str(&words.join("."))
    }
}

/// A host's release that can be downloaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// `remoteman-host-setup-X.Y.Z.exe`, say.
    pub file: String,
    pub url: String,
}

impl Release {
    /// The release of `version`, in the folder `files` (remoteman's own: [`FILES`]).
    pub fn of(kind: &Kind, files: &str, version: Version) -> Release {
        let file = kind.file(&version);
        Release { url: format!("{files}{file}"), file, version }
    }

    /// Its SHA-256, in a file of its own beside it.
    pub fn sha256_url(&self) -> String {
        format!("{}.sha256", self.url)
    }

    /// The signature over that file, beside it ([`RELEASE_KEY`]'s).
    pub fn signature_url(&self) -> String {
        format!("{}.sha256.sig", self.url)
    }
}

/// The newest release of a kind that a download page links: every `FILES` + `PREFIX X.Y.Z
/// SUFFIX` on it, the highest X.Y.Z. This is the one place that knows where releases are listed;
/// a manifest, once there is one, is read here instead.
pub fn newest_on_page(html: &str, files: &str, kind: &Kind) -> Result<Release, String> {
    let link = format!("{files}{}", kind.prefix);
    let newest = html
        .match_indices(&link)
        .filter_map(|(at, _)| {
            let rest = &html[at + link.len()..];
            let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
            // (A version's dots and the suffix's first one: `0.1.9.exe` is 0.1.9 and `.exe`.)
            let number = rest[..end].trim_end_matches('.');
            rest[number.len()..].starts_with(kind.suffix).then(|| Version::parse(number)).flatten()
        })
        .max();
    newest
        .map(|v| Release::of(kind, files, v))
        .ok_or_else(|| format!("the download page links no {}X.Y.Z{} in {files}, so the newest version can't be told (has the page changed?)", kind.prefix, kind.suffix))
}

/// The SHA-256 a `.sha256` file gives for `file`, in lower-case hex. The file is one line,
/// `<64 hex digits>  <file name>` (as `sha256sum` writes it; the name may be left out).
pub fn sha256_of(text: &str, file: &str) -> Result<String, String> {
    let line = text.trim_start_matches('\u{feff}').lines().map(str::trim).find(|l| !l.is_empty()).ok_or("the .sha256 file is empty")?;
    let mut words = line.split_whitespace();
    let hash = words.next().unwrap_or_default();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("the .sha256 file doesn't start with a SHA-256 (64 hex digits): {}", line.chars().take(80).collect::<String>()));
    }
    // `sha256sum -b` marks the name with a star.
    if let Some(name) = words.next().map(|n| n.trim_start_matches('*'))
        && name != file
    {
        return Err(format!("the .sha256 file is for {name}, not {file}"));
    }
    Ok(hash.to_ascii_lowercase())
}

/// Whether `signature` (the `.sha256.sig` beside it: the 64 bytes of an Ed25519 signature, in
/// base64) is `key`'s over the `.sha256` file `sums`, byte for byte, and that file names `file`.
/// The file's name is in what is signed, so a release can't be passed off as another version.
pub fn signed(sums: &str, signature: &str, key: &str, file: &str) -> Result<(), String> {
    let key = base64(key).filter(|k| k.len() == 32).ok_or("the release key isn't 32 bytes in base64")?;
    let signature = base64(signature).filter(|s| s.len() == 64).ok_or("the .sha256.sig file isn't an Ed25519 signature (64 bytes in base64)")?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &key)
        .verify(sums.as_bytes(), &signature)
        .map_err(|_| "the .sha256 file isn't signed with remoteman's release key".to_string())?;
    // Signed, but with no name it would be good for any file.
    let named = sums.lines().find(|l| !l.trim().is_empty()).and_then(|l| l.split_whitespace().nth(1)).map(|n| n.trim_start_matches('*'));
    match named {
        Some(name) if name == file => Ok(()),
        Some(name) => Err(format!("the signed .sha256 file is for {name}, not {file}")),
        None => Err(format!("the signed .sha256 file doesn't name {file}")),
    }
}

/// Standard base64 (with or without its `=` at the end, spaces and line ends skipped).
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut bits, mut have) = (0u32, 0u32);
    for c in text.trim_end_matches(|c: char| c == '=' || c.is_ascii_whitespace()).bytes().filter(|c| !c.is_ascii_whitespace()) {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | v as u32;
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    Some(out)
}

/// A file's SHA-256 in lower-case hex.
pub fn hash(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut sha = ring::digest::Context::new(&ring::digest::SHA256);
    let mut piece = vec![0u8; 1 << 20];
    loop {
        match file.read(&mut piece) {
            Ok(0) => break,
            Ok(n) => sha.update(&piece[..n]),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Ok(sha.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// What a host's updates folder holds that can go: unfinished downloads, releases of this
/// version or older ones, and, when one has just been downloaded (`keep`), every other.
pub fn stale(names: &[String], kind: &Kind, current: &Version, keep: Option<&str>) -> Vec<String> {
    names
        .iter()
        .filter(|name| {
            if let Some(part) = name.strip_suffix(".part") {
                return part.starts_with(kind.prefix);
            }
            let Some(version) = kind.version_of(name) else { return false };
            version <= *current || keep.is_some_and(|k| k != name.as_str())
        })
        .cloned()
        .collect()
}

/// Where the looking for updates stands, as the log and the owner's app say it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Not looked yet since the host started.
    NotYet,
    Checking,
    /// Nothing newer: the newest release on the download page is that one.
    UpToDate(Version),
    Available(Version),
    Downloading(Version),
    /// The installer runs; the host is stopped and started again by it.
    Installing(Version),
    /// This host was installed by an update from that version (said once, after the update).
    Updated(Version),
    /// An AppImage that updates itself: that version has been put in its place, and is what
    /// runs from the next start (appimage.rs).
    Ready(Version),
    Failed(String),
}

impl State {
    /// One word for the app to go by.
    pub fn key(&self) -> &'static str {
        match self {
            State::NotYet => "not-yet",
            State::Checking => "checking",
            State::UpToDate(_) => "up-to-date",
            State::Available(_) => "available",
            State::Downloading(_) => "downloading",
            State::Installing(_) => "installing",
            State::Updated(_) => "updated",
            State::Ready(_) => "ready",
            State::Failed(_) => "failed",
        }
    }

    /// The state as said to the owner, for a host of version `this` on a `machine` ("PC",
    /// "computer"): after a check, whether there is an update, what this one has, and what an
    /// install would get.
    pub fn words(&self, this: &Version, machine: &str) -> String {
        match self {
            State::NotYet => "not looked for yet".into(),
            State::Checking => "looking for updates".into(),
            State::UpToDate(newest) => format!("no update: this {machine} has {this}, and the newest release is {newest}"),
            State::Available(v) => format!("update available: this {machine} has {this}, and installing gets {v}"),
            State::Downloading(v) => format!("downloading {v}"),
            State::Installing(v) => format!("installing {v}"),
            State::Updated(from) => format!("updated from {from} to {this}"),
            State::Ready(v) => format!("{v} is downloaded: it runs from the next start"),
            State::Failed(why) => format!("failed: {why}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(v("0.1.10") > v("0.1.9"));
        assert!(v("0.2.0") > v("0.1.99"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert_eq!(v("0.2"), v("0.2.0"));
        assert_eq!(v("0.1.7").to_string(), "0.1.7");
        for bad in ["", "0..1", "0.1.x", "v0.1.7", "0.1.7-beta", " 0.1.7", "1.2.3.4.5", "0.1.1234567890"] {
            assert!(Version::parse(bad).is_none(), "{bad:?}");
        }
        // This program's own version is one.
        assert_eq!(Version::this().to_string(), env!("CARGO_PKG_VERSION"));
    }

    const PAGE_OF_LINKS: &str = r#"<a href="https://files.ruxn.com/p/remoteman/remoteman-host-setup-0.1.9.exe">Host</a>
        <a href="https://files.ruxn.com/p/remoteman/remoteman-viewer-setup-0.1.12.exe">Viewer</a>
        <a href="https://files.ruxn.com/p/remoteman/remoteman-host-setup-0.1.10.exe.sha256">host</a>
        <a href="https://files.ruxn.com/p/remoteman/remoteman-host-0.1.14-macos.dmg">Mac</a>
        <a href="https://files.ruxn.com/p/remoteman/remoteman-host-0.1.11-x86_64.AppImage">Linux</a>
        <a href="https://files.ruxn.com/p/remoteman/remoteman-host-0.1.12-x86_64.AppImage.sha256">Linux</a>
        <a href="https://files.ruxn.com/p/remoteman/remoteman-viewer-0.1.13-x86_64.AppImage">Linux viewer</a>
        <a href="https://example.com/p/remoteman/remoteman-host-setup-9.9.9.exe">elsewhere</a>
        <a href="https://example.com/p/remoteman/remoteman-host-9.9.9-x86_64.AppImage">elsewhere</a>"#;

    #[test]
    fn the_newest_windows_installer_is_read_from_the_page() {
        let r = newest_on_page(PAGE_OF_LINKS, FILES, &WINDOWS_HOST).unwrap();
        assert_eq!(r.version, v("0.1.10"));
        assert_eq!(r.file, "remoteman-host-setup-0.1.10.exe");
        assert_eq!(r.url, "https://files.ruxn.com/p/remoteman/remoteman-host-setup-0.1.10.exe");
        assert_eq!(r.sha256_url(), "https://files.ruxn.com/p/remoteman/remoteman-host-setup-0.1.10.exe.sha256");
        assert_eq!(r.signature_url(), "https://files.ruxn.com/p/remoteman/remoteman-host-setup-0.1.10.exe.sha256.sig");
        let none = newest_on_page("<html>moved</html>", FILES, &WINDOWS_HOST).unwrap_err();
        assert!(none.contains("has the page changed"), "{none}");
        assert!(newest_on_page("https://files.ruxn.com/p/remoteman/remoteman-host-setup-latest.exe", FILES, &WINDOWS_HOST).is_err());
    }

    #[test]
    fn the_newest_windows_viewer_installer_is_read_from_the_page() {
        let r = newest_on_page(PAGE_OF_LINKS, FILES, &WINDOWS_VIEWER).unwrap();
        assert_eq!(r.version, v("0.1.12"));
        assert_eq!(r.file, "remoteman-viewer-setup-0.1.12.exe");
        assert_eq!(r.url, "https://files.ruxn.com/p/remoteman/remoteman-viewer-setup-0.1.12.exe");
        assert_eq!(r.sha256_url(), "https://files.ruxn.com/p/remoteman/remoteman-viewer-setup-0.1.12.exe.sha256");
        assert_eq!(r.signature_url(), "https://files.ruxn.com/p/remoteman/remoteman-viewer-setup-0.1.12.exe.sha256.sig");
        assert!(newest_on_page("https://files.ruxn.com/p/remoteman/remoteman-host-setup-0.1.10.exe", FILES, &WINDOWS_VIEWER).is_err());
    }

    #[test]
    fn the_newest_linux_appimage_is_read_from_the_page() {
        // Not the Mac's, the viewer's or the Windows installers, which start alike.
        let r = newest_on_page(PAGE_OF_LINKS, FILES, &LINUX_HOST).unwrap();
        assert_eq!(r.version, v("0.1.12"));
        assert_eq!(r.file, "remoteman-host-0.1.12-x86_64.AppImage");
        assert_eq!(r.url, "https://files.ruxn.com/p/remoteman/remoteman-host-0.1.12-x86_64.AppImage");
        assert!(newest_on_page("https://files.ruxn.com/p/remoteman/remoteman-host-0.1.14-macos.dmg", FILES, &LINUX_HOST).is_err());
        // Another folder, for a test's own server.
        let r = newest_on_page(r#"<a href="http://127.0.0.1:8000/remoteman-host-0.2.0-x86_64.AppImage">"#, "http://127.0.0.1:8000/", &LINUX_HOST).unwrap();
        assert_eq!(r.url, "http://127.0.0.1:8000/remoteman-host-0.2.0-x86_64.AppImage");
    }

    /// The page as the repository has it now: whatever it says, it must still be read.
    #[test]
    fn the_sites_own_page_is_read() {
        let page = include_str!("../../../site/public/index.html");
        for kind in [WINDOWS_HOST, WINDOWS_VIEWER, LINUX_HOST] {
            let r = newest_on_page(page, FILES, &kind).unwrap();
            assert!(page.contains(&format!("href=\"{}\"", r.url)), "{}", r.url);
            assert!(page.contains(&r.sha256_url()));
        }
    }

    #[test]
    fn sha256_files_are_read() {
        let hash = "9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08";
        let file = "remoteman-host-setup-0.1.8.exe";
        assert_eq!(sha256_of(&format!("{hash}  {file}\n"), file).unwrap(), hash.to_ascii_lowercase());
        assert_eq!(sha256_of(&format!("\u{feff}{hash} *{file}\r\n"), file).unwrap(), hash.to_ascii_lowercase());
        assert_eq!(sha256_of(&format!("\n{hash}\n"), file).unwrap(), hash.to_ascii_lowercase());
        assert!(sha256_of(&format!("{hash}  remoteman-host-setup-0.1.7.exe\n"), file).unwrap_err().contains("0.1.7"));
        assert!(sha256_of(&format!("{}  {file}\n", &hash[..63]), file).is_err());
        assert!(sha256_of("<html>not found</html>", file).is_err());
        assert!(sha256_of("", file).is_err());
    }

    #[test]
    fn a_file_is_hashed() {
        let path = std::env::temp_dir().join(format!("remoteman-update-hash-{}", std::process::id()));
        std::fs::write(&path, "test").unwrap();
        assert_eq!(hash(&path).unwrap(), "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08");
        let _ = std::fs::remove_file(&path);
        assert!(hash(&path).is_err());
    }

    /// RFC 8032's first test key; the signature made with OpenSSL, as scripts/sign-release.sh
    /// makes it (`openssl pkeyutl -sign -rawin`), over the line below.
    const TEST_KEY: &str = "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=";
    const TEST_SUMS: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08  remoteman-host-0.2.0-x86_64.AppImage\n";
    const TEST_SIG: &str = "sLqP4Q+JDObbGekP3/QQ8ajT18pw4oGXu7pC/39Jz4eLrj8Ug2ibBzcUoS0VvOOGTjCsWYoNN3d7tgPn9zqqDQ==";

    #[test]
    fn signatures_are_checked() {
        let file = "remoteman-host-0.2.0-x86_64.AppImage";
        assert_eq!(signed(TEST_SUMS, TEST_SIG, TEST_KEY, file), Ok(()));
        // As base64 tools wrap and end it.
        assert_eq!(signed(TEST_SUMS, &format!("{}\n", TEST_SIG), TEST_KEY, file), Ok(()));
        // Another file's name, a changed hash, a changed signature, another key.
        assert!(signed(TEST_SUMS, TEST_SIG, TEST_KEY, "remoteman-host-0.3.0-x86_64.AppImage").unwrap_err().contains("is for"));
        assert!(signed(&TEST_SUMS.replacen('9', "8", 1), TEST_SIG, TEST_KEY, file).unwrap_err().contains("isn't signed"));
        let mut other = TEST_SIG.as_bytes().to_vec();
        other[10] = if other[10] == b'A' { b'B' } else { b'A' };
        assert!(signed(TEST_SUMS, std::str::from_utf8(&other).unwrap(), TEST_KEY, file).is_err());
        assert!(signed(TEST_SUMS, TEST_SIG, "PUAXw+hDiVqStwqnTRt+vJyYLM8uxJaMwM1V8Sr0Zgw=", file).unwrap_err().contains("isn't signed"));
        assert!(signed(TEST_SUMS, "<html>not found</html>", TEST_KEY, file).unwrap_err().contains("isn't an Ed25519 signature"));
        assert!(signed(TEST_SUMS, TEST_SIG, "short", file).unwrap_err().contains("release key"));
    }

    /// The key in this build is the one releases are signed with: a line signed with it by
    /// scripts/sign-release.sh, which names no file a host would install.
    #[test]
    fn the_release_key_is_the_one_that_signs() {
        let sums = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08  remoteman-release-key-check.txt\n";
        let signature = "VryJu1+34ArgUWK12r4hnqnv5FJvgNjvmGIQmMr0oymwsqxGTzAZSpU/pNxIVVB46PaNE/IcQR/4tVEIBTvBBg==";
        assert_eq!(signed(sums, signature, RELEASE_KEY, "remoteman-release-key-check.txt"), Ok(()));
        assert!(signed(sums, signature, TEST_KEY, "remoteman-release-key-check.txt").is_err());
    }

    #[test]
    fn base64_is_read() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64("aGVs\nbG8=\n").unwrap(), b"hello");
        assert_eq!(base64("").unwrap(), b"");
        assert!(base64("aGVs!bG8=").is_none());
    }

    #[test]
    fn old_downloads_go() {
        let names = strings(&["remoteman-host-setup-0.1.6.exe", "remoteman-host-setup-0.1.7.exe", "remoteman-host-setup-0.1.8.exe", "remoteman-host-setup-0.1.9.exe", "remoteman-host-setup-0.1.9.exe.part", "remoteman-host-update.exe", "update.log"]);
        // At the start of 0.1.7: what is done with, and what didn't finish.
        assert_eq!(stale(&names, &WINDOWS_HOST, &v("0.1.7"), None), strings(&["remoteman-host-setup-0.1.6.exe", "remoteman-host-setup-0.1.7.exe", "remoteman-host-setup-0.1.9.exe.part"]));
        // 0.1.9 just downloaded: every other installer.
        assert_eq!(stale(&names, &WINDOWS_HOST, &v("0.1.7"), Some("remoteman-host-setup-0.1.9.exe")), strings(&["remoteman-host-setup-0.1.6.exe", "remoteman-host-setup-0.1.7.exe", "remoteman-host-setup-0.1.8.exe", "remoteman-host-setup-0.1.9.exe.part"]));
        let names = strings(&["remoteman-host-0.1.15-x86_64.AppImage", "remoteman-host-0.1.16-x86_64.AppImage", "remoteman-host-0.1.17-x86_64.AppImage.part", "pending.json", "update.log"]);
        assert_eq!(stale(&names, &LINUX_HOST, &v("0.1.15"), None), strings(&["remoteman-host-0.1.15-x86_64.AppImage", "remoteman-host-0.1.17-x86_64.AppImage.part"]));
        assert_eq!(stale(&names, &LINUX_HOST, &v("0.1.16"), None), strings(&["remoteman-host-0.1.15-x86_64.AppImage", "remoteman-host-0.1.16-x86_64.AppImage", "remoteman-host-0.1.17-x86_64.AppImage.part"]));
        let viewer_names = strings(&["remoteman-viewer-setup-0.1.6.exe", "remoteman-viewer-setup-0.1.7.exe", "remoteman-viewer-setup-0.1.8.exe", "remoteman-viewer-setup-0.1.9.exe.part", "remoteman-host-setup-0.1.6.exe"]);
        assert_eq!(stale(&viewer_names, &WINDOWS_VIEWER, &v("0.1.7"), None), strings(&["remoteman-viewer-setup-0.1.6.exe", "remoteman-viewer-setup-0.1.7.exe", "remoteman-viewer-setup-0.1.9.exe.part"]));
        assert_eq!(stale(&viewer_names, &WINDOWS_VIEWER, &v("0.1.7"), Some("remoteman-viewer-setup-0.1.8.exe")), strings(&["remoteman-viewer-setup-0.1.6.exe", "remoteman-viewer-setup-0.1.7.exe", "remoteman-viewer-setup-0.1.9.exe.part"]));
    }

    #[test]
    fn states_in_words() {
        let this = v("0.1.7");
        assert_eq!(State::Available(v("0.1.8")).words(&this, "PC"), "update available: this PC has 0.1.7, and installing gets 0.1.8");
        assert_eq!(State::UpToDate(v("0.1.7")).words(&this, "computer"), "no update: this computer has 0.1.7, and the newest release is 0.1.7");
        assert_eq!(State::Updated(v("0.1.6")).words(&this, "PC"), "updated from 0.1.6 to 0.1.7");
        assert_eq!(State::Downloading(v("0.1.8")).words(&this, "PC"), "downloading 0.1.8");
        assert_eq!(State::Failed("no network".into()).words(&this, "PC"), "failed: no network");
        assert_eq!(State::UpToDate(v("0.1.7")).key(), "up-to-date");
        for word in ["off", "check", "install"] {
            assert_eq!(Mode::parse(word).unwrap().as_str(), word);
        }
        assert!(Mode::parse("on").is_none());
    }
}
