//! PipeWire's explicit sync, the consumer's half: a frame comes with two DRM timeline syncobjs
//! (as fds in the buffer's second and third data) and a point on each. The picture may be read
//! once the acquire point is signalled, and the compositor may draw into the buffer again once
//! we signal the release point.
//!
//! Mutter 51.2 shares DMA-BUFs with modifiers on NVIDIA only with a client that does this ("pw_stream
//! does not use explicit sync, falling back to shared memory buffers"), and offers nothing else
//! this crate takes: without it the picture never started. KWin doesn't ask for it.

use std::os::fd::{AsRawFd, OwnedFd};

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

/// A DRM device to turn syncobj fds into handles on. Any render node will do: a syncobj fd can
/// be imported into any DRM device.
pub struct Syncobjs {
    drm: OwnedFd,
}

impl Syncobjs {
    pub fn open() -> Result<Self> {
        for n in 128..136 {
            if let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(format!("/dev/dri/renderD{n}")) {
                return Ok(Self { drm: f.into() });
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

    /// Run `f` with `fd`'s syncobj as a handle on our device, and let it go after.
    fn with_handle<R>(&self, fd: i32, f: impl FnOnce(u32) -> std::io::Result<R>) -> Result<R> {
        let mut h = SyncobjHandle { handle: 0, flags: 0, fd, pad: 0 };
        self.ioctl(SYNCOBJ_FD_TO_HANDLE, &mut h).context("import the syncobj")?;
        let r = f(h.handle);
        let mut d = SyncobjDestroy { handle: h.handle, pad: 0 };
        let _ = self.ioctl(SYNCOBJ_DESTROY, &mut d);
        Ok(r?)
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
