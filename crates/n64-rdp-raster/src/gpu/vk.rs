//! Vulkan: the device, its memory, images and buffers, and commands. With `pipelines` and `external`, it is the only place of this crate that calls Vulkan.
//!
//! Everything here is private to the crate. An object keeps its device alive. Images, buffers and passes' targets that are dropped are destroyed
//! only when the GPU is done with every batch that can have used them (`Device::bury`). `Renderer` keeps everything else for as long.
#![allow(unsafe_code)]

use std::ffi::CStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ash::vk;

use crate::Error;
use crate::rect::Area;

/// Textures that shaders can name by number.
const MOST_TEXTURES: u32 = 8192;
/// What a block of memory that many images share has.
const BLOCK_BYTES: u64 = 32 << 20;

pub(crate) fn error(what: &str, result: vk::Result) -> Error {
    Error {
        device_lost: result == vk::Result::ERROR_DEVICE_LOST,
        message: format!("the raster renderer: {what}: {result}"),
    }
}

pub(crate) fn unsupported(what: &str) -> Error {
    Error {
        device_lost: false,
        message: format!("the raster renderer needs {what}, which this GPU does not have"),
    }
}

pub(crate) trait Context<T> {
    fn context(self, what: &str) -> Result<T, Error>;
}

impl<T> Context<T> for Result<T, vk::Result> {
    fn context(self, what: &str) -> Result<T, Error> {
        self.map_err(|e| error(what, e))
    }
}

/// Memory that parts are taken from.
struct Block {
    memory: vk::DeviceMemory,
    kind: u32,
    /// Free parts, as an offset and a size, in order.
    free: Vec<(u64, u64)>,
}

/// A part of a block, or memory of its own.
#[derive(Clone, Copy, Debug)]
pub(super) struct Part {
    memory: vk::DeviceMemory,
    offset: u64,
    size: u64,
    shared: bool,
}

/// Something that was dropped, and that the GPU may still use.
pub(super) enum Dead {
    Image(vk::Image, vk::ImageView, Part),
    Buffer(vk::Buffer, vk::DeviceMemory),
    Targets(vk::Framebuffer),
    #[cfg(unix)]
    Semaphore(vk::Semaphore),
}

pub(crate) struct Device {
    pub raw: ash::Device,
    instance: ash::Instance,
    _entry: ash::Entry,
    queue: vk::Queue,
    pub family: u32,
    memory: vk::PhysicalDeviceMemoryProperties,
    blocks: Mutex<Vec<Block>>,
    /// The number of the batch that is open, or that will be next.
    batch: AtomicU64,
    /// With the number of the last batch that can use it.
    dead: Mutex<Vec<(u64, Dead)>>,
    /// The format of color targets.
    pub color_format: vk::Format,
    /// It has 16 bits for each channel, and not 8.
    pub deep_color: bool,
    pub textures: u32,
    pub largest_image: u32,
    #[cfg(unix)]
    pub external: Option<super::external::External>,
    #[cfg(any(target_os = "android", target_os = "macos"))]
    physical: vk::PhysicalDevice,
    /// Whether what [`forge_gpu_picture`] needs is on.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub shows_pictures: bool,
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Device").field("color_format", &self.color_format).finish_non_exhaustive()
    }
}

/// Destroys what was made so far, when the rest of a device cannot be made.
struct InstanceGuard(Option<ash::Instance>);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if let Some(instance) = self.0.take() {
            // SAFETY: the instance is valid, and nothing that was made from it is left.
            unsafe { instance.destroy_instance(None) };
        }
    }
}

fn has(extensions: &[vk::ExtensionProperties], name: &CStr) -> bool {
    extensions.iter().any(|e| e.extension_name_as_c_str() == Ok(name))
}

/// The Vulkan library that the exact RDP uses, and an instance that also has devices with only a part of Vulkan, as MoltenVK's are.
pub(crate) fn instance() -> Result<(ash::Entry, ash::Instance), Error> {
    let entry = n64_rdp::load_entry()?;
    // SAFETY: the entry points are loaded.
    let available = unsafe { entry.enumerate_instance_extension_properties(None) }
        .context("instance extensions")?;
    let mut names = Vec::new();
    let mut flags = vk::InstanceCreateFlags::empty();
    if has(&available, ash::khr::portability_enumeration::NAME) {
        names.push(ash::khr::portability_enumeration::NAME.as_ptr());
        flags |= vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR;
    }
    let application = vk::ApplicationInfo::default()
        .application_name(c"n64-rdp-raster")
        .api_version(vk::API_VERSION_1_1);
    let info = vk::InstanceCreateInfo::default()
        .application_info(&application)
        .enabled_extension_names(&names)
        .flags(flags);
    // SAFETY: `info` and all that it points at live until the call returns, and the names are extensions that the loader has.
    let instance = unsafe { entry.create_instance(&info, None) }.context("no instance")?;
    Ok((entry, instance))
}

impl Device {
    /// Opens the device with this UUID. Without `deep`, color targets have 8 bits for each channel, as on a GPU with little memory.
    pub fn open(uuid: [u8; 16], deep: bool) -> Result<Arc<Device>, Error> {
        let (entry, instance) = instance()?;
        let mut guard = InstanceGuard(Some(instance.clone()));

        // SAFETY: the instance is valid.
        let all = unsafe { instance.enumerate_physical_devices() }.context("no devices")?;
        let physical = all.into_iter().find(|&p| {
            let mut id = vk::PhysicalDeviceIDProperties::default();
            let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
            // SAFETY: the device is one of the instance's.
            let version = unsafe { instance.get_physical_device_properties(p) }.api_version;
            if version < vk::API_VERSION_1_1 {
                return false;
            }
            // SAFETY: as above, and it has Vulkan 1.1, which has this call and the structure in the chain.
            unsafe { instance.get_physical_device_properties2(p, &mut properties) };
            id.device_uuid == uuid
        });
        let physical = physical.ok_or_else(|| Error {
            device_lost: false,
            message: "the raster renderer: the GPU is not there, or it has no Vulkan 1.1".into(),
        })?;

        // SAFETY: the physical device is valid, here and below.
        let extensions = unsafe { instance.enumerate_device_extension_properties(physical) }
            .context("device extensions")?;
        if !has(&extensions, ash::ext::descriptor_indexing::NAME) {
            return Err(unsupported("VK_EXT_descriptor_indexing"));
        }
        let mut indexing = vk::PhysicalDeviceDescriptorIndexingFeatures::default();
        let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut indexing);
        // SAFETY: as above, and the chain has only a structure of an extension that the device has.
        unsafe { instance.get_physical_device_features2(physical, &mut features) };
        let features = features.features;
        let needs = [
            (features.dual_src_blend, "dualSrcBlend"),
            (features.depth_clamp, "depthClamp"),
            (features.robust_buffer_access, "robustBufferAccess"),
            (indexing.runtime_descriptor_array, "runtimeDescriptorArray"),
            (
                indexing.shader_sampled_image_array_non_uniform_indexing,
                "shaderSampledImageArrayNonUniformIndexing",
            ),
            (indexing.descriptor_binding_partially_bound, "descriptorBindingPartiallyBound"),
            (
                indexing.descriptor_binding_sampled_image_update_after_bind,
                "descriptorBindingSampledImageUpdateAfterBind",
            ),
            (
                indexing.descriptor_binding_update_unused_while_pending,
                "descriptorBindingUpdateUnusedWhilePending",
            ),
        ];
        if let Some((_, name)) = needs.iter().find(|n| n.0 == vk::FALSE) {
            return Err(unsupported(name));
        }

        let mut limits = vk::PhysicalDeviceDescriptorIndexingProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut limits);
        // SAFETY: as for the features.
        unsafe { instance.get_physical_device_properties2(physical, &mut properties) };
        let core = properties.properties.limits;
        let largest_image = core.max_image_dimension2_d.min(0x4000);
        let storage_buffers = core.max_per_stage_descriptor_storage_buffers;
        let textures = MOST_TEXTURES
            .min(limits.max_per_stage_descriptor_update_after_bind_sampled_images)
            .min(limits.max_descriptor_set_update_after_bind_sampled_images)
            .min(limits.max_per_stage_update_after_bind_resources)
            .saturating_sub(64);
        if textures < 256 {
            return Err(unsupported("256 textures for a shader"));
        }
        // Vulkan promises only 4.
        if storage_buffers < 5 {
            return Err(unsupported("5 storage buffers for a shader"));
        }

        // SAFETY: the physical device is valid.
        let families = unsafe { instance.get_physical_device_queue_family_properties(physical) };
        let wanted = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
        let family = families
            .iter()
            .position(|f| f.queue_flags.contains(wanted))
            .ok_or_else(|| unsupported("a queue for graphics and compute"))?
            as u32;
        // SAFETY: the physical device is valid.
        let memory = unsafe { instance.get_physical_device_memory_properties(physical) };

        let format = |format, wanted| {
            // SAFETY: the physical device is valid.
            let p = unsafe { instance.get_physical_device_format_properties(physical, format) };
            p.optimal_tiling_features.contains(wanted)
        };
        let target = vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND
            | vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::TRANSFER_DST;
        // The base's own rule: with little memory, 8 bits are enough.
        let largest_heap = memory
            .memory_heaps_as_slice()
            .iter()
            .filter(|h| h.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
            .map(|h| h.size)
            .max();
        let deep_color = deep
            && largest_heap.unwrap_or(0) > 512 << 20
            && format(vk::Format::R16G16B16A16_UNORM, target);
        let depth = vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT
            | vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::TRANSFER_DST;
        if !format(vk::Format::D32_SFLOAT, depth) {
            return Err(unsupported("D32_SFLOAT depth images that can be sampled"));
        }

        let mut names = vec![ash::ext::descriptor_indexing::NAME.as_ptr()];
        if has(&extensions, ash::khr::portability_subset::NAME) {
            names.push(ash::khr::portability_subset::NAME.as_ptr());
        }
        #[cfg(unix)]
        let external = super::external::Found::new(&instance, physical, |n| has(&extensions, n));
        #[cfg(unix)]
        if let Some(external) = &external {
            names.extend(external.extensions().iter().map(|n| n.as_ptr()));
        }
        #[cfg(any(target_os = "android", target_os = "macos"))]
        let shows_pictures =
            forge_gpu_picture::extensions(|n| has(&extensions, n)).is_some_and(|needed| {
                let there = external.as_ref().map(|e| e.extensions()).unwrap_or_default();
                names.extend(needed.iter().filter(|n| !there.contains(n)).map(|n| n.as_ptr()));
                true
            });

        let enabled = vk::PhysicalDeviceFeatures::default()
            .dual_src_blend(true)
            .depth_clamp(true)
            .robust_buffer_access(true);
        let mut indexing = vk::PhysicalDeviceDescriptorIndexingFeatures::default()
            .runtime_descriptor_array(true)
            .shader_sampled_image_array_non_uniform_indexing(true)
            .descriptor_binding_partially_bound(true)
            .descriptor_binding_sampled_image_update_after_bind(true)
            .descriptor_binding_update_unused_while_pending(true);
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&[1.0])];
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&names)
            .enabled_features(&enabled)
            .push_next(&mut indexing);
        // SAFETY: `info` and all that it points at live until the call returns, and every extension and feature in it was found above.
        let raw = unsafe { instance.create_device(physical, &info, None) }.context("no device")?;
        // SAFETY: the device was made with one queue of this family.
        let queue = unsafe { raw.get_device_queue(family, 0) };
        guard.0 = None;
        Ok(Arc::new(Device {
            #[cfg(unix)]
            external: external.map(|e| e.load(&instance, &raw)),
            #[cfg(any(target_os = "android", target_os = "macos"))]
            physical,
            #[cfg(any(target_os = "android", target_os = "macos"))]
            shows_pictures,
            raw,
            instance,
            _entry: entry,
            queue,
            family,
            memory,
            blocks: Mutex::new(Vec::new()),
            batch: AtomicU64::new(1),
            dead: Mutex::new(Vec::new()),
            color_format: if deep_color {
                vk::Format::R16G16B16A16_UNORM
            } else {
                vk::Format::R8G8B8A8_UNORM
            },
            deep_color,
            textures,
            largest_image,
        }))
    }

    /// The ring of the pictures that the system shows from where they are.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub fn picture_ring(&self) -> Option<forge_gpu_picture::Ring> {
        if !self.shows_pictures {
            return None;
        }
        // SAFETY: the device was made from this instance with the extensions, and [`super::pictures::Pictures`] frees the ring before it.
        unsafe { forge_gpu_picture::Ring::new(&self.instance, self.physical, &self.raw) }
    }

    pub fn wait_idle(&self) {
        // SAFETY: the device is valid, and only this renderer's thread uses the queue. A failure leaves nothing to wait for.
        let _ = unsafe { self.raw.device_wait_idle() };
    }

    /// The first kind of memory in `bits` with all of these flags.
    pub fn memory_kind(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Option<u32> {
        let kinds = self.memory.memory_types_as_slice();
        (0..kinds.len() as u32)
            .find(|&i| bits & (1 << i) != 0 && kinds[i as usize].property_flags.contains(flags))
    }

    /// Memory for an image. Small ones share blocks.
    fn allocate(&self, needs: vk::MemoryRequirements) -> Result<Part, Error> {
        let kind = self
            .memory_kind(needs.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .or_else(|| self.memory_kind(needs.memory_type_bits, vk::MemoryPropertyFlags::empty()))
            .ok_or_else(|| unsupported("memory for images"))?;
        let make = |size| {
            let info =
                vk::MemoryAllocateInfo::default().allocation_size(size).memory_type_index(kind);
            // SAFETY: the kind of memory is one of the device's.
            unsafe { self.raw.allocate_memory(&info, None) }.context("no memory for an image")
        };
        if needs.size > BLOCK_BYTES / 8 {
            return Ok(Part {
                memory: make(needs.size)?,
                offset: 0,
                size: needs.size,
                shared: false,
            });
        }
        let mut blocks = self.blocks.lock().unwrap_or_else(PoisonError::into_inner);
        for block in blocks.iter_mut().filter(|b| b.kind == kind) {
            for i in 0..block.free.len() {
                let (start, size) = block.free[i];
                let offset = start.next_multiple_of(needs.alignment.max(1));
                let end = offset + needs.size;
                if end <= start + size {
                    let mut left = Vec::with_capacity(2);
                    if offset > start {
                        left.push((start, offset - start));
                    }
                    if end < start + size {
                        left.push((end, start + size - end));
                    }
                    block.free.splice(i..=i, left);
                    return Ok(Part {
                        memory: block.memory,
                        offset,
                        size: needs.size,
                        shared: true,
                    });
                }
            }
        }
        let memory = make(BLOCK_BYTES)?;
        blocks.push(Block { memory, kind, free: vec![(needs.size, BLOCK_BYTES - needs.size)] });
        Ok(Part { memory, offset: 0, size: needs.size, shared: true })
    }

    fn release(&self, part: &Part) {
        if !part.shared {
            // SAFETY: only one image had this memory, and it is destroyed.
            unsafe { self.raw.free_memory(part.memory, None) };
            return;
        }
        let mut blocks = self.blocks.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(i) = blocks.iter().position(|b| b.memory == part.memory) else { return };
        let free = &mut blocks[i].free;
        let at = free.partition_point(|f| f.0 < part.offset);
        free.insert(at, (part.offset, part.size));
        if at + 1 < free.len() && free[at].0 + free[at].1 == free[at + 1].0 {
            free[at].1 += free[at + 1].1;
            free.remove(at + 1);
        }
        if at > 0 && free[at - 1].0 + free[at - 1].1 == free[at].0 {
            free[at - 1].1 += free[at].1;
            free.remove(at);
        }
        if blocks[i].free == [(0, BLOCK_BYTES)] {
            let block = blocks.remove(i);
            // SAFETY: no image has a part of this block any more.
            unsafe { self.raw.free_memory(block.memory, None) };
        }
    }

    /// Keeps something until the GPU is done with the open batch.
    pub(super) fn bury(&self, dead: Dead) {
        let batch = self.batch.load(Ordering::Relaxed);
        self.dead.lock().unwrap_or_else(PoisonError::into_inner).push((batch, dead));
    }

    pub fn batch(&self) -> u64 {
        self.batch.load(Ordering::Relaxed)
    }

    /// The open batch was submitted, and another one is next.
    pub fn next_batch(&self) {
        self.batch.fetch_add(1, Ordering::Relaxed);
    }

    /// The GPU is done with this batch, and with all before it.
    pub fn batch_is_done(&self, batch: u64) {
        let mut dead = self.dead.lock().unwrap_or_else(PoisonError::into_inner);
        for (_, dead) in dead.extract_if(.., |d| d.0 <= batch) {
            self.destroy(dead);
        }
    }

    fn destroy(&self, dead: Dead) {
        // SAFETY: the GPU is done with it, and its only owner was dropped. What was not made is null, which is ignored. Freeing memory unmaps it.
        unsafe {
            match dead {
                Dead::Image(image, view, part) => {
                    self.raw.destroy_image_view(view, None);
                    self.raw.destroy_image(image, None);
                    self.release(&part);
                }
                Dead::Buffer(buffer, memory) => {
                    self.raw.destroy_buffer(buffer, None);
                    self.raw.free_memory(memory, None);
                }
                Dead::Targets(targets) => self.raw.destroy_framebuffer(targets, None),
                #[cfg(unix)]
                Dead::Semaphore(semaphore) => self.raw.destroy_semaphore(semaphore, None),
            }
        }
    }

    pub fn submit(
        &self,
        commands: &Commands,
        fence: vk::Fence,
        wait: Option<vk::Semaphore>,
        signal: Option<vk::Semaphore>,
    ) -> Result<(), Error> {
        let buffers = [commands.raw];
        let (wait, signal) = (wait.as_slice(), signal.as_slice());
        let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
        let info = vk::SubmitInfo::default()
            .command_buffers(&buffers)
            .wait_semaphores(wait)
            .wait_dst_stage_mask(&stages[..wait.len()])
            .signal_semaphores(signal);
        // SAFETY: the commands were ended, all that they use is kept until the fence is signaled, the fence is not in use, and only this
        // renderer's thread uses the queue.
        unsafe { self.raw.queue_submit(self.queue, &[info], fence) }.context("no submission")
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.batch_is_done(u64::MAX);
        let blocks = self.blocks.get_mut().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: every object of the device kept it alive, so none is left, and with them no commands. The instance has no other device.
        unsafe {
            for block in blocks.drain(..) {
                self.raw.free_memory(block.memory, None);
            }
            self.raw.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// What commands do with an image next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Use {
    Nothing,
    ColorTarget,
    DepthTarget,
    /// The depth test and shaders read it.
    DepthRead,
    Sampled,
    Storage,
    CopyFrom,
    CopyTo,
}

impl Use {
    fn vulkan(self) -> (vk::ImageLayout, vk::PipelineStageFlags, vk::AccessFlags) {
        use vk::{AccessFlags as A, ImageLayout as L, PipelineStageFlags as S};
        let depth_tests = S::EARLY_FRAGMENT_TESTS | S::LATE_FRAGMENT_TESTS;
        match self {
            Use::Nothing => (L::UNDEFINED, S::TOP_OF_PIPE, A::empty()),
            Use::ColorTarget => (
                L::COLOR_ATTACHMENT_OPTIMAL,
                S::COLOR_ATTACHMENT_OUTPUT,
                A::COLOR_ATTACHMENT_READ | A::COLOR_ATTACHMENT_WRITE,
            ),
            Use::DepthTarget => (
                L::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                depth_tests,
                A::DEPTH_STENCIL_ATTACHMENT_READ | A::DEPTH_STENCIL_ATTACHMENT_WRITE,
            ),
            Use::DepthRead => (
                L::DEPTH_STENCIL_READ_ONLY_OPTIMAL,
                depth_tests | S::FRAGMENT_SHADER,
                A::DEPTH_STENCIL_ATTACHMENT_READ | A::SHADER_READ,
            ),
            Use::Sampled => (L::SHADER_READ_ONLY_OPTIMAL, S::FRAGMENT_SHADER, A::SHADER_READ),
            Use::Storage => (L::GENERAL, S::COMPUTE_SHADER, A::SHADER_WRITE),
            Use::CopyFrom => (L::TRANSFER_SRC_OPTIMAL, S::TRANSFER, A::TRANSFER_READ),
            Use::CopyTo => (L::TRANSFER_DST_OPTIMAL, S::TRANSFER, A::TRANSFER_WRITE),
        }
    }
}

/// An image with its memory and its view.
#[derive(Debug)]
pub(crate) struct Image {
    device: Arc<Device>,
    raw: vk::Image,
    pub view: vk::ImageView,
    part: Part,
    pub width: u32,
    pub height: u32,
    aspect: vk::ImageAspectFlags,
    last: Use,
}

impl Image {
    pub fn new(
        device: &Arc<Device>,
        format: vk::Format,
        width: u32,
        height: u32,
        usage: vk::ImageUsageFlags,
    ) -> Result<Image, Error> {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage);
        // SAFETY: the format has the usage (checked when the device was opened, or required by Vulkan), and the size is within its limits.
        let raw = unsafe { device.raw.create_image(&info, None) }.context("no image")?;
        // SAFETY: the image is valid.
        let needs = unsafe { device.raw.get_image_memory_requirements(raw) };
        let part = match device.allocate(needs) {
            Ok(part) => part,
            Err(e) => {
                // SAFETY: nothing uses the image yet.
                unsafe { device.raw.destroy_image(raw, None) };
                return Err(e);
            }
        };
        let aspect = if format == vk::Format::D32_SFLOAT {
            vk::ImageAspectFlags::DEPTH
        } else {
            vk::ImageAspectFlags::COLOR
        };
        // It is destroyed with its memory from here on, also when the rest fails.
        let mut image = Image {
            device: device.clone(),
            raw,
            view: vk::ImageView::null(),
            part,
            width,
            height,
            aspect,
            last: Use::Nothing,
        };
        // SAFETY: the memory is of a kind that the image takes, and the part is as large and aligned as it needs.
        unsafe { device.raw.bind_image_memory(raw, image.part.memory, image.part.offset) }
            .context("no memory for an image")?;
        let info = vk::ImageViewCreateInfo::default()
            .image(raw)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(range(aspect));
        // SAFETY: the image has its memory, and the view is of all of it.
        image.view = unsafe { device.raw.create_image_view(&info, None) }.context("no view")?;
        Ok(image)
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        self.device.bury(Dead::Image(self.raw, self.view, self.part));
    }
}

fn range(aspect: vk::ImageAspectFlags) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(1).layer_count(1)
}

/// A buffer that the host can write or read, with its memory mapped.
#[derive(Debug)]
pub(crate) struct HostBuffer {
    device: Arc<Device>,
    pub raw: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *mut u8,
    pub size: usize,
}

// SAFETY: the mapped memory belongs to this buffer alone, and is only reached through `&` for reading and `&mut` for writing.
unsafe impl Send for HostBuffer {}
// SAFETY: as above.
unsafe impl Sync for HostBuffer {}

impl HostBuffer {
    /// `read`: the host reads it, so it is best in cached memory.
    pub fn new(
        device: &Arc<Device>,
        size: usize,
        usage: vk::BufferUsageFlags,
        read: bool,
    ) -> Result<HostBuffer, Error> {
        use vk::MemoryPropertyFlags as F;
        let info = vk::BufferCreateInfo::default().size(size as u64).usage(usage);
        // SAFETY: the size is not 0, and the usage is a valid one.
        let raw = unsafe { device.raw.create_buffer(&info, None) }.context("no buffer")?;
        let mut buffer = HostBuffer {
            device: device.clone(),
            raw,
            memory: vk::DeviceMemory::null(),
            mapped: std::ptr::null_mut(),
            size,
        };
        // SAFETY: the buffer is valid.
        let needs = unsafe { device.raw.get_buffer_memory_requirements(raw) };
        let host = F::HOST_VISIBLE | F::HOST_COHERENT;
        let best = if read { host | F::HOST_CACHED } else { host | F::DEVICE_LOCAL };
        let bits = needs.memory_type_bits;
        // Vulkan always has coherent memory for buffers.
        let kinds = [device.memory_kind(bits, best), device.memory_kind(bits, host)];
        let mut memory = Err(unsupported("memory for buffers"));
        for kind in kinds.into_iter().flatten() {
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(needs.size)
                .memory_type_index(kind);
            // SAFETY: the kind of memory is one of the device's.
            memory = unsafe { device.raw.allocate_memory(&info, None) }
                .context("no memory for a buffer");
            if memory.is_ok() {
                break;
            }
        }
        buffer.memory = memory?;
        // SAFETY: the memory is of a kind that the buffer takes and as large as it needs, and nothing else has it. It can be mapped, and stays
        // so until it is freed.
        let mapped = unsafe {
            device.raw.bind_buffer_memory(raw, buffer.memory, 0).and_then(|()| {
                device.raw.map_memory(buffer.memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
            })
        };
        buffer.mapped = mapped.context("no mapped memory")?.cast();
        Ok(buffer)
    }

    pub fn write(&mut self, offset: usize, bytes: &[u8]) {
        if offset.checked_add(bytes.len()).is_none_or(|end| end > self.size) {
            return;
        }
        // SAFETY: the range is inside of the mapping, which nothing else writes. The renderer writes only what no running commands read.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.mapped.add(offset), bytes.len());
        }
    }

    /// The first bytes, once the commands that wrote them are done.
    pub fn read(&self, size: usize, out: &mut Vec<u8>) {
        out.clear();
        // SAFETY: the range is inside of the mapping, whose memory is coherent, and the renderer waited for the commands that wrote it.
        out.extend_from_slice(unsafe {
            std::slice::from_raw_parts(self.mapped, size.min(self.size))
        });
    }
}

impl Drop for HostBuffer {
    fn drop(&mut self) {
        self.device.bury(Dead::Buffer(self.raw, self.memory));
    }
}

/// Descriptor sets that live as long as a batch of commands.
#[derive(Debug)]
pub(crate) struct Sets {
    device: Arc<Device>,
    pools: Vec<vk::DescriptorPool>,
    current: usize,
}

const SETS_IN_POOL: u32 = 256;

impl Sets {
    pub fn new(device: &Arc<Device>) -> Self {
        Sets { device: device.clone(), pools: Vec::new(), current: 0 }
    }

    pub fn reset(&mut self) -> Result<(), Error> {
        for &pool in &self.pools {
            // SAFETY: the GPU is done with the batch that used these sets.
            unsafe {
                self.device.raw.reset_descriptor_pool(pool, vk::DescriptorPoolResetFlags::empty())
            }
            .context("no descriptor pool")?;
        }
        self.current = 0;
        Ok(())
    }

    pub fn allocate(
        &mut self,
        layout: vk::DescriptorSetLayout,
    ) -> Result<vk::DescriptorSet, Error> {
        loop {
            if let Some(&pool) = self.pools.get(self.current) {
                let layouts = [layout];
                let info = vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&layouts);
                // SAFETY: the pool and the layout are valid.
                match unsafe { self.device.raw.allocate_descriptor_sets(&info) } {
                    Ok(sets) => return Ok(sets[0]),
                    Err(
                        vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL,
                    ) if self.current + 1 < self.pools.len() || self.pools.len() < 1024 => {
                        self.current += 1;
                    }
                    Err(e) => return Err(error("no descriptor set", e)),
                }
                continue;
            }
            let size = |ty, count| vk::DescriptorPoolSize { ty, descriptor_count: count };
            let sizes = [
                size(vk::DescriptorType::STORAGE_BUFFER, SETS_IN_POOL * 5),
                size(vk::DescriptorType::SAMPLED_IMAGE, SETS_IN_POOL),
                size(vk::DescriptorType::STORAGE_IMAGE, SETS_IN_POOL),
                size(vk::DescriptorType::SAMPLER, SETS_IN_POOL * 9),
            ];
            let info =
                vk::DescriptorPoolCreateInfo::default().max_sets(SETS_IN_POOL).pool_sizes(&sizes);
            // SAFETY: the sizes are not 0.
            let pool = unsafe { self.device.raw.create_descriptor_pool(&info, None) }
                .context("no descriptor pool")?;
            self.pools.push(pool);
            self.current = self.pools.len() - 1;
        }
    }

    pub fn write_buffer(&self, set: vk::DescriptorSet, binding: u32, part: BufferPart) {
        let info = [vk::DescriptorBufferInfo {
            buffer: part.buffer,
            offset: part.offset as u64,
            range: part.size.max(4) as u64,
        }];
        let write = vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(binding)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(&info);
        // SAFETY: no commands use the set yet, and the part is inside of its buffer.
        unsafe { self.device.raw.update_descriptor_sets(&[write], &[]) };
    }

    pub fn write_image(&self, set: vk::DescriptorSet, binding: u32, image: &Image, to: Use) {
        let kind = if to == Use::Storage {
            vk::DescriptorType::STORAGE_IMAGE
        } else {
            vk::DescriptorType::SAMPLED_IMAGE
        };
        write_image(&self.device, set, binding, 0, image, to, kind);
    }
}

impl Drop for Sets {
    fn drop(&mut self) {
        for &pool in &self.pools {
            // SAFETY: the GPU is done with the sets.
            unsafe { self.device.raw.destroy_descriptor_pool(pool, None) };
        }
    }
}

fn write_image(
    device: &Device,
    set: vk::DescriptorSet,
    binding: u32,
    element: u32,
    image: &Image,
    to: Use,
    kind: vk::DescriptorType,
) {
    let info =
        [vk::DescriptorImageInfo::default().image_view(image.view).image_layout(to.vulkan().0)];
    let write = vk::WriteDescriptorSet::default()
        .dst_set(set)
        .dst_binding(binding)
        .dst_array_element(element)
        .descriptor_type(kind)
        .image_info(&info);
    // SAFETY: no commands use this element of the set, and the image is valid.
    unsafe { device.raw.update_descriptor_sets(&[write], &[]) };
}

/// The set with all textures, which shaders name by number. It can change while commands use other textures of it.
#[derive(Debug)]
pub(crate) struct TextureSet {
    device: Arc<Device>,
    pool: vk::DescriptorPool,
    pub raw: vk::DescriptorSet,
}

impl TextureSet {
    pub fn new(device: &Arc<Device>, layout: vk::DescriptorSetLayout) -> Result<Self, Error> {
        let sizes = [vk::DescriptorPoolSize {
            ty: vk::DescriptorType::SAMPLED_IMAGE,
            descriptor_count: device.textures,
        }];
        let info = vk::DescriptorPoolCreateInfo::default()
            .flags(vk::DescriptorPoolCreateFlags::UPDATE_AFTER_BIND)
            .max_sets(1)
            .pool_sizes(&sizes);
        // SAFETY: the sizes are within the limits that the device gave.
        let pool = unsafe { device.raw.create_descriptor_pool(&info, None) }
            .context("no descriptor pool")?;
        let mut set = TextureSet { device: device.clone(), pool, raw: vk::DescriptorSet::null() };
        let layouts = [layout];
        let info =
            vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts);
        // SAFETY: the pool has room for this one set.
        set.raw =
            unsafe { device.raw.allocate_descriptor_sets(&info) }.context("no descriptor set")?[0];
        Ok(set)
    }

    /// `slot` is one that no running commands use.
    pub fn write(&self, slot: u32, image: &Image) {
        write_image(
            &self.device,
            self.raw,
            0,
            slot,
            image,
            Use::Sampled,
            vk::DescriptorType::SAMPLED_IMAGE,
        );
    }
}

impl Drop for TextureSet {
    fn drop(&mut self) {
        // SAFETY: the renderer waits for the GPU before it drops the set.
        unsafe { self.device.raw.destroy_descriptor_pool(self.pool, None) };
    }
}

/// A part of a buffer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BufferPart {
    pub buffer: vk::Buffer,
    pub offset: usize,
    pub size: usize,
}

/// How commands copy rows of pixels from an image into a buffer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rows {
    pub buffer: vk::Buffer,
    pub offset: u64,
    /// Pixels from one row to the next in the buffer.
    pub stride: u32,
    pub width: u32,
    pub height: u32,
}

/// A command buffer that is being recorded.
#[derive(Debug)]
pub(crate) struct Commands {
    pub device: Arc<Device>,
    pool: vk::CommandPool,
    pub raw: vk::CommandBuffer,
}

impl Commands {
    pub fn new(device: &Arc<Device>) -> Result<Commands, Error> {
        let info = vk::CommandPoolCreateInfo::default().queue_family_index(device.family);
        // SAFETY: the family is the one of the device's queue.
        let pool =
            unsafe { device.raw.create_command_pool(&info, None) }.context("no command pool")?;
        let mut commands =
            Commands { device: device.clone(), pool, raw: vk::CommandBuffer::null() };
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: the pool is valid.
        commands.raw =
            unsafe { device.raw.allocate_command_buffers(&info) }.context("no command buffer")?[0];
        Ok(commands)
    }

    /// Starts from nothing. The GPU is done with what was recorded before.
    pub fn begin(&self) -> Result<(), Error> {
        let info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the GPU is done with the pool's only command buffer.
        unsafe {
            self.device
                .raw
                .reset_command_pool(self.pool, vk::CommandPoolResetFlags::empty())
                .and_then(|()| self.device.raw.begin_command_buffer(self.raw, &info))
        }
        .context("no command buffer")
    }

    pub fn end(&self) -> Result<(), Error> {
        // SAFETY: the buffer is being recorded, and no pass is open.
        unsafe { self.device.raw.end_command_buffer(self.raw) }.context("no command buffer")
    }

    /// What was done with the image before is finished, and it is ready for `to`. With `discard`, its pixels may be lost.
    pub fn prepare(&self, image: &mut Image, to: Use, discard: bool) {
        let writes = !matches!(to, Use::Sampled | Use::DepthRead | Use::CopyFrom);
        if image.last == to && !writes {
            return;
        }
        let (old, before, before_access) = image.last.vulkan();
        let (new, after, after_access) = to.vulkan();
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(before_access)
            .dst_access_mask(after_access)
            .old_layout(if discard { vk::ImageLayout::UNDEFINED } else { old })
            .new_layout(new)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image.raw)
            .subresource_range(range(image.aspect));
        image.last = to;
        // SAFETY: the buffer is being recorded, outside of a pass, and the image was left in the layout that `last` says.
        unsafe {
            self.device.raw.cmd_pipeline_barrier(
                self.raw,
                before,
                after,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
    }

    /// Fills the whole image with this color, or for a depth image with the first number.
    pub fn clear(&self, image: &mut Image, value: [f32; 4]) {
        self.prepare(image, Use::CopyTo, true);
        let ranges = [range(image.aspect)];
        let layout = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
        // SAFETY: the buffer is being recorded, outside of a pass, and the image is in this layout and has the usage for it.
        unsafe {
            if image.aspect == vk::ImageAspectFlags::DEPTH {
                let value = vk::ClearDepthStencilValue { depth: value[0], stencil: 0 };
                self.device
                    .raw
                    .cmd_clear_depth_stencil_image(self.raw, image.raw, layout, &value, &ranges);
            } else {
                let value = vk::ClearColorValue { float32: value };
                self.device.raw.cmd_clear_color_image(self.raw, image.raw, layout, &value, &ranges);
            }
        }
    }

    /// Opens a pass on images that `prepare` made ready.
    pub fn begin_pass(
        &self,
        pass: vk::RenderPass,
        color: Option<&Image>,
        depth: Option<&Image>,
    ) -> Result<(), Error> {
        let views: Vec<_> = color.into_iter().chain(depth).map(|i| i.view).collect();
        let size = |f: fn(&Image) -> u32| color.into_iter().chain(depth).map(f).min().unwrap_or(1);
        let extent = vk::Extent2D { width: size(|i| i.width), height: size(|i| i.height) };
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(pass)
            .attachments(&views)
            .width(extent.width)
            .height(extent.height)
            .layers(1);
        // SAFETY: the pass has these attachments, in this order and with these formats, and each is at least as large.
        let raw =
            unsafe { self.device.raw.create_framebuffer(&info, None) }.context("no framebuffer")?;
        self.device.bury(Dead::Targets(raw));
        let info = vk::RenderPassBeginInfo::default()
            .render_pass(pass)
            .framebuffer(raw)
            .render_area(vk::Rect2D { offset: vk::Offset2D::default(), extent });
        // SAFETY: the buffer is being recorded, no pass is open, and the images are in the layouts that the pass names.
        unsafe {
            self.device.raw.cmd_begin_render_pass(self.raw, &info, vk::SubpassContents::INLINE);
        }
        Ok(())
    }

    pub fn end_pass(&self) {
        // SAFETY: a pass is open.
        unsafe { self.device.raw.cmd_end_render_pass(self.raw) };
    }

    pub fn viewport(&self, width: f32, height: f32) {
        let viewport =
            vk::Viewport { x: 0.0, y: 0.0, width, height, min_depth: 0.0, max_depth: 1.0 };
        // SAFETY: the buffer is being recorded, and the size is within an image's.
        unsafe { self.device.raw.cmd_set_viewport(self.raw, 0, &[viewport]) };
    }

    pub fn scissor(&self, area: Area) {
        // SAFETY: the buffer is being recorded, and the area is within an image's size.
        unsafe { self.device.raw.cmd_set_scissor(self.raw, 0, &[rect(area)]) };
    }

    pub fn bind(&self, point: vk::PipelineBindPoint, pipeline: vk::Pipeline) {
        // SAFETY: the buffer is being recorded, and the pipeline lives as long as the renderer.
        unsafe { self.device.raw.cmd_bind_pipeline(self.raw, point, pipeline) };
    }

    pub fn bind_sets(
        &self,
        point: vk::PipelineBindPoint,
        layout: vk::PipelineLayout,
        first: u32,
        sets: &[vk::DescriptorSet],
    ) {
        // SAFETY: the buffer is being recorded, and the sets have the layouts that the pipeline's layout names.
        unsafe {
            self.device.raw.cmd_bind_descriptor_sets(self.raw, point, layout, first, sets, &[]);
        }
    }

    pub fn push(&self, layout: vk::PipelineLayout, stages: vk::ShaderStageFlags, words: &[u32]) {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
        // SAFETY: the buffer is being recorded, and the layout has these constants for these stages.
        unsafe { self.device.raw.cmd_push_constants(self.raw, layout, stages, 0, &bytes) };
    }

    pub fn bind_vertices(&self, part: BufferPart) {
        // SAFETY: the buffer is being recorded, and the part is inside of its buffer.
        unsafe {
            self.device.raw.cmd_bind_vertex_buffers(
                self.raw,
                0,
                &[part.buffer],
                &[part.offset as u64],
            );
        }
    }

    pub fn draw(&self, first: u32, count: u32) {
        // SAFETY: a pass is open, and a pipeline with all that it needs is bound. Reads outside of the vertices are robust.
        unsafe { self.device.raw.cmd_draw(self.raw, count, 1, first, 0) };
    }

    pub fn dispatch(&self, x: u32, y: u32) {
        // SAFETY: no pass is open, and a pipeline with all that it needs is bound.
        unsafe { self.device.raw.cmd_dispatch(self.raw, x, y, 1) };
    }

    /// Fills a part of the open pass's color, or of its depth with the first number.
    pub fn clear_area(&self, depth: bool, value: [f32; 4], area: Area) {
        let clear = if depth {
            vk::ClearAttachment {
                aspect_mask: vk::ImageAspectFlags::DEPTH,
                color_attachment: 0,
                clear_value: vk::ClearValue {
                    depth_stencil: vk::ClearDepthStencilValue { depth: value[0], stencil: 0 },
                },
            }
        } else {
            vk::ClearAttachment {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                color_attachment: 0,
                clear_value: vk::ClearValue { color: vk::ClearColorValue { float32: value } },
            }
        };
        let rect = vk::ClearRect { rect: rect(area), base_array_layer: 0, layer_count: 1 };
        // SAFETY: a pass with this attachment is open, and the area is inside of it.
        unsafe { self.device.raw.cmd_clear_attachments(self.raw, &[clear], &[rect]) };
    }

    /// Copies the upper left part of an image into a buffer.
    pub fn copy_out(&self, image: &mut Image, rows: Rows) {
        self.prepare(image, Use::CopyFrom, false);
        let copy = vk::BufferImageCopy::default()
            .buffer_offset(rows.offset)
            .buffer_row_length(rows.stride)
            .image_subresource(
                vk::ImageSubresourceLayers::default().aspect_mask(image.aspect).layer_count(1),
            )
            .image_extent(vk::Extent3D { width: rows.width, height: rows.height, depth: 1 });
        // SAFETY: no pass is open, the image is in this layout, and the rows are inside of both.
        unsafe {
            self.device.raw.cmd_copy_image_to_buffer(
                self.raw,
                image.raw,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                rows.buffer,
                &[copy],
            );
        }
    }

    /// The host can read what was copied, once the commands are done.
    pub fn finish_copy_to_host(&self) {
        self.after_copies(vk::PipelineStageFlags::HOST, vk::AccessFlags::HOST_READ);
    }

    /// Copies the picture that was copied into a buffer, tightly packed, to where the system shows it.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub fn copy_to_picture(
        &self,
        buffer: &HostBuffer,
        ring: &forge_gpu_picture::Ring,
        target: &forge_gpu_picture::Target,
    ) {
        self.after_copies(vk::PipelineStageFlags::TRANSFER, vk::AccessFlags::TRANSFER_READ);
        // SAFETY: the commands are being recorded, outside of a pass, and the buffer has the whole picture.
        unsafe { ring.copy_buffer(self.raw, target, buffer.raw, 0, target.size.0) };
    }

    /// Later copies into a buffer come after those before.
    #[cfg(unix)]
    pub fn order_copies(&self) {
        self.after_copies(vk::PipelineStageFlags::TRANSFER, vk::AccessFlags::TRANSFER_WRITE);
    }

    fn after_copies(&self, stage: vk::PipelineStageFlags, access: vk::AccessFlags) {
        let barrier = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(access);
        // SAFETY: the buffer is being recorded, outside of a pass.
        unsafe {
            self.device.raw.cmd_pipeline_barrier(
                self.raw,
                vk::PipelineStageFlags::TRANSFER,
                stage,
                vk::DependencyFlags::empty(),
                &[barrier],
                &[],
                &[],
            );
        }
    }
}

impl Drop for Commands {
    fn drop(&mut self) {
        // SAFETY: the renderer waits for the GPU before it drops commands.
        unsafe { self.device.raw.destroy_command_pool(self.pool, None) };
    }
}

fn rect(area: Area) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D { x: area.left as i32, y: area.top as i32 },
        extent: vk::Extent2D { width: area.width(), height: area.height() },
    }
}

/// Says when the GPU is done with a batch.
#[derive(Debug)]
pub(crate) struct Fence {
    device: Arc<Device>,
    pub raw: vk::Fence,
}

impl Fence {
    pub fn new(device: &Arc<Device>) -> Result<Fence, Error> {
        // SAFETY: the device is valid.
        let raw = unsafe { device.raw.create_fence(&vk::FenceCreateInfo::default(), None) }
            .context("no fence")?;
        Ok(Fence { device: device.clone(), raw })
    }

    pub fn is_done(&self) -> Result<bool, Error> {
        // SAFETY: the fence is valid.
        unsafe { self.device.raw.get_fence_status(self.raw) }.context("a batch failed")
    }

    pub fn wait(&self) -> Result<(), Error> {
        // SAFETY: the fence is valid, and a batch that signals it was submitted.
        unsafe { self.device.raw.wait_for_fences(&[self.raw], true, u64::MAX) }
            .context("a batch failed")
    }

    pub fn reset(&self) -> Result<(), Error> {
        // SAFETY: the fence is valid, and no batch that is still running has it.
        unsafe { self.device.raw.reset_fences(&[self.raw]) }.context("no fence")
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        // SAFETY: the renderer waits for the GPU before it drops a fence.
        unsafe { self.device.raw.destroy_fence(self.raw, None) };
    }
}

/// The UUID of the device with exactly this name, for tests.
///
/// # Errors
/// There is no Vulkan, or no such device. The message has the names of those that are there.
#[cfg(test)]
pub(crate) fn device_named(name: &str) -> Result<[u8; 16], String> {
    let (_entry, instance) = instance().map_err(|e| e.message)?;
    let guard = InstanceGuard(Some(instance.clone()));
    // SAFETY: the instance is valid until the guard is dropped.
    let all = unsafe { instance.enumerate_physical_devices() }.map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    for p in all {
        // SAFETY: the device is one of the instance's.
        let properties = unsafe { instance.get_physical_device_properties(p) };
        let its = properties.device_name_as_c_str().unwrap_or_default().to_string_lossy();
        if its != name || properties.api_version < vk::API_VERSION_1_1 {
            names.push(its.into_owned());
            continue;
        }
        let mut id = vk::PhysicalDeviceIDProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
        // SAFETY: as above, and it has Vulkan 1.1, which has this call and the structure in the chain.
        unsafe { instance.get_physical_device_properties2(p, &mut properties) };
        return Ok(id.device_uuid);
    }
    drop(guard);
    Err(format!("no device with Vulkan 1.1 has the name {name:?}, but there are {names:?}"))
}
