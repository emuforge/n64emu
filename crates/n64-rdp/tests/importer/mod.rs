//! A front end of its own for tests: a second Vulkan instance and device of the same GPU, which imports the shared buffers and semaphores as
//! OpenGL would, and copies each picture to the host. It does exactly what the protocol of `Rdp::share` asks of a front end.
#![allow(dead_code)]

use std::collections::HashMap;
use std::os::fd::IntoRawFd;

use ash::vk;
use n64_rdp::{SharedBuffer, SharedPicture};

/// One imported buffer.
struct Imported {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    ready: vk::Semaphore,
    released: vk::Semaphore,
}

pub struct Importer {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    queue: vk::Queue,
    family: u32,
    kinds: vk::PhysicalDeviceMemoryProperties,
    pool: vk::CommandPool,
    /// Command buffers that were submitted, freed at the end.
    used: Vec<vk::CommandBuffer>,
    buffers: HashMap<u32, Imported>,
    /// Host memory that pictures are copied to.
    host: vk::Buffer,
    host_memory: vk::DeviceMemory,
    host_bytes: *mut u8,
    host_size: u64,
    /// The buffer that it shows, which it gives back when it shows anything else.
    shown: Option<u32>,
    memory_fd: ash::khr::external_memory_fd::Device,
    semaphore_fd: ash::khr::external_semaphore_fd::Device,
}

const HOST_SIZE: u64 = (640 << 2) * (576 << 2) * 4;

fn host_kind(kinds: &vk::PhysicalDeviceMemoryProperties, bits: u32) -> u32 {
    let wanted = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
    (0..kinds.memory_type_count)
        .find(|i| {
            bits >> i & 1 == 1 && kinds.memory_types[*i as usize].property_flags.contains(wanted)
        })
        .unwrap()
}

impl Importer {
    /// A device of the GPU with these UUIDs, in an instance of its own, or `None` when there is none.
    pub fn new(uuids: ([u8; 16], [u8; 16])) -> Option<Importer> {
        // SAFETY: this loads the system's Vulkan loader, which the test keeps until the importer is dropped.
        let entry = unsafe { ash::Entry::load() }.unwrap();
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
        // SAFETY: the structure lives until the call is over.
        let instance = unsafe {
            entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None)
        }
        .unwrap();
        // SAFETY: the instance is valid, and so are its physical devices; the linked structure is of Vulkan 1.1.
        let physical =
            unsafe { instance.enumerate_physical_devices() }.unwrap().into_iter().find(|p| {
                let mut ids = vk::PhysicalDeviceIDProperties::default();
                let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut ids);
                // SAFETY: the device is this instance's, and the linked structure is of Vulkan 1.1.
                unsafe { instance.get_physical_device_properties2(*p, &mut properties) };
                (ids.device_uuid, ids.driver_uuid) == uuids
            });
        let Some(physical) = physical else {
            // SAFETY: nothing was made from it.
            unsafe { instance.destroy_instance(None) };
            return None;
        };
        // SAFETY: as above.
        let (family, kinds) = unsafe {
            let families = instance.get_physical_device_queue_family_properties(physical);
            let family = families
                .iter()
                .position(|f| {
                    f.queue_flags.intersects(vk::QueueFlags::COMPUTE | vk::QueueFlags::GRAPHICS)
                })
                .unwrap() as u32;
            (family, instance.get_physical_device_memory_properties(physical))
        };
        let priorities = [1.0];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&priorities)];
        let names = [
            ash::khr::external_memory_fd::NAME.as_ptr(),
            ash::khr::external_semaphore_fd::NAME.as_ptr(),
        ];
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&names);
        // SAFETY: the device has both extensions (the RDP's device of the same UUIDs exported with them), and `info` lives until the call is over.
        let device = unsafe { instance.create_device(physical, &info, None) }.unwrap();
        // SAFETY: one queue of this family was made; the other objects are this device's, made with complete structures.
        unsafe {
            let queue = device.get_device_queue(family, 0);
            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(family),
                    None,
                )
                .unwrap();
            let (host, host_memory, host_bytes) = Importer::host_buffer(&device, &kinds);
            Some(Importer {
                memory_fd: ash::khr::external_memory_fd::Device::new(&instance, &device),
                semaphore_fd: ash::khr::external_semaphore_fd::Device::new(&instance, &device),
                _entry: entry,
                instance,
                device,
                queue,
                family,
                kinds,
                pool,
                used: Vec::new(),
                buffers: HashMap::new(),
                host,
                host_memory,
                host_bytes,
                host_size: HOST_SIZE,
                shown: None,
            })
        }
    }

    /// SAFETY: the device is valid.
    unsafe fn host_buffer(
        device: &ash::Device,
        kinds: &vk::PhysicalDeviceMemoryProperties,
    ) -> (vk::Buffer, vk::DeviceMemory, *mut u8) {
        // SAFETY: the caller's; each structure lives until its call is over, and the memory is mapped once.
        unsafe {
            let info = vk::BufferCreateInfo::default()
                .size(HOST_SIZE)
                .usage(vk::BufferUsageFlags::TRANSFER_DST);
            let buffer = device.create_buffer(&info, None).unwrap();
            let needs = device.get_buffer_memory_requirements(buffer);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(needs.size)
                .memory_type_index(host_kind(kinds, needs.memory_type_bits));
            let memory = device.allocate_memory(&info, None).unwrap();
            device.bind_buffer_memory(buffer, memory, 0).unwrap();
            let bytes = device
                .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
                .unwrap()
                .cast::<u8>();
            (buffer, memory, bytes)
        }
    }

    /// What a front end does with [`n64_rdp::Shared::buffers`]: when there are new ones, it waits for its own work, drops the old ones without
    /// signaling anything, and imports the new ones.
    pub fn take(&mut self, buffers: Vec<SharedBuffer>) {
        if buffers.is_empty() {
            return;
        }
        // SAFETY: after the wait nothing uses the old objects; the new ones are imported from descriptors that the RDP exported for this GPU,
        // with the sizes and the dedicated allocation that it gives, and each descriptor belongs to the device after its import.
        unsafe {
            self.device.device_wait_idle().unwrap();
            for (_, old) in self.buffers.drain() {
                self.device.destroy_buffer(old.buffer, None);
                self.device.free_memory(old.memory, None);
                self.device.destroy_semaphore(old.ready, None);
                self.device.destroy_semaphore(old.released, None);
            }
            self.shown = None;
            let opaque = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
            for shared in buffers {
                assert!(shared.dedicated && shared.size <= shared.allocation);
                let mut outside =
                    vk::ExternalMemoryBufferCreateInfo::default().handle_types(opaque);
                let info = vk::BufferCreateInfo::default()
                    .size(shared.size)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                    .push_next(&mut outside);
                let buffer = self.device.create_buffer(&info, None).unwrap();
                let needs = self.device.get_buffer_memory_requirements(buffer);
                let kind = (0..self.kinds.memory_type_count)
                    .find(|i| {
                        needs.memory_type_bits >> i & 1 == 1
                            && self.kinds.memory_types[*i as usize]
                                .property_flags
                                .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                    })
                    .unwrap();
                let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
                let mut import = vk::ImportMemoryFdInfoKHR::default()
                    .handle_type(opaque)
                    .fd(shared.memory.into_raw_fd());
                let info = vk::MemoryAllocateInfo::default()
                    .allocation_size(shared.allocation)
                    .memory_type_index(kind)
                    .push_next(&mut dedicated)
                    .push_next(&mut import);
                let memory = self.device.allocate_memory(&info, None).unwrap();
                self.device.bind_buffer_memory(buffer, memory, 0).unwrap();
                let semaphore = |fd: std::os::fd::OwnedFd| {
                    let made = self
                        .device
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                        .unwrap();
                    let info = vk::ImportSemaphoreFdInfoKHR::default()
                        .semaphore(made)
                        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD)
                        .fd(fd.into_raw_fd());
                    self.semaphore_fd.import_semaphore_fd(&info).unwrap();
                    made
                };
                let ready = semaphore(shared.ready);
                let released = semaphore(shared.released);
                self.buffers.insert(shared.id, Imported { buffer, memory, ready, released });
            }
        }
    }

    fn commands(&mut self) -> vk::CommandBuffer {
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.pool)
            .command_buffer_count(1);
        // SAFETY: the pool is this device's, and only this thread uses it.
        unsafe {
            let commands = self.device.allocate_command_buffers(&info).unwrap()[0];
            self.device
                .begin_command_buffer(commands, &vk::CommandBufferBeginInfo::default())
                .unwrap();
            self.used.push(commands);
            commands
        }
    }

    /// A transfer of a buffer between the external family and this device's.
    fn ownership(&self, commands: vk::CommandBuffer, buffer: vk::Buffer, acquire: bool) {
        let (from, to) = if acquire {
            (vk::QUEUE_FAMILY_EXTERNAL, self.family)
        } else {
            (self.family, vk::QUEUE_FAMILY_EXTERNAL)
        };
        let barrier = [vk::BufferMemoryBarrier::default()
            .src_access_mask(if acquire {
                vk::AccessFlags::empty()
            } else {
                vk::AccessFlags::TRANSFER_READ
            })
            .dst_access_mask(if acquire {
                vk::AccessFlags::TRANSFER_READ
            } else {
                vk::AccessFlags::empty()
            })
            .src_queue_family_index(from)
            .dst_queue_family_index(to)
            .buffer(buffer)
            .offset(0)
            .size(vk::WHOLE_SIZE)];
        let transfer = vk::PipelineStageFlags::TRANSFER;
        let other = if acquire {
            vk::PipelineStageFlags::TOP_OF_PIPE
        } else {
            vk::PipelineStageFlags::BOTTOM_OF_PIPE
        };
        let (first, second) = if acquire { (transfer, transfer) } else { (transfer, other) };
        // SAFETY: the command buffer is being recorded, and the buffer is this device's.
        unsafe {
            self.device.cmd_pipeline_barrier(
                commands,
                first,
                second,
                vk::DependencyFlags::empty(),
                &[],
                &barrier,
                &[],
            )
        };
    }

    fn copy(
        &self,
        commands: vk::CommandBuffer,
        from: vk::Buffer,
        to: vk::Buffer,
        at: u64,
        bytes: u64,
    ) {
        let region = [vk::BufferCopy::default().src_offset(at).dst_offset(0).size(bytes)];
        // SAFETY: the command buffer is being recorded, and both ranges are inside of their buffers (checked by the caller).
        unsafe { self.device.cmd_copy_buffer(commands, from, to, &region) };
    }

    fn submit(
        &self,
        commands: Option<vk::CommandBuffer>,
        wait: Option<vk::Semaphore>,
        signal: Option<vk::Semaphore>,
        fence: vk::Fence,
    ) {
        let list: Vec<_> = commands.into_iter().collect();
        let waits: Vec<_> = wait.into_iter().collect();
        let stages = vec![vk::PipelineStageFlags::TRANSFER; waits.len()];
        let signals: Vec<_> = signal.into_iter().collect();
        let info = [vk::SubmitInfo::default()
            .command_buffers(&list)
            .wait_semaphores(&waits)
            .wait_dst_stage_mask(&stages)
            .signal_semaphores(&signals)];
        // SAFETY: the command buffers are complete, and the semaphores follow the protocol: `ready` once for each picture handed out, `released`
        // once after it.
        unsafe {
            for commands in &list {
                self.device.end_command_buffer(*commands).unwrap();
            }
            self.device.queue_submit(self.queue, &info, fence).unwrap();
        }
    }

    /// What a front end does with [`n64_rdp::Shared::picture`]: it shows the picture (here: waits for `ready`, takes the buffer, copies its rows
    /// to the host, gives the buffer back to the external family and waits for that), and gives back the buffer that it showed before (one
    /// signal of `released`). `None` shows a blank, which gives back the buffer that was shown.
    pub fn show(&mut self, picture: Option<&SharedPicture>) -> Option<Vec<u8>> {
        self.give_back();
        let picture = picture?;
        let imported = &self.buffers[&picture.id];
        let (buffer, ready) = (imported.buffer, imported.ready);
        let bytes = u64::from(picture.stride) * u64::from(picture.picture.height);
        assert!(bytes <= self.host_size && picture.offset % 256 == 0 && picture.stride % 4 == 0);
        assert!(picture.stride >= picture.picture.width * 4);
        let commands = self.commands();
        self.ownership(commands, buffer, true);
        self.copy(commands, buffer, self.host, picture.offset, bytes);
        self.ownership(commands, buffer, false);
        // SAFETY: a new fence of this device, waited for here and destroyed; after it the copy is in the host's memory.
        let out = unsafe {
            let fence = self.device.create_fence(&vk::FenceCreateInfo::default(), None).unwrap();
            self.submit(Some(commands), Some(ready), None, fence);
            self.device.wait_for_fences(&[fence], true, u64::MAX).unwrap();
            self.device.destroy_fence(fence, None);
            let mut out =
                Vec::with_capacity((picture.picture.width * 4 * picture.picture.height) as usize);
            for row in 0..picture.picture.height as usize {
                let at = row * picture.stride as usize;
                out.extend_from_slice(std::slice::from_raw_parts(
                    self.host_bytes.add(at),
                    picture.picture.width as usize * 4,
                ));
            }
            out
        };
        self.shown = Some(picture.id);
        Some(out)
    }

    /// Gives back the buffer that is shown: one signal of `released`, after the buffer was given back in the work that read it.
    fn give_back(&mut self) {
        if let Some(id) = self.shown.take() {
            let released = self.buffers[&id].released;
            self.submit(None, None, Some(released), vk::Fence::null());
        }
    }
}

impl Drop for Importer {
    fn drop(&mut self) {
        // SAFETY: after the wait nothing of this device runs, and everything here is its own.
        unsafe {
            self.device.device_wait_idle().unwrap();
            if !self.used.is_empty() {
                self.device.free_command_buffers(self.pool, &self.used);
            }
            for (_, old) in self.buffers.drain() {
                self.device.destroy_buffer(old.buffer, None);
                self.device.free_memory(old.memory, None);
                self.device.destroy_semaphore(old.ready, None);
                self.device.destroy_semaphore(old.released, None);
            }
            self.device.destroy_buffer(self.host, None);
            self.device.free_memory(self.host_memory, None);
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// n64emu's `Weaver` (in `n64emu-core`), again: the same rules, with whether the frame follows the last one instead of frame numbers.
#[derive(Default)]
pub struct Weaver {
    last: Vec<u8>,
    of: Option<n64_rdp::Picture>,
}

impl Weaver {
    /// The woven picture, and whether the last field was used.
    pub fn weave(
        &mut self,
        picture: n64_rdp::Picture,
        follows: bool,
        rgba: &[u8],
    ) -> (n64_rdp::Picture, Vec<u8>, bool) {
        use n64_rdp::Parity;
        let row = picture.width as usize * 4;
        let Some(field) =
            picture.field.filter(|_| row > 0 && rgba.len() == row * picture.height as usize)
        else {
            self.of = None;
            return (picture, rgba.to_vec(), false);
        };
        let other = if field == Parity::Even { Parity::Odd } else { Parity::Even };
        let fits = follows && self.of == Some(n64_rdp::Picture { field: Some(other), ..picture });
        let mut woven = Vec::with_capacity(rgba.len() * 2);
        for at in (0..rgba.len()).step_by(row) {
            let now = &rgba[at..at + row];
            let last = if fits { &self.last[at..at + row] } else { now };
            let (first, second) = if field == Parity::Even { (now, last) } else { (last, now) };
            woven.extend_from_slice(first);
            woven.extend_from_slice(second);
        }
        self.last = rgba.to_vec();
        self.of = Some(picture);
        (n64_rdp::Picture { height: picture.height * 2, ..picture }, woven, fits)
    }
}
