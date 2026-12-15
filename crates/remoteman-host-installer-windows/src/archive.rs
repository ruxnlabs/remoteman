//! The files the installer carries, appended to its own exe:
//!
//!     [the exe] [stream 0] [stream 1] [index] [padding] [trailer]
//!
//! Each file's content is a blob, kept once however many paths have it. Stream 0 has the blobs
//! the pages need beside them (`--runtime`; none since the pages are GPUI's, which needs no
//! runtime), stream 1 the rest; each is one XZ stream (LZMA2, preset 9, behind the x86 branch
//! filter), its blobs one after the other, ordered by file name so that alike files (a DLL's
//! strings in each language) sit together. The index
//! (JSON) lists the streams with their blobs (size, SHA-256) and the two sets of paths: `ui`,
//! the runtime the pages are unpacked with, and `payload`, the install folder's files. Every
//! file unpacked is checked against its SHA-256 as it is written.
//!
//! The trailer is the last 32 bytes before a code signature, if the file is ever signed (a
//! signature is appended after everything, and the padding keeps the end 8-byte aligned so
//! signing adds nothing before it): "RMSETUP1", the index's offset and length, and the length
//! of the bare exe. The uninstaller is the exe, stream 0 and an index with the `ui` set only.
//! A release that signs its files carries the uninstaller in the payload, as `uninstall.exe`,
//! made before the installer is packed ([`pack_uninstaller`]) and signed with the other files:
//! one written at install time could carry no signature. The install then leaves that one in
//! place ([`Archive::carries_uninstaller`]).

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use lzma_rust2::{FilterType, XzOptions, XzReader, XzWriter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 8] = b"RMSETUP1";
/// The uninstaller's name in the install folder, and in the payload of a release that carries it.
pub const UNINSTALLER: &str = "uninstall.exe";
const TRAILER: u64 = 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Index {
    pub version: String,
    pub streams: Vec<Stream>,
    pub ui: Vec<Entry>,
    pub payload: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stream {
    /// From the start of the file.
    pub offset: u64,
    pub packed: u64,
    pub blobs: Vec<Blob>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Blob {
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    /// Relative, with backslashes.
    pub path: String,
    pub sha256: String,
}

pub struct Archive {
    pub file: PathBuf,
    pub exe_len: u64,
    pub index: Index,
}

/// A file unpacked: where, how big, and its SHA-256.
#[derive(Clone, Debug)]
pub struct Unpacked {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

fn damaged(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("the setup file is damaged or incomplete ({what}); download it again"))
}

impl Archive {
    pub fn open(path: &Path) -> io::Result<Archive> {
        let mut file = File::open(path)?;
        let end = archive_end(&mut file)?;
        if end < TRAILER {
            return Err(damaged("too short"));
        }
        file.seek(SeekFrom::Start(end - TRAILER))?;
        let mut trailer = [0u8; TRAILER as usize];
        file.read_exact(&mut trailer)?;
        if &trailer[..8] != MAGIC {
            return Err(damaged("no archive"));
        }
        let word = |i: usize| u64::from_le_bytes(trailer[i..i + 8].try_into().unwrap());
        let (offset, len, exe_len) = (word(8), word(16), word(24));
        if offset + len > end || exe_len > offset || len > 64 << 20 {
            return Err(damaged("bad trailer"));
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut json = vec![0u8; len as usize];
        file.read_exact(&mut json)?;
        let index: Index = serde_json::from_slice(&json).map_err(|e| damaged(format!("index: {e}")))?;
        Ok(Archive { file: path.to_path_buf(), exe_len, index })
    }

    /// Whether the files to install have Remoteman Host (`app\`).
    pub fn has_app(&self) -> bool {
        self.index.payload.iter().any(|e| e.path.eq_ignore_ascii_case(r"app\remoteman-host-app.exe"))
    }

    /// The bare exe, as `out`.
    pub fn write_exe(&self, out: &Path) -> io::Result<()> {
        let mut from = File::open(&self.file)?.take(self.exe_len);
        let mut to = BufWriter::new(File::create(out)?);
        io::copy(&mut from, &mut to)?;
        to.flush()
    }

    /// Whether the files to install have the uninstaller among them, made and signed at release.
    pub fn carries_uninstaller(&self) -> bool {
        self.index.payload.iter().any(|e| e.path.eq_ignore_ascii_case(UNINSTALLER))
    }

    /// The uninstaller: the exe, the stream with the runtime, and an index with only that.
    pub fn write_uninstaller(&self, out: &Path) -> io::Result<()> {
        let mut source = File::open(&self.file)?;
        let mut to = BufWriter::new(File::create(out)?);
        let mut program = Vec::new();
        (&mut source).take(self.exe_len).read_to_end(&mut program)?;
        // A signed installer's header says where its signature is, which this file doesn't have.
        if let Some((at, offset, size)) = signature_entry(&program[..program.len().min(4096)])
            && (offset != 0 || size != 0)
        {
            program[at..at + 8].fill(0);
        }
        to.write_all(&program)?;
        let needed: std::collections::HashSet<&str> = self.index.ui.iter().map(|e| e.sha256.as_str()).collect();
        let mut streams = Vec::new();
        let mut at = self.exe_len;
        for stream in &self.index.streams {
            if !stream.blobs.iter().any(|b| needed.contains(b.sha256.as_str())) {
                continue;
            }
            source.seek(SeekFrom::Start(stream.offset))?;
            let copied = io::copy(&mut (&mut source).take(stream.packed), &mut to)?;
            if copied != stream.packed {
                return Err(damaged("a stream is cut short"));
            }
            streams.push(Stream { offset: at, packed: stream.packed, blobs: stream.blobs.clone() });
            at += stream.packed;
        }
        let index = Index { version: self.index.version.clone(), streams, ui: self.index.ui.clone(), payload: Vec::new() };
        finish(&mut to, at, &index, self.exe_len)?;
        to.flush()
    }

    /// Unpacks `entries` under `dest`, checking each against its SHA-256. `each` hears each
    /// file's path as it is written.
    pub fn unpack(&self, entries: &[Entry], dest: &Path, each: &mut dyn FnMut(&str)) -> io::Result<Vec<Unpacked>> {
        // Where each wanted blob goes.
        let mut wanted: HashMap<&str, Vec<&Entry>> = HashMap::new();
        for e in entries {
            wanted.entry(e.sha256.as_str()).or_default().push(e);
        }
        let mut done = Vec::new();
        let mut source = File::open(&self.file)?;
        for stream in &self.index.streams {
            let last = stream.blobs.iter().rposition(|b| wanted.contains_key(b.sha256.as_str()));
            let Some(last) = last else { continue };
            source.seek(SeekFrom::Start(stream.offset))?;
            let packed = BufReader::with_capacity(1 << 20, (&mut source).take(stream.packed));
            let mut xz = XzReader::new(packed, false);
            for blob in &stream.blobs[..=last] {
                let mut part = (&mut xz).take(blob.size);
                match wanted.get(blob.sha256.as_str()) {
                    None => {
                        let skipped = io::copy(&mut part, &mut io::sink())?;
                        if skipped != blob.size {
                            return Err(damaged("a stream is cut short"));
                        }
                    }
                    Some(paths) => {
                        let first = safe_join(dest, &paths[0].path)?;
                        each(&paths[0].path);
                        let (size, sha) = write_checked(&mut part, &first)?;
                        if size != blob.size || sha != blob.sha256 {
                            let _ = std::fs::remove_file(&first);
                            return Err(damaged(format!("{} does not match", paths[0].path)));
                        }
                        done.push(Unpacked { path: first.clone(), size, sha256: sha.clone() });
                        for other in &paths[1..] {
                            let to = safe_join(dest, &other.path)?;
                            each(&other.path);
                            if let Some(parent) = to.parent() {
                                std::fs::create_dir_all(parent)?;
                            }
                            retry(|| std::fs::copy(&first, &to).map(|_| ()), &to)?;
                            done.push(Unpacked { path: to, size, sha256: sha.clone() });
                        }
                    }
                }
            }
        }
        if done.len() != entries.len() {
            return Err(damaged(format!("{} of {} files found", done.len(), entries.len())));
        }
        Ok(done)
    }
}

/// Joins a relative archive entry path onto `dest`, rejecting absolute paths, drive prefixes,
/// and parent-directory (`..`) traversal components (Zip-Slip).
fn safe_join(dest: &Path, entry: &str) -> io::Result<PathBuf> {
    use std::path::Component;
    if entry.is_empty() || entry.contains('\0') {
        return Err(damaged("empty or invalid archive entry path"));
    }
    let rel = Path::new(entry);
    let mut out = dest.to_path_buf();
    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                has_normal = true;
                out.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(damaged(format!("unsafe archive path: {entry}")));
            }
        }
    }
    if !has_normal {
        return Err(damaged(format!("unsafe archive path: {entry}")));
    }
    Ok(out)
}

/// Writes `from` to `path` (making its folder), returning its size and SHA-256.
fn write_checked(from: &mut dyn Read, path: &Path) -> io::Result<(u64, String)> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = retry(|| File::create(path), path)?;
    let mut to = BufWriter::with_capacity(1 << 20, file);
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = from.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        to.write_all(&buffer[..n]).map_err(|e| in_path(e, path))?;
        size += n as u64;
    }
    to.flush().map_err(|e| in_path(e, path))?;
    Ok((size, hex(&hash.finalize())))
}

/// A file that is held open for a moment (an antivirus scanning it) is tried again for a few
/// seconds before the error is given, naming the file.
fn retry<T>(mut f: impl FnMut() -> io::Result<T>, path: &Path) -> io::Result<T> {
    let mut tries = 0;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if tries < 15 && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(e) => return Err(in_path(e, path)),
        }
    }
}

fn in_path(e: io::Error, path: &Path) -> io::Error {
    let what = match e.raw_os_error() {
        Some(32 | 33) => "it is in use by another program".to_string(),
        Some(5) => "access is denied".to_string(),
        _ => e.to_string(),
    };
    io::Error::new(e.kind(), format!("{}: {what}", path.display()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A file's size and SHA-256, read back from the disk.
pub fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    let mut file = BufReader::with_capacity(1 << 20, File::open(path)?);
    let mut hash = Sha256::new();
    let size = io::copy(&mut file, &mut HashWriter(&mut hash))?;
    Ok((size, hex(&hash.finalize())))
}

struct HashWriter<'a>(&'a mut Sha256);
impl Write for HashWriter<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Where a program's header keeps the certificate table's entry (its fifth directory: a file
/// offset and a size, 4 bytes each), with the entry as it is. `head` is the file's start; `None`
/// if it isn't a program's.
fn signature_entry(head: &[u8]) -> Option<(usize, u32, u32)> {
    let u16_at = |i: usize| head.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |i: usize| head.get(i..i + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let pe = u32_at(0x3c)? as usize;
    if head.get(pe..pe + 4) != Some(b"PE\0\0") {
        return None;
    }
    let optional = pe + 24;
    let directories = match u16_at(optional)? {
        0x20b => optional + 112,
        0x10b => optional + 96,
        _ => return None,
    };
    let at = directories + 4 * 8;
    Some((at, u32_at(at)?, u32_at(at + 4)?))
}

/// Where the archive ends: the end of the file, or where a code signature appended to it starts.
fn archive_end(file: &mut File) -> io::Result<u64> {
    let len = file.metadata()?.len();
    let mut head = vec![0u8; 4096.min(len as usize)];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut head)?;
    match signature_entry(&head) {
        Some((_, offset, size)) if offset != 0 && size != 0 && offset as u64 + size as u64 == len => Ok(offset as u64),
        _ => Ok(len),
    }
}

/// `--pack --uninstaller`: the uninstaller of the bare program `exe`, as an install would write
/// it, for a release to sign and carry in the payload as [`UNINSTALLER`].
pub fn pack_uninstaller(exe: &Path, version: &str, out: &Path) -> io::Result<u64> {
    let program = std::fs::read(exe)?;
    let mut to = BufWriter::new(File::create(out)?);
    to.write_all(&program)?;
    let index = Index { version: version.to_string(), streams: Vec::new(), ui: Vec::new(), payload: Vec::new() };
    finish(&mut to, program.len() as u64, &index, program.len() as u64)?;
    to.flush()?;
    Ok(to.get_ref().metadata()?.len())
}

/// The index, the padding and the trailer, after the streams (written up to `at`).
fn finish(to: &mut dyn Write, at: u64, index: &Index, exe_len: u64) -> io::Result<()> {
    let json = serde_json::to_vec(index).map_err(io::Error::other)?;
    to.write_all(&json)?;
    let end = at + json.len() as u64;
    let pad = (8 - (end + TRAILER) % 8) % 8;
    to.write_all(&vec![0u8; pad as usize])?;
    to.write_all(MAGIC)?;
    to.write_all(&at.to_le_bytes())?;
    to.write_all(&(json.len() as u64).to_le_bytes())?;
    to.write_all(&exe_len.to_le_bytes())?;
    Ok(())
}

// ---- Packing (the build) ----

/// Every file under `root`, relative, with backslashes.
fn files_under(root: &Path) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('/', "\\");
                out.push(rel);
            }
        }
    }
    out.sort();
    Ok(out)
}

pub struct PackReport {
    pub exe: u64,
    /// Per stream: files, bytes before, bytes packed.
    pub streams: Vec<(usize, u64, u64)>,
    pub total: u64,
    pub ui_files: usize,
    pub payload_files: usize,
    pub payload_bytes: u64,
}

/// Packs `payload` (the install folder's files) onto `exe`, as `out`, and `runtime`, files the
/// pages need beside them, if any (none since the pages are GPUI's; an older build's Windows App
/// Runtime was).
/// A blob to pack: its size, a file that has it, and that file's name.
type Source = (u64, PathBuf, String);

pub fn pack(exe: &Path, runtime: Option<&Path>, payload: &Path, version: &str, out: &Path) -> io::Result<PackReport> {
    let mut blobs: BTreeMap<String, Source> = BTreeMap::new(); // by SHA-256
    let mut collect = |root: &Path| -> io::Result<Vec<Entry>> {
        let mut entries = Vec::new();
        for rel in files_under(root)? {
            let path = root.join(&rel);
            let (size, sha) = hash_file(&path)?;
            let name = rel.rsplit('\\').next().unwrap_or(&rel).to_ascii_lowercase();
            blobs.entry(sha.clone()).or_insert((size, path, name));
            entries.push(Entry { path: rel, sha256: sha });
        }
        Ok(entries)
    };
    let ui = match runtime {
        Some(runtime) => collect(runtime)?,
        None => Vec::new(),
    };
    let payload_entries = collect(payload)?;
    // What the product can't be installed without: the host's setup.ps1, the viewer's program.
    let needed = match crate::product() {
        crate::Product::Host => "setup.ps1",
        crate::Product::Viewer => "remoteman.exe",
    };
    if !payload_entries.iter().any(|e| e.path.eq_ignore_ascii_case(needed)) {
        return Err(io::Error::other(format!("{} has no {needed}", payload.display())));
    }
    let in_ui: std::collections::HashSet<&str> = ui.iter().map(|e| e.sha256.as_str()).collect();
    // Alike files together: by name, then by where they come from.
    let mut order: Vec<(&String, &Source)> = blobs.iter().collect();
    order.sort_by(|a, b| (&a.1.2, &a.1.1).cmp(&(&b.1.2, &b.1.1)));
    let groups: [Vec<(&String, &Source)>; 2] = [
        order.iter().filter(|(sha, _)| in_ui.contains(sha.as_str())).cloned().collect(),
        order.iter().filter(|(sha, _)| !in_ui.contains(sha.as_str())).cloned().collect(),
    ];

    let exe_bytes = std::fs::read(exe)?;
    // An exe that already carries an archive is cut back to the bare exe.
    let exe_len = match Archive::open(exe) {
        Ok(a) => a.exe_len,
        Err(_) => exe_bytes.len() as u64,
    };
    let mut to = BufWriter::new(File::create(out)?);
    to.write_all(&exe_bytes[..exe_len as usize])?;
    let mut at = exe_len;
    let mut streams = Vec::new();
    let mut report = Vec::new();
    for group in groups {
        if group.is_empty() {
            continue;
        }
        let total: u64 = group.iter().map(|(_, b)| b.0).sum();
        let mut options = XzOptions::with_preset(9);
        options.prepend_pre_filter(FilterType::BcjX86, 0);
        let mut counter = Counter { inner: &mut to, count: 0 };
        let mut xz = XzWriter::new(&mut counter, options)?;
        let mut list = Vec::new();
        for (sha, (size, path, _)) in &group {
            let copied = io::copy(&mut BufReader::new(File::open(path)?), &mut xz)?;
            if copied != *size {
                return Err(io::Error::other(format!("{} changed while it was packed", path.display())));
            }
            list.push(Blob { sha256: (*sha).clone(), size: *size });
        }
        xz.finish()?;
        let packed = counter.count;
        streams.push(Stream { offset: at, packed, blobs: list });
        report.push((group.len(), total, packed));
        at += packed;
    }
    let index = Index { version: version.to_string(), streams, ui: ui.clone(), payload: payload_entries.clone() };
    finish(&mut to, at, &index, exe_len)?;
    to.flush()?;
    drop(to);
    // Read back, as the installer will.
    let check = Archive::open(out)?;
    if check.index.payload.len() != payload_entries.len() {
        return Err(io::Error::other("the packed file doesn't read back"));
    }
    let payload_bytes = payload_entries.iter().map(|e| blobs[&e.sha256].0).sum();
    Ok(PackReport {
        exe: exe_len,
        streams: report,
        total: std::fs::metadata(out)?.len(),
        ui_files: ui.len(),
        payload_files: payload_entries.len(),
        payload_bytes,
    })
}

struct Counter<'a, W: Write> {
    inner: &'a mut W,
    count: u64,
}
impl<W: Write> Write for Counter<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(b)?;
        self.count += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// `--pack`: the build's command. Prints what went where.
pub fn pack_command(args: &crate::Args) -> i32 {
    crate::system::attach_console();
    let exe = std::env::current_exe().expect("this exe");
    if args.uninstaller {
        let (Some(version), Some(out)) = (&args.version, &args.out) else {
            println!("usage: {} --pack --uninstaller --version V --out FILE", crate::product().setup_name());
            return 2;
        };
        return match pack_uninstaller(&exe, version, out) {
            Ok(bytes) => {
                println!("the uninstaller, {}: {bytes} bytes", out.display());
                0
            }
            Err(e) => {
                println!("making the uninstaller failed: {e}");
                1
            }
        };
    }
    let (Some(payload), Some(version), Some(out)) = (&args.payload, &args.version, &args.out) else {
        println!("usage: {} --pack [--runtime DIR] --payload DIR --version V --out FILE", crate::product().setup_name());
        return 2;
    };
    let started = std::time::Instant::now();
    match pack(&exe, args.runtime.as_deref(), payload, version, out) {
        Ok(r) => {
            let mb = |b: u64| b as f64 / 1_048_576.0;
            println!("packed {} in {:.0} s: {:.1} MB ({} bytes)", out.display(), started.elapsed().as_secs_f64(), mb(r.total), r.total);
            println!("  the program: {:.1} MB", mb(r.exe));
            let names: &[&str] = if r.ui_files > 0 { &["the files the pages need (carried once)", "the rest of the files to install"] } else { &["the files to install"] };
            for (i, (files, bytes, packed)) in r.streams.iter().enumerate() {
                println!("  {}: {files} files, {:.1} MB packed into {:.1} MB", names.get(i).unwrap_or(&"more"), mb(*bytes), mb(*packed));
            }
            println!("  {} runtime files for the pages; {} files to install, {:.1} MB", r.ui_files, r.payload_files, mb(r.payload_bytes));
            0
        }
        Err(e) => {
            println!("packing failed: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(root: &Path, files: &[(&str, &[u8])]) {
        for (path, bytes) in files {
            let p = root.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        }
    }

    /// A program's start with a certificate table entry at `offset`, `size`: enough of a header
    /// for [`signature_entry`].
    fn program(offset: u32, size: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 512];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        bytes[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
        let table = 0x98 + 112 + 4 * 8;
        bytes[table..table + 4].copy_from_slice(&offset.to_le_bytes());
        bytes[table + 4..table + 8].copy_from_slice(&size.to_le_bytes());
        bytes
    }

    /// A release's uninstaller is made from the bare program, signed, and carried in the payload:
    /// it reads back as an uninstaller before and after a signature is appended to it, and the
    /// installer that carries it says so.
    #[test]
    fn a_carried_uninstaller_reads_back_signed() {
        let dir = std::env::temp_dir().join(format!("rm-archive-carried-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("payload")).unwrap();
        std::fs::write(dir.join("stub.exe"), program(0, 0)).unwrap();
        let carried = dir.join("payload").join(UNINSTALLER);
        let len = pack_uninstaller(&dir.join("stub.exe"), "9.9.9", &carried).unwrap();
        assert_eq!(len % 8, 0, "a signature is appended with nothing before it");
        let bare = Archive::open(&carried).unwrap();
        assert_eq!((bare.index.version.as_str(), bare.index.payload.len(), bare.index.ui.len()), ("9.9.9", 0, 0));

        // Signed: the signature after everything, the header naming it.
        let mut bytes = std::fs::read(&carried).unwrap();
        let (at, _, _) = signature_entry(&bytes).unwrap();
        bytes[at..at + 4].copy_from_slice(&(len as u32).to_le_bytes());
        bytes[at + 4..at + 8].copy_from_slice(&1024u32.to_le_bytes());
        bytes.extend_from_slice(&[0xa5u8; 1024]);
        std::fs::write(&carried, &bytes).unwrap();
        let signed = Archive::open(&carried).unwrap();
        assert_eq!(signed.index.version, "9.9.9");
        assert!(signed.index.payload.is_empty());

        tree(&dir.join("payload"), &[("setup.ps1", b"param()"), ("remoteman.exe", b"viewer")]);
        let out = dir.join("setup.exe");
        pack(&dir.join("stub.exe"), None, &dir.join("payload"), "9.9.9", &out).unwrap();
        let archive = Archive::open(&out).unwrap();
        assert!(archive.carries_uninstaller());
        archive.unpack(&archive.index.payload, &dir.join("into"), &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(dir.join("into").join(UNINSTALLER)).unwrap(), bytes);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The uninstaller an install writes from a signed installer doesn't name the installer's
    /// signature, which it doesn't have.
    #[test]
    fn a_written_uninstaller_names_no_signature() {
        let dir = std::env::temp_dir().join(format!("rm-archive-written-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        tree(&dir.join("payload"), &[("setup.ps1", b"param()"), ("remoteman.exe", b"viewer")]);
        std::fs::write(dir.join("stub.exe"), program(0, 0)).unwrap();
        let out = dir.join("setup.exe");
        pack(&dir.join("stub.exe"), None, &dir.join("payload"), "9.9.9", &out).unwrap();
        let mut bytes = std::fs::read(&out).unwrap();
        let (at, _, _) = signature_entry(&bytes).unwrap();
        let end = bytes.len() as u32;
        bytes[at..at + 4].copy_from_slice(&end.to_le_bytes());
        bytes[at + 4..at + 8].copy_from_slice(&1024u32.to_le_bytes());
        bytes.extend_from_slice(&[0xa5u8; 1024]);
        std::fs::write(&out, &bytes).unwrap();

        let signed = Archive::open(&out).unwrap();
        assert_eq!(signed.index.payload.len(), 2);
        let uninstaller = dir.join(UNINSTALLER);
        signed.write_uninstaller(&uninstaller).unwrap();
        let written = std::fs::read(&uninstaller).unwrap();
        assert_eq!(signature_entry(&written), Some((at, 0, 0)));
        assert!(Archive::open(&uninstaller).unwrap().index.payload.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn packs_unpacks_and_carries_shared_files_once() {
        let dir = std::env::temp_dir().join(format!("rm-archive-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        tree(&dir.join("runtime"), &[("a.dll", &shared), (r"en-us\a.dll.mui", b"strings")]);
        tree(&dir.join("payload"), &[("setup.ps1", b"param()"), ("host.exe", b"host"), (r"app\a.dll", &shared), (r"app\remoteman-host-app.exe", b"app")]);
        tree(&dir, &[("stub.exe", b"MZ not really an exe")]);
        let out = dir.join("setup.exe");
        let report = pack(&dir.join("stub.exe"), Some(&dir.join("runtime")), &dir.join("payload"), "9.9.9", &out).unwrap();
        // The shared DLL is in the runtime's stream only.
        assert_eq!(report.streams.len(), 2);
        assert_eq!(report.streams[0].0, 2);
        assert_eq!(report.streams[1].0, 3);
        assert_eq!(std::fs::metadata(&out).unwrap().len() % 8, 0);

        let archive = Archive::open(&out).unwrap();
        assert_eq!(archive.index.version, "9.9.9");
        assert!(archive.has_app());
        assert_eq!(archive.exe_len, b"MZ not really an exe".len() as u64);
        let unpacked = archive.unpack(&archive.index.payload, &dir.join("into"), &mut |_| {}).unwrap();
        assert_eq!(unpacked.len(), 4);
        assert_eq!(std::fs::read(dir.join(r"into\app\a.dll")).unwrap(), shared);
        assert_eq!(std::fs::read(dir.join(r"into\setup.ps1")).unwrap(), b"param()");

        let uninstaller = dir.join("uninstall.exe");
        archive.write_uninstaller(&uninstaller).unwrap();
        let small = Archive::open(&uninstaller).unwrap();
        assert!(small.index.payload.is_empty());
        assert_eq!(small.index.streams.len(), 1);
        small.unpack(&small.index.ui, &dir.join("ui"), &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(dir.join(r"ui\en-us\a.dll.mui")).unwrap(), b"strings");
        archive.write_exe(&dir.join("bare.exe")).unwrap();
        assert_eq!(std::fs::read(dir.join("bare.exe")).unwrap(), b"MZ not really an exe");
        assert!(!archive.carries_uninstaller());

        // A byte changed in a stream is found.
        let mut bytes = std::fs::read(&out).unwrap();
        let at = archive.index.streams[1].offset as usize + 40;
        bytes[at] ^= 0x55;
        std::fs::write(&out, &bytes).unwrap();
        let damaged = Archive::open(&out).unwrap();
        assert!(damaged.unpack(&damaged.index.payload, &dir.join("into2"), &mut |_| {}).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
