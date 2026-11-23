//! NCS bytecode: the file container, the opcode table and an instruction
//! decoder shared by the VM and the disassembler.
//!
//! Layout (big-endian throughout): `"NCS "`, `"V1.0"`, `0x42`, a u32 total
//! size, then the program. Every instruction starts with an opcode byte and a
//! type byte, followed by operands whose shape depends on the opcode.

use byteorder::{BigEndian, ByteOrder};

use crate::variable::ScriptState;
use crate::Error;

/// Offset of the first instruction: 8 byte header, 1 byte size opcode, 4 byte size.
pub const ENTRY_OFFSET: usize = 13;

/// Type-byte values. The meaning of the type byte depends on the opcode.
pub mod ty {
    pub const NONE: u8 = 0;
    pub const DIRECT: u8 = 1;
    pub const INT: u8 = 3;
    pub const FLOAT: u8 = 4;
    pub const STRING: u8 = 5;
    pub const OBJECT: u8 = 6;
    /// Engine types 0..=5 (DA: event, location, command, effect, itemproperty, player).
    pub const ENGINE0: u8 = 16;
    pub const ENGINE5: u8 = 21;

    pub const INT_INT: u8 = 32;
    pub const FLOAT_FLOAT: u8 = 33;
    pub const OBJECT_OBJECT: u8 = 34;
    pub const STRING_STRING: u8 = 35;
    pub const STRUCT_STRUCT: u8 = 36;
    pub const INT_FLOAT: u8 = 37;
    pub const FLOAT_INT: u8 = 38;
    pub const VECTOR_VECTOR: u8 = 58;
    pub const VECTOR_FLOAT: u8 = 59;
    pub const FLOAT_VECTOR: u8 = 60;

    pub const INT_ARRAY: u8 = 64;
    pub const FLOAT_ARRAY: u8 = 65;
    pub const STRING_ARRAY: u8 = 66;
    pub const OBJECT_ARRAY: u8 = 67;
    pub const RESOURCE_ARRAY: u8 = 68;
    pub const ENGINE0_ARRAY: u8 = 80;
    pub const ENGINE5_ARRAY: u8 = 85;

    /// CONST string literal with a 16-bit length prefix.
    pub const RESOURCE: u8 = 96;
}

/// NCS opcodes. Opcodes 0x1C (STORESTATEALL) and anything not listed are
/// rejected by [`decode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opcode {
    Nop,
    CpDownSp,
    RsAdd,
    CpTopSp,
    Const,
    Action,
    LogAnd,
    LogOr,
    IncOr,
    ExcOr,
    BoolAnd,
    Equal,
    NotEqual,
    Geq,
    Gt,
    Lt,
    Leq,
    ShLeft,
    ShRight,
    UShRight,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Neg,
    Comp,
    MovSp,
    StoreStateAll,
    Jmp,
    Jsr,
    Jz,
    Retn,
    Destruct,
    Not,
    DecSp,
    IncSp,
    Jnz,
    CpDownBp,
    CpTopBp,
    DecBp,
    IncBp,
    SaveBp,
    RestoreBp,
    StoreState,
    WriteArray,
    ReadArray,
    GetRef,
    GetRefArray,
}

impl Opcode {
    /// Map an opcode byte. 0x2D is a second NOP slot in the original tables.
    pub fn from_byte(byte: u8) -> Option<Opcode> {
        use Opcode::*;
        Some(match byte {
            0x00 | 0x2D => Nop,
            0x01 => CpDownSp,
            0x02 => RsAdd,
            0x03 => CpTopSp,
            0x04 => Const,
            0x05 => Action,
            0x06 => LogAnd,
            0x07 => LogOr,
            0x08 => IncOr,
            0x09 => ExcOr,
            0x0A => BoolAnd,
            0x0B => Equal,
            0x0C => NotEqual,
            0x0D => Geq,
            0x0E => Gt,
            0x0F => Lt,
            0x10 => Leq,
            0x11 => ShLeft,
            0x12 => ShRight,
            0x13 => UShRight,
            0x14 => Add,
            0x15 => Sub,
            0x16 => Mul,
            0x17 => Div,
            0x18 => Mod,
            0x19 => Neg,
            0x1A => Comp,
            0x1B => MovSp,
            0x1C => StoreStateAll,
            0x1D => Jmp,
            0x1E => Jsr,
            0x1F => Jz,
            0x20 => Retn,
            0x21 => Destruct,
            0x22 => Not,
            0x23 => DecSp,
            0x24 => IncSp,
            0x25 => Jnz,
            0x26 => CpDownBp,
            0x27 => CpTopBp,
            0x28 => DecBp,
            0x29 => IncBp,
            0x2A => SaveBp,
            0x2B => RestoreBp,
            0x2C => StoreState,
            0x30 => WriteArray,
            0x32 => ReadArray,
            0x37 => GetRef,
            0x39 => GetRefArray,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        use Opcode::*;
        match self {
            Nop => "NOP",
            CpDownSp => "CPDOWNSP",
            RsAdd => "RSADD",
            CpTopSp => "CPTOPSP",
            Const => "CONST",
            Action => "ACTION",
            LogAnd => "LOGAND",
            LogOr => "LOGOR",
            IncOr => "INCOR",
            ExcOr => "EXCOR",
            BoolAnd => "BOOLAND",
            Equal => "EQUAL",
            NotEqual => "NEQUAL",
            Geq => "GEQ",
            Gt => "GT",
            Lt => "LT",
            Leq => "LEQ",
            ShLeft => "SHLEFT",
            ShRight => "SHRIGHT",
            UShRight => "USHRIGHT",
            Add => "ADD",
            Sub => "SUB",
            Mul => "MUL",
            Div => "DIV",
            Mod => "MOD",
            Neg => "NEG",
            Comp => "COMP",
            MovSp => "MOVSP",
            StoreStateAll => "STORESTATEALL",
            Jmp => "JMP",
            Jsr => "JSR",
            Jz => "JZ",
            Retn => "RETN",
            Destruct => "DESTRUCT",
            Not => "NOT",
            DecSp => "DECSP",
            IncSp => "INCSP",
            Jnz => "JNZ",
            CpDownBp => "CPDOWNBP",
            CpTopBp => "CPTOPBP",
            DecBp => "DECBP",
            IncBp => "INCBP",
            SaveBp => "SAVEBP",
            RestoreBp => "RESTOREBP",
            StoreState => "STORESTATE",
            WriteArray => "WRITEARRAY",
            ReadArray => "READARRAY",
            GetRef => "GETREF",
            GetRefArray => "GETREFARRAY",
        }
    }
}

/// A CONST literal.
#[derive(Clone, Debug, PartialEq)]
pub enum Constant {
    Int(i32),
    Float(f32),
    /// Bytes mapped one-to-one to chars (Latin-1).
    String(String),
    /// Raw object id as stored in the bytecode; the VM resolves 0 to OBJECT_SELF.
    Object(u32),
}

/// Decoded operands. The variant is fixed by the opcode, except that
/// EQUAL/NEQUAL carry a size only for STRUCT_STRUCT.
#[derive(Clone, Debug, PartialEq)]
pub enum Operands {
    None,
    /// Jump offsets (relative to the instruction start), MOVSP amounts and
    /// DECSP/INCSP/DECBP/INCBP stack offsets.
    Value(i32),
    /// CPDOWN/CPTOP SP/BP, READ/WRITEARRAY, GETREF(ARRAY): a frame offset and byte count.
    Frame {
        offset: i32,
        size: i16,
    },
    Constant(Constant),
    Action {
        routine: u16,
        argc: u8,
    },
    /// Byte size of a struct compared by EQUAL/NEQUAL.
    Struct {
        size: u16,
    },
    Destruct {
        size: i16,
        keep_offset: i16,
        keep_size: i16,
    },
    /// STORESTATE: byte sizes of the saved BP and SP regions. The resume
    /// offset is the instruction's type byte.
    StoreState {
        bp_size: u32,
        sp_size: u32,
    },
}

/// One decoded instruction.
#[derive(Clone, Debug, PartialEq)]
pub struct Instruction {
    /// Byte offset of the instruction in the code.
    pub offset: usize,
    /// Encoded length in bytes.
    pub len: usize,
    pub opcode: Opcode,
    pub ty: u8,
    pub operands: Operands,
}

/// A parsed NCS file. Holds the program bytes only.
#[derive(Clone, Debug)]
pub struct Ncs {
    code: Vec<u8>,
}

impl Ncs {
    /// Parse an NCS V1.0 file. The declared size bounds the program; bytes
    /// after it are ignored.
    pub fn parse(bytes: &[u8]) -> Result<Ncs, Error> {
        if bytes.len() < ENTRY_OFFSET {
            return Err(Error::Truncated);
        }
        if &bytes[0..4] != b"NCS " {
            return Err(Error::BadMagic);
        }
        if &bytes[4..8] != b"V1.0" {
            return Err(Error::UnsupportedVersion(
                String::from_utf8_lossy(&bytes[4..8]).into_owned(),
            ));
        }
        if bytes[8] != 0x42 {
            return Err(Error::BadSizeOpcode(bytes[8]));
        }
        let declared = BigEndian::read_u32(&bytes[9..13]) as usize;
        if declared < ENTRY_OFFSET || declared > bytes.len() {
            return Err(Error::BadSize {
                declared,
                actual: bytes.len(),
            });
        }
        Ok(Ncs {
            code: bytes[..declared].to_vec(),
        })
    }

    /// The program bytes, from the start of the file to the declared end.
    pub fn code(&self) -> &[u8] {
        &self.code
    }

    /// The state that starts a script from its entry point.
    pub fn entry_state() -> ScriptState {
        ScriptState {
            offset: ENTRY_OFFSET as u32,
            ..ScriptState::default()
        }
    }
}

struct Reader<'a> {
    code: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&end| end <= self.code.len())
            .ok_or(Error::Truncated)?;
        let slice = &self.code[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, Error> {
        Ok(BigEndian::read_u16(self.bytes(2)?))
    }

    fn i16(&mut self) -> Result<i16, Error> {
        Ok(BigEndian::read_i16(self.bytes(2)?))
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(BigEndian::read_u32(self.bytes(4)?))
    }

    fn i32(&mut self) -> Result<i32, Error> {
        Ok(BigEndian::read_i32(self.bytes(4)?))
    }

    fn f32(&mut self) -> Result<f32, Error> {
        Ok(BigEndian::read_f32(self.bytes(4)?))
    }
}

/// Decode the instruction starting at `offset`.
///
/// Errors carry the instruction offset via [`Error::At`].
pub fn decode(code: &[u8], offset: usize) -> Result<Instruction, Error> {
    decode_inner(code, offset).map_err(|e| e.at(offset))
}

fn decode_inner(code: &[u8], offset: usize) -> Result<Instruction, Error> {
    let mut r = Reader { code, pos: offset };
    let opcode_byte = r.u8()?;
    let ty = r.u8()?;
    let opcode = Opcode::from_byte(opcode_byte).ok_or(Error::IllegalOpcode(opcode_byte))?;

    let operands = match opcode {
        Opcode::StoreStateAll => return Err(Error::Unsupported(opcode.name())),
        Opcode::CpDownSp
        | Opcode::CpTopSp
        | Opcode::CpDownBp
        | Opcode::CpTopBp
        | Opcode::WriteArray
        | Opcode::ReadArray
        | Opcode::GetRef
        | Opcode::GetRefArray => Operands::Frame {
            offset: r.i32()?,
            size: r.i16()?,
        },
        Opcode::Const => Operands::Constant(match ty {
            ty::INT => Constant::Int(r.i32()?),
            ty::FLOAT => Constant::Float(r.f32()?),
            ty::STRING | ty::RESOURCE => {
                let len = r.u16()? as usize;
                Constant::String(r.bytes(len)?.iter().map(|&b| char::from(b)).collect())
            }
            ty::OBJECT => Constant::Object(r.u32()?),
            _ => {
                return Err(Error::IllegalType {
                    opcode: opcode.name(),
                    ty,
                })
            }
        }),
        Opcode::Action => Operands::Action {
            routine: r.u16()?,
            argc: r.u8()?,
        },
        Opcode::Equal | Opcode::NotEqual if ty == ty::STRUCT_STRUCT => {
            Operands::Struct { size: r.u16()? }
        }
        Opcode::MovSp
        | Opcode::Jmp
        | Opcode::Jsr
        | Opcode::Jz
        | Opcode::Jnz
        | Opcode::DecSp
        | Opcode::IncSp
        | Opcode::DecBp
        | Opcode::IncBp => Operands::Value(r.i32()?),
        Opcode::Destruct => Operands::Destruct {
            size: r.i16()?,
            keep_offset: r.i16()?,
            keep_size: r.i16()?,
        },
        Opcode::StoreState => Operands::StoreState {
            bp_size: r.u32()?,
            sp_size: r.u32()?,
        },
        _ => Operands::None,
    };

    Ok(Instruction {
        offset,
        len: r.pos - offset,
        opcode,
        ty,
        operands,
    })
}
