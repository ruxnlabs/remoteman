//! NVDEC's pictures as DMA-BUFs, for the compositor to show as they are.
//!
//! NVDEC decodes into CUDA memory, which no compositor can take, and FFmpeg's Vulkan decoder on
//! NVIDIA makes pictures that can't leave the device. CUDA can't hand its memory out as a DMA-BUF
//! on most systems, and NVIDIA's Vulkan exports an allocation either to CUDA (an opaque file) or
//! as a DMA-BUF, never both. So each picture is copied twice, both times on the GPU: by CUDA from
//! the decoder into a staging buffer that Vulkan made and CUDA imported, then by Vulkan from
//! there into a buffer of a small pool exported as DMA-BUFs, which the compositor imports. A
//! picture is two planes, linear, as NV12 or P010; both copies of a 4K picture take well under a
//! millisecond, and nothing comes near the CPU.
//!
//! The pool's slots are each in use until the compositor lets go of the picture in it (the hold
//! that goes with the picture); a new picture takes a free one.

use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, anyhow, bail, ensure};
use ash::vk;

use crate::decode::Pixels;

/// CUDA's driver API, as much of it as this needs, opened from the driver's library.
#[allow(non_snake_case)]
struct Cuda {
    _lib: *mut c_void,
    cuCtxPushCurrent: unsafe extern "C" fn(usize) -> i32,
    cuCtxPopCurrent: unsafe extern "C" fn(*mut usize) -> i32,
    cuCtxGetDevice: unsafe extern "C" fn(*mut i32) -> i32,
    cuDeviceGetUuid: unsafe extern "C" fn(*mut [u8; 16], i32) -> i32,
    cuImportExternalMemory: unsafe extern "C" fn(*mut usize, *const HandleDesc) -> i32,
    cuExternalMemoryGetMappedBuffer: unsafe extern "C" fn(*mut u64, usize, *const BufferDesc) -> i32,
    cuDestroyExternalMemory: unsafe extern "C" fn(usize) -> i32,
    cuMemFree: unsafe extern "C" fn(u64) -> i32,
    cuMemcpy2DAsync: unsafe extern "C" fn(*const Memcpy2D, usize) -> i32,
    cuStreamSynchronize: unsafe extern "C" fn(usize) -> i32,
}

// SAFETY: the driver's functions may be called from any thread.
unsafe impl Send for Cuda {}

/// `CUDA_EXTERNAL_MEMORY_HANDLE_DESC`: the handle is a union of a descriptor and two pointers,
/// at byte 8.
#[repr(C)]
struct HandleDesc {
    kind: u32,
    _pad: u32,
    fd: i32,
    _pad2: u32,
    _rest_of_handle: u64,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

#[repr(C)]
struct BufferDesc {
    offset: u64,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

#[repr(C)]
struct Memcpy2D {
    src_x: usize,
    src_y: usize,
    src_type: u32,
    src_host: *const c_void,
    src_device: u64,
    src_array: *mut c_void,
    src_pitch: usize,
    dst_x: usize,
    dst_y: usize,
    dst_type: u32,
    dst_host: *mut c_void,
    dst_device: u64,
    dst_array: *mut c_void,
    dst_pitch: usize,
    width: usize,
    height: usize,
}

const OPAQUE_FD: u32 = 1;
const DEDICATED: u32 = 1;
const DEVICE_MEMORY: u32 = 2;

impl Cuda {
    #[allow(clippy::missing_transmute_annotations, reason = "each symbol becomes the type of its field")]
    fn open() -> Result<Self> {
        // SAFETY: dlopen and dlsym of the CUDA driver; each symbol is cast to its documented type.
        unsafe {
            let lib = libc::dlopen(c"libcuda.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            ensure!(!lib.is_null(), "libcuda.so.1 isn't there");
            macro_rules! sym {
                ($name:literal) => {{
                    let f = libc::dlsym(lib, concat!($name, "\0").as_ptr().cast());
                    ensure!(!f.is_null(), concat!("CUDA has no ", $name));
                    std::mem::transmute::<*mut c_void, _>(f)
                }};
            }
            Ok(Self {
                _lib: lib,
                cuCtxPushCurrent: sym!("cuCtxPushCurrent_v2"),
                cuCtxPopCurrent: sym!("cuCtxPopCurrent_v2"),
                cuCtxGetDevice: sym!("cuCtxGetDevice"),
                cuDeviceGetUuid: sym!("cuDeviceGetUuid"),
                cuImportExternalMemory: sym!("cuImportExternalMemory"),
                cuExternalMemoryGetMappedBuffer: sym!("cuExternalMemoryGetMappedBuffer"),
                cuDestroyExternalMemory: sym!("cuDestroyExternalMemory"),
                cuMemFree: sym!("cuMemFree_v2"),
                cuMemcpy2DAsync: sym!("cuMemcpy2DAsync_v2"),
                cuStreamSynchronize: sym!("cuStreamSynchronize"),
            })
        }
    }
}

fn check(what: &str, code: i32) -> Result<()> {
    if code == 0 { Ok(()) } else { Err(anyhow!("{what}: CUDA error {code}")) }
}

/// The picture's two planes, as the pool lays them out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Shape {
    width: u32,
    height: u32,
    /// Bytes per sample: 1 (NV12) or 2 (P010).
    sample: u32,
}

impl Shape {
    /// Rows 256-byte aligned, as CUDA copies fastest and every compositor takes.
    fn pitch(&self) -> u64 {
        ((self.width * self.sample) as u64).next_multiple_of(256)
    }
    fn luma(&self) -> u64 {
        self.pitch() * self.height as u64
    }
    fn size(&self) -> u64 {
        self.luma() + self.pitch() * self.height.div_ceil(2) as u64
    }
    fn fourcc(&self) -> u32 {
        u32::from_le_bytes(if self.sample == 2 { *b"P010" } else { *b"NV12" })
    }
}

struct Slot {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    dmabuf: OwnedFd,
    /// The copy into it from the staging buffer, recorded once, and its fence.
    copy: vk::CommandBuffer,
    fence: vk::Fence,
    busy: Arc<AtomicBool>,
}

/// The staging buffer: Vulkan's memory, imported into CUDA.
struct Staging {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    external: usize,
    pointer: u64,
}

/// Marks its slot free when the compositor has let go of the picture in it.
struct Release(Arc<AtomicBool>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// How many pictures may be out at once: the compositor holds two or three.
const SLOTS_AT_MOST: usize = 8;

pub struct Exporter {
    cuda: Cuda,
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    memory_fd: ash::khr::external_memory_fd::Device,
    memory_types: vk::PhysicalDeviceMemoryProperties,
    queue: vk::Queue,
    pool: vk::CommandPool,
    /// The CUDA context the decoder decodes in.
    context: usize,
    shape: Option<Shape>,
    staging: Option<Staging>,
    slots: Vec<Slot>,
    next: usize,
}

// SAFETY: Vulkan handles and the CUDA context are used by the decoding thread only, one call at a
// time.
unsafe impl Send for Exporter {}

impl Exporter {
    /// For pictures decoded in the CUDA context `context`: a Vulkan device on the same GPU.
    pub fn new(context: usize) -> Result<Self> {
        let cuda = Cuda::open()?;
        let mut uuid = [0u8; 16];
        // SAFETY: the decoder's context, pushed and popped around the calls.
        unsafe {
            check("cuCtxPushCurrent", (cuda.cuCtxPushCurrent)(context))?;
            let mut device = 0;
            let got = check("cuCtxGetDevice", (cuda.cuCtxGetDevice)(&mut device)).and_then(|()| check("cuDeviceGetUuid", (cuda.cuDeviceGetUuid)(&mut uuid, device)));
            let mut popped = 0;
            (cuda.cuCtxPopCurrent)(&mut popped);
            got?;
        }
        // SAFETY: Vulkan's loader, opened as the system has it.
        let entry = unsafe { ash::Entry::load() }.context("Vulkan's loader isn't there")?;
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
        // SAFETY: a plain instance, destroyed in Drop.
        let instance = unsafe { entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None) }.context("vkCreateInstance")?;
        let made = (|| {
            // The GPU CUDA decodes on.
            // SAFETY: queries on a live instance.
            let physical = unsafe { instance.enumerate_physical_devices() }?
                .into_iter()
                .find(|p| {
                    let mut id = vk::PhysicalDeviceIDProperties::default();
                    let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
                    // SAFETY: as above.
                    unsafe { instance.get_physical_device_properties2(*p, &mut props) };
                    id.device_uuid == uuid
                })
                .ok_or_else(|| anyhow!("no Vulkan device is the GPU CUDA decodes on"))?;
            for kind in [vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD, vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT] {
                let mut external = vk::ExternalBufferProperties::default();
                let asked = vk::PhysicalDeviceExternalBufferInfo::default().usage(vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST).handle_type(kind);
                // SAFETY: as above.
                unsafe { instance.get_physical_device_external_buffer_properties(physical, &asked, &mut external) };
                ensure!(external.external_memory_properties.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE), "this GPU's Vulkan can't export a buffer as {kind:?}");
            }
            // A queue that copies: the first family that does.
            // SAFETY: as above.
            let family = unsafe { instance.get_physical_device_queue_family_properties(physical) }
                .iter()
                .position(|f| f.queue_flags.intersects(vk::QueueFlags::TRANSFER | vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE))
                .ok_or_else(|| anyhow!("no Vulkan queue copies"))? as u32;
            let extensions = [ash::khr::external_memory_fd::NAME.as_ptr(), ash::ext::external_memory_dma_buf::NAME.as_ptr()];
            let priority = [1.0];
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&priority)];
            // SAFETY: a device on that GPU with the two extensions; destroyed in Drop.
            let device = unsafe { instance.create_device(physical, &vk::DeviceCreateInfo::default().queue_create_infos(&queues).enabled_extension_names(&extensions), None) }.context("vkCreateDevice")?;
            // SAFETY: as above.
            let memory_types = unsafe { instance.get_physical_device_memory_properties(physical) };
            // SAFETY: the device just made.
            let (queue, pool) = unsafe {
                let queue = device.get_device_queue(family, 0);
                match device.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(family), None) {
                    Ok(pool) => (queue, pool),
                    Err(e) => {
                        device.destroy_device(None);
                        bail!("vkCreateCommandPool: {e}");
                    }
                }
            };
            Ok((device, memory_types, queue, pool))
        })();
        let (device, memory_types, queue, pool) = match made {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: nothing else was made from it.
                unsafe { instance.destroy_instance(None) };
                return Err(e);
            }
        };
        let memory_fd = ash::khr::external_memory_fd::Device::new(&instance, &device);
        Ok(Self { cuda, _entry: entry, instance, device, memory_fd, memory_types, queue, pool, context, shape: None, staging: None, slots: Vec::new(), next: 0 })
    }

    /// A buffer of `size` bytes in the GPU's own memory, made to be exported as `kind`, and the
    /// memory's file of that kind.
    fn exported(&self, size: u64, kind: vk::ExternalMemoryHandleTypeFlags) -> Result<(vk::Buffer, vk::DeviceMemory, u64, i32)> {
        let d = &self.device;
        // SAFETY: Vulkan objects made and, on any failure, destroyed here; else by the caller.
        unsafe {
            let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(kind);
            let buffer = d.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::TRANSFER_SRC).push_next(&mut external), None)?;
            let needs = d.get_buffer_memory_requirements(buffer);
            let Some(index) = (0..self.memory_types.memory_type_count)
                .find(|i| needs.memory_type_bits & (1 << i) != 0 && self.memory_types.memory_types[*i as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
            else {
                d.destroy_buffer(buffer, None);
                bail!("no memory on the GPU for the picture");
            };
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(kind);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
            let memory = match d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(needs.size).memory_type_index(index).push_next(&mut export).push_next(&mut dedicated), None) {
                Ok(m) => m,
                Err(e) => {
                    d.destroy_buffer(buffer, None);
                    bail!("vkAllocateMemory: {e}");
                }
            };
            let fd = d.bind_buffer_memory(buffer, memory, 0).and_then(|()| self.memory_fd.get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(memory).handle_type(kind)));
            match fd {
                Ok(fd) => Ok((buffer, memory, needs.size, fd)),
                Err(e) => {
                    d.destroy_buffer(buffer, None);
                    d.free_memory(memory, None);
                    bail!("export the picture's memory: {e}");
                }
            }
        }
    }

    /// The staging buffer for this shape: Vulkan's memory that CUDA writes into.
    fn staging(&self, shape: Shape) -> Result<Staging> {
        let (buffer, memory, size, opaque) = self.exported(shape.size(), vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD)?;
        let c = &self.cuda;
        let d = &self.device;
        // SAFETY: CUDA takes the file over once it has imported it; until then it is ours.
        unsafe {
            let undo = || {
                d.destroy_buffer(buffer, None);
                d.free_memory(memory, None);
            };
            if let Err(e) = check("cuCtxPushCurrent", (c.cuCtxPushCurrent)(self.context)) {
                libc::close(opaque);
                undo();
                return Err(e);
            }
            let mut external = 0usize;
            let mut pointer = 0u64;
            let desc = HandleDesc { kind: OPAQUE_FD, _pad: 0, fd: opaque, _pad2: 0, _rest_of_handle: 0, size, flags: DEDICATED, reserved: [0; 16] };
            let imported = check("cuImportExternalMemory", (c.cuImportExternalMemory)(&mut external, &desc)).and_then(|()| {
                let buf = BufferDesc { offset: 0, size: shape.size(), flags: 0, reserved: [0; 16] };
                check("cuExternalMemoryGetMappedBuffer", (c.cuExternalMemoryGetMappedBuffer)(&mut pointer, external, &buf))
            });
            let mut popped = 0;
            (c.cuCtxPopCurrent)(&mut popped);
            if let Err(e) = imported {
                if external == 0 {
                    libc::close(opaque);
                } else {
                    (c.cuDestroyExternalMemory)(external);
                }
                undo();
                return Err(e);
            }
            Ok(Staging { buffer, memory, external, pointer })
        }
    }

    /// A slot of the pool: a buffer exported as a DMA-BUF, and its copy from the staging buffer.
    fn slot(&self, shape: Shape, staging: vk::Buffer) -> Result<Slot> {
        let (buffer, memory, _, fd) = self.exported(shape.size(), vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)?;
        let d = &self.device;
        // SAFETY: the slot's own objects; on failure destroyed here.
        unsafe {
            let dmabuf = OwnedFd::from_raw_fd(fd);
            let recorded = (|| {
                let copy = d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(self.pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1))?[0];
                d.begin_command_buffer(copy, &vk::CommandBufferBeginInfo::default())?;
                d.cmd_copy_buffer(copy, staging, buffer, &[vk::BufferCopy { src_offset: 0, dst_offset: 0, size: shape.size() }]);
                d.end_command_buffer(copy)?;
                let fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
                Ok::<_, vk::Result>((copy, fence))
            })();
            match recorded {
                Ok((copy, fence)) => Ok(Slot { buffer, memory, dmabuf, copy, fence, busy: Arc::default() }),
                Err(e) => {
                    d.destroy_buffer(buffer, None);
                    d.free_memory(memory, None);
                    bail!("record the picture's copy: {e}");
                }
            }
        }
    }

    fn free_slot(&self, slot: Slot) {
        // SAFETY: the slot's own objects, its copy finished (waited on as it was made); the
        // compositor has its own reference to the DMA-BUF.
        unsafe {
            self.device.free_command_buffers(self.pool, &[slot.copy]);
            self.device.destroy_fence(slot.fence, None);
            self.device.destroy_buffer(slot.buffer, None);
            self.device.free_memory(slot.memory, None);
        }
    }

    fn free_staging(&self, staging: Staging) {
        let c = &self.cuda;
        // SAFETY: CUDA's mapping and import of the staging memory, then Vulkan's buffer and memory.
        unsafe {
            if (c.cuCtxPushCurrent)(self.context) == 0 {
                (c.cuMemFree)(staging.pointer);
                (c.cuDestroyExternalMemory)(staging.external);
                let mut popped = 0;
                (c.cuCtxPopCurrent)(&mut popped);
            }
            self.device.destroy_buffer(staging.buffer, None);
            self.device.free_memory(staging.memory, None);
        }
    }

    /// Let go of the pool and the staging buffer (a new size, or the end). Slots still on the
    /// display are left to the compositor rather than pulled from under it.
    fn clear(&mut self) {
        for slot in std::mem::take(&mut self.slots) {
            if slot.busy.load(Ordering::Acquire) {
                std::mem::forget(slot);
            } else {
                self.free_slot(slot);
            }
        }
        if let Some(staging) = self.staging.take() {
            self.free_staging(staging);
        }
    }

    /// Copy the NVDEC picture in `frame` into a free slot, and hand that out as a DMA-BUF.
    /// `None` for a format this doesn't do (4:4:4 comes in memory).
    ///
    /// # Safety
    /// `frame` is a decoded CUDA frame of the decoder this was made for.
    pub unsafe fn export(&mut self, frame: *const ffmpeg_next::ffi::AVFrame) -> Result<Option<Pixels>> {
        use ffmpeg_next::ffi;
        // SAFETY: as the caller says.
        let (width, height, sw, data, pitch) = unsafe {
            let f = &*frame;
            let frames = (*f.hw_frames_ctx).data as *const ffi::AVHWFramesContext;
            (f.width as u32, f.height as u32, (*frames).sw_format, [f.data[0] as u64, f.data[1] as u64], [f.linesize[0] as usize, f.linesize[1] as usize])
        };
        let sample = match sw {
            ffi::AVPixelFormat::AV_PIX_FMT_NV12 => 1,
            ffi::AVPixelFormat::AV_PIX_FMT_P010LE => 2,
            _ => return Ok(None),
        };
        let shape = Shape { width, height, sample };
        if self.shape != Some(shape) {
            self.clear();
            self.staging = Some(self.staging(shape)?);
            self.shape = Some(shape);
        }
        let staging = self.staging.as_ref().map(|s| (s.buffer, s.pointer)).ok_or_else(|| anyhow!("no staging buffer"))?;
        let free = (0..self.slots.len()).map(|i| (self.next + i) % self.slots.len()).find(|i| !self.slots[*i].busy.load(Ordering::Acquire));
        let at = match free {
            Some(i) => i,
            None if self.slots.len() < SLOTS_AT_MOST => {
                let slot = self.slot(shape, staging.0)?;
                self.slots.push(slot);
                self.slots.len() - 1
            }
            // All on the display, which shouldn't be: the oldest is written over.
            None => self.next % self.slots.len(),
        };
        self.next = at + 1;
        let c = &self.cuda;
        let plane = |src: u64, src_pitch: usize, dst: u64, rows: u32| Memcpy2D {
            src_x: 0,
            src_y: 0,
            src_type: DEVICE_MEMORY,
            src_host: std::ptr::null(),
            src_device: src,
            src_array: std::ptr::null_mut(),
            src_pitch,
            dst_x: 0,
            dst_y: 0,
            dst_type: DEVICE_MEMORY,
            dst_host: std::ptr::null_mut(),
            dst_device: dst,
            dst_array: std::ptr::null_mut(),
            dst_pitch: shape.pitch() as usize,
            width: (width * sample) as usize,
            height: rows as usize,
        };
        // CUDA's copy, finished before Vulkan's starts.
        // SAFETY: device memory of the frame and of the staging buffer, both at least this large,
        // in the decoder's context.
        unsafe {
            check("cuCtxPushCurrent", (c.cuCtxPushCurrent)(self.context))?;
            let copied = check("cuMemcpy2DAsync", (c.cuMemcpy2DAsync)(&plane(data[0], pitch[0], staging.1, height), 0))
                .and_then(|()| check("cuMemcpy2DAsync", (c.cuMemcpy2DAsync)(&plane(data[1], pitch[1], staging.1 + shape.luma(), height.div_ceil(2)), 0)))
                .and_then(|()| check("cuStreamSynchronize", (c.cuStreamSynchronize)(0)));
            let mut popped = 0;
            (c.cuCtxPopCurrent)(&mut popped);
            copied?;
        }
        // Vulkan's, waited on: the DMA-BUF carries no fence the compositor would wait on.
        let slot = &self.slots[at];
        // SAFETY: the slot's recorded copy and fence, not in use (its last copy was waited on).
        unsafe {
            let d = &self.device;
            d.reset_fences(&[slot.fence])?;
            let buffers = [slot.copy];
            d.queue_submit(self.queue, &[vk::SubmitInfo::default().command_buffers(&buffers)], slot.fence)?;
            d.wait_for_fences(&[slot.fence], true, 1_000_000_000)?;
        }
        slot.busy.store(true, Ordering::Release);
        let fd = slot.dmabuf.as_raw_fd();
        let pitch = shape.pitch() as u32;
        Ok(Some(Pixels::Dmabuf {
            fourcc: shape.fourcc(),
            modifier: 0,
            planes: vec![(fd, 0, pitch), (fd, shape.luma() as u32, pitch)],
            hold: Box::new(Release(slot.busy.clone())),
        }))
    }
}

impl Drop for Exporter {
    fn drop(&mut self) {
        // SAFETY: the queue's work is waited on before anything it used goes.
        unsafe {
            let _ = self.device.queue_wait_idle(self.queue);
        }
        self.clear();
        // SAFETY: everything made from them is gone (or left to the compositor above).
        unsafe {
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}
