//! n64emu as a loadable core library: exports both libretro (`retro_*`) and emuforge C
//! (`emuforge_*`) interfaces with embedded Nintendo 64 controller assets and ROM identification.

use std::path::Path;

use forge_c::forge_app::files;
use forge_c::{Assets, Identity};
use n64_cart::Rom;

fn clean(bytes: &[u8]) -> Option<String> {
    let text: String = bytes
        .iter()
        .map(|&b| if (0x20..0x7f).contains(&b) { char::from(b) } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

fn identify(path: &Path) -> Result<Identity, String> {
    let file = files::read_game(path, &["z64", "n64", "v64"])?;
    let rom = Rom::from_file(file).map_err(|why| why.0)?;
    let data = rom.data();
    let id = files::game_id(data);
    let label = data.get(0x20..0x34).and_then(clean);
    let serial = data.get(0x3b..0x3f).and_then(clean);
    let region = data.get(0x3e..0x3f).and_then(clean);
    let version = data.get(0x3f).map(|v| format!("1.{v}"));
    Ok(Identity { id, label, serial, region, version, header_skip: 0 })
}

const ASSETS: Assets = Assets {
    system_id: "n64",
    system_name: "Nintendo 64",
    controller_svg: Some(include_str!("../../../assets/controller/n64emu-controller.svg")),
    controller_layout: Some(include_str!("../../../assets/controller/n64emu-layout.toml")),
    icon_png: Some(include_bytes!("../../../packaging/linux/n64emu.png")),
    license: "MPL-2.0",
    repository: "emuforge/n64emu",
    identify: Some(identify),
};

forge_libretro::export!(n64emu::core());
forge_c::export!(n64emu::core(), ASSETS);
