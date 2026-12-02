//! The rule for which device tests may use. Nothing here loads Vulkan.

mod device;

use device::{Kind, allowed, own_shader_cache, random_allowed_with};

const REAL: &str = "A real GPU (with a name)";

#[test]
fn without_a_choice_only_a_device_of_the_cpu_type_is_used() {
    for number in -2..10 {
        let kind = Kind::from_vulkan(number);
        assert_eq!(allowed(kind, REAL, None).is_ok(), number == 4, "type {number}");
    }
}

#[test]
fn a_real_gpu_needs_its_exact_name() {
    assert!(allowed(Kind::Discrete, REAL, Some(REAL)).is_ok());
    for wrong in [
        "",
        " ",
        "0",
        "1",
        "any",
        "all",
        "true",
        "A real GPU",
        "a real gpu (with a name)",
        "A real GPU (with a name) ",
    ] {
        for kind in [Kind::Discrete, Kind::Integrated, Kind::Virtual, Kind::Other, Kind::Unknown(9)]
        {
            assert!(allowed(kind, REAL, Some(wrong)).is_err(), "{wrong:?}");
        }
    }
    // A device without a name cannot be chosen with an empty variable.
    assert!(allowed(Kind::Discrete, "", Some("")).is_err());
}

#[test]
fn a_choice_that_names_another_device_does_not_fall_back_to_the_cpu() {
    assert!(allowed(Kind::Cpu, "llvmpipe", Some(REAL)).is_err());
}

#[test]
fn a_refused_device_is_named_with_the_reason() {
    let reason = allowed(Kind::Discrete, REAL, None).unwrap_err();
    assert!(
        reason.contains(REAL) && reason.contains("Discrete") && reason.contains(device::CHOICE),
        "{reason}"
    );
}

#[test]
fn random_commands_are_for_a_cpu_device_or_one_that_is_named_for_them_exactly() {
    for number in -2..10 {
        let kind = Kind::from_vulkan(number);
        assert_eq!(random_allowed_with(kind, REAL, None), number == 4, "type {number}");
        assert!(random_allowed_with(kind, REAL, Some(REAL)), "type {number}");
        for other in ["", "Arc", "intel(r) arc(tm) a750 graphics (dg2)", "llvmpipe"] {
            assert_eq!(random_allowed_with(kind, REAL, Some(other)), number == 4, "{other:?}");
        }
        assert_eq!(random_allowed_with(kind, "", Some("")), number == 4);
    }
}

#[test]
fn a_run_without_a_shader_cache_of_its_own_uses_no_device() {
    for folder in [None, Some(""), Some("  ")] {
        assert!(own_shader_cache(folder).is_err());
    }
    assert!(own_shader_cache(Some("somewhere")).is_ok());
}
