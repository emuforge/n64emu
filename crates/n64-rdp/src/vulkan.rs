//! The Vulkan layer: the only module with unsafe code. It is our own, and it is not ported.
//!
//! Everything is a compute shader over storage buffers, with one queue. **What makes the functions of this module safe to call:**
//! - What the GPU uses is kept until it is done. [`Recorder`] keeps every buffer and pipeline that it names, and [`Submitted`] keeps them until its
//!   fence says so. If that cannot be known after an error, they are leaked and never freed early.
//! - Memory that this process can reach is only read or written under its buffer's lock, and only while no recorder and no submission
//!   names that buffer. Otherwise the call gives an error.
//! - Every range is checked against its buffer.
//! - **The shaders are trusted.** They are this crate's own, and their indices have to stay inside of what is bound.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::CStr;
use std::ops::Range;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ash::vk;

use crate::Error;

fn error(what: &str, result: vk::Result) -> Error {
    Error {
        device_lost: result == vk::Result::ERROR_DEVICE_LOST,
        message: format!("{what}: {result:?}"),
    }
}

fn misuse(what: &str) -> Error {
    Error { device_lost: false, message: what.into() }
}

/// Whoever makes, lists or destroys an instance holds this lock: the loader frees the drivers that it lists extensions from when another thread
/// makes or destroys an instance meanwhile, and crashes.
static LOADER: Mutex<()> = Mutex::new(());

/// A Vulkan instance that this crate made.
struct Instance {
    instance: ash::Instance,
    /// It keeps the loader open for as long as the instance is there.
    _entry: ash::Entry,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _alone = LOADER.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: everything made from it keeps an `Arc` of it, so nothing of it is left or in use.
        unsafe { self.instance.destroy_instance(None) };
    }
}

/// A device that is there. No logical device is made for it before [`Device::open`].
#[derive(Clone)]
pub struct Device {
    instance: Arc<Instance>,
    physical: vk::PhysicalDevice,
    name: String,
    kind: i32,
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// Where the Vulkan library is looked for on Apple platforms. On macOS: first a MoltenVK bundled in the app
/// (`Contents/Frameworks/libMoltenVK.dylib`, beside `Contents/MacOS`), then the system's loader and Homebrew's installations.
/// On iOS: `Frameworks/MoltenVK.framework/MoltenVK` or `Frameworks/libMoltenVK.dylib` beside the app binary.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn vulkan_libraries_for(exe: Option<&std::path::Path>) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "macos")]
    {
        if let Some(contents) = exe.and_then(|exe| exe.parent().and_then(std::path::Path::parent)) {
            paths.push(contents.join("Frameworks/libMoltenVK.dylib"));
        }
        paths.extend(
            [
                "libvulkan.1.dylib",
                "libvulkan.dylib",
                "/opt/homebrew/lib/libvulkan.1.dylib",
                "/opt/homebrew/opt/molten-vk/lib/libMoltenVK.dylib",
                "/usr/local/lib/libvulkan.1.dylib",
                "/usr/local/lib/libMoltenVK.dylib",
            ]
            .map(std::path::PathBuf::from),
        );
    }
    #[cfg(target_os = "ios")]
    {
        if let Some(dir) = exe.and_then(std::path::Path::parent) {
            paths.push(dir.join("Frameworks/MoltenVK.framework/MoltenVK"));
            paths.push(dir.join("Frameworks/libMoltenVK.dylib"));
        }
        paths.extend(
            ["MoltenVK.framework/MoltenVK", "libMoltenVK.dylib"].map(std::path::PathBuf::from),
        );
    }
    paths
}

/// Loads the Vulkan library. On macOS and iOS, a bundled MoltenVK in the app bundle is tried first, as it
/// needs no system Vulkan loader; on macOS, the system's loader and Homebrew's installations follow.
///
/// It is public for a renderer beside this one, which has to find the same library.
///
/// # Errors
/// There is none, or it cannot be loaded.
pub fn load_entry() -> Result<ash::Entry, Error> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let exe = std::env::current_exe().ok();
        let mut last = None;
        for path in vulkan_libraries_for(exe.as_deref()) {
            // A path in a bundle or prefix that is not there is skipped without asking the dynamic linker to search for a bare name.
            if path.is_absolute() && !path.exists() {
                continue;
            }
            // SAFETY: this loads a trusted Vulkan loader or MoltenVK from the app bundle or standard system locations.
            // `Instance` keeps it loaded for as long as the instance exists.
            match unsafe { ash::Entry::load_from(&path) } {
                Ok(entry) => return Ok(entry),
                Err(e) => last = Some(e),
            }
        }
        Err(misuse(&match last {
            Some(e) => format!("there is no Vulkan loader or MoltenVK: {e}"),
            None => "there is no Vulkan loader or MoltenVK".into(),
        }))
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        // SAFETY: this loads the system's Vulkan loader, which the process trusts. `Instance` keeps it loaded.
        unsafe { ash::Entry::load() }
            .map_err(|e| misuse(&format!("there is no Vulkan loader: {e}")))
    }
}

impl Device {
    /// All devices, in the loader's order. This opens the Vulkan loader and makes an instance, and no logical device.
    ///
    /// # Errors
    /// There is no Vulkan 1.1 loader, or it failed.
    pub fn all() -> Result<Vec<Device>, Error> {
        // Declared before the lock, so that an instance without devices is let go of after it: that takes the lock too.
        let _last: Arc<Instance>;
        let _alone = LOADER.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = load_entry()?;
        let app = vk::ApplicationInfo::default()
            .application_name(c"n64emu")
            .api_version(vk::API_VERSION_1_1);
        // Enable portability enumeration when the loader offers it, so portability drivers (such as MoltenVK on macOS) are listed.
        // SAFETY: the entry is valid, and no layer is named.
        let portability =
            unsafe { entry.enumerate_instance_extension_properties(None) }.is_ok_and(|exts| {
                exts.iter().any(|e| {
                    e.extension_name_as_c_str() == Ok(ash::khr::portability_enumeration::NAME)
                })
            });
        let extensions = if portability {
            vec![ash::khr::portability_enumeration::NAME.as_ptr()]
        } else {
            Vec::new()
        };
        let mut info = vk::InstanceCreateInfo::default()
            .application_info(&app)
            .enabled_extension_names(&extensions);
        if portability {
            info = info.flags(vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR);
        }
        // SAFETY: `info` and what it points to live until the call is over; any enabled extension was just listed by this loader.
        let instance = unsafe { entry.create_instance(&info, None) }
            .map_err(|e| error("making an instance", e))?;
        let instance = Arc::new(Instance { instance, _entry: entry });
        _last = instance.clone();
        // SAFETY: the instance is valid.
        let found = unsafe { instance.instance.enumerate_physical_devices() }
            .map_err(|e| error("listing the devices", e))?;
        Ok(found
            .into_iter()
            .map(|physical| {
                // SAFETY: `physical` is this instance's.
                let p = unsafe { instance.instance.get_physical_device_properties(physical) };
                let name = p.device_name_as_c_str().unwrap_or(c"").to_string_lossy().into_owned();
                Device { instance: instance.clone(), physical, name, kind: p.device_type.as_raw() }
            })
            .collect())
    }

    /// Its name, as its driver gives it.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its `VkPhysicalDeviceType`: 1 is integrated, 2 discrete, 3 virtual, 4 a CPU and 0 something else.
    #[must_use]
    pub fn kind(&self) -> i32 {
        self.kind
    }

    /// Makes a logical device with one queue that only this crate uses.
    ///
    /// # Errors
    /// The device lacks what the RDP needs (the message says what), or Vulkan failed.
    pub fn open(&self) -> Result<Gpu, Error> {
        self.open_with(true)
    }

    /// For measuring: the same, with or without robust buffer access. With it, a shader that used a wrong index would stay inside of the buffer's
    /// range or memory. **No result may depend on it:** what such an access gives is not the same on each driver. It is only a second safety net.
    ///
    /// # Errors
    /// As [`Device::open`].
    #[doc(hidden)]
    pub fn open_with(&self, robust: bool) -> Result<Gpu, Error> {
        self.open_for_tests(robust, true)
    }

    /// For tests: the same, and with `small_types` false, the shaders calculate with 32-bit numbers only, as on a device without
    /// `shaderInt8` and `shaderInt16`. Both have to give the same.
    ///
    /// # Errors
    /// As [`Device::open`].
    #[doc(hidden)]
    pub fn open_for_tests(&self, robust: bool, small_types: bool) -> Result<Gpu, Error> {
        let instance = &self.instance.instance;
        // SAFETY: all of these only ask about this instance's own device. The structures that are linked live until each call is over.
        let (version, extensions, families) = unsafe {
            (
                instance.get_physical_device_properties(self.physical).api_version,
                instance
                    .enumerate_device_extension_properties(self.physical)
                    .map_err(|e| error("listing the device's extensions", e))?,
                instance.get_physical_device_queue_family_properties(self.physical),
            )
        };
        if version < vk::API_VERSION_1_1 {
            return Err(misuse("the device does not have Vulkan 1.1"));
        }
        let has = |name: &CStr| extensions.iter().any(|e| e.extension_name_as_c_str() == Ok(name));
        let (bit8, small) = (ash::khr::_8bit_storage::NAME, ash::khr::shader_float16_int8::NAME);
        if !has(bit8) {
            return Err(misuse("the device does not have VK_KHR_8bit_storage"));
        }
        let mut can16 = vk::PhysicalDevice16BitStorageFeatures::default();
        let mut can8 = vk::PhysicalDevice8BitStorageFeatures::default();
        let mut can_small = vk::PhysicalDeviceShaderFloat16Int8Features::default();
        let mut can =
            vk::PhysicalDeviceFeatures2::default().push_next(&mut can16).push_next(&mut can8);
        if has(small) {
            can = can.push_next(&mut can_small);
        }
        // SAFETY: as above. Each structure that is linked is of Vulkan 1.1 or of an extension that the device has.
        unsafe { instance.get_physical_device_features2(self.physical, &mut can) };
        let int16 = can.features.shader_int16 == vk::TRUE;
        let robust = robust && can.features.robust_buffer_access == vk::TRUE;
        if can16.storage_buffer16_bit_access == vk::FALSE
            || can8.storage_buffer8_bit_access == vk::FALSE
        {
            return Err(misuse("the device cannot use 8-bit and 16-bit values in storage buffers"));
        }
        let small_types = small_types && int16 && can_small.shader_int8 == vk::TRUE;
        let family = families
            .iter()
            .position(|f| f.queue_flags.contains(vk::QueueFlags::COMPUTE))
            .ok_or_else(|| misuse("the device has no queue for compute"))?
            as u32;

        let mut names = vec![bit8.as_ptr()];
        if small_types {
            names.push(small.as_ptr());
        }
        // Vulkan requires enabling VK_KHR_portability_subset whenever the physical device exposes it (such as MoltenVK).
        let portability = ash::khr::portability_subset::NAME;
        if has(portability) {
            names.push(portability.as_ptr());
        }
        // For pictures that a front end reads from the GPU's memory (`Rdp::share`), when the device has them. Vulkan 1.1 has the rest of both.
        let external = [ash::khr::external_memory_fd::NAME, ash::khr::external_semaphore_fd::NAME];
        let external_fd = external.iter().all(|name| has(name));
        if external_fd {
            names.extend(external.iter().map(|name| name.as_ptr()));
        }
        let dmabuf_ext = ash::ext::external_memory_dma_buf::NAME;
        let external_dmabuf = external_fd && has(dmabuf_ext);
        if external_dmabuf {
            names.push(dmabuf_ext.as_ptr());
        }
        #[cfg(any(target_os = "android", target_os = "macos"))]
        let pictures = forge_gpu_picture::extensions(|name| has(name)).is_some_and(|needed| {
            let new = needed.iter().filter(|name| !(external_fd && external.contains(name)));
            names.extend(new.map(|name| name.as_ptr()));
            true
        });
        let priorities = [1.0];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&priorities)];
        let mut want16 =
            vk::PhysicalDevice16BitStorageFeatures::default().storage_buffer16_bit_access(true);
        let mut want8 =
            vk::PhysicalDevice8BitStorageFeatures::default().storage_buffer8_bit_access(true);
        let mut want_small =
            vk::PhysicalDeviceShaderFloat16Int8Features::default().shader_int8(true);
        let mut want = vk::PhysicalDeviceFeatures2::default()
            .features(
                vk::PhysicalDeviceFeatures::default()
                    .shader_int16(small_types)
                    .robust_buffer_access(robust),
            )
            .push_next(&mut want16)
            .push_next(&mut want8);
        if small_types {
            want = want.push_next(&mut want_small);
        }
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&names)
            .push_next(&mut want);
        // SAFETY: the family, the extensions and the features were just found on this device, and all that `info` points to lives until the call is over.
        let device = unsafe { instance.create_device(self.physical, &info, None) }
            .map_err(|e| error("making a device", e))?;
        // SAFETY: one queue of this family was asked for.
        let queue = unsafe { device.get_device_queue(family, 0) };
        let parts = Parts {
            physical: self.physical,
            queue,
            family,
            small_types,
            external_fd,
            external_dmabuf,
            #[cfg(any(target_os = "android", target_os = "macos"))]
            pictures,
            lock: Arc::default(),
        };
        Gpu::new(Some(self.instance.clone()), &self.instance.instance, device, parts)
    }
}

/// What a front end gives together with its own device.
struct Parts {
    physical: vk::PhysicalDevice,
    queue: vk::Queue,
    family: u32,
    small_types: bool,
    #[cfg_attr(not(unix), allow(dead_code))]
    external_fd: bool,
    #[cfg_attr(not(unix), allow(dead_code))]
    external_dmabuf: bool,
    /// Whether what [`forge_gpu_picture`] needs is on.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pictures: bool,
    lock: Arc<Mutex<()>>,
}

/// A front end's own Vulkan device, for [`Gpu::from_front_end`].
#[allow(missing_debug_implementations)]
pub struct FrontEnd {
    /// Its instance, of Vulkan 1.1 or later.
    pub instance: ash::Instance,
    /// The physical device that `device` was made for.
    pub physical: vk::PhysicalDevice,
    /// Its device.
    pub device: ash::Device,
    /// A queue of `device` for compute, of this family.
    pub queue: vk::Queue,
    /// The family of `queue`.
    pub family: u32,
    /// Whether `shaderInt16` and `shaderInt8` were both turned on.
    pub small_types: bool,
    /// Whether `VK_KHR_external_memory_fd` and `VK_KHR_external_semaphore_fd` were turned on, for [`crate::Rdp::share`].
    pub external_fd: bool,
    /// **Whoever uses `queue` holds this lock while they do, the front end too:** for each submission, presentation and wait on
    /// the queue, and for a wait on the whole device. This crate holds it only during such a call.
    pub queue_lock: Arc<Mutex<()>>,
}

/// Cached shader modules, descriptor set layouts, and pipeline layouts shared across pipelines on one device.
#[derive(Default)]
struct ShaderCache {
    /// Compiled `VkShaderModule`s, keyed by `(ptr, len)` of the `'static` SPIR-V slice.
    modules: HashMap<(usize, usize), vk::ShaderModule>,
    /// `VkDescriptorSetLayout`s for compute storage-buffer sets, keyed by binding count.
    set_layouts: HashMap<u32, vk::DescriptorSetLayout>,
    /// `VkPipelineLayout`s, keyed by `(bindings_per_set, push_constant_bytes)`.
    pipeline_layouts: HashMap<(Vec<u32>, usize), vk::PipelineLayout>,
}

struct Inner {
    device: ash::Device,
    parts: Parts,
    memory: vk::PhysicalDeviceMemoryProperties,
    /// Whether the device exposes unified (`DEVICE_LOCAL | HOST_VISIBLE | HOST_COHERENT | HOST_CACHED`) memory.
    unified: bool,
    /// Where a range of a storage buffer can start, and how many bytes one binding can have.
    alignment: u64,
    most_bound: usize,
    cache: vk::PipelineCache,
    /// Shared shader modules and layouts kept alive for the device's lifetime so drivers (especially MoltenVK)
    /// retain per-module compilation artifacts across specialization variants.
    shaders: Mutex<ShaderCache>,
    /// It is there when this crate made the device, and then closes both.
    owned: Option<Arc<Instance>>,
    /// Nanoseconds for each step of a timestamp, or none when the queue has no timestamps.
    timestamp_period: Option<f64>,
    /// **For developers:** the GPU's time in each pass, when it is measured. It changes no result.
    times: Mutex<Option<PassTimes>>,
    /// The device's and its driver's UUIDs.
    uuids: ([u8; 16], [u8; 16]),
    /// What exports memory and semaphores, or why they cannot be.
    #[cfg(unix)]
    external: Result<External, String>,
}

/// The functions that export memory and semaphores as file descriptors, and the kind of memory for a shared buffer.
#[cfg(unix)]
struct External {
    memory: ash::khr::external_memory_fd::Device,
    semaphores: ash::khr::external_semaphore_fd::Device,
    dmabuf: bool,
}

/// The GPU's time in each pass, by name (nanoseconds and how often), and of whole submissions.
#[derive(Clone, Debug, Default)]
pub(crate) struct PassTimes {
    pub(crate) passes: std::collections::BTreeMap<&'static str, (f64, u64)>,
    /// Submissions, and the GPU's time from the start of each to its end, in nanoseconds.
    pub(crate) submissions: u64,
    pub(crate) span: f64,
    /// Dispatches and copies in them.
    pub(crate) dispatches: u64,
    pub(crate) copies: u64,
    /// Nanoseconds between the end of one submission and the start of the next, which the GPU did not spend on them.
    pub(crate) idle: f64,
    /// The first timestamp and the last end, for the time from the first submission to the last.
    pub(crate) first: Option<u64>,
    pub(crate) last_end: Option<u64>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let shaders = self.shaders.get_mut().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: every object made from the device keeps an `Arc` of this, so all of them are gone, and nothing that they were
        // in is running. Only a device that this crate made is closed.
        unsafe {
            for &layout in shaders.pipeline_layouts.values() {
                self.device.destroy_pipeline_layout(layout, None);
            }
            for &set in shaders.set_layouts.values() {
                self.device.destroy_descriptor_set_layout(set, None);
            }
            for &module in shaders.modules.values() {
                self.device.destroy_shader_module(module, None);
            }
            self.device.destroy_pipeline_cache(self.cache, None);
            if self.owned.is_some() {
                self.device.destroy_device(None);
            }
        }
    }
}

/// An open Vulkan device. Clones are the same device.
#[derive(Clone)]
pub struct Gpu(Arc<Inner>);

impl std::fmt::Debug for Gpu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gpu")
            .field("small_types", &self.0.parts.small_types)
            .finish_non_exhaustive()
    }
}

impl Gpu {
    /// Uses a front end's device. The front end still closes it.
    ///
    /// # Safety
    /// The front end promises all of this:
    /// - The handles are valid and belong together, as [`FrontEnd`] says. The device has Vulkan 1.1.
    /// - They stay valid until every [`Gpu`] of them and every [`crate::Rdp`] that uses one is dropped.
    /// - `VK_KHR_8bit_storage` (or Vulkan 1.2), `storageBuffer8BitAccess` and `storageBuffer16BitAccess` were turned on, and
    ///   `shaderInt8` and `shaderInt16` too if `small_types` is true.
    /// - Nobody uses the queue without holding `queue_lock`, in any thread.
    /// - `VK_KHR_external_memory_fd` and `VK_KHR_external_semaphore_fd` were turned on if `external_fd` is true.
    ///
    /// # Errors
    /// Vulkan failed.
    pub unsafe fn from_front_end(f: FrontEnd) -> Result<Gpu, Error> {
        let parts = Parts {
            physical: f.physical,
            queue: f.queue,
            family: f.family,
            small_types: f.small_types,
            external_fd: f.external_fd,
            external_dmabuf: false,
            #[cfg(any(target_os = "android", target_os = "macos"))]
            pictures: false,
            lock: f.queue_lock,
        };
        Gpu::new(None, &f.instance, f.device, parts)
    }

    fn new(
        owned: Option<Arc<Instance>>,
        instance: &ash::Instance,
        device: ash::Device,
        parts: Parts,
    ) -> Result<Gpu, Error> {
        // SAFETY: the physical device is this instance's, and the device was made for it.
        let (memory, limits, cache) = unsafe {
            (
                instance.get_physical_device_memory_properties(parts.physical),
                instance.get_physical_device_properties(parts.physical).limits,
                device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None),
            )
        };
        let cache = match cache {
            Ok(cache) => cache,
            Err(e) => {
                if owned.is_some() {
                    // SAFETY: this crate made the device, and nothing else was made from it.
                    unsafe { device.destroy_device(None) };
                }
                return Err(error("making a pipeline cache", e));
            }
        };
        if limits.max_per_stage_descriptor_storage_buffers < BUFFERS {
            // SAFETY: the cache was just made, and nothing uses it. Only a device that this crate made is closed.
            unsafe {
                device.destroy_pipeline_cache(cache, None);
                if owned.is_some() {
                    device.destroy_device(None);
                }
            }
            return Err(misuse("the device cannot give a shader enough storage buffers"));
        }
        let alignment = limits.min_storage_buffer_offset_alignment.max(16);
        let unified_flags = vk::MemoryPropertyFlags::DEVICE_LOCAL
            | vk::MemoryPropertyFlags::HOST_VISIBLE
            | vk::MemoryPropertyFlags::HOST_COHERENT
            | vk::MemoryPropertyFlags::HOST_CACHED;
        let unified = memory.memory_types[..memory.memory_type_count as usize]
            .iter()
            .any(|kind| kind.property_flags.contains(unified_flags));
        // SAFETY: the physical device is this instance's.
        let families =
            unsafe { instance.get_physical_device_queue_family_properties(parts.physical) };
        let valid = families.get(parts.family as usize).map_or(0, |f| f.timestamp_valid_bits);
        let timestamp_period = (valid > 0 && limits.timestamp_period > 0.0)
            .then_some(f64::from(limits.timestamp_period));
        let mut ids = vk::PhysicalDeviceIDProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut ids);
        // SAFETY: the physical device is this instance's, and the structure that is linked is of Vulkan 1.1.
        unsafe { instance.get_physical_device_properties2(parts.physical, &mut properties) };
        let uuids = (ids.device_uuid, ids.driver_uuid);
        #[cfg(unix)]
        let external = External::new(instance, &device, &parts);
        Ok(Gpu(Arc::new(Inner {
            device,
            parts,
            memory,
            unified,
            alignment,
            most_bound: limits.max_storage_buffer_range as usize,
            cache,
            shaders: Mutex::default(),
            owned,
            timestamp_period,
            times: Mutex::new(None),
            uuids,
            #[cfg(unix)]
            external,
        })))
    }

    /// The device's and its driver's UUIDs (`VkPhysicalDeviceIDProperties`). A front end shares pictures only with an OpenGL or a Vulkan of the
    /// same two.
    #[must_use]
    pub fn uuids(&self) -> ([u8; 16], [u8; 16]) {
        self.0.uuids
    }

    /// **For developers:** starts or stops measuring the GPU's time in each pass. Measuring changes no result.
    pub(crate) fn time_passes(&self, on: bool) {
        let mut times = self.0.times.lock().unwrap_or_else(PoisonError::into_inner);
        *times = (on && self.0.timestamp_period.is_some()).then(PassTimes::default);
    }

    /// What was measured so far, or `None`.
    pub(crate) fn pass_times(&self) -> Option<PassTimes> {
        self.0.times.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Nanoseconds for each step of a timestamp, or 0 without them.
    pub(crate) fn timestamp_period(&self) -> f64 {
        self.0.timestamp_period.unwrap_or(0.0)
    }

    fn measuring(&self) -> bool {
        self.0.times.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// Whether shaders can calculate with 8-bit and 16-bit numbers.
    pub(crate) fn small_types(&self) -> bool {
        self.0.parts.small_types
    }

    /// How many bytes of a storage buffer one binding can have. Vulkan promises 128 MB.
    pub(crate) fn most_bound(&self) -> usize {
        self.0.most_bound
    }

    /// Where a range of a storage buffer can start.
    pub(crate) fn alignment(&self) -> usize {
        self.0.alignment as usize
    }

    /// Whether the device has cached, coherent, device-local unified memory (`MTLStorageModeShared` on Apple silicon).
    pub(crate) fn unified(&self) -> bool {
        self.0.unified
    }

    /// Whether the system can show this device's pictures from where they are.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub(crate) fn shows_pictures(&self) -> bool {
        self.0.parts.pictures && self.0.owned.is_some()
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub(crate) fn picture_ring(&self) -> Option<forge_gpu_picture::Ring> {
        let owned = self.0.owned.as_ref().filter(|_| self.0.parts.pictures)?;
        // SAFETY: the device was made from this instance with the extensions, and [`crate::pictures::Pictures`] frees the ring before it.
        unsafe {
            forge_gpu_picture::Ring::new(&owned.instance, self.0.parts.physical, &self.0.device)
        }
    }

    pub(crate) fn lock_queue(&self) -> std::sync::MutexGuard<'_, ()> {
        // The lock protects no data, so a panic of somebody who held it left nothing half done.
        self.0.parts.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A buffer without memory. Dropping it frees what is there.
    fn unbound(&self, size: usize) -> Result<(Buffer, vk::MemoryRequirements), Error> {
        let d = &self.0.device;
        let usage = vk::BufferUsageFlags::STORAGE_BUFFER
            | vk::BufferUsageFlags::TRANSFER_SRC
            | vk::BufferUsageFlags::TRANSFER_DST
            | vk::BufferUsageFlags::INDIRECT_BUFFER;
        let info = vk::BufferCreateInfo::default().size(size.max(4) as u64).usage(usage);
        // SAFETY: the device is valid, and `info` is complete.
        let buffer =
            unsafe { d.create_buffer(&info, None) }.map_err(|e| error("making a buffer", e))?;
        let made = Buffer {
            gpu: self.clone(),
            buffer,
            memory: None,
            size,
            host: Mutex::default(),
            kept: AtomicU64::new(0),
        };
        // SAFETY: the buffer is this device's.
        let needs = unsafe { d.get_buffer_memory_requirements(buffer) };
        Ok((made, needs))
    }

    /// Takes memory of the first kind in `wanted` that `needs` allows.
    fn allocate(
        &self,
        needs: &vk::MemoryRequirements,
        wanted: &[vk::MemoryPropertyFlags],
    ) -> Result<Arc<Allocation>, Error> {
        let kinds = &self.0.memory.memory_types[..self.0.memory.memory_type_count as usize];
        let kind = wanted
            .iter()
            .find_map(|flags| {
                kinds.iter().enumerate().position(|(i, kind)| {
                    needs.memory_type_bits >> i & 1 == 1 && kind.property_flags.contains(*flags)
                })
            })
            .ok_or_else(|| misuse("the device has no memory for a buffer"))?;
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(kind as u32);
        // SAFETY: the device is valid, and the kind of memory is one that it has.
        let memory = unsafe { self.0.device.allocate_memory(&info, None) }
            .map_err(|e| error("allocating memory", e))?;
        Ok(Arc::new(Allocation { gpu: self.clone(), memory }))
    }

    /// Makes buffers of the GPU's own, one for each size, in one piece of memory: a driver lists each piece that a submission uses, so
    /// fewer of them make a submission cheaper. Where so much cannot be had in one piece, each buffer gets its own.
    pub(crate) fn buffers<const N: usize>(
        &self,
        sizes: [usize; N],
    ) -> Result<[Arc<Buffer>; N], Error> {
        match self.buffers_in_one_piece(&sizes) {
            Ok(made) => made.try_into().map_err(|_| misuse("a buffer is missing")),
            Err(_) => {
                let made: Vec<_> =
                    sizes.iter().map(|size| self.buffer(*size, false)).collect::<Result<_, _>>()?;
                made.try_into().map_err(|_| misuse("a buffer is missing"))
            }
        }
    }

    fn buffers_in_one_piece(&self, sizes: &[usize]) -> Result<Vec<Arc<Buffer>>, Error> {
        let mut all = vk::MemoryRequirements { memory_type_bits: u32::MAX, ..Default::default() };
        let mut made = Vec::with_capacity(sizes.len());
        for size in sizes {
            let (buffer, needs) = self.unbound(*size)?;
            let at = all.size.next_multiple_of(needs.alignment.max(1));
            all.size = at + needs.size;
            all.memory_type_bits &= needs.memory_type_bits;
            made.push((buffer, at));
        }
        let memory = self.allocate(&all, OWN_MEMORY)?;
        made.into_iter()
            .map(|(mut buffer, at)| {
                // SAFETY: the memory is of a kind that every one of these buffers takes, `at` is aligned as this one needs, and what it
                // needs from there on is inside of the memory and no other buffer's. Nothing was bound to this buffer.
                unsafe { self.0.device.bind_buffer_memory(buffer.buffer, memory.memory, at) }
                    .map_err(|e| error("binding memory", e))?;
                buffer.memory = Some(memory.clone());
                Ok(Arc::new(buffer))
            })
            .collect()
    }

    /// Makes a buffer. One for the host can be read and written by this process.
    pub(crate) fn buffer(&self, size: usize, host: bool) -> Result<Arc<Buffer>, Error> {
        let d = &self.0.device;
        let (mut made, needs) = self.unbound(size)?;
        type Flags = vk::MemoryPropertyFlags;
        let coherent = Flags::HOST_VISIBLE | Flags::HOST_COHERENT;
        let wanted: &[Flags] = if host {
            &[
                Flags::DEVICE_LOCAL | coherent | Flags::HOST_CACHED,
                coherent | Flags::HOST_CACHED,
                coherent,
            ]
        } else {
            OWN_MEMORY
        };
        let memory = self.allocate(&needs, wanted)?;
        // SAFETY: the memory is what the buffer needs, and nothing else was bound to either.
        unsafe { d.bind_buffer_memory(made.buffer, memory.memory, 0) }
            .map_err(|e| error("binding memory", e))?;
        if host {
            // SAFETY: this kind of memory can be mapped, and it is mapped once. It is unmapped when it is freed.
            let pointer = unsafe {
                d.map_memory(memory.memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
            };
            let pointer = pointer.map_err(|e| error("mapping memory", e))?.cast::<u8>();
            // SAFETY: at least `size` bytes are mapped there, and no GPU work uses them yet. Zeros make each byte initialized.
            unsafe { pointer.write_bytes(0, size) };
            made.host = Mutex::new(Host { pointer: NonNull::new(pointer), users: 0 });
        }
        made.memory = Some(memory);
        Ok(Arc::new(made))
    }
}

#[cfg(unix)]
impl External {
    /// The functions, if the device has both extensions turned on and can export a buffer and a binary semaphore as opaque file descriptors.
    fn new(
        instance: &ash::Instance,
        device: &ash::Device,
        parts: &Parts,
    ) -> Result<External, String> {
        if !parts.external_fd {
            return Err("the device does not have VK_KHR_external_memory_fd and VK_KHR_external_semaphore_fd turned on".into());
        }
        let opaque = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
        let info =
            vk::PhysicalDeviceExternalBufferInfo::default().usage(SHARED_USAGE).handle_type(opaque);
        let mut buffer = vk::ExternalBufferProperties::default();
        let semaphore_info = vk::PhysicalDeviceExternalSemaphoreInfo::default()
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD);
        let mut semaphore = vk::ExternalSemaphoreProperties::default();
        // SAFETY: both only ask about this instance's own device, with Vulkan 1.1's structures, which live until each call is over.
        unsafe {
            instance.get_physical_device_external_buffer_properties(
                parts.physical,
                &info,
                &mut buffer,
            );
            instance.get_physical_device_external_semaphore_properties(
                parts.physical,
                &semaphore_info,
                &mut semaphore,
            );
        }
        let memory = buffer.external_memory_properties;
        if !memory.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
            || !memory.compatible_handle_types.contains(opaque)
        {
            return Err(
                "the device cannot export a buffer's memory as an opaque file descriptor".into()
            );
        }
        if !semaphore
            .external_semaphore_features
            .contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE)
        {
            return Err("the device cannot export a semaphore as an opaque file descriptor".into());
        }
        let dmabuf = if parts.external_dmabuf {
            let dma = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
            let dma_info = vk::PhysicalDeviceExternalBufferInfo::default()
                .usage(SHARED_USAGE)
                .handle_type(dma);
            let mut dma_props = vk::ExternalBufferProperties::default();
            // SAFETY: asks about this instance's physical device using Vulkan 1.1 structures.
            unsafe {
                instance.get_physical_device_external_buffer_properties(
                    parts.physical,
                    &dma_info,
                    &mut dma_props,
                );
            }
            let dm = dma_props.external_memory_properties;
            dm.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
                && dm.compatible_handle_types.contains(dma)
        } else {
            false
        };
        Ok(External {
            memory: ash::khr::external_memory_fd::Device::new(instance, device),
            semaphores: ash::khr::external_semaphore_fd::Device::new(instance, device),
            dmabuf,
        })
    }
}

/// What a shared buffer is used for.
#[cfg(unix)]
const SHARED_USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::STORAGE_BUFFER.as_raw()
        | vk::BufferUsageFlags::TRANSFER_SRC.as_raw()
        | vk::BufferUsageFlags::TRANSFER_DST.as_raw(),
);

/// A buffer whose memory is exported: the file descriptor of its memory, and the size of that allocation.
#[cfg(unix)]
pub(crate) struct Exported {
    pub(crate) buffer: Arc<Buffer>,
    pub(crate) memory: std::os::fd::OwnedFd,
    pub(crate) allocation: u64,
}

#[cfg(unix)]
impl Gpu {
    /// Whether this device can share pictures, or why not.
    pub(crate) fn can_share(&self) -> Result<(), Error> {
        self.0.external.as_ref().map(|_| ()).map_err(|why| misuse(why))
    }

    /// Whether this device can export linear buffers as Linux DMA-BUFs (`DMA_BUF_EXT`), or why not.
    pub(crate) fn can_export_dmabuf(&self) -> Result<(), Error> {
        let external = self.external()?;
        if external.dmabuf {
            Ok(())
        } else {
            Err(misuse(
                "the device cannot export a buffer as a DMA-BUF (VK_EXT_external_memory_dma_buf)",
            ))
        }
    }

    fn external(&self) -> Result<&External, Error> {
        self.0.external.as_ref().map_err(|why| misuse(why))
    }

    /// Makes a buffer in the GPU's own memory, a dedicated allocation, whose memory is exported as an opaque file descriptor.
    pub(crate) fn exported_buffer(&self, size: usize) -> Result<Exported, Error> {
        self.exported_buffer_with(size, vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD)
    }

    /// Makes a buffer in the GPU's own memory, a dedicated allocation, whose memory is exported as a Linux DMA-BUF.
    pub(crate) fn exported_dmabuf_buffer(&self, size: usize) -> Result<Exported, Error> {
        self.can_export_dmabuf()?;
        self.exported_buffer_with(size, vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
    }

    fn exported_buffer_with(
        &self,
        size: usize,
        handle_type: vk::ExternalMemoryHandleTypeFlags,
    ) -> Result<Exported, Error> {
        let external = self.external()?;
        let d = &self.0.device;
        let mut outside = vk::ExternalMemoryBufferCreateInfo::default().handle_types(handle_type);
        let info = vk::BufferCreateInfo::default()
            .size(size.max(4) as u64)
            .usage(SHARED_USAGE)
            .push_next(&mut outside);
        // SAFETY: the device is valid, and `info` and what it links live until the call is over. The handle type was found exportable for this use.
        let buffer =
            unsafe { d.create_buffer(&info, None) }.map_err(|e| error("making a buffer", e))?;
        // From here on, dropping `made` frees what is there.
        let mut made = Buffer {
            gpu: self.clone(),
            buffer,
            memory: None,
            size,
            host: Mutex::default(),
            kept: AtomicU64::new(0),
        };
        // SAFETY: the buffer is this device's.
        let needs = unsafe { d.get_buffer_memory_requirements(buffer) };
        let kinds = &self.0.memory.memory_types[..self.0.memory.memory_type_count as usize];
        let kind = (0..kinds.len())
            .find(|i| {
                needs.memory_type_bits >> i & 1 == 1
                    && kinds[*i].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            })
            .ok_or_else(|| misuse("the device has no memory of its own for a shared buffer"))?;
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
        let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(handle_type);
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(kind as u32)
            .push_next(&mut dedicated)
            .push_next(&mut export);
        // SAFETY: the size and the kind of memory are what the buffer needs, the dedicated allocation names this buffer, which nothing was bound to,
        // and the handle type is the buffer's. What `info` links lives until the call is over.
        let memory =
            unsafe { d.allocate_memory(&info, None) }.map_err(|e| error("allocating memory", e))?;
        let memory = Arc::new(Allocation { gpu: self.clone(), memory });
        made.memory = Some(memory.clone());
        // SAFETY: as above.
        unsafe { d.bind_buffer_memory(buffer, memory.memory, 0) }
            .map_err(|e| error("binding memory", e))?;
        let get = vk::MemoryGetFdInfoKHR::default().memory(memory.memory).handle_type(handle_type);
        // SAFETY: the memory was allocated to be exported with this handle type. Each call gives a new descriptor, which belongs to the caller.
        let fd = unsafe { external.memory.get_memory_fd(&get) }
            .map_err(|e| error("exporting memory", e))?;
        // SAFETY: Vulkan gave this descriptor to this process, and nobody else owns it.
        let memory = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        Ok(Exported { buffer: Arc::new(made), memory, allocation: needs.size })
    }

    /// Makes a binary semaphore that is exported as an opaque file descriptor. Both sides have the same one then.
    pub(crate) fn exported_semaphore(
        &self,
    ) -> Result<(Arc<Semaphore>, std::os::fd::OwnedFd), Error> {
        let external = self.external()?;
        let d = &self.0.device;
        let opaque = vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD;
        let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(opaque);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut export);
        // SAFETY: the device is valid, and `info` and what it links live until the call is over. The handle type was found exportable.
        let semaphore = unsafe { d.create_semaphore(&info, None) }
            .map_err(|e| error("making a semaphore", e))?;
        let made = Arc::new(Semaphore { gpu: self.clone(), semaphore });
        let get = vk::SemaphoreGetFdInfoKHR::default().semaphore(semaphore).handle_type(opaque);
        // SAFETY: the semaphore was made to be exported with this handle type, which needs no state for it. The descriptor belongs to the caller.
        let fd = unsafe { external.semaphores.get_semaphore_fd(&get) }
            .map_err(|e| error("exporting a semaphore", e))?;
        // SAFETY: Vulkan gave this descriptor to this process, and nobody else owns it.
        let fd = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        Ok((made, fd))
    }
}

/// A binary semaphore, which a submission waits for or signals.
pub(crate) struct Semaphore {
    gpu: Gpu,
    semaphore: vk::Semaphore,
}

impl Drop for Semaphore {
    fn drop(&mut self) {
        // SAFETY: recorders and submissions keep an `Arc` of it, so no work that waits for it or signals it is still running here. Whoever
        // imported it has a payload of its own.
        unsafe { self.gpu.0.device.destroy_semaphore(self.semaphore, None) };
    }
}

/// How this process reaches a buffer.
#[derive(Default)]
struct Host {
    pointer: Option<NonNull<u8>>,
    /// How many recorders and submissions name the buffer.
    users: usize,
}

// SAFETY: the pointer is to memory that belongs to the buffer alone, and any thread can use a mapping. It is only used under the buffer's lock.
unsafe impl Send for Host {}

/// The kinds of memory for a buffer that only the GPU uses, the best one first.
const OWN_MEMORY: &[vk::MemoryPropertyFlags] =
    &[vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::empty()];

/// A piece of the device's memory, which one buffer or more are in.
struct Allocation {
    gpu: Gpu,
    memory: vk::DeviceMemory,
}

impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: each buffer in it keeps an `Arc` of it until that buffer is destroyed, so nothing uses it. Freeing memory also unmaps it.
        unsafe { self.gpu.0.device.free_memory(self.memory, None) };
    }
}

/// A buffer.
pub(crate) struct Buffer {
    gpu: Gpu,
    buffer: vk::Buffer,
    /// It is there once memory was bound.
    memory: Option<Arc<Allocation>>,
    size: usize,
    host: Mutex<Host>,
    /// The number of the recorder that kept it last, so that asking again costs little.
    kept: AtomicU64,
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: recorders and submissions keep an `Arc` of it, so no GPU work uses it. Its memory goes after it.
        unsafe { self.gpu.0.device.destroy_buffer(self.buffer, None) };
        self.memory = None;
    }
}

impl Buffer {
    pub(crate) fn size(&self) -> usize {
        self.size
    }

    /// Whether no recorder and no submission names it.
    pub(crate) fn is_free(&self) -> bool {
        self.lock().users == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Host> {
        // Nothing under this lock can stop halfway and leave it wrong.
        self.host.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `use_bytes` on these bytes, if the buffer is the host's and nothing on the GPU can use it.
    pub(crate) fn with<T>(
        &self,
        range: Range<usize>,
        use_bytes: impl FnOnce(&mut [u8]) -> T,
    ) -> Result<T, Error> {
        let host = self.lock();
        let pointer = host.pointer.ok_or_else(|| misuse("this buffer is only the GPU's"))?;
        if host.users != 0 {
            return Err(misuse("the GPU can still use this buffer"));
        }
        if range.start > range.end || range.end > self.size {
            return Err(misuse("a range is outside of its buffer"));
        }
        // SAFETY: the range is inside of the mapped, initialized bytes. The lock keeps everybody else of this process out, also whoever would
        // name the buffer for the GPU. With no users, no GPU work that names it is recorded or running. The memory is coherent, and
        // `Recorder::submit` ends with a barrier that makes the GPU's writes visible here.
        Ok(use_bytes(unsafe {
            std::slice::from_raw_parts_mut(pointer.as_ptr().add(range.start), range.len())
        }))
    }
}

impl Gpu {
    /// Returns the cached `VkShaderModule` for a `'static` SPIR-V binary, parsing and creating it once.
    fn shader_module(&self, spirv: &'static [u8]) -> Result<vk::ShaderModule, Error> {
        let key = (spirv.as_ptr() as usize, spirv.len());
        let mut cache = self.0.shaders.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&module) = cache.modules.get(&key) {
            return Ok(module);
        }
        let code = ash::util::read_spv(&mut std::io::Cursor::new(spirv))
            .map_err(|e| misuse(&format!("bad SPIR-V: {e}")))?;
        // SAFETY: the code is this crate's own, which spirv-val accepted (`shaders/build.sh`).
        // The module stays in `Inner::shaders` and is destroyed only in `Inner::drop`, when nothing uses it.
        let module = unsafe {
            self.0
                .device
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)
        }
        .map_err(|e| error("making a shader module", e))?;
        cache.modules.insert(key, module);
        Ok(module)
    }

    /// Returns cached `VkPipelineLayout` and `VkDescriptorSetLayout`s for a compute pipeline signature.
    fn pipeline_layout(
        &self,
        bindings: &[u32],
        push: usize,
    ) -> Result<(vk::PipelineLayout, Vec<vk::DescriptorSetLayout>), Error> {
        let d = &self.0.device;
        let mut cache = self.0.shaders.lock().unwrap_or_else(PoisonError::into_inner);
        let mut sets = Vec::with_capacity(bindings.len());
        for &count in bindings {
            if let Some(&set) = cache.set_layouts.get(&count) {
                sets.push(set);
                continue;
            }
            let list: Vec<_> = (0..count)
                .map(|binding| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(binding)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&list);
            // SAFETY: `info` and its list live until the call is over. The layout stays in `Inner::shaders`
            // and is destroyed only in `Inner::drop`, when nothing uses it.
            let set = unsafe { d.create_descriptor_set_layout(&info, None) }
                .map_err(|e| error("making a set layout", e))?;
            cache.set_layouts.insert(count, set);
            sets.push(set);
        }
        let key = (bindings.to_vec(), push);
        if let Some(&layout) = cache.pipeline_layouts.get(&key) {
            return Ok((layout, sets));
        }
        let ranges = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .size(push as u32)];
        let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&sets);
        let info = if push == 0 { info } else { info.push_constant_ranges(&ranges) };
        // SAFETY: the set layouts are this device's, and what `info` points to lives until the call is over.
        // The layout stays in `Inner::shaders` and is destroyed only in `Inner::drop`, when nothing uses it.
        let layout = unsafe { d.create_pipeline_layout(&info, None) }
            .map_err(|e| error("making a pipeline layout", e))?;
        cache.pipeline_layouts.insert(key, layout);
        Ok((layout, sets))
    }
}

/// A compute shader with its constants.
pub(crate) struct Pipeline {
    gpu: Gpu,
    pipeline: vk::Pipeline,
    /// Shared from `Gpu`'s `ShaderCache`; destroyed in `Inner::drop`.
    layout: vk::PipelineLayout,
    /// Shared from `Gpu`'s `ShaderCache`; destroyed in `Inner::drop`.
    sets: Vec<vk::DescriptorSetLayout>,
    bindings: Vec<u32>,
    push: usize,
    /// The number of the recorder that kept it last.
    kept: AtomicU64,
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        // SAFETY: recorders and submissions keep an `Arc` of it, so no GPU work uses it. Null handles are allowed.
        // `layout` and `sets` are shared in `Inner::shaders` and destroyed in `Inner::drop`.
        unsafe {
            self.gpu.0.device.destroy_pipeline(self.pipeline, None);
        }
    }
}

impl Pipeline {
    /// Compiles a shader, and waits for it. `bindings` says how many storage buffers each set has, from binding 0 on, `push` how many
    /// bytes of push constants it has, and `constants` are its specialization constants with their numbers.
    pub(crate) fn new(
        gpu: &Gpu,
        spirv: &'static [u8],
        bindings: &[u32],
        push: usize,
        constants: &[(u32, u32)],
    ) -> Result<Arc<Pipeline>, Error> {
        let module = gpu.shader_module(spirv)?;
        let (layout, sets) = gpu.pipeline_layout(bindings, push)?;
        let entries: Vec<_> = constants
            .iter()
            .enumerate()
            .map(|(i, (id, _))| {
                vk::SpecializationMapEntry::default().constant_id(*id).offset(i as u32 * 4).size(4)
            })
            .collect();
        let data: Vec<u8> = constants.iter().flat_map(|(_, value)| value.to_ne_bytes()).collect();
        let special = vk::SpecializationInfo::default().map_entries(&entries).data(&data);
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(module)
            .name(c"main")
            .specialization_info(&special);
        let info = [vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout)];
        // SAFETY: the cached module and layout are this device's and stay alive in `Inner::shaders`
        // for as long as `gpu` exists, all that `info` points to lives until the call is over, and the cache
        // is synchronized by Vulkan.
        let result = unsafe { gpu.0.device.create_compute_pipelines(gpu.0.cache, &info, None) };
        let pipeline = match result {
            Ok(list) => list[0],
            Err((list, e)) => {
                if let Some(&handle) = list.first() {
                    // SAFETY: Vulkan returned a handle on partial failure; nothing uses it.
                    unsafe { gpu.0.device.destroy_pipeline(handle, None) };
                }
                return Err(error("compiling a shader", e));
            }
        };
        Ok(Arc::new(Pipeline {
            gpu: gpu.clone(),
            pipeline,
            layout,
            sets,
            bindings: bindings.to_vec(),
            push,
            kept: AtomicU64::new(0),
        }))
    }
}

/// A part of a buffer that a shader gets.
#[derive(Clone)]
pub(crate) struct Part<'a>(pub &'a Arc<Buffer>, pub Range<usize>);

impl<'a> Part<'a> {
    pub(crate) fn all(buffer: &'a Arc<Buffer>) -> Part<'a> {
        Part(buffer, 0..buffer.size())
    }
}

/// How a dispatch gets its size.
pub(crate) enum Groups<'a> {
    Direct([u32; 3]),
    /// From three numbers at this place in a buffer.
    Indirect(&'a Arc<Buffer>, usize),
}

/// How many storage buffers the shader with the most of them has.
const BUFFERS: u32 = 24;

/// Maximum number of descriptor sets any compute shader in this crate binds.
const MAX_SETS: usize = 4;

/// How many descriptor sets one pool has.
const SETS: u32 = 256;

/// Everything that one submission names, and what it was recorded with.
struct Used {
    gpu: Gpu,
    pool: vk::CommandPool,
    fence: vk::Fence,
    descriptors: Vec<vk::DescriptorPool>,
    /// How many sets the last pool still has room for.
    sets_left: u32,
    /// The sets that were made, for each layout, and how many of them this submission has. The next one writes them again: making a set costs the
    /// driver more than writing it.
    sets: Vec<(vk::DescriptorSetLayout, Vec<vk::DescriptorSet>, usize)>,
    buffers: Vec<Arc<Buffer>>,
    pipelines: Vec<Arc<Pipeline>>,
    /// The GPU can still be using them.
    running: bool,
    /// Timestamps, when passes are measured: the pool and the name of each one after the first. A name is the pass before it.
    queries: vk::QueryPool,
    labels: Vec<&'static str>,
    /// Dispatches and copies that were recorded.
    dispatches: u32,
    copies: u32,
    /// Semaphores that the submission waits for before its work, and those that it signals after it.
    waits: Vec<Arc<Semaphore>>,
    signals: Vec<Arc<Semaphore>>,
}

impl Used {
    /// Adds the time of each pass, after the work is done.
    fn add_times(&self) {
        let count = self.labels.len();
        let Some(period) = self.gpu.0.timestamp_period else { return };
        if count < 2 || self.queries == vk::QueryPool::null() {
            return;
        }
        let mut stamps = vec![0u64; count];
        // SAFETY: the work that wrote these queries is done, and all `count` of them were written.
        let read = unsafe {
            self.gpu.0.device.get_query_pool_results(
                self.queries,
                0,
                &mut stamps,
                vk::QueryResultFlags::TYPE_64,
            )
        };
        if read.is_err() {
            return;
        }
        let mut times = self.gpu.0.times.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(times) = times.as_mut() else { return };
        for (i, label) in self.labels.iter().enumerate().skip(1) {
            let ns = stamps[i].wrapping_sub(stamps[i - 1]) as f64 * period;
            let entry = times.passes.entry(label).or_insert((0.0, 0));
            entry.0 += ns;
            entry.1 += 1;
        }
        let (start, end) = (stamps[0], stamps[count - 1]);
        times.submissions += 1;
        times.span += end.wrapping_sub(start) as f64 * period;
        times.dispatches += u64::from(self.dispatches);
        times.copies += u64::from(self.copies);
        if let Some(last) = times.last_end {
            times.idle += (start.saturating_sub(last)) as f64 * period;
        }
        times.first.get_or_insert(start);
        times.last_end = Some(end);
    }
}

impl Drop for Used {
    fn drop(&mut self) {
        if self.running {
            // SAFETY: the fence was submitted with this work. It is not changed by anybody else.
            let waited =
                unsafe { self.gpu.0.device.wait_for_fences(&[self.fence], true, u64::MAX) };
            if !matches!(waited, Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST)) {
                // Nobody can tell if the GPU still uses them, so they are never freed. The buffers stay in use, too.
                std::mem::forget(std::mem::take(&mut self.buffers));
                std::mem::forget(std::mem::take(&mut self.pipelines));
                std::mem::forget(std::mem::take(&mut self.waits));
                std::mem::forget(std::mem::take(&mut self.signals));
                std::mem::forget(self.gpu.clone());
                return;
            }
        }
        for buffer in &self.buffers {
            buffer.lock().users -= 1;
        }
        // SAFETY: the work was never submitted, or it is done, or the device is lost, where objects can be destroyed too. Null handles are allowed.
        unsafe {
            let d = &self.gpu.0.device;
            for pool in &self.descriptors {
                d.destroy_descriptor_pool(*pool, None);
            }
            d.destroy_query_pool(self.queries, None);
            d.destroy_command_pool(self.pool, None);
            d.destroy_fence(self.fence, None);
        }
    }
}

/// Work for the GPU that is being put together. Nothing runs before [`Recorder::submit`], and dropping it runs nothing.
pub(crate) struct Recorder {
    used: Used,
    commands: vk::CommandBuffer,
    /// Whether compute dispatches have been recorded since the last transfer-visible barrier.
    has_compute: bool,
    /// Its own number, which no other recorder of this process has, and never 0. What it keeps is marked with it.
    number: u64,
    /// Whether passes were measured when it began.
    measures: bool,
    /// Semaphores of the pictures that the system shows, to wait for and to signal. Their ring outlives the submission.
    outside: [Option<vk::Semaphore>; 2],
}

/// The number of the next [`Recorder`].
fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The objects of a submission that the GPU is done with, emptied, for the next [`Recorder`]: making a command pool, a descriptor pool
/// and a fence for each submission costs the driver new memory each time.
pub(crate) struct Spare {
    used: Used,
    commands: vk::CommandBuffer,
}

impl Recorder {
    pub(crate) fn new(gpu: &Gpu) -> Result<Recorder, Error> {
        let d = &gpu.0.device;
        let mut used = Used {
            gpu: gpu.clone(),
            pool: vk::CommandPool::null(),
            fence: vk::Fence::null(),
            descriptors: Vec::new(),
            sets_left: 0,
            sets: Vec::new(),
            buffers: Vec::new(),
            pipelines: Vec::new(),
            running: false,
            queries: vk::QueryPool::null(),
            labels: Vec::new(),
            dispatches: 0,
            copies: 0,
            waits: Vec::new(),
            signals: Vec::new(),
        };
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::TRANSIENT)
            .queue_family_index(gpu.0.parts.family);
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the family is the queue's. The pool and its one command buffer are only used through this recorder, which
        // nobody shares. `used` destroys them.
        let commands = unsafe {
            used.fence = d
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(|e| error("making a fence", e))?;
            used.pool = d
                .create_command_pool(&info, None)
                .map_err(|e| error("making a command pool", e))?;
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(used.pool)
                .command_buffer_count(1);
            let commands = d
                .allocate_command_buffers(&info)
                .map_err(|e| error("making a command buffer", e))?[0];
            d.begin_command_buffer(commands, &begin)
                .map_err(|e| error("beginning a command buffer", e))?;
            commands
        };
        Ok(Recorder::begun(used, commands))
    }

    /// A recorder with the objects of a finished submission, which were emptied.
    pub(crate) fn again(spare: Spare) -> Result<Recorder, Error> {
        let Spare { used, commands } = spare;
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the command pool was reset after the GPU was done with its work, so its one command buffer is in the initial state, and
        // only this recorder uses it.
        unsafe { used.gpu.0.device.begin_command_buffer(commands, &begin) }
            .map_err(|e| error("beginning a command buffer", e))?;
        Ok(Recorder::begun(used, commands))
    }

    /// A recorder whose command buffer was begun.
    fn begun(used: Used, commands: vk::CommandBuffer) -> Recorder {
        let measures = used.gpu.measuring();
        let mut recorder = Recorder {
            used,
            commands,
            has_compute: false,
            number: next_number(),
            measures,
            outside: [None; 2],
        };
        recorder.mark("start");
        recorder
    }

    /// **For developers:** marks the end of a pass by its name, when passes are measured. The first mark of a recorder starts the clock.
    pub(crate) fn mark(&mut self, label: &'static str) {
        const MOST: u32 = 1024;
        if !self.measures || self.used.labels.len() as u32 >= MOST - 1 {
            return;
        }
        let gpu = self.used.gpu.clone();
        let d = &gpu.0.device;
        if self.used.queries == vk::QueryPool::null() {
            let info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(MOST);
            // SAFETY: `info` lives until the call is over. `used` destroys the pool.
            let Ok(pool) = (unsafe { d.create_query_pool(&info, None) }) else { return };
            self.used.queries = pool;
            // SAFETY: the pool is this device's and new, and the command buffer is being recorded outside of a render pass.
            unsafe { d.cmd_reset_query_pool(self.commands, pool, 0, MOST) };
            self.used.labels.push("");
        } else {
            self.used.labels.push(label);
        }
        let index = self.used.labels.len() as u32 - 1;
        // SAFETY: the query was reset in this command buffer, and is written once.
        unsafe {
            d.cmd_write_timestamp(
                self.commands,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                self.used.queries,
                index,
            )
        };
    }

    /// Keeps a buffer until the work is done, and keeps this process out of it until then.
    fn keep(&mut self, buffer: &Arc<Buffer>) -> Result<(), Error> {
        if !Arc::ptr_eq(&buffer.gpu.0, &self.used.gpu.0) {
            return Err(misuse("a buffer is another device's"));
        }
        // Only this recorder writes its number, so a buffer that has it is in `used`. Another recorder can write its own over it: then the
        // buffer is there twice, and is let go of twice.
        if buffer.kept.load(Ordering::Relaxed) != self.number {
            buffer.lock().users += 1;
            self.used.buffers.push(buffer.clone());
            buffer.kept.store(self.number, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Keeps a pipeline until the work is done.
    fn keep_pipeline(&mut self, pipeline: &Arc<Pipeline>) {
        if pipeline.kept.load(Ordering::Relaxed) != self.number {
            self.used.pipelines.push(pipeline.clone());
            pipeline.kept.store(self.number, Ordering::Relaxed);
        }
    }

    /// Copies bytes between two buffers. Starts and lengths are multiples of 4.
    pub(crate) fn copy(
        &mut self,
        from: &Arc<Buffer>,
        from_start: usize,
        to: &Arc<Buffer>,
        to_start: usize,
        length: usize,
    ) -> Result<(), Error> {
        let fits = |buffer: &Buffer, start: usize| {
            start.checked_add(length).is_some_and(|end| end <= buffer.size)
        };
        if length == 0
            || !(from_start | to_start | length).is_multiple_of(4)
            || !fits(from, from_start)
            || !fits(to, to_start)
            || Arc::ptr_eq(from, to)
        {
            return Err(misuse("a copy is not possible"));
        }
        self.keep(from)?;
        self.keep(to)?;
        let region = [vk::BufferCopy::default()
            .src_offset(from_start as u64)
            .dst_offset(to_start as u64)
            .size(length as u64)];
        self.used.copies += 1;
        // SAFETY: both buffers are this device's and are kept, they are not the same, and both ranges are inside of them.
        unsafe {
            self.used.gpu.0.device.cmd_copy_buffer(self.commands, from.buffer, to.buffer, &region)
        };
        Ok(())
    }

    /// Fills a whole buffer with zeros.
    pub(crate) fn clear(&mut self, buffer: &Arc<Buffer>) -> Result<(), Error> {
        self.fill(buffer, 0)
    }

    /// Sets each 32-bit number of a whole buffer to `value`.
    pub(crate) fn fill(&mut self, buffer: &Arc<Buffer>, value: u32) -> Result<(), Error> {
        self.keep(buffer)?;
        // SAFETY: the buffer is this device's and is kept. With its whole size, what is left past a multiple of 4 is not touched.
        unsafe {
            self.used.gpu.0.device.cmd_fill_buffer(
                self.commands,
                buffer.buffer,
                0,
                vk::WHOLE_SIZE,
                value,
            )
        };
        Ok(())
    }

    /// Everything before this is done, and can be seen by everything after it.
    pub(crate) fn barrier(&mut self) {
        self.has_compute = false;
        self.memory_barrier(
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
        );
    }

    /// Narrow barrier between consecutive compute passes: stays inside one Metal compute encoder on MoltenVK.
    pub(crate) fn compute_barrier(&mut self) {
        self.memory_barrier(
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::SHADER_WRITE,
            vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
        );
    }

    /// Barrier from compute writes (e.g. binning indirect counts + work lists) to compute and indirect dispatch reads.
    pub(crate) fn compute_indirect_barrier(&mut self) {
        self.memory_barrier(
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::DRAW_INDIRECT,
            vk::AccessFlags::SHADER_WRITE,
            vk::AccessFlags::SHADER_READ
                | vk::AccessFlags::SHADER_WRITE
                | vk::AccessFlags::INDIRECT_COMMAND_READ,
        );
    }

    /// Barrier after indirect compute dispatches before subsequent compute passes (including clearing indirect counts).
    pub(crate) fn compute_after_indirect_barrier(&mut self) {
        self.memory_barrier(
            vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::DRAW_INDIRECT,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::SHADER_WRITE,
            vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
        );
    }

    /// Copies a tightly packed picture for the system to show. The submission waits for the last use of its place, and signals that it is done.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub(crate) fn copy_to_picture(
        &mut self,
        buffer: &Arc<Buffer>,
        ring: &forge_gpu_picture::Ring,
        target: &forge_gpu_picture::Target,
    ) -> Result<(), Error> {
        self.keep(buffer)?;
        self.compute_to_transfer_barrier();
        // SAFETY: the commands are being recorded, the ring is this device's, and the buffer is kept and has the whole picture.
        unsafe { ring.copy_buffer(self.commands, target, buffer.buffer, 0, target.size.0) };
        self.outside = [target.wait, target.signal];
        Ok(())
    }

    /// Synchronizes prior compute passes with upcoming buffer copies, if any compute ran since the last transfer barrier.
    pub(crate) fn compute_to_transfer_barrier(&mut self) {
        if !self.has_compute {
            return;
        }
        self.has_compute = false;
        self.memory_barrier(
            vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::TRANSFER_READ | vk::AccessFlags::TRANSFER_WRITE,
        );
    }

    /// Makes buffer copies visible to subsequent compute shaders and transfers.
    pub(crate) fn transfer_to_compute_barrier(&mut self) {
        self.memory_barrier(
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::SHADER_READ
                | vk::AccessFlags::SHADER_WRITE
                | vk::AccessFlags::TRANSFER_READ
                | vk::AccessFlags::TRANSFER_WRITE,
        );
    }

    fn memory_barrier(
        &mut self,
        src_stage: vk::PipelineStageFlags,
        dst_stage: vk::PipelineStageFlags,
        src_access: vk::AccessFlags,
        dst_access: vk::AccessFlags,
    ) {
        let barrier =
            [vk::MemoryBarrier::default().src_access_mask(src_access).dst_access_mask(dst_access)];
        // SAFETY: the command buffer is being recorded, outside of a render pass, and the masks are allowed for these stages.
        unsafe {
            self.used.gpu.0.device.cmd_pipeline_barrier(
                self.commands,
                src_stage,
                dst_stage,
                vk::DependencyFlags::empty(),
                &barrier,
                &[],
                &[],
            );
        }
    }

    /// Takes a buffer back from whoever outside of this Vulkan device used it last (`VK_QUEUE_FAMILY_EXTERNAL`), after `released`, which they
    /// signal: the whole submission waits for that. Without `released` it is the buffer's first use, which needs neither.
    pub(crate) fn acquire(
        &mut self,
        buffer: &Arc<Buffer>,
        released: Option<&Arc<Semaphore>>,
    ) -> Result<(), Error> {
        let Some(released) = released else { return Ok(()) };
        self.keep(buffer)?;
        if !Arc::ptr_eq(&released.gpu.0, &self.used.gpu.0) {
            return Err(misuse("a semaphore is another device's"));
        }
        self.used.waits.push(released.clone());
        let ours = self.used.gpu.0.parts.family;
        self.ownership(buffer, vk::QUEUE_FAMILY_EXTERNAL, ours);
        Ok(())
    }

    /// Gives a buffer to whoever outside of this Vulkan device uses it next (`VK_QUEUE_FAMILY_EXTERNAL`), and signals `ready` when the submission is
    /// done. **Nothing after this in the same submission may use the buffer.**
    pub(crate) fn release(
        &mut self,
        buffer: &Arc<Buffer>,
        ready: &Arc<Semaphore>,
    ) -> Result<(), Error> {
        self.keep(buffer)?;
        if !Arc::ptr_eq(&ready.gpu.0, &self.used.gpu.0) {
            return Err(misuse("a semaphore is another device's"));
        }
        self.used.signals.push(ready.clone());
        let ours = self.used.gpu.0.parts.family;
        self.ownership(buffer, ours, vk::QUEUE_FAMILY_EXTERNAL);
        Ok(())
    }

    /// A transfer of a whole buffer between two queue families, for shaders and copies.
    fn ownership(&mut self, buffer: &Arc<Buffer>, from: u32, to: u32) {
        let work = vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER;
        let access = vk::AccessFlags::SHADER_READ
            | vk::AccessFlags::SHADER_WRITE
            | vk::AccessFlags::TRANSFER_READ
            | vk::AccessFlags::TRANSFER_WRITE;
        let acquire = to != vk::QUEUE_FAMILY_EXTERNAL;
        let barrier = [vk::BufferMemoryBarrier::default()
            .src_access_mask(if acquire { vk::AccessFlags::empty() } else { access })
            .dst_access_mask(if acquire { access } else { vk::AccessFlags::empty() })
            .src_queue_family_index(from)
            .dst_queue_family_index(to)
            .buffer(buffer.buffer)
            .offset(0)
            .size(vk::WHOLE_SIZE)];
        // The acquire comes after the semaphore's wait, which is for these stages too; the release's second stages are not used.
        let (first, second) =
            if acquire { (work, work) } else { (work, vk::PipelineStageFlags::BOTTOM_OF_PIPE) };
        // SAFETY: the command buffer is being recorded, outside of a render pass, the buffer is this device's and is kept, and one of the
        // families is the queue's and the other the external one, as a transfer of ownership needs.
        unsafe {
            self.used.gpu.0.device.cmd_pipeline_barrier(
                self.commands,
                first,
                second,
                vk::DependencyFlags::empty(),
                &[],
                &barrier,
                &[],
            );
        }
    }

    /// Gives a set for each of `layouts` that nothing uses: it is new, or a finished submission had it. It has to be written before it is bound.
    fn alloc_sets(
        &mut self,
        layouts: &[vk::DescriptorSetLayout],
        out: &mut [vk::DescriptorSet],
    ) -> Result<(), Error> {
        debug_assert_eq!(layouts.len(), out.len());
        for (layout, out) in layouts.iter().zip(out) {
            let sets = &mut self.used.sets;
            let at = sets.iter().position(|(of, ..)| of == layout).unwrap_or_else(|| {
                sets.push((*layout, Vec::new(), 0));
                sets.len() - 1
            });
            let (_, made, taken) = &sets[at];
            *out = match made.get(*taken) {
                Some(set) => *set,
                None => {
                    let set = self.make_set(*layout)?;
                    self.used.sets[at].1.push(set);
                    set
                }
            };
            self.used.sets[at].2 += 1;
        }
        Ok(())
    }

    fn make_set(&mut self, layout: vk::DescriptorSetLayout) -> Result<vk::DescriptorSet, Error> {
        let used = &mut self.used;
        let d = &used.gpu.0.device;
        let pool = match used.descriptors.last() {
            Some(pool) if used.sets_left > 0 => *pool,
            _ => {
                let sizes = [vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(SETS * 16)];
                let info =
                    vk::DescriptorPoolCreateInfo::default().max_sets(SETS).pool_sizes(&sizes);
                // SAFETY: `info` lives until the call is over. `used` destroys the pool.
                let pool = unsafe { d.create_descriptor_pool(&info, None) }
                    .map_err(|e| error("making a descriptor pool", e))?;
                used.descriptors.push(pool);
                used.sets_left = SETS;
                pool
            }
        };
        used.sets_left -= 1;
        let (layouts, mut set) = ([layout], [vk::DescriptorSet::null()]);
        let info =
            vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts);
        // SAFETY: the layout stays alive in `Inner::shaders`, `set` has room for the one set, and only this recorder uses the pool, which has
        // room for `SETS` sets of up to 16 storage buffers each.
        let result =
            unsafe { (d.fp_v1_0().allocate_descriptor_sets)(d.handle(), &info, set.as_mut_ptr()) };
        result.result().map_err(|e| error("making descriptor sets", e))?;
        Ok(set[0])
    }

    /// Validates a buffer binding range and retains the buffer for this submission.
    fn check_and_keep(&mut self, Part(buffer, range): &Part<'_>) -> Result<(), Error> {
        if range.start >= range.end
            || range.end > buffer.size
            || range.start % self.used.gpu.alignment() != 0
        {
            return Err(misuse(
                "a shader was given a range that is outside of its buffer, or that starts at the wrong place",
            ));
        }
        self.keep(buffer)
    }

    /// Runs a shader. `sets` are its buffers, set by set and from binding 0 on.
    pub(crate) fn run(
        &mut self,
        pipeline: &Arc<Pipeline>,
        sets: &[&[Part<'_>]],
        push: &[u8],
        groups: Groups<'_>,
    ) -> Result<(), Error> {
        let same = sets.len() <= MAX_SETS
            && pipeline.bindings.len() == sets.len()
            && pipeline.bindings.iter().zip(sets).all(|(count, set)| *count as usize == set.len());
        if !same || push.len() != pipeline.push || !Arc::ptr_eq(&pipeline.gpu.0, &self.used.gpu.0) {
            return Err(misuse("a shader was given what it does not take"));
        }
        let mut total_bindings = 0usize;
        for part in sets.iter().copied().flatten() {
            self.check_and_keep(part)?;
            total_bindings += 1;
        }
        if total_bindings > BUFFERS as usize {
            return Err(misuse("a shader was given more storage buffers than supported"));
        }
        if let Groups::Indirect(buffer, start) = &groups {
            if start % 4 != 0 || start.checked_add(12).is_none_or(|end| end > buffer.size) {
                return Err(misuse("the size of a dispatch is outside of its buffer"));
            }
            self.keep(buffer)?;
        }
        self.keep_pipeline(pipeline);

        let mut made = [vk::DescriptorSet::null(); MAX_SETS];
        self.alloc_sets(&pipeline.sets, &mut made[..sets.len()])?;

        let mut infos = [vk::DescriptorBufferInfo::default(); BUFFERS as usize];
        let mut idx = 0usize;
        for set in sets {
            for Part(buffer, range) in *set {
                infos[idx] = vk::DescriptorBufferInfo::default()
                    .buffer(buffer.buffer)
                    .offset(range.start as u64)
                    .range(range.len() as u64);
                idx += 1;
            }
        }
        let mut writes = [vk::WriteDescriptorSet::default(); BUFFERS as usize];
        let mut idx = 0usize;
        for (set, &handle) in sets.iter().zip(&made[..sets.len()]) {
            for binding in 0..set.len() {
                writes[idx] = vk::WriteDescriptorSet::default()
                    .dst_set(handle)
                    .dst_binding(binding as u32)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&infos[idx]));
                idx += 1;
            }
        }
        let d = &self.used.gpu.0.device;
        // SAFETY: nothing uses the sets, as `alloc_sets` says. `infos` outlives `update_descriptor_sets`. All buffers and the pipeline are this
        // device's and are kept. Their ranges were checked, and each binding is in its layout. Indirect counts come from this crate's shaders.
        unsafe {
            let compute = vk::PipelineBindPoint::COMPUTE;
            d.update_descriptor_sets(&writes[..idx], &[]);
            d.cmd_bind_pipeline(self.commands, compute, pipeline.pipeline);
            d.cmd_bind_descriptor_sets(
                self.commands,
                compute,
                pipeline.layout,
                0,
                &made[..sets.len()],
                &[],
            );
            if !push.is_empty() {
                d.cmd_push_constants(
                    self.commands,
                    pipeline.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    push,
                );
            }
            self.used.dispatches += 1;
            self.has_compute = true;
            match groups {
                Groups::Direct([x, y, z]) => d.cmd_dispatch(self.commands, x, y, z),
                Groups::Indirect(buffer, start) => {
                    d.cmd_dispatch_indirect(self.commands, buffer.buffer, start as u64)
                }
            }
        }
        Ok(())
    }

    /// Runs multiple compute dispatches sharing the same pipeline layout and descriptor sets 0 and 2,
    /// varying only the pipeline, set 1 (one storage buffer), and dispatch groups. Allocates and binds
    /// sets 0 and 2 once across the whole loop.
    pub(crate) fn run_shared_sets_0_2(
        &mut self,
        set0: &[Part<'_>],
        set2: &[Part<'_>],
        dispatches: &[(&Arc<Pipeline>, Part<'_>, Groups<'_>)],
    ) -> Result<(), Error> {
        let Some((first_pipeline, _, _)) = dispatches.first() else {
            return Ok(());
        };
        let shared_layout = first_pipeline.layout;
        let expected_bindings = [set0.len() as u32, 1, set2.len() as u32];
        if set0.len() + set2.len() > BUFFERS as usize {
            return Err(misuse("a shader was given more storage buffers than supported"));
        }
        for part in set0.iter().chain(set2.iter()) {
            self.check_and_keep(part)?;
        }
        for (pipeline, set1, groups) in dispatches {
            if pipeline.bindings != expected_bindings
                || pipeline.push != 0
                || pipeline.layout != shared_layout
                || !Arc::ptr_eq(&pipeline.gpu.0, &self.used.gpu.0)
            {
                return Err(misuse("a shader was given what it does not take"));
            }
            self.check_and_keep(set1)?;
            if let Groups::Indirect(buffer, start) = groups {
                if start % 4 != 0 || start.checked_add(12).is_none_or(|end| end > buffer.size) {
                    return Err(misuse("the size of a dispatch is outside of its buffer"));
                }
                self.keep(buffer)?;
            }
            self.keep_pipeline(pipeline);
        }

        // Allocate, populate, and bind sets 0 and 2 once for all dispatches in this loop.
        let mut shared_sets = [vk::DescriptorSet::null(); 2];
        self.alloc_sets(&[first_pipeline.sets[0], first_pipeline.sets[2]], &mut shared_sets)?;
        let mut infos = [vk::DescriptorBufferInfo::default(); BUFFERS as usize];
        for (idx, Part(buffer, range)) in set0.iter().chain(set2.iter()).enumerate() {
            infos[idx] = vk::DescriptorBufferInfo::default()
                .buffer(buffer.buffer)
                .offset(range.start as u64)
                .range(range.len() as u64);
        }
        let mut writes = [vk::WriteDescriptorSet::default(); BUFFERS as usize];
        let mut w = 0usize;
        for binding in 0..set0.len() {
            writes[w] = vk::WriteDescriptorSet::default()
                .dst_set(shared_sets[0])
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(&infos[w]));
            w += 1;
        }
        for binding in 0..set2.len() {
            writes[w] = vk::WriteDescriptorSet::default()
                .dst_set(shared_sets[1])
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(&infos[w]));
            w += 1;
        }
        let compute = vk::PipelineBindPoint::COMPUTE;
        // SAFETY: nothing uses `shared_sets`, as `alloc_sets` says, `infos` outlives `update_descriptor_sets`, all buffers
        // are kept, and every pipeline in `dispatches` shares `shared_layout` so sets 0 and 2 remain bound.
        unsafe {
            let d = &self.used.gpu.0.device;
            d.update_descriptor_sets(&writes[..w], &[]);
            d.cmd_bind_descriptor_sets(
                self.commands,
                compute,
                shared_layout,
                0,
                &shared_sets[0..1],
                &[],
            );
            d.cmd_bind_descriptor_sets(
                self.commands,
                compute,
                shared_layout,
                2,
                &shared_sets[1..2],
                &[],
            );
        }

        let set1_layout = [first_pipeline.sets[1]];
        let mut bound_pipeline = vk::Pipeline::null();
        for (pipeline, Part(buf1, range1), groups) in dispatches {
            let mut set1_ds = [vk::DescriptorSet::null(); 1];
            self.alloc_sets(&set1_layout, &mut set1_ds)?;
            let info1 = [vk::DescriptorBufferInfo::default()
                .buffer(buf1.buffer)
                .offset(range1.start as u64)
                .range(range1.len() as u64)];
            let write1 = [vk::WriteDescriptorSet::default()
                .dst_set(set1_ds[0])
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&info1)];
            let d = &self.used.gpu.0.device;
            // SAFETY: nothing uses `set1_ds`, as `alloc_sets` says, all buffers and `pipeline` are kept for this submission,
            // `shared_layout` matches `pipeline.layout`, and sets 0 and 2 were already bound above.
            unsafe {
                d.update_descriptor_sets(&write1, &[]);
                if pipeline.pipeline != bound_pipeline {
                    d.cmd_bind_pipeline(self.commands, compute, pipeline.pipeline);
                    bound_pipeline = pipeline.pipeline;
                }
                d.cmd_bind_descriptor_sets(self.commands, compute, shared_layout, 1, &set1_ds, &[]);
                self.used.dispatches += 1;
                self.has_compute = true;
                match groups {
                    Groups::Direct([x, y, z]) => d.cmd_dispatch(self.commands, *x, *y, *z),
                    Groups::Indirect(buffer, start) => {
                        d.cmd_dispatch_indirect(self.commands, buffer.buffer, *start as u64)
                    }
                }
            }
        }
        Ok(())
    }

    /// Gives the work to the GPU.
    pub(crate) fn submit(mut self) -> Result<Submitted, Error> {
        self.has_compute = false;
        self.memory_barrier(
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::ALL_COMMANDS | vk::PipelineStageFlags::HOST,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::MEMORY_READ
                | vk::AccessFlags::MEMORY_WRITE
                | vk::AccessFlags::HOST_READ,
        );
        self.mark("rest");
        let gpu = self.used.gpu.clone();
        let commands = [self.commands];
        let [wait, signal] = self.outside;
        let waits: Vec<_> = self.used.waits.iter().map(|s| s.semaphore).chain(wait).collect();
        let stages = vec![
            vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER;
            waits.len()
        ];
        let signals: Vec<_> = self.used.signals.iter().map(|s| s.semaphore).chain(signal).collect();
        let info = [vk::SubmitInfo::default()
            .command_buffers(&commands)
            .wait_semaphores(&waits)
            .wait_dst_stage_mask(&stages)
            .signal_semaphores(&signals)];
        let locked = gpu.lock_queue();
        // SAFETY: the command buffer is complete, and all that it names is kept in `used`, the semaphores too. The fence is new. Everybody who uses
        // the queue holds its lock. Each semaphore that is waited for was signaled by whoever it was shared with, as the protocol of `Rdp::share`
        // asks before the buffer is used again, and each one that is signaled was waited for since its last signal.
        let result = unsafe {
            gpu.0
                .device
                .end_command_buffer(self.commands)
                .and_then(|()| gpu.0.device.queue_submit(gpu.0.parts.queue, &info, self.used.fence))
        };
        drop(locked);
        // After any error here the work is not running: Vulkan says that such a submission had no effect, or the device is lost.
        result.map_err(|e| error("submitting", e))?;
        self.used.running = true;
        Ok(Submitted(self.used, self.commands))
    }
}

/// Work that the GPU has. Dropping it waits for it.
pub(crate) struct Submitted(Used, vk::CommandBuffer);

impl Submitted {
    /// Whether the GPU is done with it, without waiting.
    pub(crate) fn is_done(&self) -> Result<bool, Error> {
        // SAFETY: the fence was submitted with this work, and nobody else changes it.
        unsafe { self.0.gpu.0.device.get_fence_status(self.0.fence) }
            .map_err(|e| error("asking the GPU", e))
    }

    /// Waits until it is done, if [`Submitted::is_done`] did not say that it is (`done`). After that, this process can use its buffers again. Gives its objects, emptied, for another
    /// [`Recorder`], or nothing when they could not be emptied (then they are destroyed).
    pub(crate) fn wait(self, done: bool) -> Result<Option<Spare>, Error> {
        if !done {
            // SAFETY: the fence was submitted with this work, and nobody else changes it.
            unsafe { self.0.gpu.0.device.wait_for_fences(&[self.0.fence], true, u64::MAX) }
                .map_err(|e| error("waiting for the GPU", e))?;
        }
        let Submitted(mut used, commands) = self;
        let gpu = used.gpu.clone();
        let d = &gpu.0.device;
        used.running = false;
        used.add_times();
        for buffer in std::mem::take(&mut used.buffers) {
            buffer.lock().users -= 1;
        }
        used.pipelines.clear();
        used.waits.clear();
        used.signals.clear();
        used.labels.clear();
        (used.dispatches, used.copies) = (0, 0);
        for (.., taken) in &mut used.sets {
            *taken = 0;
        }
        // SAFETY: the GPU is done with all that was recorded (the fence was waited for), so the pools, the fence and the query pool can be
        // reset or destroyed. Only this process has them.
        let reset = unsafe {
            d.destroy_query_pool(used.queries, None);
            used.queries = vk::QueryPool::null();
            d.reset_fences(&[used.fence])
                .and(d.reset_command_pool(used.pool, vk::CommandPoolResetFlags::empty()))
        };
        Ok(reset.ok().map(|()| Spare { used, commands }))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use std::path::{Path, PathBuf};

    use super::vulkan_libraries_for;

    #[test]
    fn macos_prefers_bundled_moltenvk_before_system_and_homebrew_loaders() {
        let exe = Path::new("/Applications/n64emu.app/Contents/MacOS/n64emu");
        let paths = vulkan_libraries_for(Some(exe));
        assert_eq!(
            paths[0],
            PathBuf::from("/Applications/n64emu.app/Contents/Frameworks/libMoltenVK.dylib")
        );
        assert!(paths.contains(&PathBuf::from("libvulkan.1.dylib")));
        assert!(
            paths.contains(&PathBuf::from("/opt/homebrew/opt/molten-vk/lib/libMoltenVK.dylib"))
        );
    }
}
