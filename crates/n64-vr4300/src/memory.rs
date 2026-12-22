//! Loads, stores, CACHE and instruction fetches: translation, the caches, and the processor's side of the bus.
//!
//! **An access that needs the bus first waits for its turn** ([`Vr4300::turn`]). If that is at or after the stop, it
//! is paused: nothing has changed but the time, and [`Pipe::since`](crate::processor::Pipe::since) has when it began.
//! Its instruction starts again in the next run, and all times come from that beginning, so they are the same as without the pause.

use crate::alu::{self, Part};
use crate::buffer::{Kind, Write};
use crate::cache::{self, DataCache, InstructionCache};
use crate::cop0::status;
use crate::instruction::Instruction;
use crate::processor::{Cause, Exception, Fault, Halt, Outcome, Remembered, Stage, Vr4300};
use crate::space::{KSEG0, Segment};
use crate::tlb::{Found, Page};
use crate::{BEHIND, Bus, NO_ANSWER, Size, timing};

impl Size {
    /// How many bytes it has.
    const fn bytes(self) -> u64 {
        match self {
            Self::Byte => 1,
            Self::Half => 2,
            Self::Word => 4,
            Self::Double => 8,
        }
    }

    /// Base-2 logarithm of [`Size::bytes`].
    const fn shift(self) -> u32 {
        match self {
            Self::Byte => 0,
            Self::Half => 1,
            Self::Word => 2,
            Self::Double => 3,
        }
    }

    /// Its bits in a register.
    const fn mask(self) -> u64 {
        u64::MAX >> (64 - 8 * self.bytes())
    }

    /// What changes in the address when the order of bytes is reversed (ReverseEndian in 16.6).
    const fn reversed(self) -> u64 {
        8 - self.bytes()
    }
}

impl From<Size> for Kind {
    fn from(size: Size) -> Self {
        match size {
            Size::Byte => Self::Byte,
            Size::Half => Self::Half,
            Size::Word => Self::Word,
            Size::Double => Self::Double,
        }
    }
}

/// How a load uses its address.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// It is the address of what is loaded.
    Whole,
    /// It is any byte of what is loaded, as for LWL.
    Part,
}

impl Vr4300 {
    /// The address that a base and an offset give. With 32-bit addresses, only the low 32 bits count, and their
    /// sign is extended (5.2.4, and "Remark" at LD in 16.6, **which is for Kernel mode. That it is so in other modes is a guess**).
    #[inline(always)]
    pub(crate) const fn address(&self, base: u64, offset: u64) -> u64 {
        let address = base.wrapping_add(offset);
        if self.scratch.space.wide { address } else { alu::word(address) }
    }

    /// Where the bytes of a part of a word or doubleword are, when the order of bytes is reversed (16.6, LWL).
    pub(crate) const fn turned(&self, address: u64) -> u64 {
        if self.scratch.reversed { address ^ 7 } else { address }
    }

    /// An exception about an address.
    const fn refuse<T>(&mut self, address: u64, exception: Exception) -> Outcome<T> {
        self.scratch.bad_address = address;
        Err(Halt::Raised(exception))
    }

    /// Looks for a page in the TLB. If more than one entry matches, the TLB shuts down, and nothing is found any more until a
    /// reset (5.1, 6.3.5). **The manual only says that it "cannot be used" then, so this is a guess.**
    fn find_page(&mut self, address: u64) -> Option<Page> {
        match self.tlb.find(address, self.cop0.asid(), self.scratch.space.wide) {
            _ if self.cop0.status & status::TS != 0 => None,
            Found::Nothing => None,
            Found::One(number) => Some(self.tlb.page(number, address)),
            Found::Several => {
                self.cop0.status |= status::TS;
                self.tlb.forget();
                self.forget_pages();
                self.scratch.fetch_line = u64::MAX;
                self.scratch.fetch_user_page = [u64::MAX; 2];
                None
            }
        }
    }

    /// The same for an instruction fetch, which can use what loads and stores remember: a page that the TLB had, and that is valid.
    fn find_fetched_page(&mut self, address: u64) -> Option<Page> {
        let key = address >> 12;
        let epoch = self.scratch.pages_epoch;
        let known = *self.remembered(address);
        if known.epoch == epoch && known.page == key {
            return Some(Page {
                physical: known.physical() | address as u32 & 0xFFF,
                cached: known.cached(),
                valid: true,
                dirty: known.dirty(),
            });
        }
        let page = self.find_page(address)?;
        if page.valid && !self.scratch.careful {
            let epoch = self.scratch.pages_epoch;
            *self.remembered(address) =
                Remembered::new(key, epoch, page.physical, page.cached, page.dirty);
        }
        Some(page)
    }

    /// Translates an address of a load, a store or CACHE (figure 5-19): the physical one, and whether it is cached.
    pub(crate) fn translate(&mut self, address: u64, cause: Cause) -> Outcome<(u32, bool)> {
        match self.scratch.space.segment(address) {
            Segment::Direct(physical, cached) => return Ok((physical, cached)),
            Segment::Error => return self.refuse(address, Exception::Address(cause)),
            Segment::Mapped => {}
        }
        let key = address >> 12;
        let epoch = self.scratch.pages_epoch;
        let known = *self.remembered(address);
        if known.epoch == epoch && known.page == key && (known.dirty() || cause == Cause::Load) {
            return Ok((known.physical() | address as u32 & 0xFFF, known.cached()));
        }
        let Some(page) = self.find_page(address) else {
            return self.refuse(address, Exception::Miss(cause));
        };
        if !page.valid {
            return self.refuse(address, Exception::Invalid(cause));
        }
        if !page.dirty && cause == Cause::Store {
            return self.refuse(address, Exception::Modified);
        }
        if !self.scratch.careful {
            let epoch = self.scratch.pages_epoch;
            *self.remembered(address) =
                Remembered::new(key, epoch, page.physical, page.cached, page.dirty);
        }
        Ok((page.physical, page.cached))
    }

    /// The same for a load or a store, with the exceptions that come after those of the address (table 6-5). It ends
    /// here if the instruction may not use memory, as it will be interrupted.
    fn reach(&mut self, address: u64, cause: Cause) -> Outcome<(u32, bool)> {
        let (physical, cached) = self.translate(address, cause)?;
        if self.cop0.watches(physical, cause == Cause::Store) {
            return Err(Halt::Raised(Exception::Watch));
        }
        if self.scratch.probing {
            return Err(Halt::Raised(Exception::Interrupt));
        }
        Ok((physical, cached))
    }

    /// Waits until the data cache can be used: an instruction before may have stored to it (4.6.7), and the rest of
    /// a line may still be on its way (11.3.2).
    #[inline(always)]
    fn settle(&mut self, line: usize) {
        if self.pipe.after_store == self.instructions || self.now < self.pipe.filled_at {
            self.settle_late(line);
        }
    }

    /// The same when there may be something to wait for. **That only accesses to cached addresses wait for a store is a guess.**
    #[inline(never)]
    fn settle_late(&mut self, line: usize) {
        if self.pipe.after_store == self.instructions {
            self.pipe.after_store = 0;
            self.stall(timing::DATA_BUSY);
        }
        if self.now < self.pipe.filled_at && self.pipe.filling as usize == line {
            self.stall(self.pipe.filled_at - self.now);
        }
    }

    /// Whether a load or store can use the data cache at once: its address is in kseg0, and its line is there.
    #[inline(always)]
    pub(crate) fn hits(&self, address: u64, shift: u32) -> bool {
        let offset = address.wrapping_sub(KSEG0);
        offset.rotate_right(shift) < (self.scratch.direct >> shift)
            && self.data.has(DataCache::line(address), offset as u32)
    }

    /// Whether an aligned `kuseg`/`xuseg` load or store (`WRITE`) hits both [`NeedsCache::pages`] and the data cache.
    #[inline(always)]
    pub(crate) fn hits_user<const WRITE: bool>(&self, address: u64, shift: u32) -> bool {
        if address.rotate_right(shift) >= (self.scratch.user_direct >> shift) {
            return false;
        }
        let page = address >> 12;
        let known = self.needs_cache.pages[page as usize & (crate::processor::PAGES - 1)];
        known.epoch == self.scratch.pages_epoch
            && known.page == page
            && known.cached()
            && (!WRITE || known.dirty())
            && self.data.has(DataCache::line(address), known.physical())
    }

    /// Loads. The result's upper bits are 0.
    #[inline(always)]
    pub(crate) fn load<B: Bus>(&mut self, bus: &mut B, address: u64, size: Size) -> Outcome<u64> {
        if self.hits(address, size.shift()) {
            self.settle(DataCache::line(address));
            return Ok(self.data.read(address, size));
        }
        self.load_slow(bus, address, size, Use::Whole)
    }

    /// Loads the word or doubleword that an address is in, for LWL and those like it. They have no exception for an
    /// address that is not a multiple of the size (16.6).
    #[inline]
    pub(crate) fn load_around_byte<B: Bus>(
        &mut self,
        bus: &mut B,
        address: u64,
        size: Size,
    ) -> Outcome<u64> {
        if self.hits(address, 0) {
            self.settle(DataCache::line(address));
            return Ok(self.data.read(address & !(size.bytes() - 1), size));
        }
        self.load_slow(bus, address, size, Use::Part)
    }

    /// Loads, whatever the address is.
    #[inline(never)]
    fn load_slow<B: Bus>(
        &mut self,
        bus: &mut B,
        address: u64,
        size: Size,
        used: Use,
    ) -> Outcome<u64> {
        if used == Use::Whole && self.hits_user::<false>(address, size.shift()) {
            self.settle(DataCache::line(address));
            return Ok(self.data.read(address, size));
        }
        if used == Use::Whole && address & (size.bytes() - 1) != 0 {
            return self.refuse(address, Exception::Address(Cause::Load));
        }
        let (physical, cached) = self.reach(address, Cause::Load)?;
        let turned = match used {
            _ if !self.scratch.reversed => 0,
            Use::Whole => size.reversed(),
            Use::Part => 7,
        };
        let address = (address ^ turned) & !(size.bytes() - 1);
        let physical = (physical ^ turned as u32) & !(size.bytes() as u32 - 1);
        if !cached {
            return self.load_past(bus, physical, size);
        }
        self.reach_line(bus, address, physical, Cause::Load)?;
        Ok(self.data.read(address, size))
    }

    /// Loads without the cache. **That LL does the same here is a guess,** as its operation is undefined (16.6).
    fn load_past<B: Bus>(&mut self, bus: &mut B, physical: u32, size: Size) -> Outcome<u64> {
        self.pipe.stage = Stage::Data;
        let at = self.turn_to_read(bus)?;
        let repeats = size == Size::Word && self.repeats(bus, physical);
        let (value, wait) = bus.read(at, physical, size);
        let failed = self.take_answer(bus, at, wait, repeats)?;
        self.buffer.free_at = at + u64::from(wait);
        self.end_data(self.buffer.free_at + timing::FROM_SYSAD);
        if failed { Err(Halt::Raised(Exception::DataBus)) } else { Ok(value & size.mask()) }
    }

    /// Stores the low bits of a register.
    #[inline(always)]
    pub(crate) fn store<B: Bus>(
        &mut self,
        bus: &mut B,
        address: u64,
        size: Size,
        value: u64,
    ) -> Outcome {
        if self.hits(address, size.shift()) {
            let line = DataCache::line(address);
            self.settle(line);
            if self.scratch.watch.is_watching() {
                self.note_dcache_write(line);
            }
            self.data.write(address, size, value);
            self.pipe.after_store = self.instructions + 1;
            return Ok(());
        }
        self.store_slow(bus, address, size, value)
    }

    /// Stores, whatever the address is.
    #[inline(never)]
    fn store_slow<B: Bus>(&mut self, bus: &mut B, address: u64, size: Size, value: u64) -> Outcome {
        if self.hits_user::<true>(address, size.shift()) {
            let line = DataCache::line(address);
            self.settle(line);
            if self.scratch.watch.is_watching() {
                self.note_dcache_write(line);
            }
            self.data.write(address, size, value);
            self.pipe.after_store = self.instructions + 1;
            return Ok(());
        }
        if address & (size.bytes() - 1) != 0 {
            return self.refuse(address, Exception::Address(Cause::Store));
        }
        let (physical, cached) = self.reach(address, Cause::Store)?;
        let turned = if self.scratch.reversed { size.reversed() } else { 0 };
        let (address, physical) = (address ^ turned, physical ^ turned as u32);
        if !cached {
            let write = Write {
                address: physical,
                kind: size.into(),
                data: [value, 0],
                ..Write::default()
            };
            return self.store_past(bus, write);
        }
        self.reach_line(bus, address, physical, Cause::Store)?;
        if self.scratch.watch.is_watching() {
            self.note_dcache_write(DataCache::line(address));
        }
        self.data.write(address, size, value);
        self.pipe.after_store = self.instructions + 1;
        Ok(())
    }

    /// Stores some of the 8 bytes that an address is in, for SWL and those like it.
    #[inline(never)]
    pub(crate) fn store_part<B: Bus>(
        &mut self,
        bus: &mut B,
        address: u64,
        Part { value, mask }: Part,
    ) -> Outcome {
        let (physical, cached) = self.reach(address, Cause::Store)?;
        if !cached {
            let write = Write {
                address: physical & !7,
                kind: Kind::Part,
                mask,
                data: [value, 0],
                ready: 0,
            };
            return self.store_past(bus, write);
        }
        self.reach_line(bus, address, physical, Cause::Store)?;
        if self.scratch.watch.is_watching() {
            self.note_dcache_write(DataCache::line(address));
        }
        self.data.write_part(address, value, mask);
        self.pipe.after_store = self.instructions + 1;
        Ok(())
    }

    /// Checks what a store would, and stores nothing: SC does this without LLbit (16.6).
    pub(crate) fn check_store(&mut self, address: u64, size: Size) -> Outcome {
        if address & (size.bytes() - 1) != 0 {
            return self.refuse(address, Exception::Address(Cause::Store));
        }
        self.reach(address, Cause::Store).map(|_| ())
    }

    /// LL and LLD: LLAddr gets the physical address (5.4.7), and LLbit is set.
    pub(crate) fn link<B: Bus>(&mut self, bus: &mut B, address: u64, size: Size) -> Outcome<u64> {
        // Not the quick way, as the physical address is needed.
        let value = self.load_slow(bus, address, size, Use::Whole)?;
        let (physical, _) = self.translate(address, Cause::Load)?;
        self.cop0.ll_addr = physical >> 4;
        self.registers.linked = true;
        Ok(value)
    }

    /// LLbit is cleared when the line with the linked address leaves the data cache. The manual says that "reset due to cache
    /// invalidation" can be done (3.1), and that a cache miss between LL and SC can make SC fail (16.6). **That it is this line, and that
    /// LLAddr says which one it is, are guesses.**
    fn unlink(&mut self, line: usize) {
        if self.data.tags[line] & cache::VALID != 0
            && self.data.physical(line) >> 4 == self.cop0.ll_addr
        {
            self.registers.linked = false;
        }
    }

    /// Keeps when an access began, if it has not begun already.
    fn start_waiting(&mut self) {
        if !self.pipe.is_waiting {
            self.pipe.is_waiting = true;
            self.pipe.since = self.now;
        }
    }

    /// The processor has waited until `at` for its turn to use the bus. If that is not before the stop, the access is paused.
    fn turn<B: Bus>(&mut self, bus: &B, at: u64) -> Outcome {
        self.now = self.now.max(at);
        if at < self.stop(bus) {
            return Ok(());
        }
        self.scratch.limit = 0;
        Err(Halt::Paused)
    }

    /// Whether a loop that waits may repeat an access of 32 bits that comes now. If something else changed [`Bus::kept`] since the last one, that is an effect.
    fn repeats<B: Bus>(&mut self, bus: &B, address: u32) -> bool {
        let repeats = bus.repeats(address);
        if repeats && bus.kept() != self.scratch.bus_kept {
            self.scratch.effects += 1;
        }
        repeats
    }

    /// What has to be done after each use of the bus, as it can change the stop and the pins. `repeats` is for an access that a loop that waits may
    /// repeat ([`Bus::repeats`]).
    fn note_use<B: Bus>(&mut self, bus: &B, at: u64, repeats: bool) {
        if repeats {
            let raised = bus.raised();
            if raised != self.scratch.bus_raised {
                self.scratch.effects += 1;
            }
            (self.scratch.bus_kept, self.scratch.bus_raised) = (bus.kept(), raised);
            self.scratch.watch.uses_bus = true;
        } else {
            self.scratch.effects += 1;
        }
        debug_assert!(bus.stop_at() >= at, "the stop is before the access that set it");
        self.scratch.used_at = at;
        self.scratch.limit = 0;
    }

    /// Makes the oldest write that waits, whose time this is.
    pub(crate) fn issue<B: Bus>(&mut self, bus: &mut B, at: u64) {
        debug_assert!(at <= self.now && self.now - at <= BEHIND, "{at} at {}", self.now);
        let write = self.buffer.pop();
        let Write { address, data: [value, rest], .. } = write;
        let repeats = write.kind == Kind::Word && self.repeats(bus, address);
        let wait = match write.kind {
            Kind::Byte => bus.write(at, address, Size::Byte, value),
            Kind::Half => bus.write(at, address, Size::Half, value),
            Kind::Word => bus.write(at, address, Size::Word, value),
            Kind::Double => bus.write(at, address, Size::Double, value),
            Kind::Part => bus.write_masked(at, address, value, write.mask),
            Kind::Line => {
                let words = [(value >> 32) as u32, value as u32, (rest >> 32) as u32, rest as u32];
                bus.write_line(at, address, &words)
            }
        };
        self.buffer.free_at = at + u64::from(wait);
        self.buffer.leaving = write.doublewords();
        self.note_use(bus, at, repeats);
    }

    /// Waits until a read can use the bus, and gives that time. All writes that wait are made first, as requests go out in order
    /// (12.4.1). The first wait is one of tables 11-1 and 11-2. **That it is the same for a read without the cache is a guess.**
    fn turn_to_read<B: Bus>(&mut self, bus: &mut B) -> Outcome<u64> {
        self.start_waiting();
        while self.buffer.count != 0 {
            let due = self.buffer.due();
            self.turn(bus, due)?;
            self.issue(bus, due);
        }
        let at = timing::address(self.pipe.since + timing::MISS).max(self.buffer.free_at);
        self.turn(bus, at)?;
        Ok(at)
    }

    /// Looks at the answer to a read: whether it is an error. Without one, the processor stops.
    fn take_answer<B: Bus>(
        &mut self,
        bus: &mut B,
        at: u64,
        wait: u32,
        repeats: bool,
    ) -> Outcome<bool> {
        let has_answer = wait != NO_ANSWER;
        let failed = has_answer && bus.failed();
        self.note_use(bus, at, repeats && has_answer && !failed);
        self.buffer.leaving = 0;
        if has_answer {
            return Ok(failed);
        }
        self.is_stopped = true;
        Err(Halt::Paused)
    }

    /// The data access that waited is done, and the pipeline goes on.
    fn end_data(&mut self, now: u64) {
        self.pipe.waited += now - self.pipe.since;
        self.now = now;
        self.pipe.is_waiting = false;
        self.pipe.stage = Stage::Start;
    }

    /// The fetch that waited is done, and the pipeline goes on.
    fn end_fetch(&mut self, now: u64) {
        let waited = now - self.pipe.since;
        self.pipe.waited += waited;
        self.pipe.waited_fetch += waited;
        self.now = now;
        self.pipe.is_waiting = false;
    }

    /// Waits until there is room in the write buffer (4.9).
    fn make_room<B: Bus>(&mut self, bus: &mut B, doublewords: u8) -> Outcome {
        self.pipe.stage = Stage::Data;
        self.start_waiting();
        loop {
            let due = self.buffer.due();
            if due > self.now {
                if self.buffer.has_room(doublewords, self.now) {
                    break;
                }
                if self.now < self.buffer.free_at {
                    // A place gets free when the write that is on the bus is done.
                    self.now = self.buffer.free_at;
                    continue;
                }
            }
            self.turn(bus, due)?;
            self.issue(bus, due);
        }
        self.end_data(self.now);
        Ok(())
    }

    /// Puts a store in the write buffer.
    fn store_past<B: Bus>(&mut self, bus: &mut B, mut write: Write) -> Outcome {
        self.make_room(bus, write.doublewords())?;
        write.ready = timing::write(self.now);
        self.push(write);
        Ok(())
    }

    /// Puts a write in the write buffer, where there is room.
    fn push(&mut self, write: Write) {
        self.buffer.push(write);
        self.scratch.limit = self.scratch.limit.min(self.buffer.due());
    }

    /// Makes sure that the data cache has the line of an address.
    fn reach_line<B: Bus>(
        &mut self,
        bus: &mut B,
        address: u64,
        physical: u32,
        cause: Cause,
    ) -> Outcome {
        let line = DataCache::line(address);
        self.settle(line);
        if self.data.has(line, physical) {
            return Ok(());
        }
        self.pipe.stage = Stage::Data;
        let at = self.turn_to_read(bus)?;
        let mut words = [0; 4];
        let wait = bus.read_line(at, physical & !15, &mut words);
        let failed = self.take_answer(bus, at, wait, false)?;
        let first = at + u64::from(wait);
        let whole = first + timing::REST_OF_LINE;
        self.buffer.free_at = whole;
        self.unlink(line);
        // What was there before only goes out after the read (12.5.2). All other writes are already made, so there is room.
        if self.data.is_dirty(line) {
            let (from, old) = (self.data.physical(line), *self.data.line_mut(line));
            self.push(Write::line(whole, from, old));
        }
        // **That a line is not valid after an error is a guess.**
        self.data.tags[line] = if failed { 0 } else { physical & !0xFFF | cache::VALID };
        *self.data.line_mut(line) = words;
        self.pipe.filling = line as u32;
        self.pipe.filled_at = whole + timing::FROM_SYSAD;
        // A load goes on with the first doubleword, which has what it needs (11.3.2). A store waits for all of it (4.6.7).
        let end = if cause == Cause::Load { first } else { whole };
        self.end_data(end + timing::FROM_SYSAD);
        if failed { Err(Halt::Raised(Exception::DataBus)) } else { Ok(()) }
    }

    /// Writes back a line of the data cache, if it is dirty. It is clean then.
    fn write_back<B: Bus>(&mut self, bus: &mut B, line: usize) -> Outcome {
        if self.data.is_dirty(line) {
            self.make_room(bus, timing::BUFFERED_LINE)?;
            let (to, words) = (self.data.physical(line), *self.data.line_mut(line));
            self.push(Write::line(timing::write(self.now), to, words));
            self.data.tags[line] &= !cache::DIRTY;
        }
        Ok(())
    }

    /// CACHE (16.6). Bits 17 and 16 say which cache, and bits 20 to 18 what is done. **What is not in the manual's table does
    /// nothing, as a guess,** and so is the same after a reserved cache.
    ///
    /// Index operations are translated too, and can raise the same exceptions. All of them are those of a load: CACHE never
    /// raises a Watch exception (6.4.17), and no TLB Modification exception.
    #[inline(never)]
    pub(crate) fn cache<B: Bus>(&mut self, bus: &mut B, i: Instruction) -> Outcome {
        self.scratch.effects += 1;
        let address = self.address(self.get(i.rs()), i.signed());
        let (physical, _) = self.translate(address, Cause::Load)?;
        if self.scratch.probing {
            return Err(Halt::Raised(Exception::Interrupt));
        }
        let (cache, operation) = (i.rt() as u32 & 3, i.rt() as u32 >> 2);
        match cache {
            0 => self.cache_code(bus, operation, address, physical)?,
            1 => self.cache_data(bus, operation, address, physical)?,
            _ => {}
        }
        self.stall(timing::cache_operation(cache, operation));
        Ok(())
    }

    /// CACHE for the instruction cache.
    fn cache_code<B: Bus>(
        &mut self,
        bus: &mut B,
        operation: u32,
        address: u64,
        physical: u32,
    ) -> Outcome {
        let line = InstructionCache::line(address);
        let hit = self.code.has(line, physical);
        let tag = self.code.tags[line];
        match operation {
            // Index_Invalidate, and Hit_Invalidate.
            0 => self.code.tags[line] &= !cache::VALID,
            4 if hit => self.code.tags[line] &= !cache::VALID,
            // Index_Load_Tag: PState is 10 for a valid line (5.4.8).
            1 => self.cop0.tag_lo = tag >> 12 << 8 | (tag & cache::VALID) << 7,
            // Index_Store_Tag: only the upper bit of PState counts (B.1.1).
            2 => {
                let tag_lo = self.cop0.tag_lo;
                self.code.tags[line] = tag_lo >> 8 << 12 | tag_lo >> 7 & cache::VALID;
            }
            // Fill. That a bus error in it is one of a load is a guess.
            5 => {
                self.pipe.stage = Stage::Data;
                let failed = self.fill_code(bus, line, physical)?;
                self.end_data(self.buffer.free_at + timing::FROM_SYSAD);
                self.scratch.fetch_line = u64::MAX;
                if failed {
                    return Err(Halt::Raised(Exception::DataBus));
                }
            }
            // Hit_Write_Back writes the 8 words, whatever happened to them. That they need the whole write buffer follows from how
            // much a data line needs.
            6 if hit => {
                self.make_room(bus, 2 * timing::BUFFERED_LINE)?;
                let to = self.code.physical(line);
                let [a, b, c, d, e, f, g, h] = *self.code.line_mut(line);
                let ready = timing::write(self.now);
                self.push(Write::line(ready, to, [a, b, c, d]));
                self.push(Write::line(ready, to | 16, [e, f, g, h]));
            }
            _ => {}
        }
        self.scratch.fetch_line = u64::MAX;
        Ok(())
    }

    /// CACHE for the data cache.
    ///
    /// **Index_Write_Back_Invalidate only writes back dirty lines here.** Its text (16.6) says that it does if "the state is not
    /// Invalid", but only modified lines are written back by 11.3.1, and only Dirty has a "Write Back" in figure 11-6.
    fn cache_data<B: Bus>(
        &mut self,
        bus: &mut B,
        operation: u32,
        address: u64,
        physical: u32,
    ) -> Outcome {
        let line = DataCache::line(address);
        self.settle(line);
        let hit = self.data.has(line, physical);
        let tag = self.data.tags[line];
        match operation {
            // Index_Write_Back_Invalidate, and Hit_Write_Back_Invalidate.
            0 => {
                self.write_back(bus, line)?;
                self.invalidate(line);
            }
            5 if hit => {
                self.write_back(bus, line)?;
                self.invalidate(line);
            }
            // Index_Load_Tag: PState is 11 for a valid line, whether it is dirty or not (5.4.8).
            1 => self.cop0.tag_lo = (tag >> 12 << 8) | ((tag & cache::VALID) * 0xC0),
            // Index_Store_Tag: 11 is dirty, and 10 is clean. 01 is "not guaranteed", and that it is invalid is a guess.
            2 => {
                self.unlink(line);
                let tag_lo = self.cop0.tag_lo;
                let state = match tag_lo >> 6 & 3 {
                    3 => cache::VALID | cache::DIRTY,
                    2 => cache::VALID,
                    _ => 0,
                };
                self.data.tags[line] = tag_lo >> 8 << 12 | state;
            }
            // Create_Dirty_Exclusive.
            3 => {
                if !hit {
                    self.write_back(bus, line)?;
                    self.unlink(line);
                }
                self.data.tags[line] = physical & !0xFFF | cache::VALID | cache::DIRTY;
            }
            // Hit_Invalidate.
            4 if hit => self.invalidate(line),
            // Hit_Write_Back. The line is clean after it (B.1.1).
            6 if hit => self.write_back(bus, line)?,
            _ => {}
        }
        Ok(())
    }

    /// A line of the data cache is not valid any more.
    fn invalidate(&mut self, line: usize) {
        self.unlink(line);
        self.data.tags[line] &= !(cache::VALID | cache::DIRTY);
    }

    /// Fills a line of the instruction cache, once its turn has come, and gives whether the bus answered with an
    /// error. The pipeline waits for all 8 words (4.6.3).
    fn fill_code<B: Bus>(&mut self, bus: &mut B, line: usize, physical: u32) -> Outcome<bool> {
        let at = self.turn_to_read(bus)?;
        let mut words = [0; 8];
        let wait = bus.read_line(at, physical & !31, &mut words);
        let failed = self.take_answer(bus, at, wait, false)?;
        self.buffer.free_at = at + u64::from(wait);
        // After an error, the whole line is filled too (4.7.8). **That it is not valid then is a guess.**
        self.code.tags[line] = if failed { 0 } else { physical & !0xFFF | cache::VALID };
        *self.code.line_mut(line) = words;
        Ok(failed)
    }

    /// Updates the remembered `kuseg`/`xuseg` pages for direct instruction fetches from `tlb.micro`.
    #[inline]
    pub(crate) fn refresh_user_fetch(&mut self) {
        if !self.scratch.fetches_user || self.pipe.fault != Fault::None {
            self.scratch.fetch_user_page = [u64::MAX; 2];
            return;
        }
        let limit = if self.scratch.space.wide { 1 << 28 } else { 1 << 19 };
        for slot in 0..2 {
            let micro = self.tlb.micro[slot];
            if micro.cached && micro.page != 0 && (micro.page - 1) < limit {
                self.scratch.fetch_user_page[slot] = micro.page - 1;
                self.scratch.fetch_user_tag[slot] = micro.physical | cache::VALID;
            } else {
                self.scratch.fetch_user_page[slot] = u64::MAX;
            }
        }
    }

    /// Fetches the next instruction. Nothing if that has to wait for its turn.
    #[inline(always)]
    pub(crate) fn fetch<B: Bus>(&mut self, bus: &mut B, address: u64) -> Option<u32> {
        // The address divided by 32. If it is not a multiple of 4, its low bits come to the top, where a line has none.
        if address.rotate_right(2) >> 3 == self.scratch.fetch_line {
            return Some(self.code.word(address));
        }
        self.fetch_other(bus, address)
    }

    /// Fetches the next instruction from a line other than `scratch.fetch_line`.
    #[inline(always)]
    pub(crate) fn fetch_other<B: Bus>(&mut self, bus: &mut B, address: u64) -> Option<u32> {
        // Another line of kseg0 that the cache has: what `fetch_slow` would find, without looking at the rest.
        let offset = address.wrapping_sub(KSEG0);
        if offset.rotate_right(2) < self.scratch.fetch_direct
            && self.code.has(InstructionCache::line(address), offset as u32)
        {
            self.scratch.fetch_line = address >> 5;
            return Some(self.code.word(address));
        }
        // User segment page in `tlb.micro[0]` or `tlb.micro[1]` (4 KB page, aligned word, no fault).
        let vpn = address.rotate_right(2) >> 10;
        if vpn == self.scratch.fetch_user_page[0]
            && self.code.tags[InstructionCache::line(address)] == self.scratch.fetch_user_tag[0]
        {
            self.scratch.fetch_line = address >> 5;
            return Some(self.code.word(address));
        }
        if vpn == self.scratch.fetch_user_page[1]
            && self.code.tags[InstructionCache::line(address)] == self.scratch.fetch_user_tag[1]
        {
            self.tlb.micro.swap(0, 1);
            self.scratch.fetch_user_page.swap(0, 1);
            self.scratch.fetch_user_tag.swap(0, 1);
            self.scratch.fetch_line = address >> 5;
            return Some(self.code.word(address));
        }
        self.fetch_slow(bus, address, 1)
    }

    /// Fetches the current instruction, after a jump out of the pipeline.
    pub(crate) fn fetch_current<B: Bus>(&mut self, bus: &mut B, address: u64) -> Option<u32> {
        self.fetch_slow(bus, address, 0)
    }

    /// Keeps a fault for when that instruction's turn comes. What it fetched does not matter.
    const fn keep_fault(&mut self, fault: Fault, ahead: u64) -> Option<u32> {
        self.pipe.fault = fault;
        self.pipe.fault_at = self.instructions + ahead;
        self.scratch.fetch_direct = 0;
        self.scratch.fetch_user_page = [u64::MAX; 2];
        self.scratch.limit = 0;
        Some(0)
    }

    /// Fetches the instruction that is so many ones `ahead`, whatever the address is.
    #[inline(never)]
    fn fetch_slow<B: Bus>(&mut self, bus: &mut B, pc: u64, ahead: u64) -> Option<u32> {
        // If the current one could not be fetched, the next one never is (4.7.2).
        if self.pipe.fault != Fault::None {
            return Some(0);
        }
        // The same if the current one raises an exception in EX, as that comes before RF's wait: "no request is issued
        // to the external memory" (4.7.3). What needs no wait changes nothing, so this is only looked at before one.
        let is_killed = |this: &Self| ahead != 0 && this.raises_early().is_some();
        let address = self.address(pc, 0);
        if pc & 3 != 0 {
            return self.keep_fault(Fault::Address, ahead);
        }
        let (physical, cached) = match self.scratch.space.segment(address) {
            Segment::Error => return self.keep_fault(Fault::Address, ahead),
            // **That these addresses do not use the micro-TLB is a guess.** They do not use the TLB, which it has parts of (5.1).
            Segment::Direct(physical, cached) => (physical, cached),
            Segment::Mapped => {
                let found = match self.tlb.find_micro(address) {
                    Some(found) => found,
                    None if is_killed(self) => return self.keep_fault(Fault::Unfetched, ahead),
                    None => {
                        let Some(page) = self.find_fetched_page(address) else {
                            return self.keep_fault(Fault::Miss, ahead);
                        };
                        if !page.valid {
                            return self.keep_fault(Fault::Invalid, ahead);
                        }
                        self.now += timing::MICRO_TLB;
                        self.pipe.waited += timing::MICRO_TLB;
                        self.pipe.waited_fetch += timing::MICRO_TLB;
                        self.tlb.fill_micro(address, page.physical, page.cached);
                        (page.physical, page.cached)
                    }
                };
                self.refresh_user_fetch();
                found
            }
        };
        // Table 19-1 says that a fetch also depends on RE. **That the two words of a doubleword change places, as they do for LW, is a guess.**
        let turned = if self.scratch.reversed { 4 } else { 0 };
        let (from, physical) = (address ^ turned, physical ^ turned as u32);
        if !cached {
            if is_killed(self) {
                return self.keep_fault(Fault::Unfetched, ahead);
            }
            return self.fetch_past(bus, physical, ahead);
        }
        let line = InstructionCache::line(from);
        // With ITS, the line is always read again after a jump (6.3.5).
        let traced = self.cop0.status & status::ITS != 0
            && (ahead == 0 || pc != self.pipe.pc.wrapping_add(4));
        if traced || !self.code.has(line, physical) {
            if is_killed(self) {
                return self.keep_fault(Fault::Unfetched, ahead);
            }
            self.scratch.fetch_line = u64::MAX;
            let failed = self.fill_code(bus, line, physical).ok()?;
            self.end_fetch(self.buffer.free_at + timing::FROM_SYSAD);
            if failed {
                return self.keep_fault(Fault::Bus, ahead);
            }
        }
        if self.can_remember_line() {
            // The program counter itself, as that is what it is compared with.
            self.scratch.fetch_line = pc >> 5;
        }
        self.refresh_user_fetch();
        Some(self.code.word(from))
    }

    /// Fetches without the cache. **That this is one word at a time is a guess.** A doubleword is the only other size that could be used.
    fn fetch_past<B: Bus>(&mut self, bus: &mut B, physical: u32, ahead: u64) -> Option<u32> {
        let at = self.turn_to_read(bus).ok()?;
        let (value, wait) = bus.read(at, physical, Size::Word);
        let failed = self.take_answer(bus, at, wait, false).ok()?;
        self.buffer.free_at = at + u64::from(wait);
        self.end_fetch(self.buffer.free_at + timing::FROM_SYSAD);
        if failed { self.keep_fault(Fault::Bus, ahead) } else { Some(value as u32) }
    }
}
