//! **The thread that makes machine code while the game runs.** It gets the IR of a unit and gives back its bytes; it touches neither the
//! heap nor the state. The emulation thread copies the bytes to the heap between runs, so what runs never changes under it.

use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Instant;

use cranelift_codegen::Context;
use cranelift_codegen::isa::OwnedTargetIsa;

use crate::engine::{Error, machine_code};

/// What the worker made: the code, and the host's nanoseconds that it took.
pub(crate) type Made = (Result<Vec<u8>, Error>, u64);

/// The thread, and the two ways to it. It makes units in the order in which they were sent, and ends when this is dropped, after the unit
/// that it is at.
pub(crate) struct Worker {
    jobs: Sender<Context>,
    made: Receiver<Made>,
}

impl Worker {
    /// Starts it. `None`: the system gave no thread.
    pub(crate) fn new(isa: OwnedTargetIsa) -> Option<Self> {
        let (jobs, todo) = channel::<Context>();
        let (done, made) = channel();
        std::thread::Builder::new()
            .name("n64-jit".into())
            .spawn(move || {
                for mut context in todo {
                    let began = Instant::now();
                    let code = machine_code(&mut context, &*isa).map(<[u8]>::to_vec);
                    let took = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    if done.send((code, took)).is_err() {
                        return;
                    }
                }
            })
            .ok()?;
        Some(Self { jobs, made })
    }

    /// Sends a unit's IR.
    pub(crate) fn send(&self, context: Context) -> Result<(), Error> {
        self.jobs.send(context).map_err(|_| gone())
    }

    /// The next unit's code, if it is made; with `wait`, when it is.
    pub(crate) fn next(&self, wait: bool) -> Result<Option<Made>, Error> {
        if wait {
            return self.made.recv().map(Some).map_err(|_| gone());
        }
        match self.made.try_recv() {
            Ok(made) => Ok(Some(made)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(gone()),
        }
    }
}

/// The thread ended, which it only does by a panic in Cranelift.
fn gone() -> Error {
    Error::Ir("the thread that compiles has ended".into())
}
