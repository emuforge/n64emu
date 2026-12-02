//! Pictures that a front end reads straight from the GPU's memory, without a copy through the host's. This is n64emu's own code, and is not ported.
//!
//! The RDP writes each picture into one of a few buffers whose memory it exports as file descriptors, and a front end imports them once (in
//! OpenGL with `GL_EXT_memory_object_fd`, or in another Vulkan device). Two semaphores of each buffer, exported the same way, say when a picture
//! in it is done and when the front end no longer reads it. **What the front end has to do is in [`Shared`].**

use std::os::fd::OwnedFd;

use crate::Picture;

/// One buffer that the front end imports once: dedicated memory, exported as an opaque file descriptor (`VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT`,
/// `GL_HANDLE_TYPE_OPAQUE_FD_EXT`), and two binary semaphores, exported as opaque file descriptors too. Whoever imports a descriptor owns it then.
#[derive(Debug)]
pub struct SharedBuffer {
    /// Its number, which [`SharedPicture::id`] names. Numbers are not used twice by one [`crate::Rdp`].
    pub id: u32,
    /// The memory.
    pub memory: OwnedFd,
    /// The allocation's size in bytes, which `glImportMemoryFdEXT` is told.
    pub allocation: u64,
    /// The buffer's own size in bytes, from offset 0 of the memory (`glBufferStorageMemEXT`).
    pub size: u64,
    /// Whether it is a dedicated allocation (`GL_DEDICATED_MEMORY_OBJECT_EXT` before the import).
    pub dedicated: bool,
    /// Signaled by the RDP when a picture in it is done.
    pub ready: OwnedFd,
    /// Signaled by the front end when it no longer reads the buffer.
    pub released: OwnedFd,
}

/// A picture in a shared buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedPicture {
    /// The buffer's [`SharedBuffer::id`].
    pub id: u32,
    /// As [`crate::Rdp::picture`] gives it, but **woven**: interlaced, `height` has the rows of both fields, and `field` says which one is new.
    pub picture: Picture,
    /// Bytes from one row to the next, a multiple of 4. Each dot has 4 bytes, red first, and rows go from the top down.
    pub stride: u32,
    /// Where the first row starts, a multiple of 256.
    pub offset: u64,
}

/// What [`crate::Rdp::shared_picture`] gives.
#[derive(Debug, Default)]
pub struct Shared {
    /// When this is not empty, the front end drops every buffer that it had, without signaling them, after a `glFinish`, and imports these
    /// before it uses `picture`.
    pub buffers: Vec<SharedBuffer>,
    /// The picture that the call before started, or `None` when it started none or the VI showed nothing.
    pub picture: Option<SharedPicture>,
}
