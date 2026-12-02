//! Writes the scenes as files, for a program that runs the original on them: `N64_RDP_LISTS=folder` says where to.

mod lists;

#[test]
fn the_scenes_are_the_same_each_time_and_can_be_written() {
    let many = std::env::var("N64_RDP_MANY").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let (first, second) = (lists::all(many), lists::all(many));
    for (a, b) in first.iter().zip(&second) {
        assert_eq!(lists::file(a), lists::file(b), "{}", a.name);
    }
    let Ok(folder) = std::env::var("N64_RDP_LISTS") else {
        println!("N64_RDP_LISTS is not set, so no files were written");
        return;
    };
    let names: Vec<String> = first.iter().map(|s| format!("{}\n", s.name)).collect();
    for scene in &first {
        std::fs::write(format!("{folder}/{}.list", scene.name), lists::file(scene)).unwrap();
    }
    std::fs::write(format!("{folder}/names"), names.concat()).unwrap();
}

#[test]
fn the_frames_for_timing_can_be_written() {
    let Ok(folder) = std::env::var("N64_RDP_FRAMES") else {
        println!("N64_RDP_FRAMES is not set, so no file was written");
        return;
    };
    std::fs::write(format!("{folder}/frames.list"), lists::file(&lists::frames())).unwrap();
}
