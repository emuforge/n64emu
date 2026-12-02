# Attribution: n64-rsp-jit

**The recompiler is our own, and what each instruction does in it is the RSP of ares,** as `n64-rsp` ports it. It is
not a port of ares's recompiler.

- **Our own** (MPL-2.0): how the code is planned, timed, made, kept and run: `front.rs`, `plan.rs`, `key.rs`, `calls.rs`,
  `lib.rs`, how `build.rs` and `vector.rs` put the code together, and the tests. It times each step with `n64-rsp`'s own rules, and calls
  `n64-rsp` for all that it does not make itself.
- **From ares** (ISC): what each instruction does, in `build.rs` (the scalar unit, its loads, stores and branches, and COP0) and
  `vector.rs` (the vector unit's common calculations). They were written again as Cranelift's IR from `n64-rsp`'s port, and
  the lockstep tests compare them with it. So they carry ares's notice, and the crate is `MPL-2.0 AND ISC`. Its authors, the
  files and the commit are in [n64-rsp's attribution](../n64-rsp/ATTRIBUTION.md), and the whole license text in
  [LICENSE-ISC](../n64-rsp/LICENSE-ISC).
- **Ideas that ares's recompiler has too:** ares's RSP recompiler (`ares/n64/rsp/recompiler.cpp`, ISC) was read for its design
  before this one was planned, and no code of it was used. Both find code again by what IMEM holds, key it by where it starts
  with the pipeline's state, and know each block's cycles when compiling.

## What it is built on

- **[`n64-jit`](../n64-jit),** n64emu's recompiler framework (MPL-2.0), which has all of the `unsafe` code.
- **[Cranelift](https://github.com/bytecodealliance/wasmtime/tree/main/cranelift)** by the Bytecode Alliance, which makes the
  machine code, through `n64-jit` (`cranelift-codegen`, `cranelift-frontend` and `cranelift-native` 0.128.4,
  Apache-2.0 WITH LLVM-exception, as their `Cargo.toml` says). This crate has no dependency of its own on it.
