//! RDRAM, with what is known of who wrote where.

use crate::rect::Ranges;
use crate::{Error, Source};

/// Where commands drew, so that [`Source::now`] may have old bytes there.
#[derive(Debug, Default)]
pub(crate) struct Drawn {
    /// By calls before this one: [`Source::exact`] has these bytes.
    before: Ranges,
    /// By this call.
    now: Ranges,
}

impl Drawn {
    /// Another call starts.
    pub fn next_call(&mut self) {
        self.before.append(&mut self.now);
    }

    pub fn clear(&mut self) {
        self.before.clear();
        self.now.clear();
    }

    pub fn add(&mut self, start: u32, end: u32) {
        self.now.add(start, end);
    }

    /// Something else wrote here, and waited for the RDP before it did.
    pub fn written(&mut self, start: u32, end: u32) {
        self.before.remove(start, end);
        self.now.remove(start, end);
    }
}

/// RDRAM during one call.
pub(crate) struct Memory<'a> {
    pub source: &'a mut dyn Source,
    pub drawn: &'a mut Drawn,
    pub size: u32,
}

impl Memory<'_> {
    /// The part of a range that exists.
    fn clamped(&self, start: u32, end: u32) -> std::ops::Range<u32> {
        start.min(self.size)..end.min(self.size).max(start.min(self.size))
    }

    /// Commands of an earlier call drew here, and it is not known that the exact RDP did it since.
    pub fn is_stale(&self, start: u32, end: u32) -> bool {
        self.drawn.before.overlaps(start, end)
    }

    /// The bytes without waiting, cut off at the end of RDRAM.
    pub fn now(&mut self, start: u32, end: u32) -> &[u8] {
        let range = self.clamped(start, end);
        self.source.now(range)
    }

    /// The bytes, with all that earlier calls drew, cut off at the end of RDRAM. It waits only if they drew here.
    pub fn read(&mut self, start: u32, end: u32) -> Result<&[u8], Error> {
        let range = self.clamped(start, end);
        if self.drawn.before.overlaps(start, end) {
            // It waits for all of them, so none of their bytes are old after it.
            self.drawn.before.clear();
            self.source.exact(range)
        } else {
            Ok(self.source.now(range))
        }
    }
}
