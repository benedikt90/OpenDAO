//! `tools gfx-as <name>`: disassemble the AVM1 ActionScript of a GFx movie.
//!
//! Every block of bytecode is printed: the root timeline's DoAction and DoInitAction blocks, the
//! clip actions of placed objects, and the timelines of the sprites. Constant pool strings are
//! resolved at the Push that uses them, and nested function, try and with bodies are indented.
//! Jump targets are offsets within the block that holds them.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{anyhow, Context, Result};
use aurora::dao::index_dao;
use aurora::filetype;
use flash::gfx::{Character, Control, Frame, Movie, Sprite};

/// Print the export names of a GFx movie, one per line (the linkage names `attachMovie` finds).
pub fn gfx_exports(name: &str, game_dir: &Path) -> Result<()> {
    let name = name.strip_suffix(".gfx").unwrap_or(name);
    let rm = index_dao(game_dir)?;
    let gfx = filetype::from_extension("gfx").context("the gfx file type is unknown")?;
    let data = rm
        .get(name, gfx)
        .with_context(|| format!("reading {name}.gfx"))?;
    let movie = Movie::parse_with_resolver(&data, &mut |import: &str| rm.get(import, gfx).ok())
        .map_err(|e| anyhow!("parsing {name}.gfx: {e:?}"))?;
    let mut names: Vec<&String> = movie.exports.keys().collect();
    names.sort();
    for export in names {
        println!("{export}");
    }
    let mut imports: Vec<&String> = movie.imports.keys().collect();
    imports.sort();
    for import in imports {
        println!("import {import}");
    }
    Ok(())
}

/// Print the timelines of a GFx movie without bytecode: for every sprite (with its export names) and
/// the root, each frame's placements (depth, character, instance name, class), removals and the
/// presence of frame actions and DoInitAction blocks. Only sprites whose export name or id contains
/// `filter` are shown (all, and the root, when it is empty).
pub fn gfx_timelines(name: &str, filter: &str, game_dir: &Path) -> Result<()> {
    let name = name.strip_suffix(".gfx").unwrap_or(name);
    let rm = index_dao(game_dir)?;
    let gfx = filetype::from_extension("gfx").context("the gfx file type is unknown")?;
    let data = rm
        .get(name, gfx)
        .with_context(|| format!("reading {name}.gfx"))?;
    let movie = Movie::parse_with_resolver(&data, &mut |import: &str| rm.get(import, gfx).ok())
        .map_err(|e| anyhow!("parsing {name}.gfx: {e:?}"))?;
    let exports: std::collections::HashMap<u16, &str> = movie
        .exports
        .iter()
        .map(|(n, id)| (*id, n.as_str()))
        .collect();
    let mut out = String::new();
    let describe = |id: u16| -> String {
        let kind = match movie.characters.get(&id) {
            Some(Character::Sprite(_)) => "sprite",
            Some(Character::Shape(_)) => "shape",
            Some(Character::EditText(_)) => "text",
            Some(Character::Font(_)) => "font",
            Some(Character::ExternalImage(_)) => "image",
            None => "?",
        };
        match exports.get(&id) {
            Some(export) => format!("{kind} {id} [{export}]"),
            None => format!("{kind} {id}"),
        }
    };
    let mut dump = |owner: &str, frames: &[Frame]| -> Result<()> {
        writeln!(out, "{owner}: {} frames", frames.len())?;
        for (index, frame) in frames.iter().enumerate() {
            let mut line = String::new();
            for label in &frame.labels {
                write!(line, " label={label}")?;
            }
            for init in &frame.init_actions {
                write!(line, " INIT(sprite {})", init.sprite_id)?;
            }
            for control in &frame.controls {
                match control {
                    Control::PlaceObject(p) => {
                        write!(
                            line,
                            " {}place d{}",
                            if p.has_move { "move-" } else { "" },
                            p.depth
                        )?;
                        if let Some(id) = p.character_id {
                            write!(line, " {}", describe(id))?;
                        }
                        if let Some(n) = &p.name {
                            write!(line, " name={n}")?;
                        }
                        if let Some(c) = &p.class_name {
                            write!(line, " class={c}")?;
                        }
                        if !p.clip_actions.is_empty() {
                            write!(line, " clipactions={}", p.clip_actions.len())?;
                        }
                        line.push(';');
                    }
                    Control::RemoveObject(r) => write!(line, " remove d{};", r.depth)?,
                    Control::DoAction(_) => line.push_str(" DOACTION;"),
                }
            }
            if !line.is_empty() {
                writeln!(out, "  f{index}:{line}")?;
            }
        }
        Ok(())
    };
    if filter.is_empty() {
        dump("root", &movie.timeline)?;
    }
    let mut sprites: Vec<(u16, &Sprite)> = movie
        .characters
        .iter()
        .filter_map(|(id, c)| match c {
            Character::Sprite(s) => Some((*id, s)),
            _ => None,
        })
        .collect();
    sprites.sort_by_key(|(id, _)| *id);
    for (id, sprite) in sprites {
        let label = describe(id);
        if filter.is_empty() || label.contains(filter) {
            dump(&label, &sprite.frames)?;
        }
    }
    print!("{out}");
    Ok(())
}

/// A decoding failure: the bytecode ends inside an action.
#[derive(Debug)]
struct Truncated;

type Decoded<T> = std::result::Result<T, Truncated>;

/// A body of bytecode, with the label it is printed under.
type Body<'a> = (&'a [u8], String);

/// Print the bytecode of every frame in the movie, then of every sprite.
pub fn gfx_as(name: &str, game_dir: &Path) -> Result<()> {
    print!("{}", gfx_as_text(name, game_dir)?);
    Ok(())
}

/// The disassembly `gfx_as` prints, as text (`gui_messages` reads the calls out of it).
pub fn gfx_as_text(name: &str, game_dir: &Path) -> Result<String> {
    let name = name.strip_suffix(".gfx").unwrap_or(name);
    let rm = index_dao(game_dir)?;
    let gfx = filetype::from_extension("gfx").context("the gfx file type is unknown")?;
    let data = rm
        .get(name, gfx)
        .with_context(|| format!("reading {name}.gfx"))?;
    let movie = Movie::parse_with_resolver(&data, &mut |import: &str| rm.get(import, gfx).ok())
        .map_err(|e| anyhow!("parsing {name}.gfx: {e:?}"))?;

    let mut out = String::new();
    writeln!(
        out,
        "# {name}.gfx: {} root frames, {} characters, {} exports",
        movie.timeline.len(),
        movie.characters.len(),
        movie.exports.len()
    )?;
    dump_frames(&mut out, "root", &movie.timeline)?;

    let mut sprites: Vec<(u16, &Sprite)> = movie
        .characters
        .iter()
        .filter_map(|(id, c)| match c {
            Character::Sprite(s) => Some((*id, s)),
            _ => None,
        })
        .collect();
    sprites.sort_by_key(|(id, _)| *id);
    for (id, sprite) in sprites {
        dump_frames(&mut out, &format!("sprite {id}"), &sprite.frames)?;
    }
    Ok(out)
}

fn dump_frames(out: &mut String, owner: &str, frames: &[Frame]) -> Result<()> {
    for (index, frame) in frames.iter().enumerate() {
        if !frame.labels.is_empty() {
            writeln!(out, "[{owner} frame {index}] labels {:?}", frame.labels)?;
        }
        for init in &frame.init_actions {
            writeln!(
                out,
                "[{owner} frame {index}] DoInitAction for sprite {}",
                init.sprite_id
            )?;
            dump_block(out, &init.actions, 1, &[])?;
        }
        for control in &frame.controls {
            match control {
                Control::DoAction(action) => {
                    writeln!(out, "[{owner} frame {index}] DoAction")?;
                    dump_block(out, &action.actions, 1, &[])?;
                }
                Control::PlaceObject(place) => {
                    for clip in &place.clip_actions {
                        writeln!(
                            out,
                            "[{owner} frame {index}] clip action on {:?} events {:#x} key {}",
                            place.name, clip.event_flags, clip.key_code
                        )?;
                        dump_block(out, &clip.actions, 1, &[])?;
                    }
                }
                Control::RemoveObject(_) => {}
            }
        }
    }
    Ok(())
}

/// Print one block of bytecode, indented by `depth`. `pool` is the constant pool in effect.
fn dump_block(out: &mut String, bytes: &[u8], depth: usize, pool: &[String]) -> Result<()> {
    let mut pool = pool.to_vec();
    dump_actions(out, bytes, depth, &mut pool)
}

fn dump_actions(
    out: &mut String,
    bytes: &[u8],
    depth: usize,
    pool: &mut Vec<String>,
) -> Result<()> {
    let indent = "    ".repeat(depth);
    let mut pos = 0;
    while pos < bytes.len() {
        let start = pos;
        let opcode = bytes[pos];
        pos += 1;
        if opcode == 0x00 {
            writeln!(out, "{indent}{start:06x}  End")?;
            break;
        }
        let length = if opcode >= 0x80 {
            match bytes.get(pos..pos + 2) {
                Some(b) => {
                    pos += 2;
                    usize::from(u16::from_le_bytes([b[0], b[1]]))
                }
                None => {
                    writeln!(out, "{indent}{start:06x}  <truncated length>")?;
                    break;
                }
            }
        } else {
            0
        };
        let end = pos + length;
        let Some(payload) = bytes.get(pos..end) else {
            writeln!(
                out,
                "{indent}{start:06x}  <action {opcode:#04x} runs past the block>"
            )?;
            break;
        };
        let mut c = Cursor {
            data: payload,
            pos: 0,
        };
        let mut line = format!("{indent}{start:06x}  {}", mnemonic(opcode));
        // Some actions have their bodies after the record, not inside its length
        let tail = bytes.get(end..).unwrap_or_default();
        match describe(opcode, &mut c, end, tail, pool, &mut line) {
            Ok((consumed, nested)) => {
                writeln!(out, "{line}")?;
                for (body, label) in nested {
                    writeln!(out, "{indent}    {label}")?;
                    let mut body_pool = pool.clone();
                    dump_actions(out, body, depth + 2, &mut body_pool)?;
                }
                pos = end + consumed;
            }
            Err(Truncated) => {
                writeln!(out, "{line} <truncated>")?;
                pos = end;
            }
        }
    }
    Ok(())
}

/// Read the action's operands into `line`. `tail` is the bytecode after the record, where the
/// bodies of function, try and with actions are. Returns how many bytes of `tail` the bodies take,
/// and the nested blocks to print after the line, each with a label. Constant pool actions replace
/// `pool`.
fn describe<'a>(
    opcode: u8,
    c: &mut Cursor<'a>,
    end: usize,
    tail: &'a [u8],
    pool: &mut Vec<String>,
    line: &mut String,
) -> Decoded<(usize, Vec<Body<'a>>)> {
    let mut nested = Vec::new();
    let mut consumed = 0;
    match opcode {
        0x81 => write_args(line, &[format!("frame {}", c.u16()?)]),
        0x83 => {
            let url = c.cstr()?;
            let target = c.cstr()?;
            write_args(line, &[format!("{url:?}"), format!("{target:?}")]);
        }
        0x87 => write_args(line, &[format!("r{}", c.u8()?)]),
        0x88 => {
            let count = c.u16()?;
            pool.clear();
            for _ in 0..count {
                pool.push(c.cstr()?);
            }
            let strings: Vec<String> = pool.iter().map(|s| format!("{s:?}")).collect();
            write_args(line, &[format!("[{}]", strings.join(", "))]);
        }
        0x8A => {
            let frame = c.u16()?;
            let skip = c.u8()?;
            write_args(line, &[format!("frame {frame}"), format!("skip {skip}")]);
        }
        0x8B => write_args(line, &[format!("{:?}", c.cstr()?)]),
        0x8C => write_args(line, &[format!("{:?}", c.cstr()?)]),
        0x8D => write_args(line, &[format!("skip {}", c.u8()?)]),
        0x8E => {
            let name = c.cstr()?;
            let count = c.u16()?;
            let registers = c.u8()?;
            let flags = c.u16()?;
            let mut params = Vec::new();
            for _ in 0..count {
                let reg = c.u8()?;
                params.push(format!("r{reg} {}", c.cstr()?));
            }
            let body_len = usize::from(c.u16()?);
            write_args(
                line,
                &[
                    format!("{name:?}"),
                    format!("({})", params.join(", ")),
                    format!("regs {registers} flags {flags:#x}"),
                ],
            );
            nested.push((body(tail, 0, body_len)?, "function body".to_string()));
            consumed = body_len;
        }
        0x8F => {
            let flags = c.u8()?;
            let try_len = usize::from(c.u16()?);
            let catch_len = usize::from(c.u16()?);
            let finally_len = usize::from(c.u16()?);
            let catch = if flags & 0x04 != 0 {
                format!("catch in r{}", c.u8()?)
            } else {
                format!("catch {:?}", c.cstr()?)
            };
            write_args(line, &[catch]);
            nested.push((body(tail, 0, try_len)?, "try".to_string()));
            if flags & 0x01 != 0 {
                nested.push((body(tail, try_len, catch_len)?, "catch".to_string()));
            }
            if flags & 0x02 != 0 {
                nested.push((
                    body(tail, try_len + catch_len, finally_len)?,
                    "finally".to_string(),
                ));
            }
            consumed = try_len + catch_len + finally_len;
        }
        0x94 => {
            let body_len = usize::from(c.u16()?);
            nested.push((body(tail, 0, body_len)?, "with".to_string()));
            consumed = body_len;
        }
        0x96 => {
            let mut values = Vec::new();
            while c.pos < c.data.len() {
                values.push(push_value(c, pool)?);
            }
            write_args(line, &values);
        }
        0x99 | 0x9D => {
            let offset = i64::from(c.i16()?);
            let target = end as i64 + offset;
            write_args(line, &[format!("-> {target:06x}")]);
        }
        0x9A => write_args(line, &[format!("method {}", c.u8()?)]),
        0x9B => {
            let name = c.cstr()?;
            let count = c.u16()?;
            let mut params = Vec::new();
            for _ in 0..count {
                params.push(c.cstr()?);
            }
            let body_len = usize::from(c.u16()?);
            write_args(
                line,
                &[format!("{name:?}"), format!("({})", params.join(", "))],
            );
            nested.push((body(tail, 0, body_len)?, "function body".to_string()));
            consumed = body_len;
        }
        0x9F => {
            let flags = c.u8()?;
            let mut args = vec![format!("flags {flags:#x}")];
            if flags & 0x02 != 0 {
                args.push(format!("bias {}", c.u16()?));
            }
            write_args(line, &args);
        }
        _ => {}
    }
    Ok((consumed, nested))
}

/// `len` bytes of a body that starts `offset` bytes into `tail`.
fn body(tail: &[u8], offset: usize, len: usize) -> Decoded<&[u8]> {
    tail.get(offset..offset + len).ok_or(Truncated)
}

/// One Push operand: its type and value, with constant pool references resolved.
fn push_value(c: &mut Cursor, pool: &[String]) -> Decoded<String> {
    Ok(match c.u8()? {
        0 => format!("{:?}", c.cstr()?),
        1 => format!("float {}", f32::from_bits(c.u32()?)),
        2 => "null".to_string(),
        3 => "undefined".to_string(),
        4 => format!("r{}", c.u8()?),
        5 => format!("bool {}", c.u8()? != 0),
        6 => {
            let high = u64::from(c.u32()?);
            let low = u64::from(c.u32()?);
            format!("double {}", f64::from_bits((high << 32) | low))
        }
        7 => format!("int {}", c.u32()? as i32),
        8 => const_ref(usize::from(c.u8()?), pool),
        9 => const_ref(usize::from(c.u16()?), pool),
        t => format!("<push type {t}>"),
    })
}

fn const_ref(index: usize, pool: &[String]) -> String {
    match pool.get(index) {
        Some(s) => format!("{s:?}"),
        None => format!("const[{index}]?"),
    }
}

fn write_args(line: &mut String, args: &[String]) {
    if !args.is_empty() {
        line.push_str("  ");
        line.push_str(&args.join(", "));
    }
}

/// The name of an action, as the Adobe documentation spells it.
fn mnemonic(opcode: u8) -> String {
    let name = match opcode {
        0x04 => "NextFrame",
        0x05 => "PreviousFrame",
        0x06 => "Play",
        0x07 => "Stop",
        0x08 => "ToggleQuality",
        0x09 => "StopSounds",
        0x0A => "Add",
        0x0B => "Subtract",
        0x0C => "Multiply",
        0x0D => "Divide",
        0x0E => "Equals",
        0x0F => "Less",
        0x10 => "And",
        0x11 => "Or",
        0x12 => "Not",
        0x13 => "StringEquals",
        0x14 => "StringLength",
        0x15 => "StringExtract",
        0x17 => "Pop",
        0x18 => "ToInteger",
        0x1C => "GetVariable",
        0x1D => "SetVariable",
        0x20 => "SetTarget2",
        0x21 => "StringAdd",
        0x22 => "GetProperty",
        0x23 => "SetProperty",
        0x24 => "CloneSprite",
        0x25 => "RemoveSprite",
        0x26 => "Trace",
        0x27 => "StartDrag",
        0x28 => "EndDrag",
        0x29 => "StringLess",
        0x2A => "Throw",
        0x2B => "CastOp",
        0x2C => "ImplementsOp",
        0x30 => "RandomNumber",
        0x31 => "MBStringLength",
        0x32 => "CharToAscii",
        0x33 => "AsciiToChar",
        0x34 => "GetTime",
        0x35 => "MBStringExtract",
        0x36 => "MBCharToAscii",
        0x37 => "MBAsciiToChar",
        0x3A => "Delete",
        0x3B => "Delete2",
        0x3C => "DefineLocal",
        0x3D => "CallFunction",
        0x3E => "Return",
        0x3F => "Modulo",
        0x40 => "NewObject",
        0x41 => "DefineLocal2",
        0x42 => "InitArray",
        0x43 => "InitObject",
        0x44 => "TypeOf",
        0x45 => "TargetPath",
        0x46 => "Enumerate",
        0x47 => "Add2",
        0x48 => "Less2",
        0x49 => "Equals2",
        0x4A => "ToNumber",
        0x4B => "ToString",
        0x4C => "PushDuplicate",
        0x4D => "StackSwap",
        0x4E => "GetMember",
        0x4F => "SetMember",
        0x50 => "Increment",
        0x51 => "Decrement",
        0x52 => "CallMethod",
        0x53 => "NewMethod",
        0x54 => "InstanceOf",
        0x55 => "Enumerate2",
        0x60 => "BitAnd",
        0x61 => "BitOr",
        0x62 => "BitXor",
        0x63 => "BitLShift",
        0x64 => "BitRShift",
        0x65 => "BitURShift",
        0x66 => "StrictEquals",
        0x67 => "Greater",
        0x68 => "StringGreater",
        0x69 => "Extends",
        0x81 => "GotoFrame",
        0x83 => "GetURL",
        0x87 => "StoreRegister",
        0x88 => "ConstantPool",
        0x8A => "WaitForFrame",
        0x8B => "SetTarget",
        0x8C => "GotoLabel",
        0x8D => "WaitForFrame2",
        0x8E => "DefineFunction2",
        0x8F => "Try",
        0x94 => "With",
        0x96 => "Push",
        0x99 => "Jump",
        0x9A => "GetURL2",
        0x9B => "DefineFunction",
        0x9D => "If",
        0x9E => "Call",
        0x9F => "GotoFrame2",
        _ => return format!("Unknown({opcode:#04x})"),
    };
    name.to_string()
}

/// A reader over one action's payload.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Decoded<&'a [u8]> {
        let slice = self.data.get(self.pos..self.pos + n).ok_or(Truncated)?;
        self.pos += n;
        Ok(slice)
    }

    fn u8(&mut self) -> Decoded<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Decoded<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn i16(&mut self) -> Decoded<i16> {
        Ok(self.u16()? as i16)
    }

    fn u32(&mut self) -> Decoded<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A zero-terminated string. Bytes are shown as Latin-1 characters.
    fn cstr(&mut self) -> Decoded<String> {
        let rest = self.data.get(self.pos..).ok_or(Truncated)?;
        let len = rest.iter().position(|&b| b == 0).ok_or(Truncated)?;
        let text: String = rest[..len].iter().map(|&b| char::from(b)).collect();
        self.pos += len + 1;
        Ok(text)
    }
}
