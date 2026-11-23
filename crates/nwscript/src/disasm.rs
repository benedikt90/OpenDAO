//! Text disassembler for NCS files, used by the tools crate.

use std::fmt::Write;

use crate::ncs::{decode, ty, Constant, Instruction, Ncs, Operands, ENTRY_OFFSET};

/// Disassemble a whole NCS file, one instruction per line, prefixed with its
/// byte offset. A header or decode error is written inline as a `;` comment
/// and ends the listing.
pub fn disassemble(bytes: &[u8]) -> String {
    let mut out = String::new();
    let ncs = match Ncs::parse(bytes) {
        Ok(ncs) => ncs,
        Err(e) => return format!("; error: {e}\n"),
    };
    let code = ncs.code();
    let _ = writeln!(out, "; NCS V1.0, {} bytes of code", code.len());

    let mut pc = ENTRY_OFFSET;
    while pc < code.len() {
        match decode(code, pc) {
            Ok(ins) => {
                let _ = writeln!(out, "{pc:06X}  {}", format_instruction(&ins));
                pc += ins.len;
            }
            Err(e) => {
                let _ = writeln!(out, "{pc:06X}  ; error: {}", e.root());
                break;
            }
        }
    }
    out
}

/// Name for a type byte, in the context of any opcode.
fn type_name(t: u8) -> String {
    let name = match t {
        ty::NONE => return String::new(),
        ty::DIRECT => "sp",
        ty::INT => "int",
        ty::FLOAT => "float",
        ty::STRING => "string",
        ty::OBJECT => "object",
        t if (ty::ENGINE0..=ty::ENGINE5).contains(&t) => {
            return format!("engine{}", t - ty::ENGINE0)
        }
        ty::INT_INT => "int,int",
        ty::FLOAT_FLOAT => "float,float",
        ty::OBJECT_OBJECT => "object,object",
        ty::STRING_STRING => "string,string",
        ty::STRUCT_STRUCT => "struct,struct",
        ty::INT_FLOAT => "int,float",
        ty::FLOAT_INT => "float,int",
        ty::VECTOR_VECTOR => "vector,vector",
        ty::VECTOR_FLOAT => "vector,float",
        ty::FLOAT_VECTOR => "float,vector",
        ty::INT_ARRAY => "int[]",
        ty::FLOAT_ARRAY => "float[]",
        ty::STRING_ARRAY => "string[]",
        ty::OBJECT_ARRAY => "object[]",
        ty::RESOURCE_ARRAY => "resource[]",
        t if (ty::ENGINE0_ARRAY..=ty::ENGINE5_ARRAY).contains(&t) => {
            return format!("engine{}[]", t - ty::ENGINE0_ARRAY)
        }
        ty::RESOURCE => "resource",
        other => return format!("0x{other:02X}"),
    };
    name.to_owned()
}

fn format_constant(c: &Constant) -> String {
    match c {
        Constant::Int(v) => v.to_string(),
        Constant::Float(v) => format!("{v:?}"),
        Constant::String(v) => format!("{v:?}"),
        Constant::Object(raw) => format!("obj 0x{raw:08X}"),
    }
}

fn format_operands(ins: &Instruction) -> String {
    match &ins.operands {
        Operands::None => String::new(),
        Operands::Value(v) => {
            // Branches show their absolute target, which is easier to follow.
            if matches!(
                ins.opcode,
                crate::Opcode::Jmp | crate::Opcode::Jsr | crate::Opcode::Jz | crate::Opcode::Jnz
            ) {
                let target = ins.offset as i64 + i64::from(*v);
                format!("-> 0x{target:06X}")
            } else {
                v.to_string()
            }
        }
        Operands::Frame { offset, size } => format!("offset={offset} size={size}"),
        Operands::Constant(c) => format_constant(c),
        Operands::Action { routine, argc } => format!("routine={routine} argc={argc}"),
        Operands::Struct { size } => format!("size={size}"),
        Operands::Destruct {
            size,
            keep_offset,
            keep_size,
        } => format!("size={size} keep_offset={keep_offset} keep_size={keep_size}"),
        Operands::StoreState { bp_size, sp_size } => {
            format!("resume=+{} bp_size={bp_size} sp_size={sp_size}", ins.ty)
        }
    }
}

fn format_instruction(ins: &Instruction) -> String {
    // STORESTATE uses the type byte as a resume offset, not as a type.
    let t = if ins.opcode == crate::Opcode::StoreState {
        String::new()
    } else {
        type_name(ins.ty)
    };
    let operands = format_operands(ins);
    let mut line = format!("{:<13}", ins.opcode.name());
    if !t.is_empty() {
        let _ = write!(line, " {t:<12}");
    }
    if !operands.is_empty() {
        let _ = write!(line, " {operands}");
    }
    line.trim_end().to_owned()
}
