//! PipeWire's explicit sync, the consumer's half: a frame comes with two DRM timeline syncobjs
//! (as fds in the buffer's second and third data) and a point on each. The picture may be read
//! once the acquire point is signalled, and the compositor may draw into the buffer again once
//! we signal the release point.
//!
//! Mutter 51.2 shares DMA-BUFs with modifiers on NVIDIA only with a client that does this ("pw_stream
//! does not use explicit sync, falling back to shared memory buffers"), and offers nothing else
//! this crate takes: without it the picture never started. KWin doesn't ask for it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;

use anyhow::{Context, Result, bail};

/// `_IOWR('d', nr, size)`.
const fn iowr(nr: u32, size: usize) -> libc::c_ulong {
    ((3u32 << 30) | ((size as u32) << 16) | ((b'd' as u32) << 8) | nr) as libc::c_ulong
}

#[repr(C)]
struct SyncobjHandle {
    handle: u32,
    flags: u32,
    fd: i32,
    pad: u32,
}

#[repr(C)]
struct SyncobjDestroy {
    handle: u32,
    pad: u32,
}

/// `drm_syncobj_timeline_wait` as it was before `deadline_nsec` (the kernel takes the shorter one).
#[repr(C)]
struct TimelineWait {
    handles: u64,
    points: u64,
    timeout_nsec: i64,
    count_handles: u32,
    flags: u32,
    first_signaled: u32,
    pad: u32,
}

#[repr(C)]
struct TimelineArray {
    handles: u64,
    points: u64,
    count_handles: u32,
    flags: u32,
}

const SYNCOBJ_DESTROY: libc::c_ulong = iowr(0xC0, size_of::<SyncobjDestroy>());
const SYNCOBJ_FD_TO_HANDLE: libc::c_ulong = iowr(0xC2, size_of::<SyncobjHandle>());
const SYNCOBJ_TIMELINE_WAIT: libc::c_ulong = iowr(0xCA, size_of::<TimelineWait>());
const SYNCOBJ_TIMELINE_SIGNAL: libc::c_ulong = iowr(0xCD, size_of::<TimelineArray>());
/// Wait for the point to be submitted as well as signalled (it may not be submitted yet).
const WAIT_FOR_SUBMIT: u32 = 1 << 1;

/// Upper bound on cached DRM syncobj handles per stream (PipeWire pools typically use 2–8
/// buffers, i.e. 4–16 syncobj fds). Protects against unbounded growth if a compositor ever
/// hands out transient fds without removing buffers.
const MAX_CACHED_HANDLES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SyncobjKey {
    dev: u64,
    fd: i32,
    ino: u64,
}

#[derive(Debug, Clone, Copy)]
struct CacheEntry {
    handle: u32,
    last_used: u64,
}

/// Bounded LRU cache mapping `(drm_dev, syncobj_fd, st_ino)` -> imported DRM syncobj handle so
/// steady-state frames execute only `TIMELINE_WAIT` + `TIMELINE_SIGNAL` (2 ioctls/frame instead
/// of 6), while protecting against aliasing if a numeric fd is closed and reused outside
/// `remove_buffer`.
struct HandleCache {
    cap: usize,
    tick: u64,
    entries: HashMap<SyncobjKey, CacheEntry>,
}

impl HandleCache {
    fn new(cap: usize) -> Self {
        Self { cap: cap.max(1), tick: 0, entries: HashMap::new() }
    }

    fn get(&mut self, key: SyncobjKey) -> Option<u32> {
        self.tick = self.tick.wrapping_add(1);
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = self.tick;
        Some(entry.handle)
    }

    /// Insert `handle` for `key`, returning any evicted or replaced DRM handle that the caller
    /// must destroy via `SYNCOBJ_DESTROY`.
    ///
    /// If a stale entry exists for the same `(dev, fd)` with a different `ino` (meaning the
    /// numeric fd was closed and reassigned to a new syncobj), that stale entry is evicted first
    /// rather than evicting a live peer fd.
    fn insert(&mut self, key: SyncobjKey, handle: u32) -> Option<u32> {
        self.tick = self.tick.wrapping_add(1);
        if let Some(prev) = self.entries.insert(key, CacheEntry { handle, last_used: self.tick }) {
            return (prev.handle != handle).then_some(prev.handle);
        }
        if let Some(&stale_key) = self
            .entries
            .keys()
            .find(|k| k.dev == key.dev && k.fd == key.fd && k.ino != key.ino)
        {
            return self.entries.remove(&stale_key).map(|e| e.handle);
        }
        if self.entries.len() > self.cap {
            if let Some((&oldest_key, _)) = self
                .entries
                .iter()
                .filter(|&(k, _)| *k != key)
                .min_by_key(|(_, e)| e.last_used)
            {
                return self.entries.remove(&oldest_key).map(|e| e.handle);
            }
        }
        None
    }

    fn remove(&mut self, key: SyncobjKey) -> Option<u32> {
        self.entries.remove(&key).map(|e| e.handle)
    }

    /// Remove all entries for `(dev, fd)` regardless of `ino` (safe even if `fd` is already closed).
    fn remove_fd(&mut self, dev: u64, fd: i32) -> Vec<u32> {
        let mut removed = Vec::new();
        self.entries.retain(|k, e| {
            if k.dev == dev && k.fd == fd {
                removed.push(e.handle);
                false
            } else {
                true
            }
        });
        removed
    }

    fn drain_handles(&mut self) -> Vec<u32> {
        self.entries.drain().map(|(_, e)| e.handle).collect()
    }
}

/// Read `st_ino` for an open file descriptor via `fstat` (~50 ns) to guard against numeric fd reuse.
fn fd_ino(fd: i32) -> std::io::Result<u64> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `stat` is a valid out-pointer to `libc::stat`; `fstat` initializes it on success.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fstat` returned 0, so `stat` is fully initialized.
    #[allow(clippy::unnecessary_cast)]
    Ok(unsafe { stat.assume_init().st_ino as u64 })
}

/// A DRM device to turn syncobj fds into handles on. Any render node will do: a syncobj fd can
/// be imported into any DRM device. Imported handles are cached per `(dev, fd, st_ino)` and
/// destroyed on buffer removal, stream format renegotiation, LRU eviction, or drop.
pub struct Syncobjs {
    drm: OwnedFd,
    dev: u64,
    cache: RefCell<HandleCache>,
}

impl Syncobjs {
    pub fn open() -> Result<Self> {
        for n in 128..136 {
            if let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(format!("/dev/dri/renderD{n}")) {
                let dev = f.metadata().map(|m| m.rdev()).unwrap_or(n as u64);
                return Ok(Self { drm: f.into(), dev, cache: RefCell::new(HandleCache::new(MAX_CACHED_HANDLES)) });
            }
        }
        bail!("no DRM render node to wait on the compositor's syncobjs")
    }

    fn ioctl<T>(&self, request: libc::c_ulong, arg: &mut T) -> std::io::Result<()> {
        loop {
            // SAFETY: `arg` is the struct this request takes, and lives through the call.
            let r = unsafe { libc::ioctl(self.drm.as_raw_fd(), request, arg as *mut T) };
            if r == 0 {
                return Ok(());
            }
            let e = std::io::Error::last_os_error();
            if !matches!(e.raw_os_error(), Some(libc::EINTR) | Some(libc::EAGAIN)) {
                return Err(e);
            }
        }
    }

    fn import_fd(&self, fd: i32) -> Result<u32> {
        let mut h = SyncobjHandle { handle: 0, flags: 0, fd, pad: 0 };
        self.ioctl(SYNCOBJ_FD_TO_HANDLE, &mut h).context("import the syncobj")?;
        Ok(h.handle)
    }

    fn destroy_handle(&self, handle: u32) {
        let mut d = SyncobjDestroy { handle, pad: 0 };
        let _ = self.ioctl(SYNCOBJ_DESTROY, &mut d);
    }

    /// Evict and destroy any cached handle for `fd` (called when PipeWire removes a buffer).
    pub fn evict(&self, fd: i32) {
        if fd < 0 {
            return;
        }
        let evicted = self.cache.borrow_mut().remove_fd(self.dev, fd);
        for handle in evicted {
            self.destroy_handle(handle);
        }
    }

    /// Destroy and forget all cached handles (called on stream format renegotiation and drop).
    pub fn clear(&self) {
        let handles = self.cache.borrow_mut().drain_handles();
        for handle in handles {
            self.destroy_handle(handle);
        }
    }

    /// Run `f` with `fd`'s cached DRM syncobj handle, importing once on first use and retrying
    /// once with a fresh import if a cached handle became stale (`ENOENT` / `EINVAL`).
    fn with_handle<R>(&self, fd: i32, mut f: impl FnMut(u32) -> std::io::Result<R>) -> Result<R> {
        if fd < 0 {
            bail!("invalid syncobj fd {fd}");
        }
        let ino = fd_ino(fd).context("stat the syncobj")?;
        let key = SyncobjKey { dev: self.dev, fd, ino };
        let cached = self.cache.borrow_mut().get(key);
        let (handle, from_cache) = match cached {
            Some(h) => (h, true),
            None => {
                let h = self.import_fd(fd)?;
                let evicted = self.cache.borrow_mut().insert(key, h);
                if let Some(old) = evicted {
                    self.destroy_handle(old);
                }
                (h, false)
            }
        };
        match f(handle) {
            Ok(r) => Ok(r),
            Err(e) if from_cache && matches!(e.raw_os_error(), Some(libc::ENOENT | libc::EINVAL)) => {
                // Defensive recovery if a compositor replaced a syncobj fd without `remove_buffer`.
                let removed = self.cache.borrow_mut().remove(key);
                if let Some(old) = removed {
                    self.destroy_handle(old);
                }
                let ino = fd_ino(fd).context("stat the syncobj")?;
                let key = SyncobjKey { dev: self.dev, fd, ino };
                let fresh = self.import_fd(fd)?;
                let evicted = self.cache.borrow_mut().insert(key, fresh);
                if let Some(old) = evicted {
                    self.destroy_handle(old);
                }
                Ok(f(fresh)?)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Wait until `point` on `fd`'s timeline is signalled, at most `timeout`.
    pub fn wait(&self, fd: i32, point: u64, timeout: std::time::Duration) -> Result<()> {
        self.with_handle(fd, |handle| {
            let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: a valid timespec to write into.
            unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
            // The timeout is a time on the monotonic clock, not a length. (time_t is 32 bits on
            // some systems.)
            #[allow(clippy::unnecessary_cast)]
            let deadline = now.tv_sec as i64 * 1_000_000_000 + now.tv_nsec as i64 + timeout.as_nanos() as i64;
            let (handles, points) = ([handle], [point]);
            let mut w = TimelineWait { handles: handles.as_ptr() as u64, points: points.as_ptr() as u64, timeout_nsec: deadline, count_handles: 1, flags: WAIT_FOR_SUBMIT, first_signaled: 0, pad: 0 };
            self.ioctl(SYNCOBJ_TIMELINE_WAIT, &mut w)
        })
        .context("wait for the compositor to finish the picture")
    }

    /// Signal `point` on `fd`'s timeline.
    pub fn signal(&self, fd: i32, point: u64) -> Result<()> {
        self.with_handle(fd, |handle| {
            let (handles, points) = ([handle], [point]);
            let mut s = TimelineArray { handles: handles.as_ptr() as u64, points: points.as_ptr() as u64, count_handles: 1, flags: 0 };
            self.ioctl(SYNCOBJ_TIMELINE_SIGNAL, &mut s)
        })
        .context("give the buffer back to the compositor")
    }
}

impl Drop for Syncobjs {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_cache_hits_evicts_lru_guards_fd_reuse_and_drains() {
        let dev = 226 << 8 | 128;
        let mut cache = HandleCache::new(3);
        let k = |fd, ino| SyncobjKey { dev, fd, ino };

        assert_eq!(cache.get(k(10, 1000)), None);
        assert_eq!(cache.insert(k(10, 1000), 100), None);
        assert_eq!(cache.insert(k(11, 1001), 101), None);
        assert_eq!(cache.insert(k(12, 1002), 102), None);

        // Numeric fd 10 reused with a new inode must miss (never alias handle 100) and evict
        // the stale `(dev, 10, 1000)` entry instead of evicting a live peer fd.
        assert_eq!(cache.get(k(10, 2000)), None);
        assert_eq!(cache.insert(k(10, 2000), 200), Some(100));
        assert_eq!(cache.get(k(10, 1000)), None);
        assert_eq!(cache.get(k(10, 2000)), Some(200));
        assert_eq!(cache.get(k(11, 1001)), Some(101));
        assert_eq!(cache.get(k(12, 1002)), Some(102));

        // Reuse fd 10 and fd 12 so fd 11 becomes least recently used.
        assert_eq!(cache.get(k(10, 2000)), Some(200));
        assert_eq!(cache.get(k(12, 1002)), Some(102));

        // Inserting fd 13 evicts fd 11 (handle 101).
        assert_eq!(cache.insert(k(13, 1003), 103), Some(101));
        assert_eq!(cache.get(k(11, 1001)), None);
        assert_eq!(cache.get(k(10, 2000)), Some(200));
        assert_eq!(cache.get(k(13, 1003)), Some(103));

        // Explicit removal by `(dev, fd)` works without needing `fstat` (e.g. closed fd).
        assert_eq!(cache.remove_fd(dev, 10), vec![200]);
        assert_eq!(cache.remove_fd(dev, 10), Vec::<u32>::new());
        assert_eq!(cache.remove(k(10, 2000)), None);

        // Drain returns all remaining handles for Drop / Format reset.
        let mut rest = cache.drain_handles();
        rest.sort();
        assert_eq!(rest, vec![102, 103]);
        assert!(cache.drain_handles().is_empty());

        // `fd_ino` reads a real open descriptor's inode and rejects invalid descriptors.
        let file = std::fs::File::open("/dev/null").unwrap();
        assert!(fd_ino(file.as_raw_fd()).is_ok());
        assert!(fd_ino(-1).is_err());
    }
}
