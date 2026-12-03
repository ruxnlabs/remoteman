//! A picture made on one GPU, for trying whether another GPU can read it.
//!
//! On a laptop with two GPUs the compositor draws on the integrated one, and the host
//! encodes on the discrete one by asking the compositor for linear buffers (the one layout
//! both understand) and reading them across. Whether the discrete GPU's driver takes a
//! buffer another GPU allocated is up to the driver, so the host tries it once, with a
//! small linear picture made here on the compositor's GPU, before choosing that way.

use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use anyhow::{Context, Result};
use ash::vk;

/// The DRM layout (modifier) of a plain row-by-row picture.
pub const LINEAR: u64 = 0;

/// A linear BGRx picture in GPU memory, as a DMA-BUF.
pub struct Linear {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
}

impl Drop for Linear {
    fn drop(&mut self) {
        // SAFETY: our own objects, idle (nothing was ever submitted).
        unsafe {
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
            self.device.destroy_device(None);
        }
    }
}

/// Make a `width`×`height` linear picture on the GPU behind the render node `node`.
pub fn linear_on(node: &Path, width: u32, height: u32) -> Result<Linear> {
    let rdev = std::fs::metadata(node).with_context(|| format!("{}", node.display()))?.rdev();
    let (major, minor) = (libc::major(rdev) as i64, libc::minor(rdev) as i64);
    const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;
    // SAFETY: plain Vulkan setup; every handle made here is owned by the returned value, or
    // destroyed before an error is returned.
    unsafe {
        let (_, instance) = crate::vulkan()?;
        let pdev = instance
            .enumerate_physical_devices()?
            .into_iter()
            .find(|&p| {
                let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
                let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
                instance.get_physical_device_properties2(p, &mut props);
                drm.has_render == vk::TRUE && (drm.render_major, drm.render_minor) == (major, minor)
            })
            .with_context(|| format!("no Vulkan device for {}", node.display()))?;
        let family = instance.get_physical_device_queue_family_properties(pdev).iter().position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS) || q.queue_flags.contains(vk::QueueFlags::COMPUTE)).context("no queue")? as u32;
        let exts = [ash::khr::external_memory_fd::NAME.as_ptr(), ash::ext::external_memory_dma_buf::NAME.as_ptr(), ash::ext::image_drm_format_modifier::NAME.as_ptr()];
        let prio = [1.0f32];
        let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&prio)];
        let device = instance.create_device(pdev, &vk::DeviceCreateInfo::default().queue_create_infos(&queues).enabled_extension_names(&exts), None)?;
        let made = (|| {
            let handle = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
            let modifiers = [LINEAR];
            let mut list = vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
            let mut ext = vk::ExternalMemoryImageCreateInfo::default().handle_types(handle);
            let image = device.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(FORMAT)
                    .extent(vk::Extent3D { width, height, depth: 1 })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                    .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED)
                    .push_next(&mut ext)
                    .push_next(&mut list),
                None,
            )?;
            let req = device.get_image_memory_requirements(image);
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(handle);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let memory = match device.allocate_memory(
                &vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(req.memory_type_bits.trailing_zeros()).push_next(&mut export).push_next(&mut dedicated),
                None,
            ) {
                Ok(m) => m,
                Err(e) => {
                    device.destroy_image(image, None);
                    return Err(anyhow::anyhow!("allocate: {e}"));
                }
            };
            let fd = (|| {
                device.bind_image_memory(image, memory, 0)?;
                let mem_fd = ash::khr::external_memory_fd::Device::new(instance, &device);
                let fd = mem_fd.get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(memory).handle_type(handle))?;
                anyhow::Ok(OwnedFd::from_raw_fd(fd))
            })();
            let fd = match fd {
                Ok(fd) => fd,
                Err(e) => {
                    device.destroy_image(image, None);
                    device.free_memory(memory, None);
                    return Err(e);
                }
            };
            let layout = device.get_image_subresource_layout(image, vk::ImageSubresource { aspect_mask: vk::ImageAspectFlags::MEMORY_PLANE_0_EXT, mip_level: 0, array_layer: 0 });
            anyhow::Ok((fd, layout, image, memory))
        })();
        match made {
            Ok((fd, layout, image, memory)) => Ok(Linear { fd, offset: layout.offset as u32, stride: layout.row_pitch as u32, device, image, memory }),
            Err(e) => {
                device.destroy_device(None);
                Err(e)
            }
        }
    }
}
