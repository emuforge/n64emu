//! **What a recompiler of the RSP gets** (experimental): runs of steps without a branch, BREAK, COP0's registers or a delay slot, with
//! their pairs and cycles found ahead by [`crate::block`], to run in compiled code. Such steps call no [`Bus`](crate::Bus) and cannot
//! halt, so the blocks' own loop does all that is around them: the time, the program counter, loops that wait, and where a block is
//! left. Our own. The recompiler itself, with all of its `unsafe`, is a crate of its own.

use crate::decode::{BRANCH, Instruction, Op, UNSEEN, decode};
use crate::pipeline::{Pipeline, Step as Issue};
use crate::{Bus, Rsp};

/// A step for a recompiler: one instruction, or two that run beside each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Step {
    /// The first instruction's address. A second one is at the next word.
    pub pc: u16,
    /// The first instruction's word.
    pub first: u32,
    /// The second one's, if there are two.
    pub second: Option<u32>,
    /// The cycles of the step, if no branch was taken before it. The delay slot of a branch that is taken takes one more.
    pub cycles: u8,
    /// How many of its instructions change what loops that wait do not compare ([`UNSEEN`](crate::decode::UNSEEN)).
    pub unseen: u8,
    /// The pipeline after it, if no branch was taken before it.
    pub after: Pipeline,
}

/// How a node of a region ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum End {
    /// The step after the last one needs the interpreter, or the region is full: the program leaves compiled code there.
    Leave,
    /// It goes on in this node, without a branch.
    Fall(usize),
    /// The last step but one has a branch or a jump. `delay` is whether the last step is its delay slot. Without it, the delay slot needs
    /// the interpreter, and the program leaves right after the branch. `taken` and `not_taken` are the nodes after the delay slot, or
    /// `None` to leave. A jump to an address in a register always leaves.
    Branch {
        /// Whether the delay slot is in the node.
        delay: bool,
        /// Where it goes on when the branch is taken.
        taken: Option<usize>,
        /// And when it is not.
        not_taken: Option<usize>,
    },
}

/// A node of a region: the steps from an address on, with the pipeline at its start.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Node {
    /// Where it starts.
    pub pc: u16,
    /// The pipeline there.
    pub entry: Pipeline,
    /// Its steps, none of which calls the [`Bus`](crate::Bus) or halts. It can have none.
    pub steps: Vec<Step>,
    /// How it ends.
    pub end: End,
}

/// A recompiler.
pub trait Recompiler {
    /// Runs compiled code from where the program is, if it has some, up to `limit` and not at it: its first step, and each further one that
    /// starts before `limit`. Leaves the RSP as the interpreter would. `false` if it ran nothing.
    fn run(&mut self, rsp: &mut Rsp, limit: u64) -> bool;
}

/// Where the recompiler is kept. A copy of the RSP has none, and it is not in a state.
#[derive(Default)]
pub(crate) struct Slot(Option<Box<dyn Recompiler>>);

impl Slot {
    /// Whether there is one.
    #[inline(always)]
    pub(crate) fn is_some(&self) -> bool {
        self.0.is_some()
    }

    /// Takes it out, for a call.
    #[inline(always)]
    pub(crate) fn take(&mut self) -> Option<Box<dyn Recompiler>> {
        self.0.take()
    }

    /// Puts it back.
    #[inline(always)]
    pub(crate) fn set(&mut self, recompiler: Box<dyn Recompiler>) {
        self.0 = Some(recompiler);
    }
}

impl Clone for Slot {
    fn clone(&self) -> Self {
        Self(None)
    }
}

/// It says nothing about the state.
impl PartialEq for Slot {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl core::fmt::Debug for Slot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.0.is_some() { "Recompiler" } else { "None" })
    }
}

/// A console for instructions that call none of it.
struct Nothing;

impl Bus for Nothing {
    fn dma_time(&mut self, _: u64, _: u32, _: usize, _: bool) -> u32 {
        1
    }
    fn dma_read(&mut self, _: u64, _: u32, _: &mut [u8]) {}
    fn dma_write(&mut self, _: u64, _: u32, _: &[u8]) {}
    fn read_dpc(&mut self, _: u64, _: u8) -> u32 {
        0
    }
    fn write_dpc(&mut self, _: u64, _: u8, _: u32, _: &[u8; 4096]) {}
    fn set_interrupt(&mut self, _: u64, _: bool) {}
}

impl Rsp {
    /// Uses this recompiler for the runs of steps that it can do, or none. Experimental.
    pub fn set_recompiler(&mut self, recompiler: Option<Box<dyn Recompiler>>) {
        self.recompiler = Slot(recompiler);
    }

    /// For a recompiler: does what one instruction does that calls no [`Bus`](crate::Bus) and is no branch, as the interpreter does.
    pub fn execute_alone(&mut self, word: u32) {
        let op = decode(word).op;
        let at = self.clock;
        self.execute_word(op, word, at, &mut Nothing);
    }

    /// A hash of IMEM's contents, for a recompiler to keep code by. It is found again after IMEM changed.
    pub fn imem_hash(&mut self) -> u64 {
        self.cache.hash(&self.imem)
    }

    /// For a recompiler: adds to the count of instructions that loops that wait need.
    pub fn add_unseen(&mut self, count: u32) {
        self.wait.unseen = self.wait.unseen.wrapping_add(count);
    }

    /// For a recompiler: what the interpreter does after a step with a jump or branch back that was taken, for loops that wait. It can move
    /// the time on. The state has to be as the interpreter's at that point.
    pub fn arrive_compiled(&mut self, limit: u64) {
        self.arrive::<{ crate::run::QUIET }, Nothing>(limit, &mut Nothing);
    }

    /// Whether this instruction needs the interpreter in a region: it can call the [`Bus`](crate::Bus) or halt.
    fn needs_interpreter(instruction: &Instruction) -> bool {
        matches!(instruction.op, Op::Break | Op::Mtc0)
            || instruction.op == Op::Mfc0 && instruction.word >> 11 & 8 != 0
    }

    /// One step from an address, with the pipeline before it: its instructions, and the pipeline after it.
    fn plan_step(
        &mut self,
        pc: u16,
        pipeline: &mut Pipeline,
    ) -> (Instruction, Option<Instruction>, u8) {
        let first = self.fetch(pc);
        let mut issue = Issue::default();
        issue.issue(&first);
        let mut second = None;
        if !pipeline.single && !first.has(BRANCH) {
            let next = self.fetch((pc + 4) & 0xfff);
            if first.pairs_with(&next) {
                issue.issue(&next);
                second = Some(next);
            }
        }
        let cycles = pipeline.finish(&issue) as u8;
        (first, second, cycles)
    }

    /// **The region of the program from an address on, with the pipeline there,** for a recompiler: the nodes that can be reached from it
    /// without a jump to an address in a register or a step that needs the interpreter, `most` of them at most. Node 0 is the start. A place
    /// for which `elsewhere` is true gets no node: the program leaves there, as other code has it.
    pub fn plan_region(
        &mut self,
        pc: u16,
        entry: Pipeline,
        most: usize,
        elsewhere: &dyn Fn(u16, &Pipeline) -> bool,
    ) -> Vec<Node> {
        let mut nodes: Vec<Node> = vec![Node { pc, entry, steps: Vec::new(), end: End::Leave }];
        let mut done = 0;
        while done < nodes.len() {
            let (start, entry) = (nodes[done].pc, nodes[done].entry);
            let mut steps = Vec::new();
            let mut end = End::Leave;
            let (mut pc, mut pipeline) = (start, entry);
            // The node for an address and a pipeline, made if there is room.
            let find = |nodes: &mut Vec<Node>, pc: u16, pipeline: Pipeline| -> Option<usize> {
                if pc & 3 != 0 {
                    return None;
                }
                if let Some(found) =
                    nodes.iter().position(|node| node.pc == pc && node.entry == pipeline)
                {
                    return Some(found);
                }
                if elsewhere(pc, &pipeline) {
                    return None;
                }
                (nodes.len() < most).then(|| {
                    nodes.push(Node { pc, entry: pipeline, steps: Vec::new(), end: End::Leave });
                    nodes.len() - 1
                })
            };
            for _ in 0..64 {
                let (first, second, cycles) = self.plan_step(pc, &mut pipeline);
                if Self::needs_interpreter(&first)
                    || second.as_ref().is_some_and(Self::needs_interpreter)
                {
                    break;
                }
                let unseen = u8::from(first.has(UNSEEN))
                    + u8::from(second.is_some_and(|second| second.has(UNSEEN)));
                steps.push(Step {
                    pc,
                    first: first.word,
                    second: second.map(|i| i.word),
                    cycles,
                    unseen,
                    after: pipeline,
                });
                let branch = first.has(BRANCH) || second.is_some_and(|second| second.has(BRANCH));
                let next = (pc + if second.is_some() { 8 } else { 4 }) & 0xfff;
                if branch {
                    let word =
                        if first.has(BRANCH) { first.word } else { second.map_or(0, |i| i.word) };
                    let branch_pc = if first.has(BRANCH) { pc } else { (pc + 4) & 0xfff };
                    let slot_pc = next;
                    let mut slot_pipeline = pipeline;
                    let (slot, slot_second, slot_cycles) =
                        self.plan_step(slot_pc, &mut slot_pipeline);
                    if Self::needs_interpreter(&slot) || slot.has(BRANCH) || slot_second.is_some() {
                        end = End::Branch { delay: false, taken: None, not_taken: None };
                        break;
                    }
                    let slot_unseen = u8::from(slot.has(UNSEEN));
                    steps.push(Step {
                        pc: slot_pc,
                        first: slot.word,
                        second: None,
                        cycles: slot_cycles,
                        unseen: slot_unseen,
                        after: slot_pipeline,
                    });
                    let after_slot = (slot_pc + 4) & 0xfff;
                    let op = decode(word).op;
                    let target = match op {
                        Op::J | Op::Jal => Some((word << 2 & 0xfff) as u16),
                        Op::Jr | Op::Jalr => None,
                        _ => Some(
                            (u32::from(branch_pc) + 4)
                                .wrapping_add((word as u16 as i16 as i32 as u32) << 2)
                                as u16
                                & 0xfff,
                        ),
                    };
                    let unconditional = matches!(op, Op::J | Op::Jal | Op::Jr | Op::Jalr);
                    let taken = target
                        .and_then(|target| find(&mut nodes, target, slot_pipeline.jumped(target)));
                    let not_taken = if unconditional {
                        None
                    } else {
                        find(&mut nodes, after_slot, slot_pipeline)
                    };
                    end = End::Branch { delay: true, taken, not_taken };
                    break;
                }
                pc = next;
                if steps.len() == 64 {
                    end = find(&mut nodes, pc, pipeline).map_or(End::Leave, End::Fall);
                }
            }
            nodes[done].steps = steps;
            nodes[done].end = end;
            done += 1;
        }
        nodes
    }

    /// For a recompiler: a store to DMEM at this address follows, which [`Rsp::mark`] has to know of.
    pub fn store_follows(&mut self, address: u32) {
        self.will_store(address);
    }

    /// For a recompiler: the lines of DMEM that [`Rsp::mark`] has copied, one bit for each 64 bytes. While this has all bits of a store's
    /// lines, [`Rsp::store_follows`] does not have to be called.
    #[must_use]
    pub fn copied_lines(&mut self) -> &mut u64 {
        &mut self.mark.copied
    }
}
