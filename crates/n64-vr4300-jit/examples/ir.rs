//! **For developers:** how large the code of the processor's units is, from a list of hot code (`n64emu-dev --hot FILE`): Cranelift's
//! IR instructions and the machine code's bytes for each guest instruction, and the IR of one unit.
//! `cargo run --release --example ir -p n64-vr4300-jit -- FILE [UNIT]`.

use n64_jit::{Engine, FrontEnd, HotList, Settings};
use n64_vr4300_jit::Front;

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let bytes = std::fs::read(&arguments[1]).expect("a list of hot code");
    let shown: usize = arguments.get(2).and_then(|n| n.parse().ok()).unwrap_or(0);
    let lists = HotList::split(&bytes).expect("lists of hot code");
    let list =
        lists.iter().find(|list| list.front_end == n64_vr4300_jit::NAME).expect("the processor's");
    let mut engine =
        Engine::new(Settings { verify: false, ..Settings::default() }).expect("a host");
    let mut front = Front::default();
    let (mut ir, mut guest, mut bytes) = (0usize, 0u64, 0u64);
    for (number, (source, keys)) in list.units.iter().enumerate().take(200) {
        let mut entries = Vec::new();
        for &key in keys {
            for entry in front.entries(source, key) {
                if !entries.contains(&entry) {
                    entries.push(entry);
                }
            }
        }
        let before = front.counts.compiled_instructions;
        let mut count = 0;
        let unit = engine
            .compile::<Front>(entries.len() as u32, false, |emit| {
                front.build(source, &entries, emit)?;
                count = emit.builder().func.dfg.num_insts();
                if number == shown {
                    println!("{}", emit.builder().func.display());
                }
                Ok(())
            })
            .expect("a unit");
        let instructions = front.counts.compiled_instructions - before;
        ir += count;
        guest += instructions;
        bytes += u64::from(unit.bytes());
    }
    println!(
        "200 units: {guest} guest instructions, {:.1} IR instructions and {:.1} bytes of machine code for each",
        ir as f64 / guest as f64,
        bytes as f64 / guest as f64
    );
}
