//! Exclusive Windows x64 writer shared with the standalone HID lab.

use super::regular::Protocol;
use anyhow::{Context, Result, ensure};
use std::mem::ManuallyDrop;
use std::sync::Mutex;
use windows::Win32::Foundation::{
    ERROR_IO_PENDING, ERROR_REVISION_MISMATCH, GENERIC_WRITE, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResultEx, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::{Owned, PCWSTR, w};

// windows/hid-driver/protocol.h.
const SUBMIT: u32 = 0x0022_A000;
const BEGIN: u32 = 0x0022_A004;
const HEARTBEAT: u32 = 0x0022_A008;
const INFO: u32 = 0x0022_A00C;
const SUBMIT_NKRO: u32 = 0x0022_A010;
const INFO_SIZE: usize = 32;

struct Request {
    input: [u8; 21],
    output: [u8; INFO_SIZE],
    bytes: u32,
    event: Owned<HANDLE>,
    ov: OVERLAPPED,
}

// Cancellation may outlive the 5 ms cleanup budget. Keep the allocation
// pinned and require the old event to signal before opening another writer.
struct Retired {
    event: HANDLE,
    request: ManuallyDrop<Box<Request>>,
}

// SAFETY: Only the owning allocation moves, never the overlapped buffers.
// The mutex protects ownership. The only permitted operation while pending
// is waiting on the independently copied handle value.
unsafe impl Send for Retired {}

static RETIRED: Mutex<Option<Retired>> = Mutex::new(None);

pub(crate) struct Device {
    writer: Option<(Owned<HANDLE>, Box<Request>)>,
}

// SAFETY: Both handles are process-local and exclusively owned. Only an
// idle request can move to another thread. Every operation requires &mut.
unsafe impl Send for Device {}

fn is_revision_mismatch(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<windows::core::Error>()
        .is_some_and(|e| e.code() == ERROR_REVISION_MISMATCH.to_hresult())
}

impl Device {
    pub(crate) fn open() -> Result<Self> {
        Self::begin(b"RMH2")
    }

    // Negotiate RMH4 on 0.1.0.5+ (using RM_HID_IOCTL_INFO when present to avoid
    // reopen churn), falling back cleanly to RMH3 then RMH2 on older drivers.
    pub(super) fn open_desktop() -> Result<(Self, Protocol)> {
        let mut device = Self::open_raw()?;
        if let Ok(info) = device.query_info() {
            let max_abi = u32::from_le_bytes([info[4], info[5], info[6], info[7]]);
            if max_abi >= 4 {
                device.command(BEGIN, b"RMH4").context("HID BEGIN RMH4")?;
                return Ok((device, Protocol::V4));
            }
        }
        drop(device);
        match Self::begin(b"RMH3") {
            Ok(device) => Ok((device, Protocol::V3)),
            Err(error) if is_revision_mismatch(&error) => {
                Self::open().map(|device| (device, Protocol::V2))
            }
            Err(error) => Err(error),
        }
    }

    fn open_raw() -> Result<Self> {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prior) = retired.as_ref() {
            // SAFETY: the previous Request owns this event until completion.
            ensure!(
                unsafe { WaitForSingleObject(prior.event, 0) } == WAIT_OBJECT_0,
                "previous HID request is still cancelling"
            );
            if let Some(done) = retired.take() {
                drop(ManuallyDrop::into_inner(done.request));
            }
        }
        // SAFETY: fixed endpoint, no sharing or inheritance. Each successful
        // open transfers a fresh handle to its sole owner.
        let file = unsafe {
            Owned::new(
                CreateFileW(
                    w!(r"\\.\RemotemanHidLab"),
                    GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    None,
                )
                .context("open RemotemanHidLab")?,
            )
        };
        drop(retired);
        // SAFETY: private, unnamed manual-reset event for this writer.
        let event = unsafe { Owned::new(CreateEventW(None, true, false, PCWSTR::null())?) };
        let request = Box::new(Request {
            input: [0; 21],
            output: [0; INFO_SIZE],
            bytes: 0,
            event,
            ov: OVERLAPPED::default(),
        });
        Ok(Self {
            writer: Some((file, request)),
        })
    }

    fn begin(magic: &[u8; 4]) -> Result<Self> {
        let mut device = Self::open_raw()?;
        device.command(BEGIN, magic).context("HID BEGIN")?;
        Ok(device)
    }

    fn query_info(&mut self) -> Result<[u8; INFO_SIZE]> {
        let mut out = [0u8; INFO_SIZE];
        self.ioctl_raw(INFO, &[], Some(&mut out), || Ok(()), || Ok(0))?;
        Ok(out)
    }

    pub(crate) fn submit(&mut self, report: [u8; 9]) -> Result<()> {
        self.command(SUBMIT, &report)
    }

    pub(crate) fn submit_nkro(&mut self, report: [u8; 21]) -> Result<()> {
        self.command(SUBMIT_NKRO, &report)
    }

    pub(crate) fn heartbeat(&mut self) -> Result<()> {
        self.command(HEARTBEAT, &[])
    }

    fn command(&mut self, code: u32, input: &[u8]) -> Result<()> {
        self.ioctl_raw(code, input, None, || Ok(()), || Ok(0))
            .map(|_| ())
    }

    // The lab checks its foreground window after preparation and supplies
    // the same QPC clock as for SendInput. The host samples no timestamps.
    #[allow(dead_code)]
    pub(crate) fn submit_timed(
        &mut self,
        report: [u8; 9],
        guard: impl FnOnce() -> Result<()>,
        qpc: impl Fn() -> Result<i64>,
    ) -> Result<(i64, i64, i64)> {
        self.ioctl_raw(SUBMIT, &report, None, guard, qpc)
    }

    fn ioctl_raw(
        &mut self,
        code: u32,
        input: &[u8],
        output: Option<&mut [u8; INFO_SIZE]>,
        guard: impl FnOnce() -> Result<()>,
        qpc: impl Fn() -> Result<i64>,
    ) -> Result<(i64, i64, i64)> {
        // Restore ownership only on success. Even a failed timing sample
        // can follow an accepted down, so never retry on this handle.
        let (file, mut request) = self.writer.take().context("HID writer closed")?;
        let event = *request.event;
        // SAFETY: the previous request has completed. Clear its signal
        // before relying on the event to confirm a future cancellation.
        unsafe { ResetEvent(event)? };
        request.ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        request.input[..input.len()].copy_from_slice(input);
        request.output = [0; INFO_SIZE];
        request.bytes = 0;
        guard()?;
        let submit = qpc()?;

        // Retain the allocation even if the clock unwinds during pending I/O.
        let mut request = ManuallyDrop::new(request);
        let buffers = request.as_mut();
        let ov = &raw mut buffers.ov;
        let bytes = &raw mut buffers.bytes;
        let data = (!input.is_empty()).then_some(buffers.input.as_ptr().cast());
        let expected_out = if output.is_some() { INFO_SIZE as u32 } else { 0 };
        let out_ptr = output
            .is_some()
            .then_some(buffers.output.as_mut_ptr().cast());
        // SAFETY: one operation at a time. All pointers refer to disjoint
        // fields of the stable allocation until completion is confirmed.
        let mut result = unsafe {
            DeviceIoControl(
                *file,
                code,
                data,
                input.len() as u32,
                out_ptr,
                expected_out,
                Some(bytes),
                Some(ov),
            )
        };
        let returned = qpc();
        let mut complete = None;
        if result
            .as_ref()
            .is_err_and(|e| e.code() == ERROR_IO_PENDING.to_hresult())
        {
            // SAFETY: same handle and OVERLAPPED, bounded non-alertable wait.
            result = unsafe { GetOverlappedResultEx(*file, ov, bytes, 20, false) };
            if let Err(error) = result {
                let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
                // SAFETY: cancellation may race completion. Only a confirmed
                // signal permits freeing the buffers and event on this path.
                unsafe {
                    let _ = CancelIoEx(*file, Some(ov));
                    drop(file);
                    if WaitForSingleObject(event, 5) == WAIT_OBJECT_0 {
                        drop(ManuallyDrop::into_inner(request));
                    } else {
                        *retired = Some(Retired { event, request });
                    }
                }
                return Err(error).context("HID report completion (20 ms limit)");
            }
            complete = Some(qpc());
        }
        let request = ManuallyDrop::into_inner(request);
        result?;
        let returned = returned?;
        let complete = complete.transpose()?.unwrap_or(returned);
        ensure!(request.bytes == expected_out, "unexpected HID output");
        if let Some(dst) = output {
            *dst = request.output;
        }
        self.writer = Some((file, request));
        Ok((submit, returned, complete))
    }
}
