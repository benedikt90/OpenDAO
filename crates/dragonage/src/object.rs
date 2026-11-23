//! Fields shared by the area instance records (creature, placeable, waypoint).
//!
//! Port of the common parts of `Object` (`src/engines/dragonage/object.cpp`) and the script
//! field lookup in `ScriptContainer::readScript` (`src/engines/dragonage/script/container.cpp`).

use aurora::gff3::Struct;
use aurora::locstring::LocString;
use aurora::Result;

/// Script fields in the order `ScriptContainer::readScript` reads them. As in C++, a later
/// field overwrites an earlier one, so the last one present wins.
const SCRIPT_FIELDS: [&str; 3] = ["EventScript", "Script", "ScriptResRefID"];

/// The object's script resref, or `None` if it has none.
pub(crate) fn script(gff: &Struct<'_>) -> Result<Option<String>> {
    let mut script = None;
    for label in SCRIPT_FIELDS {
        if let Some(value) = gff.get_string(label)? {
            script = Some(value);
        }
    }
    Ok(script.filter(|s| !s.is_empty()))
}

/// The script resref in `label`, or `None` if the field is absent or empty.
pub(crate) fn named_script(gff: &Struct<'_>, label: &str) -> Result<Option<String>> {
    Ok(gff.get_string(label)?.filter(|s| !s.is_empty()))
}

/// `XPosition`, `YPosition`, `ZPosition`. Absent components are zero, as in C++.
pub(crate) fn position(gff: &Struct<'_>) -> Result<[f32; 3]> {
    Ok([
        double_or_zero(gff, "XPosition")?,
        double_or_zero(gff, "YPosition")?,
        double_or_zero(gff, "ZPosition")?,
    ])
}

/// Quaternion `[x, y, z, w]` from `XOrientation` .. `WOrientation`. Absent components are zero.
///
/// C++ converts `w` to an axis angle (`acos(w) * 2`) when it places the object. The raw
/// quaternion is kept here, and the conversion is left to the renderer.
pub(crate) fn orientation(gff: &Struct<'_>) -> Result<[f32; 4]> {
    Ok([
        double_or_zero(gff, "XOrientation")?,
        double_or_zero(gff, "YOrientation")?,
        double_or_zero(gff, "ZOrientation")?,
        double_or_zero(gff, "WOrientation")?,
    ])
}

/// A localized string field. Absent fields give an empty string.
pub(crate) fn locstring(gff: &Struct<'_>, label: &str) -> LocString {
    match gff.get_locstring(label) {
        Some(ls) => LocString {
            str_ref: ls.str_ref,
            strings: ls.strings.clone(),
        },
        None => LocString::new(),
    }
}

fn double_or_zero(gff: &Struct<'_>, label: &str) -> Result<f32> {
    Ok(gff.get_double(label)?.unwrap_or(0.0) as f32)
}
