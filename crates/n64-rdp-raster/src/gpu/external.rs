//! Memory and semaphores that other programs and other interfaces of the GPU can open, by file descriptors.
//!
//! This is n64emu's own code. The protocol is that of `docs/hw/rdp.md`.
#![allow(unsafe_code)]

use std::ffi::CStr;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;

use ash::vk;

use super::vk::{Commands, Context, Dead, Device, unsupported};
use crate::Error;

/// What a device can export, before it is opened.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Found {
    /// Opaque descriptors of buffers and of binary semaphores.
    opaque: bool,
    /// Linux's DMA-BUFs.
    dmabuf: bool,
}

/// The calls that export.
pub(crate) struct External {
    pub found: Found,
    memory: ash::khr::external_memory_fd::Device,
    semaphore: Option<ash::khr::external_semaphore_fd::Device>,
}

const USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::TRANSFER_DST;

impl Found {
    pub fn new(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        has: impl Fn(&CStr) -> bool,
    ) -> Option<Self> {
        if !has(ash::khr::external_memory_fd::NAME) {
            return None;
        }
        let memory = |handle| {
            let info =
                vk::PhysicalDeviceExternalBufferInfo::default().usage(USAGE).handle_type(handle);
            let mut found = vk::ExternalBufferProperties::default();
            // SAFETY: the device is valid and has Vulkan 1.1, which has this call.
            unsafe {
                instance.get_physical_device_external_buffer_properties(physical, &info, &mut found)
            };
            found
                .external_memory_properties
                .external_memory_features
                .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
        };
        let semaphores = has(ash::khr::external_semaphore_fd::NAME) && {
            let info = vk::PhysicalDeviceExternalSemaphoreInfo::default()
                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD);
            let mut found = vk::ExternalSemaphoreProperties::default();
            // SAFETY: as above.
            unsafe {
                instance
                    .get_physical_device_external_semaphore_properties(physical, &info, &mut found);
            }
            found
                .external_semaphore_features
                .contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE)
        };
        let found = Found {
            opaque: semaphores && memory(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD),
            dmabuf: has(ash::ext::external_memory_dma_buf::NAME)
                && memory(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT),
        };
        (found.opaque || found.dmabuf).then_some(found)
    }

    pub fn extensions(self) -> Vec<&'static CStr> {
        let mut names = vec![ash::khr::external_memory_fd::NAME];
        if self.opaque {
            names.push(ash::khr::external_semaphore_fd::NAME);
        }
        if self.dmabuf {
            names.push(ash::ext::external_memory_dma_buf::NAME);
        }
        names
    }

    /// `raw` was made with `extensions`.
    pub fn load(self, instance: &ash::Instance, raw: &ash::Device) -> External {
        External {
            found: self,
            memory: ash::khr::external_memory_fd::Device::new(instance, raw),
            semaphore: self
                .opaque
                .then(|| ash::khr::external_semaphore_fd::Device::new(instance, raw)),
        }
    }
}

/// What a buffer's memory is exported as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Handle {
    Opaque,
    Dmabuf,
}

impl Handle {
    fn vulkan(self) -> vk::ExternalMemoryHandleTypeFlags {
        match self {
            Handle::Opaque => vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD,
            Handle::Dmabuf => vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
        }
    }

    /// The device's calls for it, or why there are none.
    pub fn of(self, device: &Device) -> Result<&External, Error> {
        let external = device.external.as_ref().filter(|e| match self {
            Handle::Opaque => e.found.opaque,
            Handle::Dmabuf => e.found.dmabuf,
        });
        external.ok_or_else(|| {
            unsupported(match self {
                Handle::Opaque => "memory and semaphores that can be exported",
                Handle::Dmabuf => "memory that can be exported as a DMA-BUF",
            })
        })
    }
}

/// A buffer in the GPU's memory, in an allocation of its own that can be exported.
#[derive(Debug)]
pub(crate) struct SharedMemory {
    device: Arc<Device>,
    pub raw: vk::Buffer,
    memory: vk::DeviceMemory,
    handle: Handle,
    pub allocation: u64,
}

impl SharedMemory {
    pub fn new(device: &Arc<Device>, size: u64, handle: Handle) -> Result<Self, Error> {
        handle.of(device)?;
        let mut export =
            vk::ExternalMemoryBufferCreateInfo::default().handle_types(handle.vulkan());
        let info = vk::BufferCreateInfo::default().size(size).usage(USAGE).push_next(&mut export);
        // SAFETY: a buffer with this usage can be exported as this handle, as `Found` saw.
        let raw = unsafe { device.raw.create_buffer(&info, None) }.context("no shared buffer")?;
        // What was made is destroyed with it, also when the rest fails.
        let mut buffer = SharedMemory {
            device: device.clone(),
            raw,
            memory: vk::DeviceMemory::null(),
            handle,
            allocation: 0,
        };
        // SAFETY: the buffer is valid.
        let needs = unsafe { device.raw.get_buffer_memory_requirements(raw) };
        let kind = device
            .memory_kind(needs.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .or_else(|| {
                device.memory_kind(needs.memory_type_bits, vk::MemoryPropertyFlags::empty())
            })
            .ok_or_else(|| unsupported("memory for shared buffers"))?;
        let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(handle.vulkan());
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(raw);
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(kind)
            .push_next(&mut export)
            .push_next(&mut dedicated);
        // SAFETY: the kind of memory is one that the buffer takes, and the allocation is as large as it needs and for it alone.
        unsafe {
            buffer.memory =
                device.raw.allocate_memory(&info, None).context("no memory for a shared buffer")?;
            device
                .raw
                .bind_buffer_memory(raw, buffer.memory, 0)
                .context("no memory for a shared buffer")?;
        }
        buffer.allocation = needs.size;
        Ok(buffer)
    }

    /// A new descriptor of the memory, which the caller owns.
    pub fn export(&self) -> Result<OwnedFd, Error> {
        let external = self.handle.of(&self.device)?;
        let info =
            vk::MemoryGetFdInfoKHR::default().memory(self.memory).handle_type(self.handle.vulkan());
        // SAFETY: the memory was allocated to be exported as this handle.
        let fd = unsafe { external.memory.get_memory_fd(&info) }.context("no descriptor")?;
        // SAFETY: the call made the descriptor for the caller, and nothing else has it.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        self.device.bury(Dead::Buffer(self.raw, self.memory));
    }
}

/// A binary semaphore that can be exported.
#[derive(Debug)]
pub(crate) struct SharedSemaphore {
    device: Arc<Device>,
    pub raw: vk::Semaphore,
}

impl SharedSemaphore {
    pub fn new(device: &Arc<Device>) -> Result<Self, Error> {
        Handle::Opaque.of(device)?;
        let mut export = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut export);
        // SAFETY: binary semaphores can be exported as opaque descriptors, as `Found` saw.
        let raw = unsafe { device.raw.create_semaphore(&info, None) }.context("no semaphore")?;
        Ok(SharedSemaphore { device: device.clone(), raw })
    }

    /// A new descriptor of the semaphore, which the caller owns.
    pub fn export(&self) -> Result<OwnedFd, Error> {
        let calls = Handle::Opaque.of(&self.device)?.semaphore.as_ref();
        let calls = calls.ok_or_else(|| unsupported("semaphores that can be exported"))?;
        let info = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(self.raw)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD);
        // SAFETY: the semaphore was made to be exported as this handle.
        let fd = unsafe { calls.get_semaphore_fd(&info) }.context("no descriptor")?;
        // SAFETY: the call made the descriptor for the caller, and nothing else has it.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

impl Drop for SharedSemaphore {
    fn drop(&mut self) {
        self.device.bury(Dead::Semaphore(self.raw));
    }
}

/// Which way a buffer goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    /// Back to this device, from whoever read it.
    In,
    /// To whoever reads it next.
    Out,
}

/// Hands a buffer over, between this device and what is outside of it.
pub(crate) fn hand_over(commands: &Commands, buffer: &SharedMemory, way: Way) {
    let ours = commands.device.family;
    let outside = vk::QUEUE_FAMILY_EXTERNAL;
    let none = vk::AccessFlags::empty();
    let write = vk::AccessFlags::TRANSFER_WRITE;
    let (from, to, before, after) = match way {
        Way::In => (outside, ours, none, write),
        Way::Out => (ours, outside, write, none),
    };
    // On our side everything is copied into it. What the other side does is ordered by a semaphore or by a fence.
    let (first, second) = match way {
        Way::In => (vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER),
        Way::Out => (vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::BOTTOM_OF_PIPE),
    };
    let barrier = vk::BufferMemoryBarrier::default()
        .src_access_mask(before)
        .dst_access_mask(after)
        .src_queue_family_index(from)
        .dst_queue_family_index(to)
        .buffer(buffer.raw)
        .size(vk::WHOLE_SIZE);
    // SAFETY: the commands are being recorded, outside of a pass, and the buffer is valid.
    unsafe {
        commands.device.raw.cmd_pipeline_barrier(
            commands.raw,
            first,
            second,
            vk::DependencyFlags::empty(),
            &[],
            &[barrier],
            &[],
        );
    }
}
