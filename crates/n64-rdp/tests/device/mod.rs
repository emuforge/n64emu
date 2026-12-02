//! Which Vulkan device a test may use.
//!
//! **A test never takes the first GPU that it finds.** A GPU can drive the displays of whoever runs the tests, and a fault in a test, in the
//! crate or in a driver can disturb them. So:
//! - A device is used only when its type is `VK_PHYSICAL_DEVICE_TYPE_CPU`, such as llvmpipe.
//! - Any other device needs an explicit choice for that one run: its exact name in [`CHOICE`]. Part of a name, another case, an index
//!   or a word such as "any" chooses nothing. Set it only when whoever uses the machine agreed to that run. Nothing sets it in a script,
//!   a profile or CI.
//! - [`allowed`] is asked **before a logical device is made**. A device that it refuses is never opened.
//! - A device that is refused is printed with the reason, and a test without a device passes with a printed note.
//! - Only tests read [`CHOICE`]. The crate reads no environment, and opens only the device that it is given.
//!
//! **Random and deliberately broken commands run on a CPU device only** ([`random_allowed`]), also when a real GPU was chosen. A fault
//! in how they are kept inside of buffers can hang a GPU. A real GPU takes them only when its exact name is in [`RANDOM`] too, for that run,
//! after the same commands have passed on a CPU device.
//!
//! **Each run has a folder of its own for compiled shaders,** so that the person's is neither read nor filled: [`own_shader_cache`]. Mesa
//! reads `MESA_SHADER_CACHE_DIR` when a driver starts, so it has to be set before the test program does. A run that uses a device stops
//! when it is not set. For example: `MESA_SHADER_CACHE_DIR=target/shader-cache cargo test -p n64-rdp`.
//!
//! **A Vulkan error is a failed test and gives no result.** It is not tried again, and nothing that was read back after it is compared.
// Each test program uses only a part of this module.
#![allow(dead_code)]

/// The environment variable with the exact name of a device that is not of the CPU type.
pub const CHOICE: &str = "N64_RDP_TEST_DEVICE";

/// `VkPhysicalDeviceType`, with Vulkan's numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Other,
    Integrated,
    Discrete,
    Virtual,
    Cpu,
    /// A number that this list does not have.
    Unknown(i32),
}

impl Kind {
    pub fn from_vulkan(number: i32) -> Kind {
        match number {
            0 => Kind::Other,
            1 => Kind::Integrated,
            2 => Kind::Discrete,
            3 => Kind::Virtual,
            4 => Kind::Cpu,
            other => Kind::Unknown(other),
        }
    }
}

/// If a test may open this device, or the reason why not. `choice` is the value of [`CHOICE`].
/// With a choice, only the device of that name is used, so that nobody takes a result for another device's.
pub fn allowed(kind: Kind, name: &str, choice: Option<&str>) -> Result<(), String> {
    match choice {
        Some(chosen) if chosen == name && !name.is_empty() => Ok(()),
        Some(chosen) => Err(format!("skipped {name:?} ({kind:?}): {CHOICE} chooses {chosen:?}")),
        None if kind == Kind::Cpu => Ok(()),
        None => Err(format!(
            "skipped {name:?} ({kind:?}): it is not of the CPU type, and {CHOICE} does not name it"
        )),
    }
}

/// The environment variable with the exact name of a device that is not of the CPU type, on which random and broken commands may run too.
pub const RANDOM: &str = "N64_RDP_RANDOM_DEVICE";

/// Whether random or deliberately broken commands may run on this device: one of the CPU type, or the one that [`RANDOM`] names exactly.
pub fn random_allowed(kind: Kind, name: &str) -> bool {
    random_allowed_with(kind, name, std::env::var(RANDOM).ok().as_deref())
}

/// The same, with the value of [`RANDOM`].
pub fn random_allowed_with(kind: Kind, name: &str, chosen: Option<&str>) -> bool {
    kind == Kind::Cpu || !name.is_empty() && chosen == Some(name)
}

/// Whether compiled shaders go into a folder that was chosen for this run. `folder` is the value of `MESA_SHADER_CACHE_DIR`.
pub fn own_shader_cache(folder: Option<&str>) -> Result<(), String> {
    match folder {
        Some(folder) if !folder.trim().is_empty() => Ok(()),
        _ => Err("nothing was tested: MESA_SHADER_CACHE_DIR has to be a folder for this run, so that the person's shader cache is left alone".into()),
    }
}
