//! Shared pictures, read by a front end of the tests' own: a second Vulkan device that opens the descriptors, waits for `ready`, copies the
//! picture to the host and signals `released`, as OpenGL would.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::os::fd::{BorrowedFd, IntoRawFd, OwnedFd};

use ash::vk;
use n64_rdp::Parity;

use super::lists::List;
use super::{COLOR, RDRAM, Ram, SECOND, device, picture, registers};
use crate::{DmabufEvent, Picture, Raster, Shared, ViRegisters};

type Fd = vk::ExternalMemoryHandleTypeFlags;

/// A buffer that was opened.
struct Opened {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    ready: vk::Semaphore,
    released: vk::Semaphore,
}

struct FrontEnd {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    queue: vk::Queue,
    memory: vk::PhysicalDeviceMemoryProperties,
    pool: vk::CommandPool,
    /// What the host reads.
    host: (vk::Buffer, vk::DeviceMemory),
    opened: HashMap<u32, Opened>,
    /// The buffer that is on the screen, and that has to be given back.
    shown: Option<u32>,
}

/// Room for a picture at a scale of 4.
const HOST_BYTES: u64 = 640 * 576 * 16 * 4;

impl FrontEnd {
    fn new(uuid: [u8; 16], extensions: &[&std::ffi::CStr]) -> FrontEnd {
        // SAFETY: plain Vulkan with handles that were just made. The structures live until each call returns, and the caller found the device
        // to have these extensions, as the renderer opened it with them.
        unsafe {
            let entry = ash::Entry::load().unwrap();
            let application = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
            let info = vk::InstanceCreateInfo::default().application_info(&application);
            let instance = entry.create_instance(&info, None).unwrap();
            let physical = instance
                .enumerate_physical_devices()
                .unwrap()
                .into_iter()
                .find(|p| {
                    let mut id = vk::PhysicalDeviceIDProperties::default();
                    let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
                    instance.get_physical_device_properties2(*p, &mut p2);
                    id.device_uuid == uuid
                })
                .unwrap();
            let names: Vec<_> = extensions.iter().map(|n| n.as_ptr()).collect();
            let queues = [vk::DeviceQueueCreateInfo::default().queue_priorities(&[1.0])];
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&names);
            let device = instance.create_device(physical, &info, None).unwrap();
            let memory = instance.get_physical_device_memory_properties(physical);
            let queue = device.get_device_queue(0, 0);
            let pool =
                device.create_command_pool(&vk::CommandPoolCreateInfo::default(), None).unwrap();
            let info = vk::BufferCreateInfo::default()
                .size(HOST_BYTES)
                .usage(vk::BufferUsageFlags::TRANSFER_DST);
            let buffer = device.create_buffer(&info, None).unwrap();
            let needs = device.get_buffer_memory_requirements(buffer);
            let flags =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let kind = memory
                .memory_types_as_slice()
                .iter()
                .enumerate()
                .position(|(i, m)| {
                    needs.memory_type_bits & (1 << i) != 0 && m.property_flags.contains(flags)
                })
                .unwrap() as u32;
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(needs.size)
                .memory_type_index(kind);
            let host = device.allocate_memory(&info, None).unwrap();
            device.bind_buffer_memory(buffer, host, 0).unwrap();
            FrontEnd {
                _entry: entry,
                instance,
                device,
                queue,
                memory,
                pool,
                host: (buffer, host),
                opened: HashMap::new(),
                shown: None,
            }
        }
    }

    /// A buffer with this memory, which has an allocation of its own.
    fn open(
        &self,
        fd: OwnedFd,
        size: u64,
        allocation: u64,
        handle: Fd,
    ) -> (vk::Buffer, vk::DeviceMemory) {
        // SAFETY: the descriptor is a new one of an allocation of this size, made for a buffer of this size, on the same device.
        unsafe {
            let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(handle);
            let info = vk::BufferCreateInfo::default()
                .size(size)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                .push_next(&mut external);
            let buffer = self.device.create_buffer(&info, None).unwrap();
            let needs = self.device.get_buffer_memory_requirements(buffer);
            let kinds = self.memory.memory_types_as_slice();
            let kind = kinds
                .iter()
                .enumerate()
                .position(|(i, m)| {
                    needs.memory_type_bits & (1 << i) != 0
                        && m.property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                })
                .unwrap() as u32;
            let mut import =
                vk::ImportMemoryFdInfoKHR::default().handle_type(handle).fd(fd.into_raw_fd());
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(allocation)
                .memory_type_index(kind)
                .push_next(&mut import)
                .push_next(&mut dedicated);
            let memory = self.device.allocate_memory(&info, None).unwrap();
            self.device.bind_buffer_memory(buffer, memory, 0).unwrap();
            (buffer, memory)
        }
    }

    fn open_semaphore(&self, fd: OwnedFd) -> vk::Semaphore {
        let calls = ash::khr::external_semaphore_fd::Device::new(&self.instance, &self.device);
        // SAFETY: the descriptor is a new one of a binary semaphore.
        unsafe {
            let semaphore =
                self.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap();
            let info = vk::ImportSemaphoreFdInfoKHR::default()
                .semaphore(semaphore)
                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD)
                .fd(fd.into_raw_fd());
            calls.import_semaphore_fd(&info).unwrap();
            semaphore
        }
    }

    /// Copies `size` bytes to the host, between these semaphores.
    fn copy(&self, from: vk::Buffer, size: u64, wait: Option<vk::Semaphore>) -> Vec<u8> {
        // SAFETY: both buffers have these bytes, the one that is read belongs to this device between the barriers, and the queue is waited for.
        unsafe {
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.pool)
                .command_buffer_count(1);
            let commands = self.device.allocate_command_buffers(&info).unwrap();
            let c = commands[0];
            self.device.begin_command_buffer(c, &vk::CommandBufferBeginInfo::default()).unwrap();
            let all = vk::PipelineStageFlags::ALL_COMMANDS;
            let hand_over = |from_family, to_family, access: [vk::AccessFlags; 2]| {
                let barrier = vk::BufferMemoryBarrier::default()
                    .src_queue_family_index(from_family)
                    .dst_queue_family_index(to_family)
                    .src_access_mask(access[0])
                    .dst_access_mask(access[1])
                    .buffer(from)
                    .size(vk::WHOLE_SIZE);
                let none = vk::DependencyFlags::empty();
                self.device.cmd_pipeline_barrier(c, all, all, none, &[], &[barrier], &[]);
            };
            let (none, read) = (vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_READ);
            hand_over(vk::QUEUE_FAMILY_EXTERNAL, 0, [none, read]);
            let region = [vk::BufferCopy::default().size(size)];
            self.device.cmd_copy_buffer(c, from, self.host.0, &region);
            hand_over(0, vk::QUEUE_FAMILY_EXTERNAL, [read, none]);
            self.device.end_command_buffer(c).unwrap();
            let stages = [all];
            let wait = wait.as_slice();
            let info = vk::SubmitInfo::default()
                .command_buffers(&commands)
                .wait_semaphores(wait)
                .wait_dst_stage_mask(&stages[..wait.len()]);
            self.device.queue_submit(self.queue, &[info], vk::Fence::null()).unwrap();
            self.device.queue_wait_idle(self.queue).unwrap();
            self.device.free_command_buffers(self.pool, &commands);
            let at = self
                .device
                .map_memory(self.host.1, 0, size, vk::MemoryMapFlags::empty())
                .unwrap()
                .cast::<u8>();
            let bytes = std::slice::from_raw_parts(at, size as usize).to_vec();
            self.device.unmap_memory(self.host.1);
            bytes
        }
    }

    fn close(&mut self) {
        // SAFETY: the queue is waited for, and nothing uses these any more.
        unsafe {
            self.device.device_wait_idle().unwrap();
            for (_, o) in self.opened.drain() {
                self.device.destroy_buffer(o.buffer, None);
                self.device.free_memory(o.memory, None);
                self.device.destroy_semaphore(o.ready, None);
                self.device.destroy_semaphore(o.released, None);
            }
        }
    }

    /// Does what a front end does with a call's answer, and gives the picture's pixels without the space between rows.
    fn show(&mut self, shared: Shared) -> Option<(Picture, Vec<u8>)> {
        if !shared.buffers.is_empty() {
            self.close();
            self.shown = None;
            for b in shared.buffers {
                assert!(b.dedicated);
                let (buffer, memory) = self.open(b.memory, b.size, b.allocation, Fd::OPAQUE_FD);
                let ready = self.open_semaphore(b.ready);
                let released = self.open_semaphore(b.released);
                self.opened.insert(b.id, Opened { buffer, memory, ready, released });
            }
        }
        let p = shared.picture?;
        assert_ne!(self.shown, Some(p.id), "a buffer that is on the screen was written");
        let o = &self.opened[&p.id];
        let bytes = u64::from(p.stride) * u64::from(p.picture.height);
        assert_eq!((p.stride % 4, p.offset % 256), (0, 0));
        let rows = self.copy(o.buffer, bytes, Some(o.ready));
        if let Some(last) = self.shown.replace(p.id) {
            let signal = [self.opened[&last].released];
            let info = vk::SubmitInfo::default().signal_semaphores(&signal);
            // SAFETY: the semaphore is not signaled: the renderer waited for it before it wrote the buffer again.
            unsafe { self.device.queue_submit(self.queue, &[info], vk::Fence::null()).unwrap() };
        }
        Some((p.picture, packed(&rows, p.picture, p.stride)))
    }
}

impl Drop for FrontEnd {
    fn drop(&mut self) {
        self.close();
        // SAFETY: as in `close`, and nothing else is left of the device.
        unsafe {
            self.device.destroy_buffer(self.host.0, None);
            self.device.free_memory(self.host.1, None);
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

fn packed(rows: &[u8], picture: Picture, stride: u32) -> Vec<u8> {
    rows.chunks_exact(stride as usize)
        .take(picture.height as usize)
        .flat_map(|row| &row[..picture.width as usize * 4])
        .copied()
        .collect()
}

/// What a front end that gets pixels weaves of a field and the one before it.
fn weave(now: &(Picture, Vec<u8>), last: Option<&(Picture, Vec<u8>)>) -> Vec<u8> {
    let Some(field) = now.0.field else { return now.1.clone() };
    let row = now.0.width as usize * 4;
    let mut out = Vec::new();
    for (i, own) in now.1.chunks_exact(row).enumerate() {
        let other = last.map_or(own, |l| &l.1[i * row..][..row]);
        let pair = if field == Parity::Even { [own, other] } else { [other, own] };
        out.extend(pair.concat());
    }
    out
}

/// Draws two framebuffers, and gives pictures of them, two of which are the fields of one frame.
fn pictures(raster: &mut Raster, ram: &mut Ram) -> [(ViRegisters, bool); 6] {
    for (address, colors) in [(COLOR, [0xF801, 0x003F]), (SECOND + 0x4_0000, [0x07C1, 0xFFFF])] {
        let mut list = List::new();
        list.color_image(address, 320).scissor(0, 0, 320, 240).fill(colors[0], [0, 0, 320, 100]);
        list.fill(colors[1], [40, 100, 280, 240]).full_sync();
        raster.commands(&list.words, ram).unwrap();
    }
    let field = |address, odd: bool| {
        let mut r = registers(address);
        r.0[0] |= 1 << 6;
        r.0[4] = u32::from(odd);
        r
    };
    let other = SECOND + 0x4_0000;
    [
        (registers(COLOR), true),
        (registers(other), true),
        (field(COLOR, false), true),
        (field(other, true), true),
        // The field before it is not of the last frame.
        (field(COLOR, false), false),
        (registers(COLOR), true),
    ]
}

/// The last of these pictures that this one can be woven with.
fn before(all: &[(Picture, Vec<u8>)], i: usize, follows: bool) -> Option<&(Picture, Vec<u8>)> {
    let last = all.get(i.checked_sub(1)?)?;
    (follows && last.0.field.is_some() && last.0.field != all[i].0.field).then_some(last)
}

#[test]
fn a_front_end_reads_the_same_pictures_from_shared_buffers() {
    let Some((uuid, _guard)) = device() else { return };
    let (mut raster, mut ram) = (Raster::new(uuid, RDRAM as u32).unwrap(), Ram::new());
    if let Err(e) = raster.share(true) {
        println!("skipped: {e:?}");
        return;
    }
    let names = [ash::khr::external_memory_fd::NAME, ash::khr::external_semaphore_fd::NAME];
    let mut front_end = FrontEnd::new(uuid, &names);
    let mut waiting: Option<(Picture, Vec<u8>)> = None;
    for scale in [1, 2, 4, 1] {
        raster.set_scale(scale).unwrap();
        raster.restart(&[0; 4096]);
        let list = pictures(&mut raster, &mut ram);
        // The renderer keeps one last picture, so the pixels to compare with are made first.
        let plain = list.map(|(r, _)| picture(&mut raster, &r, &mut ram));
        // Each round starts after a picture that cannot be woven.
        for (i, (r, follows)) in list.iter().enumerate() {
            let shared = raster.shared_picture(r, 0, &mut ram, *follows).unwrap();
            assert_eq!(front_end.show(shared), waiting, "picture {i} at {scale}x");
            let (p, _) = plain[i];
            let height = p.height * if p.field.is_some() { 2 } else { 1 };
            let pixels = weave(&plain[i], before(&plain, i, *follows));
            waiting = Some((Picture { height, ..p }, pixels));
        }
    }
    // A blank, and then nothing.
    let mut off = registers(COLOR);
    off.0[0] = 0;
    let shared = raster.shared_picture(&off, 0, &mut ram, true).unwrap();
    assert_eq!(front_end.show(shared), waiting);
    let shared = raster.shared_picture(&off, 0, &mut ram, true).unwrap();
    assert!(front_end.show(shared).is_none());
    front_end.close();
    raster.share(false).unwrap();
    assert!(raster.shared_picture(&off, 0, &mut ram, true).is_err());
}

#[test]
fn an_encoder_reads_the_same_pictures_from_dma_bufs() {
    let Some((uuid, _guard)) = device() else { return };
    let (mut raster, mut ram) = (Raster::new(uuid, RDRAM as u32).unwrap(), Ram::new());
    let mut front_end: Option<FrontEnd> = None;
    let mut waiting: Option<(Picture, Vec<u8>)> = None;
    let mut last_id = 1 << 32;
    for scale in [1, 2, 4] {
        raster.set_scale(scale).unwrap();
        raster.restart(&[0; 4096]);
        let list = pictures(&mut raster, &mut ram);
        let plain = list.map(|(r, _)| picture(&mut raster, &r, &mut ram));
        for (i, (r, follows)) in list.iter().enumerate() {
            let mut presented = 0;
            let result = raster.dmabuf_picture(r, 0, &mut ram, *follows, |event| {
                let DmabufEvent::Present(frame) = event else { return Ok::<_, ()>(()) };
                presented += 1;
                let got = frame.map(|f| {
                    assert!(f.id > 1 << 32 && f.stride % 256 == 0 && f.offset == 0);
                    last_id = last_id.max(f.id);
                    let names = [
                        ash::khr::external_memory_fd::NAME,
                        ash::ext::external_memory_dma_buf::NAME,
                    ];
                    let front_end = front_end.get_or_insert_with(|| FrontEnd::new(uuid, &names));
                    // SAFETY: the descriptor is open during this call.
                    let fd = unsafe { BorrowedFd::borrow_raw(f.fd) }.try_clone_to_owned().unwrap();
                    let size = u64::from(f.stride) * u64::from(f.picture.height);
                    let (buffer, memory) = front_end.open(fd, size, size, Fd::DMA_BUF_EXT);
                    let rows = front_end.copy(buffer, size, None);
                    // SAFETY: the copy was waited for.
                    unsafe {
                        front_end.device.destroy_buffer(buffer, None);
                        front_end.device.free_memory(memory, None);
                    }
                    (f.picture, packed(&rows, f.picture, f.stride))
                });
                assert_eq!(got, waiting, "picture {i} at {scale}x");
                Ok(())
            });
            match result {
                Err(e) if front_end.is_none() && !e.device_lost => {
                    println!("skipped: {e:?}");
                    return;
                }
                result => result.unwrap().unwrap(),
            }
            assert_eq!(presented, 1);
            let (p, _) = plain[i];
            let height = p.height * if p.field.is_some() { 2 } else { 1 };
            let pixels = weave(&plain[i], before(&plain, i, *follows));
            waiting = Some((Picture { height, ..p }, pixels));
        }
    }
    assert!(last_id >= (1 << 32) + 7, "each ring has slots of its own");
}
