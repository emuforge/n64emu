//! Optional high-resolution texture pack loader for `n64emu`.
//!
//! Reads Rice / GlideN64-style companion PNG textures and optional pack
//! manifests (`pack.txt` or `manifest.txt`) supplied through `forge-app`'s
//! companion files interface.
//!
//! Pure Rust, zero external dependencies, and a strict zero-cost no-op when
//! disabled (the default) or when no matching companion textures are mounted.

#![forbid(unsafe_code)]

use std::collections::HashMap;

/// Setting key for high-resolution texture packs.
pub const SETTING_NAME: &str = "hd_textures";

/// Human-readable menu label for high-resolution texture packs.
pub const SETTING_LABEL: &str = "HD textures";

/// Which channels a Rice / GlideN64 replacement PNG carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureChannel {
    /// Combined RGBA texture (`_all.png`).
    All,
    /// Colour-indexed texture pre-expanded to RGBA (`_ciByRGBA.png`).
    ColorIndexRgba,
    /// RGB colour channels only (`_rgb.png`).
    Rgb,
    /// Alpha mask only (`_a.png`).
    Alpha,
}

/// Parsed Rice / GlideN64 replacement texture identifier.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextureKey {
    /// Game title prefix before the first `#`.
    pub rom_prefix: String,
    /// 32-bit CRC of the original TMEM texture payload.
    pub crc32: u32,
    /// RDP image format code (`0` = RGBA, `1` = YUV, `2` = CI, `3` = IA, `4` = I).
    pub format: u8,
    /// RDP texel size code (`0` = 4b, `1` = 8b, `2` = 16b, `3` = 32b).
    pub size: u8,
    /// Optional 32-bit CRC of the TLUT palette for colour-indexed textures.
    pub palette_crc32: Option<u32>,
    /// Channel layout encoded by the filename suffix.
    pub channel: TextureChannel,
}

/// One indexed replacement texture inside a [`TexturePack`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureEntry {
    /// Relative path inside the companion set.
    pub path: String,
    /// Parsed RDP texture lookup key.
    pub key: TextureKey,
    /// Decoded PNG width and height from the IHDR header, if valid.
    pub dimensions: Option<(u32, u32)>,
    /// Size of the companion PNG payload in bytes.
    pub byte_len: usize,
}

/// Indexed metadata for a companion high-resolution texture pack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TexturePack {
    /// Optional manifest text (`pack.txt` or `manifest.txt`) if provided.
    pub manifest: Option<String>,
    /// All parsed replacement texture entries.
    pub textures: Vec<TextureEntry>,
    /// Fast lookup index by `(crc32, format, size, palette_crc32)` into `textures`.
    pub by_crc: HashMap<(u32, u8, u8, Option<u32>), usize>,
}

impl TexturePack {
    /// Scans companion file names and loads metadata for any matching textures.
    ///
    /// Returns `None` if neither a pack manifest nor any Rice / GlideN64 PNG
    /// replacement textures exist in the companion list.
    pub fn load(names: &[String], mut read: impl FnMut(&str) -> Option<Vec<u8>>) -> Option<Self> {
        let mut manifest = None;
        for name in names {
            let file = basename(name);
            if (file.eq_ignore_ascii_case("pack.txt") || file.eq_ignore_ascii_case("manifest.txt"))
                && let Some(bytes) = read(name)
            {
                manifest = Some(String::from_utf8_lossy(&bytes).into_owned());
                break;
            }
        }

        let mut textures = Vec::new();
        let mut by_crc = HashMap::new();

        for name in names {
            let Some(key) = parse_texture_filename(name) else {
                continue;
            };
            let Some(bytes) = read(name) else {
                continue;
            };
            let dimensions = parse_png_dimensions(&bytes);
            let idx = textures.len();
            let lookup = (key.crc32, key.format, key.size, key.palette_crc32);
            // Prefer combined RGBA entries over split RGB/alpha entries if duplicates exist.
            by_crc.entry(lookup).or_insert(idx);
            textures.push(TextureEntry {
                path: name.clone(),
                key,
                dimensions,
                byte_len: bytes.len(),
            });
        }

        if manifest.is_none() && textures.is_empty() {
            return None;
        }

        Some(Self { manifest, textures, by_crc })
    }

    /// Looks up a replacement texture entry by RDP texture signature.
    #[must_use]
    pub fn lookup(
        &self,
        crc32: u32,
        format: u8,
        size: u8,
        palette_crc32: Option<u32>,
    ) -> Option<&TextureEntry> {
        let &idx = self.by_crc.get(&(crc32, format, size, palette_crc32))?;
        self.textures.get(idx)
    }
}

/// Live toggleable high-resolution texture pack controller.
///
/// Defaults to disabled and performs zero companion reads or heap allocations
/// until explicitly enabled by the player.
#[derive(Clone, Debug, Default)]
pub struct HdTextures {
    enabled: bool,
    loaded: bool,
    pack: Option<TexturePack>,
}

impl HdTextures {
    /// Creates a disabled controller with zero heap allocations.
    #[must_use]
    pub const fn new() -> Self {
        Self { enabled: false, loaded: false, pack: None }
    }

    /// Whether the player enabled HD textures.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Whether HD textures are both enabled and backed by at least one loaded texture.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && self.pack.as_ref().is_some_and(|pack| !pack.textures.is_empty())
    }

    /// Returns the loaded texture pack when enabled, or `None` when disabled or absent.
    #[must_use]
    pub fn pack(&self) -> Option<&TexturePack> {
        if !self.enabled {
            return None;
        }
        self.pack.as_ref()
    }

    /// Enables or disables HD textures, lazily scanning companion files on first enable.
    ///
    /// When `enabled` is `false`, neither `list` nor `read` is called.
    pub fn set_enabled(
        &mut self,
        enabled: bool,
        list: impl FnOnce() -> Vec<String>,
        read: impl FnMut(&str) -> Option<Vec<u8>>,
    ) {
        self.enabled = enabled;
        if enabled && !self.loaded {
            self.loaded = true;
            let names = list();
            if !names.is_empty() {
                self.pack = TexturePack::load(&names, read);
            }
        }
    }

    /// Looks up a replacement texture when enabled, or returns `None` immediately when disabled.
    #[must_use]
    pub fn lookup(
        &self,
        crc32: u32,
        format: u8,
        size: u8,
        palette_crc32: Option<u32>,
    ) -> Option<&TextureEntry> {
        if !self.enabled {
            return None;
        }
        self.pack.as_ref()?.lookup(crc32, format, size, palette_crc32)
    }
}

/// Parses a Rice / GlideN64 replacement PNG filename into a [`TextureKey`].
///
/// Expected patterns (case-insensitive `.png` extension):
/// - `<ROM>#<CRC32>#<FMT>#<SIZ>_all.png`
/// - `<ROM>#<CRC32>#<FMT>#<SIZ>#<PAL_CRC32>_ciByRGBA.png`
/// - `<ROM>#<CRC32>#<FMT>#<SIZ>_rgb.png`
/// - `<ROM>#<CRC32>#<FMT>#<SIZ>_a.png`
#[must_use]
pub fn parse_texture_filename(path: &str) -> Option<TextureKey> {
    let file = basename(path);
    let stem = strip_suffix_ignore_ascii_case(file, ".png")?;
    let (body, channel) = if let Some(rest) = strip_suffix_ignore_ascii_case(stem, "_cibyrgba") {
        (rest, TextureChannel::ColorIndexRgba)
    } else if let Some(rest) = strip_suffix_ignore_ascii_case(stem, "_all") {
        (rest, TextureChannel::All)
    } else if let Some(rest) = strip_suffix_ignore_ascii_case(stem, "_rgb") {
        (rest, TextureChannel::Rgb)
    } else {
        let rest = strip_suffix_ignore_ascii_case(stem, "_a")?;
        (rest, TextureChannel::Alpha)
    };

    let mut parts = body.split('#');
    let rom_prefix = parts.next()?.trim();
    if rom_prefix.is_empty() {
        return None;
    }
    let crc32 = u32::from_str_radix(parts.next()?, 16).ok()?;
    let format = parts.next()?.parse::<u8>().ok()?;
    let size = parts.next()?.parse::<u8>().ok()?;
    let palette_crc32 = match parts.next() {
        Some(hex) => Some(u32::from_str_radix(hex, 16).ok()?),
        None => None,
    };
    if parts.next().is_some() {
        return None;
    }

    Some(TextureKey {
        rom_prefix: rom_prefix.to_owned(),
        crc32,
        format,
        size,
        palette_crc32,
        channel,
    })
}

/// Reads the `(width, height)` from a PNG header (8-byte signature + IHDR chunk).
#[must_use]
pub fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
    if bytes.len() < 24 || bytes[..8] != SIGNATURE || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (width > 0 && height > 0).then_some((width, height))
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn strip_suffix_ignore_ascii_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let split = text.len().checked_sub(suffix.len())?;
    let (head, tail) = text.split_at(split);
    tail.eq_ignore_ascii_case(suffix).then_some(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_png(width: u32, height: u32) -> Vec<u8> {
        let mut out = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 6, 0, 0, 0]);
        out
    }

    #[test]
    fn disabled_controller_does_zero_companion_io() {
        let mut hd = HdTextures::new();
        assert!(!hd.is_enabled());
        assert!(!hd.is_active());
        assert!(hd.pack().is_none());
        assert!(hd.lookup(0x1234_5678, 0, 2, None).is_none());

        hd.set_enabled(
            false,
            || panic!("list must not be called when disabled"),
            |_| panic!("read must not be called when disabled"),
        );
        assert!(!hd.is_enabled());
        assert!(!hd.is_active());
    }

    #[test]
    fn parses_rice_and_gliden64_filenames() {
        let all = parse_texture_filename("hires/SUPER MARIO 64#4E2C1B90#0#2_all.png").unwrap();
        assert_eq!(all.rom_prefix, "SUPER MARIO 64");
        assert_eq!(all.crc32, 0x4E2C_1B90);
        assert_eq!(all.format, 0);
        assert_eq!(all.size, 2);
        assert_eq!(all.palette_crc32, None);
        assert_eq!(all.channel, TextureChannel::All);

        let ci = parse_texture_filename("ZELDA#12345678#2#1#AABBCCDD_ciByRGBA.PNG").unwrap();
        assert_eq!(ci.crc32, 0x1234_5678);
        assert_eq!(ci.format, 2);
        assert_eq!(ci.size, 1);
        assert_eq!(ci.palette_crc32, Some(0xAABB_CCDD));
        assert_eq!(ci.channel, TextureChannel::ColorIndexRgba);

        let rgb = parse_texture_filename("GAME#000000FF#3#1_rgb.png").unwrap();
        assert_eq!(rgb.channel, TextureChannel::Rgb);

        let alpha = parse_texture_filename("GAME#000000FF#3#1_a.png").unwrap();
        assert_eq!(alpha.channel, TextureChannel::Alpha);

        assert!(parse_texture_filename("readme.txt").is_none());
        assert!(parse_texture_filename("GAME#NOTHEX#0#2_all.png").is_none());
        assert!(parse_texture_filename("#12345678#0#2_all.png").is_none());
    }

    #[test]
    fn parses_png_ihdr_dimensions() {
        let png = fake_png(256, 128);
        assert_eq!(parse_png_dimensions(&png), Some((256, 128)));
        assert_eq!(parse_png_dimensions(&fake_png(0, 128)), None);
        assert_eq!(parse_png_dimensions(b"not a png"), None);
    }

    #[test]
    fn lazy_loads_pack_and_respects_toggle() {
        let tex_name = "textures/MARIO#DEADBEEF#0#2_all.png".to_owned();
        let manifest_name = "pack.txt".to_owned();
        let png = fake_png(128, 128);

        let mut list_calls = 0usize;
        let mut hd = HdTextures::new();
        hd.set_enabled(
            true,
            || {
                list_calls += 1;
                vec![manifest_name.clone(), tex_name.clone(), "ignore.bin".to_owned()]
            },
            |path| {
                if path == manifest_name {
                    Some(b"name=Test Pack\n".to_vec())
                } else if path == tex_name {
                    Some(png.clone())
                } else {
                    None
                }
            },
        );

        assert_eq!(list_calls, 1);
        assert!(hd.is_enabled());
        assert!(hd.is_active());
        assert_eq!(hd.pack().unwrap().manifest.as_deref(), Some("name=Test Pack\n"));
        let entry = hd.lookup(0xDEAD_BEEF, 0, 2, None).unwrap();
        assert_eq!(entry.dimensions, Some((128, 128)));
        assert_eq!(entry.byte_len, png.len());

        // Disabling hides lookups immediately without unloading.
        hd.set_enabled(false, || panic!("no rescan"), |_| panic!("no reread"));
        assert!(!hd.is_active());
        assert!(hd.lookup(0xDEAD_BEEF, 0, 2, None).is_none());

        // Re-enabling reuses the already-loaded pack with zero companion I/O.
        hd.set_enabled(true, || panic!("no rescan"), |_| panic!("no reread"));
        assert!(hd.is_active());
        assert!(hd.lookup(0xDEAD_BEEF, 0, 2, None).is_some());
    }
}
