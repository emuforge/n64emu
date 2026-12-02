//! Prints the host code of a small block, for developers: `cargo test -p n64-vr4300-jit --test disasm -- --nocapture`.

use cranelift_codegen::Context;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::FunctionBuilderContext;
use n64_vr4300::testkit::asm::*;
use n64_vr4300_jit::compile;

#[test]
fn a_small_block_can_be_shown() {
    let words = [
        lw(8, 4, 29),
        addu(9, 8, 10),
        special(0, 0, 9, 9, 2),
        sw(9, 8, 29),
        addiu(10, 10, 1),
        bne(10, 11, -5),
        NOP,
        NOP,
    ];
    let plan = compile::plan(&words);
    let mut flags = settings::builder();
    flags.set("opt_level", "speed").unwrap();
    let isa = cranelift_native::builder().unwrap().finish(settings::Flags::new(flags)).unwrap();
    let mut context = Context::new();
    context.set_disasm(true);
    compile::build(
        &mut context,
        &mut FunctionBuilderContext::new(),
        isa.default_call_conv(),
        0xFFFF_FFFF_8000_1000,
        false,
        &plan,
        [n64_vr4300_jit::compile::LineCheck::default(); 4].as_mut_ptr(),
        &[0; 8],
        &[128],
        true,
    );
    let compiled = context.compile(&*isa, &mut Default::default()).unwrap();
    println!("{} bytes\n{}", compiled.code_buffer().len(), compiled.vcode.as_ref().unwrap());
}
