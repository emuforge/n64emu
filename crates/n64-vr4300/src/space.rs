//! The address spaces: what each address is for in each mode, before the TLB (5.2).

/// The processor's mode (5.2.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Everything is allowed.
    #[default]
    Kernel,
    /// Between the two others.
    Supervisor,
    /// The least is allowed.
    User,
}

/// What an address is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Segment {
    /// The TLB translates it.
    Mapped,
    /// It is always this physical address, and whether it is cached.
    Direct(u32, bool),
    /// It is not allowed: an address error.
    Error,
}

/// Where kseg0 starts, and ckseg0, which is the same addresses (figure 5-6).
pub const KSEG0: u64 = 0xFFFF_FFFF_8000_0000;
/// How large kseg0 is, and each of the segments after it.
pub const SEGMENT: u64 = 0x2000_0000;

/// What the state of the processor says about addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    /// The mode.
    pub mode: Mode,
    /// Whether addresses have 64 bits.
    pub wide: bool,
    /// ERL in Status.
    pub error_level: bool,
    /// Whether kseg0 is cached.
    pub kseg0_cached: bool,
}

impl Space {
    /// What an address is for. With 32-bit addresses, it has the sign of its low 32 bits in the others.
    #[must_use]
    pub const fn segment(self, address: u64) -> Segment {
        let user = if self.wide { address >> 40 == 0 } else { address >> 31 == 0 };
        // The part of the space that both sizes of addresses have: the last 2 GB, 512 MB at a time.
        let compatible = address.wrapping_sub(KSEG0);
        let part = if compatible < 4 * SEGMENT { compatible / SEGMENT } else { 4 };
        if user {
            // With ERL, the first 2 GB go around the TLB and the caches in Kernel mode (5.2.4).
            if self.error_level && address >> 31 == 0 {
                return Segment::Direct(address as u32, false);
            }
            return Segment::Mapped;
        }
        let supervisor = self.wide && address >> 40 == 0x40_0000;
        match self.mode {
            Mode::User => Segment::Error,
            Mode::Supervisor if supervisor || part == 2 => Segment::Mapped,
            Mode::Supervisor => Segment::Error,
            Mode::Kernel => match part {
                0 => Segment::Direct((address - KSEG0) as u32, self.kseg0_cached),
                1 => Segment::Direct((address - KSEG0 - SEGMENT) as u32, false),
                2 | 3 => Segment::Mapped,
                _ if supervisor => Segment::Mapped,
                _ if self.wide => Self::wide_kernel(address),
                _ => Segment::Error,
            },
        }
    }

    /// xkphys and xkseg (figures 5-6 and 5-7).
    const fn wide_kernel(address: u64) -> Segment {
        match address >> 62 {
            2 if address >> 32 & 0x7FF_FFFF == 0 => {
                Segment::Direct(address as u32, address >> 59 & 7 != 2)
            }
            3 if address < 0xC000_00FF_8000_0000 => Segment::Mapped,
            _ => Segment::Error,
        }
    }

    /// Whether a TLB miss at this address goes to the vector for 64-bit addresses. KX, SX and UX say whether the kernel's, the supervisor's
    /// or the user's **space that the address is in** has them (6.4.8), and not the mode that the processor is in, as 5.2.2 to 5.2.4 could
    /// be read. ksseg and csseg are the supervisor's space here (5.2.4).
    #[must_use]
    pub const fn owner(address: u64) -> Mode {
        match address >> 62 {
            0 => Mode::User,
            1 => Mode::Supervisor,
            _ if address.wrapping_sub(KSEG0 + 2 * SEGMENT) < SEGMENT => Mode::Supervisor,
            _ => Mode::Kernel,
        }
    }
}
