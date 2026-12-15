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
//! Where the compositor won't take the YUV picture (Mutter on NVIDIA refuses P010, and any LINEAR
//! buffer: NVIDIA's EGL imports those for external textures only, which Mutter can't use),
//! Vulkan's copy is a compute shader instead (`yuv_to_rgb.comp`). It writes RGB, 10 bits a
//! channel where the compositor takes that, into an image in the GPU's own tiling (a DRM format
//! modifier both Vulkan and the compositor list): still one pass on the GPU, and still nothing
//! for the compositor to copy.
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

/// What the staging buffer and the pool's buffers are used for: copies, and the conversion's
/// storage buffers.
const USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(vk::BufferUsageFlags::TRANSFER_SRC.as_raw() | vk::BufferUsageFlags::TRANSFER_DST.as_raw() | vk::BufferUsageFlags::STORAGE_BUFFER.as_raw());
/// RGB pictures: Vulkan's A2B10G10R10, which NVIDIA writes from a shader in its own tilings
/// (A2R10G10B10 it doesn't), handed out as DRM's XB30.
const RGB_FORMAT: vk::Format = vk::Format::A2B10G10R10_UNORM_PACK32;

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

/// The picture's two planes, as the staging buffer lays them out, and what the pool hands out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Shape {
    width: u32,
    height: u32,
    /// Bytes per sample: 1 (NV12) or 2 (P010).
    sample: u32,
    /// RGB to hand out instead (`XB30`) and the modifier of its tiling, or 0 for the
    /// YUV as it is; and the BT.2020 matrix for it (an HDR stream's).
    rgb: u32,
    modifier: u64,
    bt2020: bool,
    /// An HDR stream's light put where this screen shows it, in the same pass (RGB only).
    place: Option<crate::present::Fit>,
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
        if self.rgb != 0 {
            return self.rgb;
        }
        u32::from_le_bytes(if self.sample == 2 { *b"P010" } else { *b"NV12" })
    }
}

/// The largest YUV picture handed out as it is (see `export`).
const YUV_AT_MOST: u64 = 16 << 20;

/// The compute shader's push constants (`yuv_to_rgb.comp`).
#[repr(C)]
#[derive(Clone, Copy)]
struct Push {
    width: u32,
    height: u32,
    pitch: u32,
    luma: u32,
    wide: u32,
    bt2020: u32,
    /// An HDR stream's SDR white and brightest, and this screen's, in nits; `here_white` 0
    /// leaves the light as it is.
    white: f32,
    peak: f32,
    here_white: f32,
    here_peak: f32,
}

/// The compute shader, as SPIR-V words.
static SHADER: &[u8] = include_bytes!("yuv_to_rgb.spv");

struct Slot {
    /// A buffer (YUV as it is), or an image and its view (RGB).
    buffer: vk::Buffer,
    image: Option<(vk::Image, vk::ImageView)>,
    memory: vk::DeviceMemory,
    dmabuf: OwnedFd,
    /// Where the picture is in the DMA-BUF (an image's one plane): offset and bytes per row.
    plane: (u64, u64),
    /// The copy (or conversion) into it from the staging buffer, recorded once, and its fence;
    /// the conversion's descriptors.
    copy: vk::CommandBuffer,
    set: Option<vk::DescriptorSet>,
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
    /// The conversion to RGB: the shader's pipeline and what it is bound with.
    convert: Convert,
    physical: vk::PhysicalDevice,
    family: u32,
    export_queue_family: u32,
    drm: ash::ext::image_drm_format_modifier::Device,
    /// The tiling RGB pictures are made in, for each RGB format asked for (`None`: none both
    /// sides take, so pictures come in memory).
    tilings: std::collections::HashMap<u32, Option<u64>>,
    /// The CUDA context the decoder decodes in.
    context: usize,
    shape: Option<Shape>,
    staging: Option<Staging>,
    slots: Vec<Slot>,
    /// Slots from a previous shape that were still held by the compositor when `clear()` ran;
    /// reaped once the compositor releases them.
    retired: Vec<Slot>,
    next: usize,
}

struct Convert {
    shader: vk::ShaderModule,
    sets: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    descriptors: vk::DescriptorPool,
}

impl Convert {
    /// The pipeline of `yuv_to_rgb.comp`, and a pool of descriptor sets, one per slot.
    fn new(d: &ash::Device) -> Result<Self> {
        let words = ash::util::read_spv(&mut std::io::Cursor::new(SHADER))?;
        // SAFETY: objects of the device, destroyed in `destroy`.
        unsafe {
            let shader = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let bindings = [(0, vk::DescriptorType::STORAGE_BUFFER), (1, vk::DescriptorType::STORAGE_IMAGE)]
                .map(|(b, ty)| vk::DescriptorSetLayoutBinding::default().binding(b).descriptor_type(ty).descriptor_count(1).stage_flags(vk::ShaderStageFlags::COMPUTE));
            let sets = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)?;
            let push = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).size(std::mem::size_of::<Push>() as u32)];
            let set_layouts = [sets];
            let layout = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts).push_constant_ranges(&push), None)?;
            let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(shader).name(c"main");
            let pipeline = d
                .create_compute_pipelines(vk::PipelineCache::null(), &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout)], None)
                .map_err(|(_, e)| e)?[0];
            let max_sets = (SLOTS_AT_MOST * 4) as u32;
            let sizes = [vk::DescriptorType::STORAGE_BUFFER, vk::DescriptorType::STORAGE_IMAGE].map(|ty| vk::DescriptorPoolSize { ty, descriptor_count: max_sets });
            let descriptors = d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET).max_sets(max_sets).pool_sizes(&sizes), None)?;
            Ok(Self { shader, sets, layout, pipeline, descriptors })
        }
    }

    fn destroy(&self, d: &ash::Device) {
        // SAFETY: the device's objects, no longer in use (the queue is idle).
        unsafe {
            d.destroy_descriptor_pool(self.descriptors, None);
            d.destroy_pipeline(self.pipeline, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.sets, None);
            d.destroy_shader_module(self.shader, None);
        }
    }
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
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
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
                let asked = vk::PhysicalDeviceExternalBufferInfo::default().usage(USAGE).handle_type(kind);
                // SAFETY: as above.
                unsafe { instance.get_physical_device_external_buffer_properties(physical, &asked, &mut external) };
                ensure!(external.external_memory_properties.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE), "this GPU's Vulkan can't export a buffer as {kind:?}");
            }
            // A queue that copies and computes (every compute queue copies).
            // SAFETY: as above.
            let family = unsafe { instance.get_physical_device_queue_family_properties(physical) }
                .iter()
                .position(|f| f.queue_flags.contains(vk::QueueFlags::COMPUTE))
                .ok_or_else(|| anyhow!("no Vulkan queue computes"))? as u32;
            let mut extensions = vec![ash::khr::external_memory_fd::NAME.as_ptr(), ash::ext::external_memory_dma_buf::NAME.as_ptr(), ash::ext::image_drm_format_modifier::NAME.as_ptr()];
            let has_foreign = unsafe { instance.enumerate_device_extension_properties(physical) }
                .map(|props| props.iter().any(|p| p.extension_name_as_c_str().ok() == Some(ash::ext::queue_family_foreign::NAME)))
                .unwrap_or(false);
            let export_queue_family = if has_foreign {
                extensions.push(ash::ext::queue_family_foreign::NAME.as_ptr());
                vk::QUEUE_FAMILY_FOREIGN_EXT
            } else {
                vk::QUEUE_FAMILY_EXTERNAL
            };
            let priority = [1.0];
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&priority)];
            // SAFETY: a device on that GPU with the required extensions; destroyed in Drop.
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
            Ok((device, memory_types, queue, pool, physical, family, export_queue_family))
        })();
        let (device, memory_types, queue, pool, physical, family, export_queue_family) = match made {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: nothing else was made from it.
                unsafe { instance.destroy_instance(None) };
                return Err(e);
            }
        };
        let convert = match Convert::new(&device) {
            Ok(c) => c,
            Err(e) => {
                // SAFETY: nothing else was made from them.
                unsafe {
                    device.destroy_command_pool(pool, None);
                    device.destroy_device(None);
                    instance.destroy_instance(None);
                }
                return Err(e.context("the conversion to RGB"));
            }
        };
        let memory_fd = ash::khr::external_memory_fd::Device::new(&instance, &device);
        let drm = ash::ext::image_drm_format_modifier::Device::new(&instance, &device);
        Ok(Self { cuda, _entry: entry, instance, device, memory_fd, memory_types, queue, pool, convert, physical, family, export_queue_family, drm, tilings: Default::default(), context, shape: None, staging: None, slots: Vec::new(), retired: Vec::new(), next: 0 })
    }

    /// A buffer of `size` bytes in the GPU's own memory, made to be exported as `kind`, and the
    /// memory's file of that kind.
    fn exported(&self, size: u64, kind: vk::ExternalMemoryHandleTypeFlags) -> Result<(vk::Buffer, vk::DeviceMemory, u64, i32)> {
        let d = &self.device;
        // SAFETY: Vulkan objects made and, on any failure, destroyed here; else by the caller.
        unsafe {
            let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(kind);
            let buffer = d.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(USAGE).push_next(&mut external), None)?;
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
            if imported.is_err() && external != 0 {
                (c.cuDestroyExternalMemory)(external);
            }
            let mut popped = 0;
            (c.cuCtxPopCurrent)(&mut popped);
            if let Err(e) = imported {
                if external == 0 {
                    libc::close(opaque);
                }
                undo();
                return Err(e);
            }
            Ok(Staging { buffer, memory, external, pointer })
        }
    }

    /// A slot of the pool for YUV as it is: a buffer exported as a DMA-BUF, and its copy from
    /// the staging buffer.
    fn slot(&self, shape: Shape, staging: vk::Buffer) -> Result<Slot> {
        if shape.rgb != 0 {
            return self.rgb_slot(shape, staging);
        }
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
                Ok((copy, fence)) => Ok(Slot { buffer, image: None, memory, dmabuf, plane: (0, shape.pitch()), copy, set: None, fence, busy: Arc::default() }),
                Err(e) => {
                    d.destroy_buffer(buffer, None);
                    d.free_memory(memory, None);
                    bail!("record the picture's copy: {e}");
                }
            }
        }
    }

    /// The tiling to make RGB pictures of `fourcc` in: a modifier the compositor takes for it,
    /// and Vulkan makes storage images of `RGB_FORMAT` in, exportable as DMA-BUFs; the GPU's own tiling
    /// (not LINEAR, see above), uncompressed (NVIDIA's compression bits 0) where there is one.
    fn tiling(&self, fourcc: u32) -> Option<u64> {
        const LINEAR: u64 = 0;
        const INVALID: u64 = 0x00ff_ffff_ffff_ffff;
        let compositor: Vec<u64> = crate::present::FORMATS.lock().unwrap().iter().filter(|(f, m)| *f == fourcc && *m != LINEAR && *m != INVALID).map(|(_, m)| *m).collect();
        let i = &self.instance;
        // SAFETY: queries on the live instance's GPU.
        let ours: Vec<u64> = unsafe {
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
            let mut props = vk::FormatProperties2::default().push_next(&mut list);
            i.get_physical_device_format_properties2(self.physical, RGB_FORMAT, &mut props);
            let mut found = vec![vk::DrmFormatModifierPropertiesEXT::default(); list.drm_format_modifier_count as usize];
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default().drm_format_modifier_properties(&mut found);
            let mut props = vk::FormatProperties2::default().push_next(&mut list);
            i.get_physical_device_format_properties2(self.physical, RGB_FORMAT, &mut props);
            found
                .iter()
                .filter(|m| m.drm_format_modifier_plane_count == 1 && m.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::STORAGE_IMAGE))
                .map(|m| m.drm_format_modifier)
                .filter(|m| {
                    let mut drm = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default().drm_format_modifier(*m).sharing_mode(vk::SharingMode::EXCLUSIVE);
                    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
                    let info = vk::PhysicalDeviceImageFormatInfo2::default()
                        .format(RGB_FORMAT)
                        .ty(vk::ImageType::TYPE_2D)
                        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                        .usage(vk::ImageUsageFlags::STORAGE)
                        .push_next(&mut drm)
                        .push_next(&mut external);
                    let mut external_props = vk::ExternalImageFormatProperties::default();
                    let mut out = vk::ImageFormatProperties2::default().push_next(&mut external_props);
                    i.get_physical_device_image_format_properties2(self.physical, &info, &mut out).is_ok()
                        && external_props.external_memory_properties.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
                })
                .collect()
        };
        let both: Vec<u64> = compositor.into_iter().filter(|m| ours.contains(m)).collect();
        let uncompressed = |m: &u64| m >> 56 != 0x03 || (m >> 23) & 7 == 0;
        both.iter().copied().find(uncompressed).or_else(|| both.first().copied())
    }

    /// A slot of the pool for RGB: an image in the shape's tiling, exported as a DMA-BUF, and
    /// the conversion into it from the staging buffer.
    fn rgb_slot(&self, shape: Shape, staging: vk::Buffer) -> Result<Slot> {
        let d = &self.device;
        let c = &self.convert;
        // SAFETY: the slot's own objects; on failure destroyed by `undo`.
        unsafe {
            let modifiers = [shape.modifier];
            let mut list = vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
            let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let image = d.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(RGB_FORMAT)
                    .extent(vk::Extent3D { width: shape.width, height: shape.height, depth: 1 })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                    .usage(vk::ImageUsageFlags::STORAGE)
                    .initial_layout(vk::ImageLayout::UNDEFINED)
                    .push_next(&mut list)
                    .push_next(&mut external),
                None,
            )?;
            let mut memory = vk::DeviceMemory::null();
            let mut view = vk::ImageView::null();
            let mut parts = (vk::CommandBuffer::null(), None, vk::Fence::null());
            let undo = |memory: vk::DeviceMemory, view: vk::ImageView, parts: (vk::CommandBuffer, Option<vk::DescriptorSet>, vk::Fence)| {
                if parts.2 != vk::Fence::null() {
                    d.destroy_fence(parts.2, None);
                }
                if let Some(s) = parts.1 {
                    let _ = d.free_descriptor_sets(c.descriptors, &[s]);
                }
                if parts.0 != vk::CommandBuffer::null() {
                    d.free_command_buffers(self.pool, &[parts.0]);
                }
                if view != vk::ImageView::null() {
                    d.destroy_image_view(view, None);
                }
                d.destroy_image(image, None);
                if memory != vk::DeviceMemory::null() {
                    d.free_memory(memory, None);
                }
            };
            let made = (|| -> Result<Slot> {
                let needs = d.get_image_memory_requirements(image);
                let index = (0..self.memory_types.memory_type_count)
                    .find(|i| needs.memory_type_bits & (1 << i) != 0 && self.memory_types.memory_types[*i as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
                    .ok_or_else(|| anyhow!("no memory on the GPU for the picture"))?;
                let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
                let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
                memory = d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(needs.size).memory_type_index(index).push_next(&mut export).push_next(&mut dedicated), None)?;
                d.bind_image_memory(image, memory, 0)?;
                let fd = self.memory_fd.get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(memory).handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT))?;
                let dmabuf = OwnedFd::from_raw_fd(fd);
                let mut got = vk::ImageDrmFormatModifierPropertiesEXT::default();
                self.drm.get_image_drm_format_modifier_properties(image, &mut got)?;
                ensure!(got.drm_format_modifier == shape.modifier, "Vulkan made the picture in another tiling");
                let layout = d.get_image_subresource_layout(image, vk::ImageSubresource { aspect_mask: vk::ImageAspectFlags::MEMORY_PLANE_0_EXT, mip_level: 0, array_layer: 0 });
                let range = vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 };
                view = d.create_image_view(&vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(RGB_FORMAT).subresource_range(range), None)?;
                let layouts = [c.sets];
                let s = d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(c.descriptors).set_layouts(&layouts))?[0];
                parts.1 = Some(s);
                let from = [vk::DescriptorBufferInfo { buffer: staging, offset: 0, range: shape.size() }];
                let to = [vk::DescriptorImageInfo { sampler: vk::Sampler::null(), image_view: view, image_layout: vk::ImageLayout::GENERAL }];
                let writes = [
                    vk::WriteDescriptorSet::default().dst_set(s).dst_binding(0).descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&from),
                    vk::WriteDescriptorSet::default().dst_set(s).dst_binding(1).descriptor_type(vk::DescriptorType::STORAGE_IMAGE).image_info(&to),
                ];
                d.update_descriptor_sets(&writes, &[]);
                let copy = d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(self.pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1))?[0];
                parts.0 = copy;
                d.begin_command_buffer(copy, &vk::CommandBufferBeginInfo::default())?;
                // Every picture is written whole: what was there before doesn't matter.
                let to_general = vk::ImageMemoryBarrier::default()
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .image(image)
                    .subresource_range(range);
                d.cmd_pipeline_barrier(copy, vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::COMPUTE_SHADER, vk::DependencyFlags::empty(), &[], &[], &[to_general]);
                let push = Push {
                    width: shape.width,
                    height: shape.height,
                    pitch: shape.pitch() as u32,
                    luma: shape.luma() as u32,
                    wide: (shape.sample == 2) as u32,
                    bt2020: shape.bt2020 as u32,
                    white: shape.place.map_or(1.0, |p| p.white as f32),
                    peak: shape.place.map_or(1.0, |p| p.peak as f32),
                    here_white: shape.place.map_or(0.0, |p| p.here_white as f32),
                    here_peak: shape.place.map_or(0.0, |p| p.here_peak as f32),
                };
                d.cmd_bind_pipeline(copy, vk::PipelineBindPoint::COMPUTE, c.pipeline);
                d.cmd_bind_descriptor_sets(copy, vk::PipelineBindPoint::COMPUTE, c.layout, 0, &[s], &[]);
                // SAFETY: `Push` is plain u32s and f32s, with no padding.
                let bytes = std::slice::from_raw_parts((&push as *const Push).cast::<u8>(), std::mem::size_of::<Push>());
                d.cmd_push_constants(copy, c.layout, vk::ShaderStageFlags::COMPUTE, 0, bytes);
                d.cmd_dispatch(copy, shape.width.div_ceil(16), shape.height.div_ceil(16), 1);
                // To the compositor, which reads it from outside Vulkan.
                let out = vk::ImageMemoryBarrier::default()
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_queue_family_index(self.family)
                    .dst_queue_family_index(self.export_queue_family)
                    .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .image(image)
                    .subresource_range(range);
                d.cmd_pipeline_barrier(copy, vk::PipelineStageFlags::COMPUTE_SHADER, vk::PipelineStageFlags::BOTTOM_OF_PIPE, vk::DependencyFlags::empty(), &[], &[], &[out]);
                d.end_command_buffer(copy)?;
                parts.2 = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
                Ok(Slot {
                    buffer: vk::Buffer::null(),
                    image: Some((image, view)),
                    memory,
                    dmabuf,
                    plane: (layout.offset, layout.row_pitch),
                    copy,
                    set: Some(s),
                    fence: parts.2,
                    busy: Arc::default(),
                })
            })();
            made.inspect_err(|_| undo(memory, view, parts))
        }
    }

    fn free_slot(&self, slot: Slot) {
        // SAFETY: the slot's own objects, its copy finished (waited on as it was made); the
        // compositor has its own reference to the DMA-BUF.
        unsafe {
            self.device.free_command_buffers(self.pool, &[slot.copy]);
            if let Some(s) = slot.set {
                let _ = self.device.free_descriptor_sets(self.convert.descriptors, &[s]);
            }
            self.device.destroy_fence(slot.fence, None);
            if let Some((image, view)) = slot.image {
                self.device.destroy_image_view(view, None);
                self.device.destroy_image(image, None);
            } else {
                self.device.destroy_buffer(slot.buffer, None);
            }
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

    /// Free any previously retired slots that the compositor has since released.
    fn reap_retired(&mut self) {
        let mut still_busy = Vec::new();
        for slot in std::mem::take(&mut self.retired) {
            if slot.busy.load(Ordering::Acquire) {
                still_busy.push(slot);
            } else {
                self.free_slot(slot);
            }
        }
        self.retired = still_busy;
    }

    /// Let go of the pool and the staging buffer (a new size, or the end). Slots still on the
    /// display are parked in `retired` and freed as soon as the compositor releases them.
    fn clear(&mut self) {
        self.reap_retired();
        for slot in std::mem::take(&mut self.slots) {
            if slot.busy.load(Ordering::Acquire) {
                self.retired.push(slot);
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
        // RGB where the compositor won't take YUV (said by the picture's surface), and where the
        // YUV picture would be over 16 MiB: NVIDIA's EGL reads the chroma of a larger linear
        // P010 or NV12 wrong (a 4K picture comes out red, luma only) and can crash the
        // compositor (KWin did), though the buffer holds the right values.
        let mut rgb = crate::present::RGB.load(Ordering::Relaxed);
        let yuv = Shape { width, height, sample, rgb: 0, modifier: 0, bt2020: false, place: None };
        // RGB too for an HDR stream whose light is to be placed (`present::FIT`): the pass
        // that converts it is where that is done.
        let place = (*crate::present::FIT.lock().unwrap()).filter(|_| crate::present::LIGHT.lock().unwrap().is_some());
        let too_big = rgb == 0 && (yuv.size() > YUV_AT_MOST || place.is_some());
        if too_big {
            rgb = u32::from_le_bytes(*b"XB30");
        }
        let modifier = if rgb == 0 {
            0
        } else {
            let tiling = match self.tilings.get(&rgb) {
                Some(t) => *t,
                None => {
                    let t = self.tiling(rgb);
                    match t {
                        Some(m) => eprintln!("remoteman: RGB pictures in tiling {m:#x}"),
                        None => eprintln!("remoteman: no tiling both Vulkan and the compositor take for RGB: pictures in memory"),
                    }
                    self.tilings.insert(rgb, t);
                    t
                }
            };
            match tiling {
                Some(m) => m,
                // Only too big or to be placed, with no tiling for RGB: YUV as before.
                None if too_big => {
                    rgb = 0;
                    0
                }
                None => return Ok(None),
            }
        };
        let bt2020 = rgb != 0 && crate::present::LIGHT.lock().unwrap().is_some();
        let place = place.filter(|_| bt2020);
        crate::present::FITTED.store(place.is_some(), Ordering::Relaxed);
        let shape = Shape { width, height, sample, rgb, modifier, bt2020, place };
        self.reap_retired();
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
        let (offset, pitch) = (slot.plane.0 as u32, slot.plane.1 as u32);
        let planes = if shape.rgb != 0 { vec![(fd, offset, pitch)] } else { vec![(fd, 0, pitch), (fd, shape.luma() as u32, pitch)] };
        Ok(Some(Pixels::Dmabuf {
            fourcc: shape.fourcc(),
            modifier: shape.modifier,
            planes,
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
        // The compositor holds its own kernel reference to any live DMA-BUF fds; free our
        // Vulkan handles and close our fds before destroying the device.
        for slot in std::mem::take(&mut self.retired) {
            self.free_slot(slot);
        }
        self.convert.destroy(&self.device);
        // SAFETY: everything made from them is gone (or left to the compositor above).
        unsafe {
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}
