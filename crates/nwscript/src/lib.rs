//! NWScript (NCS) bytecode VM, engine-agnostic.
//!
//! - [`ncs`]: NCS V1.0 container parsing and the instruction decoder.
//! - [`variable`]: script values, [`ScriptState`] and [`VariableContainer`].
//! - [`vm`]: the stack machine, [`Vm`], and the [`Host`] trait the engine implements.
//! - [`disasm`]: a text disassembler for tooling.

pub mod disasm;
pub mod ncs;
pub mod variable;
pub mod vm;

pub use disasm::disassemble;
pub use ncs::{decode, Constant, Instruction, Ncs, Opcode, Operands, ENTRY_OFFSET};
pub use variable::{
    new_array, ArrayRef, Engine, ObjectId, RefTarget, ScriptState, Type, Variable,
    VariableContainer,
};
pub use vm::{FunctionContext, Host, Signature, StaticSignature, Vm, DEFAULT_INSTRUCTION_LIMIT};

/// Everything that can go wrong parsing or running a script.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not an NCS file (bad magic)")]
    BadMagic,
    #[error("unsupported NCS version {0:?}")]
    UnsupportedVersion(String),
    #[error("script size opcode is 0x{0:02X}, expected 0x42")]
    BadSizeOpcode(u8),
    #[error("declared script size {declared} does not fit in {actual} bytes")]
    BadSize { declared: usize, actual: usize },
    #[error("unexpected end of script")]
    Truncated,
    #[error("illegal opcode 0x{0:02X}")]
    IllegalOpcode(u8),
    #[error("{opcode} does not take type 0x{ty:02X}")]
    IllegalType { opcode: &'static str, ty: u8 },
    #[error("{0} is not supported by this VM")]
    Unsupported(&'static str),
    #[error("stack underflow")]
    StackUnderflow,
    #[error("stack overflow")]
    StackOverflow,
    #[error("illegal stack offset {0}")]
    BadStackOffset(i32),
    #[error("stack offset {0} is outside the stack")]
    StackRange(i32),
    #[error("expected {expected:?}, found {found:?}")]
    TypeMismatch { expected: Type, found: Type },
    #[error("jump target {0} is outside the script")]
    JumpOutOfRange(i64),
    #[error("division by zero")]
    DivideByZero,
    #[error("integer quotient overflow")]
    QuotientOverflow,
    #[error("modulus by zero")]
    ModulusByZero,
    #[error("modulus with a negative operand")]
    ModulusNegative,
    #[error("array index {index} out of range (length {len})")]
    ArrayIndex { index: i32, len: usize },
    #[error("array element type does not match")]
    ArrayTypeMismatch,
    #[error("illegal object id 0x{0:08X}")]
    IllegalObject(u32),
    #[error("unknown ACTION routine {0}")]
    UnknownRoutine(u16),
    #[error("{name}: {given} arguments passed, expected {min} to {max}")]
    ArgCount {
        name: String,
        given: usize,
        min: usize,
        max: usize,
    },
    #[error("invalid signature for {0}")]
    BadSignature(String),
    #[error("ACTION takes a script state but none was stored")]
    NoStoredState,
    #[error("reference points at a value that no longer exists")]
    DanglingReference,
    #[error("instruction limit of {0} exceeded")]
    InstructionLimit(u64),
    #[error("cannot serialise {0}")]
    Unserializable(&'static str),
    #[error("malformed script state")]
    BadState,
    /// Raised by a [`Host`] to abort the script with a message.
    #[error("{0}")]
    Host(String),
    /// An error annotated with the byte offset of the instruction that raised it.
    #[error("at 0x{offset:06X}: {source}")]
    At {
        offset: usize,
        #[source]
        source: Box<Error>,
    },
}

impl Error {
    /// Attach the instruction offset to an error.
    pub fn at(self, offset: usize) -> Error {
        Error::At {
            offset,
            source: Box::new(self),
        }
    }

    /// The underlying error, without offset annotations.
    pub fn root(&self) -> &Error {
        match self {
            Error::At { source, .. } => source.root(),
            other => other,
        }
    }
}
