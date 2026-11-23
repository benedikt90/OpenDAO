//! The game's cursors: the `.cur` files of the install's `cursors/` folder, decoded for the window. The window shows
//! one by its index in [`SHOWN`]. The names are the exe's `CursorMan` names (its table at `0x4158c0` loads each
//! file under its name, the index being its place in that table).
//!
//! Each file is one 32x32 image of 8-bit palette indices, with a 1-bit AND mask that makes a pixel transparent
//! (every file of the install is that shape, see the test). A mask bit with a non-zero index is the XOR (invert)
//! of the screen in Windows; the window has no such pixel, so it is transparent here.

use std::path::Path;

use viewer::window::CursorImage;

/// The cursors the port shows, by file name without `.cur`. A cursor's index is its place here.
pub const SHOWN: &[&str] = &[
    "standard",
    "standard_pressed",
    "attack",
    "attack_pressed",
    "converse",
    "converse_pressed",
    "door",
    "door_pressed",
    "open",
    "open_pressed",
    "invalid_move",
    "area_transition",
    "area_transition_pressed",
    "target",
    "target_pressed",
    "target_inactive",
    "target_creature",
    "target_creature_pressed",
    "target_creature_invalid",
    "unlock",
    "unlock_pressed",
    "disabled_unlock",
    "disarm",
    "disarm_pressed",
    // The cursors of `placeable_interactions`' other actions (its `CursorID` column)
    "chest",
    "chest_pressed",
    "close",
    "close_pressed",
    "destroy",
    "destroy_pressed",
    "dialog",
    "dialog_pressed",
    "examine",
    "examine_pressed",
    "flip_cover",
    "flip_cover_pressed",
    "topple",
    "topple_pressed",
    "trigger_trap",
    "trigger_trap_pressed",
    "use",
    "use_pressed",
    // The movies' own rollover cursors (`GetRolloverCursor`, sent by `SetCursor`): the text field's
    "ibeam",
    "ibeam_pressed",
];

/// The entry of [`SHOWN`] named `name`, or "standard" for a name the port does not show.
pub fn shown(name: &str) -> &'static str {
    SHOWN
        .iter()
        .find(|shown| **shown == name)
        .copied()
        .unwrap_or("standard")
}

/// The index of cursor `name` in [`SHOWN`].
pub fn index(name: &str) -> usize {
    SHOWN
        .iter()
        .position(|shown| *shown == name)
        .expect("a cursor the port shows")
}

/// The cursors of [`SHOWN`] read from the install at `game`, in that order: None for a file that is missing or
/// does not decode.
pub fn load(game: &Path) -> Vec<Option<CursorImage>> {
    SHOWN
        .iter()
        .map(|name| {
            let path = game
                .join("packages/core/data/cursors")
                .join(format!("{name}.cur"));
            decode(&std::fs::read(path).ok()?)
        })
        .collect()
}

/// Decode a `.cur` file: its one image, its hotspot (the directory entry's two words after the size, which are the
/// planes and bit count of an icon) and its pixels, top row first. None for anything else.
pub fn decode(file: &[u8]) -> Option<CursorImage> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(file.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?));
    // ICONDIR: reserved 0, type 2 (cursor), one image; then the image's entry: width, height, colours, reserved,
    // hotspot x and y, size, and the offset of its bitmap
    if u16_at(0)? != 0 || u16_at(2)? != 2 || u16_at(4)? == 0 {
        return None;
    }
    let (w, h) = (usize::from(*file.get(6)?), usize::from(*file.get(7)?));
    let hotspot = (u16_at(10)?, u16_at(12)?);
    let dib = u32_at(18)? as usize;
    // BITMAPINFOHEADER: 8 bits, uncompressed, its height counting both masks. The palette follows it.
    let header = u32_at(dib)? as usize;
    let bits = u16_at(dib + 14)?;
    if header != 40 || bits != 8 || u32_at(dib + 16)? != 0 || w == 0 || h == 0 {
        return None;
    }
    let colours = match u32_at(dib + 32)? as usize {
        0 => 256,
        n => n.min(256),
    };
    let palette = dib + header;
    // Rows are padded to 4 bytes and stored bottom row first, the XOR image and then the AND mask
    let xor = palette + colours * 4;
    let stride = (w + 3) & !3;
    let and = xor + stride * h;
    let and_stride = w.div_ceil(32) * 4;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let row = h - 1 - y;
        for x in 0..w {
            let masked = file.get(and + row * and_stride + x / 8)? & (0x80 >> (x % 8)) != 0;
            let index = usize::from(*file.get(xor + row * stride + x)?);
            if masked || index >= colours {
                continue;
            }
            let entry = palette + index * 4;
            let (b, g, r) = (
                *file.get(entry)?,
                *file.get(entry + 1)?,
                *file.get(entry + 2)?,
            );
            rgba[(y * w + x) * 4..][..4].copy_from_slice(&[r, g, b, 255]);
        }
    }
    Some(CursorImage {
        rgba,
        size: (w as u16, h as u16),
        hotspot,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2x2 cursor with a two-colour palette, its top row `[red, transparent]` and its bottom row `[green, red]`.
    /// The file lists the bottom row first, as a bitmap does.
    fn two_by_two() -> Vec<u8> {
        let mut file = vec![0, 0, 2, 0, 1, 0, 2, 2, 0, 0, 1, 0, 1, 0];
        file.extend(0u32.to_le_bytes()); // size (not read)
        file.extend(22u32.to_le_bytes()); // offset of the bitmap
        file.extend(40u32.to_le_bytes()); // BITMAPINFOHEADER
        file.extend(2i32.to_le_bytes());
        file.extend(4i32.to_le_bytes());
        file.extend([1, 0, 8, 0]); // planes, bit count
        file.extend([0; 16]); // compression, image size, resolution
        file.extend(2u32.to_le_bytes()); // colours used
        file.extend([0; 4]);
        file.extend([0, 0, 255, 0, 0, 255, 0, 0]); // palette: red, green (blue, green, red, reserved)
        file.extend([1, 0, 0, 0, 0, 1, 0, 0]); // XOR rows: bottom [green, red], top [red, transparent]
        file.extend([0, 0, 0, 0, 0x40, 0, 0, 0]); // AND rows: bottom opaque, top transparent at x 1
        file
    }

    #[test]
    fn a_cursor_decodes_to_its_palette_colours_and_mask() {
        let image = decode(&two_by_two()).expect("the file decodes");
        assert_eq!(image.size, (2, 2));
        assert_eq!(image.hotspot, (1, 1));
        assert_eq!(
            image.rgba,
            [
                255, 0, 0, 255, 0, 0, 0, 0, // top: red, then transparent
                0, 255, 0, 255, 255, 0, 0, 255 // bottom: green, then red
            ]
        );
    }

    #[test]
    fn a_file_that_is_not_a_cursor_does_not_decode() {
        let mut file = two_by_two();
        file[2] = 1; // an icon, not a cursor
        assert!(decode(&file).is_none());
        assert!(decode(&file[..30]).is_none());
    }

    #[test]
    fn the_install_cursors_decode_to_32_pixels_square() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set; skipping");
            return;
        };
        let cursors = load(Path::new(&dir));
        assert_eq!(cursors.len(), SHOWN.len());
        for (name, image) in SHOWN.iter().zip(&cursors) {
            let image = image.as_ref().unwrap_or_else(|| panic!("{name} decodes"));
            assert_eq!(image.size, (32, 32), "{name}");
        }
    }

    #[test]
    fn every_shown_cursor_has_its_index() {
        for (i, name) in SHOWN.iter().enumerate() {
            assert_eq!(index(name), i);
        }
    }
}
