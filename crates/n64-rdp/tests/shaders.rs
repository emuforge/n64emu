//! The compiled shaders belong to their sources, and no value in them is used before it is set. Nothing here needs a device.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("shaders")
}

fn files(folder: &Path, endings: &[&str]) -> Vec<PathBuf> {
    let all = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path());
    let mut list: Vec<_> = all
        .filter(|path| path.extension().is_some_and(|e| endings.iter().any(|end| e == *end)))
        .collect();
    list.sort();
    list
}

/// The checksum of POSIX's `cksum`, as its specification defines it.
fn cksum(bytes: &[u8]) -> u32 {
    let mut length = bytes.len();
    let mut tail = Vec::new();
    while length != 0 {
        tail.push(length as u8);
        length >>= 8;
    }
    let step = |crc: u32, byte: &u8| {
        (0..8).fold(crc ^ u32::from(*byte) << 24, |crc, _| {
            if crc >> 31 == 1 { crc << 1 ^ 0x04C1_1DB7 } else { crc << 1 }
        })
    };
    !bytes.iter().chain(&tail).fold(0, step)
}

#[test]
fn every_source_and_every_compiled_shader_has_its_recorded_checksum() {
    // The example of `printf 123456789 | cksum`.
    assert_eq!(cksum(b"123456789"), 930_766_865);
    let sums = std::fs::read_to_string(folder().join("spv/SUMS")).unwrap();
    let mut recorded = BTreeSet::new();
    for line in sums.lines().skip(1) {
        let [sum, size, name] = line.splitn(3, ' ').collect::<Vec<_>>()[..] else {
            panic!("{line}")
        };
        let bytes = std::fs::read(folder().join(name)).unwrap();
        let same = sum.parse() == Ok(cksum(&bytes)) && size.parse() == Ok(bytes.len());
        assert!(same, "{name} changed: run shaders/build.sh");
        recorded.insert(name.to_string());
    }
    let there = files(&folder(), &["h", "comp", "sh"])
        .into_iter()
        .chain(files(&folder().join("spv"), &["spv"]));
    let there: BTreeSet<_> = there
        .map(|path| path.strip_prefix(folder()).unwrap().to_str().unwrap().to_string())
        .collect();
    assert_eq!(there, recorded, "run shaders/build.sh");
}

#[test]
fn the_same_compiler_makes_the_same_shaders_again() {
    let sums = std::fs::read_to_string(folder().join("spv/SUMS")).unwrap();
    let recorded = sums.lines().next().unwrap();
    let version = Command::new("glslc")
        .arg("--version")
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).replace('\n', ";"));
    if version.as_deref() != Some(recorded) {
        println!("not checked: the shaders were made with {recorded:?}, and this is {version:?}");
        return;
    }
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("spv");
    let _ = std::fs::remove_dir_all(&out);
    assert!(Command::new(folder().join("build.sh")).arg(&out).status().unwrap().success());
    let kept = files(&folder().join("spv"), &["spv"]);
    assert_eq!(kept.len(), files(&out, &["spv"]).len());
    for path in kept {
        let again = std::fs::read(out.join(path.file_name().unwrap())).unwrap();
        assert!(again == std::fs::read(&path).unwrap(), "{} is different", path.display());
    }
}

/// The optimizer turns a value that nothing set into an `OpUndef`. **This does not see** an array that is only partly set, a value that is read from outside of a
/// buffer or an array, memory of a buffer or a workgroup that nothing wrote, or anything that the driver's compiler does later.
#[test]
fn no_compiled_shader_uses_a_value_that_nothing_set() {
    const UNDEF: u32 = 1;
    for path in files(&folder().join("spv"), &["spv"]) {
        let bytes = std::fs::read(&path).unwrap();
        let words: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(words[0], 0x0723_0203, "{}", path.display());
        // Five words of header, then instructions: each has its length in the upper half of its first word, and its number in the lower one.
        let (mut at, mut count) = (5, 0);
        while at < words.len() {
            assert_ne!(words[at] >> 16, 0, "{}", path.display());
            count += u32::from(words[at] & 0xFFFF == UNDEF);
            at += (words[at] >> 16) as usize;
        }
        assert_eq!(count, 0, "{} uses {count} values that nothing set", path.display());
    }
}

/// This looks at the text, line by line. **It does not see** a declaration over more than one line, one in a macro, or an `out` parameter. Members of structures
/// and of buffers are no variables. Code inside of `#if 0` is left out.
#[test]
fn every_variable_in_the_sources_has_a_first_value() {
    // Each of its members is set before it is used.
    const ALLOWED: [(&str, &str); 1] = [("span_setup.comp", "SpanSetup span_setup;")];
    const NOT_TYPES: [&str; 6] = ["return", "precision", "const", "in", "out", "inout"];
    let is_name =
        |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let (mut found, mut seen) = (Vec::new(), 0);
    for path in files(&folder(), &["h", "comp"]) {
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        // For each open brace, whether it is of a structure or a buffer.
        let (mut open, mut head, mut off) = (Vec::<bool>::new(), String::new(), 0);
        let mut in_comment = false;
        for line in std::fs::read_to_string(&path).unwrap().lines() {
            in_comment |= line.trim_start().starts_with("/*");
            if in_comment {
                in_comment = !line.contains("*/");
                continue;
            }
            let code = line.split("//").next().unwrap().trim();
            if code.starts_with("#if") && (off > 0 || code == "#if 0") {
                off += 1;
            } else if off > 0 && code.starts_with("#endif") {
                off -= 1;
            }
            if off > 0 || code.starts_with('#') {
                continue;
            }
            if let (false, Some((kind, names))) =
                (open.contains(&true), code.strip_suffix(';').and_then(|c| c.split_once(' ')))
                && is_name(kind)
                && !NOT_TYPES.contains(&kind)
                && names.split(',').all(|n| is_name(n.trim()))
                && !ALLOWED.contains(&(name.as_str(), code))
            {
                found.push(format!("{name}: {code}"));
            }
            seen += usize::from(!open.contains(&true) && code.contains(" = "));
            for c in code.chars() {
                match c {
                    '{' => {
                        open.push(
                            ["struct ", "buffer ", "uniform "]
                                .iter()
                                .any(|word| format!("{head} ").contains(word)),
                        );
                        head.clear();
                    }
                    '}' => {
                        open.pop();
                        head.clear();
                    }
                    ';' => head.clear(),
                    c => head.push(c),
                }
            }
            head.push(' ');
        }
    }
    assert!(seen > 500, "it looked at only {seen} lines that set something");
    assert!(found.is_empty(), "these have no first value:\n{}", found.join("\n"));
}

/// The instructions of a compiled shader, each as its words.
fn instructions(path: &Path) -> Vec<Vec<u32>> {
    let bytes = std::fs::read(path).unwrap();
    let words: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
    let (mut at, mut out) = (5, Vec::new());
    while at < words.len() {
        let length = (words[at] >> 16) as usize;
        assert_ne!(length, 0, "{}", path.display());
        out.push(words[at..at + length].to_vec());
        at += length;
    }
    out
}

/// What subgroups do depends on their size, which is the driver's, and floating point can round in another way on another device. No byte may depend
/// on either, so the compiled shaders have neither: no floating-point type, no subgroup capability and no subgroup instruction.
#[test]
fn no_compiled_shader_has_floating_point_or_subgroups() {
    const CAPABILITY: u32 = 17;
    const TYPE_FLOAT: u32 = 22;
    // GroupNonUniform and its kinds, and the older subgroup extensions.
    let subgroups =
        |capability: u32| (61..=68).contains(&capability) || [4423, 4431].contains(&capability);
    let mut seen = 0;
    for path in files(&folder().join("spv"), &["spv"]) {
        for instruction in instructions(&path) {
            let opcode = instruction[0] & 0xFFFF;
            assert_ne!(opcode, TYPE_FLOAT, "{} has floating point", path.display());
            // OpGroupNonUniformElect up to OpGroupNonUniformQuadSwap.
            assert!(!(333..=366).contains(&opcode), "{} uses subgroups", path.display());
            if opcode == CAPABILITY {
                assert!(!subgroups(instruction[1]), "{} can use subgroups", path.display());
                seen += 1;
            }
        }
    }
    assert!(seen > 15, "it saw only {seen} capabilities");
}
