//! The NCS stack machine: execution state, ACTION dispatch and the host interface.
//!
//! Stack offsets follow the C++ `NCSStack` convention: an offset is a negative
//! byte distance from the stack pointer (`-4` is the top slot), and the base
//! pointer works the same way from its own position.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::ncs::{decode, ty, Constant, Instruction, Ncs, Opcode, Operands};
use crate::variable::{ObjectId, RefTarget, ScriptState, Type, Variable, VariableContainer};
use crate::Error;

/// Default cap on executed instructions per [`Vm::run`].
pub const DEFAULT_INSTRUCTION_LIMIT: u64 = 10_000_000;

/// Hard cap on stack slots, so a corrupt offset cannot exhaust memory.
const MAX_STACK_SLOTS: usize = 1 << 20;

/// Hard cap on array length, for the same reason.
const MAX_ARRAY_LEN: usize = 1 << 20;

/// The signature of an ACTION routine: return type, parameter types, and
/// default values for the trailing parameters.
#[derive(Clone, Debug)]
pub struct Signature {
    pub name: String,
    pub ret: Type,
    pub params: Vec<Type>,
    /// Defaults for the last `defaults.len()` parameters. Each must match its
    /// parameter's type (or the parameter must be `Type::Any`).
    pub defaults: Vec<Variable>,
}

impl Signature {
    pub fn new(name: impl Into<String>, ret: Type, params: Vec<Type>) -> Self {
        Signature {
            name: name.into(),
            ret,
            params,
            defaults: Vec::new(),
        }
    }

    pub fn with_defaults(mut self, defaults: Vec<Variable>) -> Self {
        self.defaults = defaults;
        self
    }

    fn validate(&self) -> Result<(), Error> {
        let bad = || Error::BadSignature(self.name.clone());
        if self.defaults.len() > self.params.len() {
            return Err(bad());
        }
        if matches!(self.ret, Type::Any | Type::Reference | Type::ScriptState) {
            return Err(bad());
        }
        if self.params.contains(&Type::Void) {
            return Err(bad());
        }
        let first_default = self.params.len() - self.defaults.len();
        for (param, default) in self.params[first_default..].iter().zip(&self.defaults) {
            if *param != Type::Any && default.type_of() != *param {
                return Err(bad());
            }
        }
        Ok(())
    }

    fn min_args(&self) -> usize {
        self.params.len() - self.defaults.len()
    }
}

/// What an ACTION routine sees: its arguments, a slot for its result, and the
/// calling context.
///
/// `params[i]` is argument `i` (argument 0 was on top of the stack). It starts
/// as the signature default, or zero for a parameter the script did not pass.
/// Reference parameters are in/out: `params[i]` holds the referenced value on
/// entry, and whatever the host leaves there is written back to the referenced
/// variable after the call.
pub struct FunctionContext<'a> {
    pub params: Vec<Variable>,
    /// How many arguments the script actually passed.
    pub params_specified: usize,
    /// The return value. Starts as the zero value of the declared return type;
    /// the host must set it to a value of that same type.
    pub ret: Variable,
    /// OBJECT_SELF of the running script.
    pub caller: ObjectId,
    /// The triggering object passed to [`Vm::run`].
    pub triggerer: ObjectId,
    /// Script variables that persist across runs.
    pub env: &'a mut VariableContainer,
}

/// A compiled-in ACTION signature. Its parameter and default types must already agree.
pub trait StaticSignature {
    fn name(&self) -> &str;
    fn return_type(&self) -> Type;
    fn parameters(&self) -> &[Type];
    fn minimum_args(&self) -> usize;
    fn append_defaults(&self, specified: usize, params: &mut Vec<Variable>);
}

impl StaticSignature for Signature {
    fn name(&self) -> &str {
        &self.name
    }
    fn return_type(&self) -> Type {
        self.ret
    }
    fn parameters(&self) -> &[Type] {
        &self.params
    }
    fn minimum_args(&self) -> usize {
        self.min_args()
    }
    fn append_defaults(&self, specified: usize, params: &mut Vec<Variable>) {
        params.extend(self.defaults[specified - self.min_args()..].iter().cloned());
    }
}

/// The engine side of the VM: which ACTION routines exist, and their behaviour.
pub trait Host {
    /// The signature of ACTION routine `routine`, or `None` if it does not exist.
    fn signature(&self, routine: u16) -> Option<Signature>;

    /// An immutable signature that can be reused across ACTION calls.
    fn static_signature(&self, _routine: u16) -> Option<&'static dyn StaticSignature> {
        None
    }

    /// Run ACTION routine `routine`. Return an error to abort the script.
    fn call(&mut self, routine: u16, ctx: &mut FunctionContext<'_>) -> Result<(), Error>;

    /// A non-fatal fault the VM worked around, such as an out-of-range array read. The
    /// default ignores it.
    fn warning(&mut self, _message: &str) {}
}

/// A script VM bound to a host and its persistent environment.
pub struct Vm<H: Host> {
    host: H,
    env: VariableContainer,
    limit: Option<u64>,
    trace: Option<(usize, usize)>,
}

impl<H: Host> Vm<H> {
    pub fn new(host: H) -> Self {
        Vm {
            host,
            env: VariableContainer::default(),
            limit: Some(DEFAULT_INSTRUCTION_LIMIT),
            trace: None,
        }
    }

    /// Print every instruction whose byte offset is in `lo..=hi` to stderr, with the top six stack slots
    /// (debugging: the port's `DAO_NCS_PC` range, see `crate::events`). None turns it off.
    pub fn set_pc_trace(&mut self, range: Option<(usize, usize)>) {
        self.trace = range;
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    pub fn environment(&self) -> &VariableContainer {
        &self.env
    }

    pub fn environment_mut(&mut self) -> &mut VariableContainer {
        &mut self.env
    }

    /// Cap on instructions per run; `None` removes the cap.
    pub fn set_instruction_limit(&mut self, limit: Option<u64>) {
        self.limit = limit;
    }

    /// Run a script from its entry point to completion. Returns the value on
    /// top of the stack at the end, or `Void` if the stack is empty.
    pub fn run(
        &mut self,
        script: &Ncs,
        owner: ObjectId,
        triggerer: ObjectId,
    ) -> Result<Variable, Error> {
        self.run_from(script, &Ncs::entry_state(), owner, triggerer)
    }

    /// Resume a script from a saved [`ScriptState`], as produced by STORESTATE.
    pub fn run_from(
        &mut self,
        script: &Ncs,
        state: &ScriptState,
        owner: ObjectId,
        triggerer: ObjectId,
    ) -> Result<Variable, Error> {
        let mut machine = Machine {
            code: script.code(),
            host: &mut self.host,
            env: &mut self.env,
            owner,
            triggerer,
            pc: 0,
            stack: Stack::new(),
            calls: Vec::new(),
            stored: None,
            array_types: HashMap::new(),
            executed: 0,
            limit: self.limit,
            trace: self.trace,
        };
        machine.start(state)?;
        machine.execute()
    }
}

/// The value stack. `slots` is the backing store; `sp` and `bp` are indices
/// into it, -1 meaning "below the bottom". Popped slots keep their old value,
/// as in the C++ VM, so a later MOVSP that re-extends the stack reveals them.
struct Stack {
    slots: Vec<Variable>,
    sp: isize,
    bp: isize,
}

/// Convert a stack-pointer or base-pointer byte offset (<= 0, multiple of 4)
/// into an index.
fn offset_to_index(pos: i32) -> Result<isize, Error> {
    if pos > 0 || pos % 4 != 0 {
        return Err(Error::BadStackOffset(pos));
    }
    Ok((pos / -4) as isize - 1)
}

impl Stack {
    fn new() -> Self {
        Stack {
            slots: Vec::new(),
            sp: -1,
            bp: -1,
        }
    }

    fn push(&mut self, value: Variable) -> Result<(), Error> {
        let next = self.sp + 1;
        if next as usize >= MAX_STACK_SLOTS {
            return Err(Error::StackOverflow);
        }
        self.sp = next;
        let idx = next as usize;
        if idx < self.slots.len() {
            self.slots[idx] = value;
        } else {
            self.slots.push(value);
        }
        Ok(())
    }

    fn pop(&mut self) -> Result<Variable, Error> {
        if self.sp < 0 {
            return Err(Error::StackUnderflow);
        }
        let value = self.slots[self.sp as usize].clone();
        self.sp -= 1;
        Ok(value)
    }

    /// The top `n` slots, topmost first (debugging output).
    fn top_values(&self, n: usize) -> String {
        (0..n)
            .filter_map(|i| {
                let index = self.sp - i as isize;
                (index >= 0).then(|| format!("[{i}]{:?}", self.slots[index as usize]))
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn top(&self) -> Result<&Variable, Error> {
        if self.sp < 0 {
            return Err(Error::StackUnderflow);
        }
        Ok(&self.slots[self.sp as usize])
    }

    /// Index of the slot at `pos` bytes relative to `base`.
    fn index_at(&self, base: isize, pos: i32) -> Result<usize, Error> {
        if pos > -4 || pos % 4 != 0 {
            return Err(Error::BadStackOffset(pos));
        }
        let idx = base + 1 + (pos / 4) as isize;
        if idx < 0 || idx as usize >= self.slots.len() {
            return Err(Error::StackRange(pos));
        }
        Ok(idx as usize)
    }

    fn sp_index(&self, pos: i32) -> Result<usize, Error> {
        self.index_at(self.sp, pos)
    }

    fn bp_index(&self, pos: i32) -> Result<usize, Error> {
        self.index_at(self.bp, pos)
    }

    fn rel_sp(&self, pos: i32) -> Result<&Variable, Error> {
        Ok(&self.slots[self.sp_index(pos)?])
    }

    fn set_rel_sp(&mut self, pos: i32, value: Variable) -> Result<(), Error> {
        let idx = self.sp_index(pos)?;
        self.slots[idx] = value;
        Ok(())
    }

    fn rel_bp(&self, pos: i32) -> Result<&Variable, Error> {
        Ok(&self.slots[self.bp_index(pos)?])
    }

    fn set_rel_bp(&mut self, pos: i32, value: Variable) -> Result<(), Error> {
        let idx = self.bp_index(pos)?;
        self.slots[idx] = value;
        Ok(())
    }

    fn sp_offset(&self) -> i32 {
        ((self.sp + 1) * -4) as i32
    }

    fn bp_offset(&self) -> i32 {
        ((self.bp + 1) * -4) as i32
    }

    fn set_sp_offset(&mut self, pos: i32) -> Result<(), Error> {
        let sp = offset_to_index(pos)?;
        if sp >= MAX_STACK_SLOTS as isize {
            return Err(Error::StackOverflow);
        }
        if (self.slots.len() as isize) <= sp {
            self.slots.resize((sp + 1) as usize, Variable::Void);
        }
        self.sp = sp;
        Ok(())
    }

    fn set_bp_offset(&mut self, pos: i32) -> Result<(), Error> {
        self.bp = offset_to_index(pos)?;
        Ok(())
    }
}

/// A made-by-RSADD array's weak handle and element type.
type TypedArray = (Weak<RefCell<Vec<Variable>>>, Type);

/// Per-run execution state.
struct Machine<'a, H: Host> {
    code: &'a [u8],
    host: &'a mut H,
    env: &'a mut VariableContainer,
    owner: ObjectId,
    triggerer: ObjectId,
    pc: usize,
    stack: Stack,
    /// Return addresses pushed by JSR.
    calls: Vec<usize>,
    /// Set by STORESTATE, consumed by an ACTION with a `ScriptState` argument.
    stored: Option<ScriptState>,
    /// Element types of the arrays the script made with RSADD, by address. An empty array
    /// holds no element to ask, so READARRAY past its end needs this to push the right zero
    /// value. The `Weak` keeps the address from being reused while the entry exists.
    array_types: HashMap<usize, TypedArray>,
    executed: u64,
    limit: Option<u64>,
    trace: Option<(usize, usize)>,
}

fn expect_ty(ins: &Instruction, allowed: &[u8]) -> Result<(), Error> {
    if allowed.contains(&ins.ty) {
        Ok(())
    } else {
        Err(Error::IllegalType {
            opcode: ins.opcode.name(),
            ty: ins.ty,
        })
    }
}

fn frame_of(ins: &Instruction) -> (i32, i16) {
    match ins.operands {
        Operands::Frame { offset, size } => (offset, size),
        _ => unreachable!("decode produces Frame operands for {:?}", ins.opcode),
    }
}

fn value_of(ins: &Instruction) -> i32 {
    match ins.operands {
        Operands::Value(v) => v,
        _ => unreachable!("decode produces Value operands for {:?}", ins.opcode),
    }
}

fn checked_offset(base: i32, delta: i32) -> Result<i32, Error> {
    base.checked_add(delta).ok_or(Error::BadStackOffset(base))
}

/// Compare for the four ordering opcodes.
fn relate<T: PartialOrd>(op: Opcode, l: T, r: T) -> bool {
    match op {
        Opcode::Geq => l >= r,
        Opcode::Gt => l > r,
        Opcode::Lt => l < r,
        Opcode::Leq => l <= r,
        _ => unreachable!("not an ordering opcode: {op:?}"),
    }
}

impl<H: Host> Machine<'_, H> {
    fn start(&mut self, state: &ScriptState) -> Result<(), Error> {
        let offset = state.offset as usize;
        if offset > self.code.len() {
            return Err(Error::JumpOutOfRange(i64::from(state.offset)));
        }
        self.pc = offset;
        // Same layout as the saved frame: globals below BP, locals above it.
        for var in state.globals.iter().rev() {
            self.stack.push(var.clone())?;
        }
        self.stack.bp = self.stack.sp;
        for var in state.locals.iter().rev() {
            self.stack.push(var.clone())?;
        }
        Ok(())
    }

    fn execute(&mut self) -> Result<Variable, Error> {
        while self.pc < self.code.len() {
            let start = self.pc;
            if let Some(limit) = self.limit {
                if self.executed >= limit {
                    return Err(Error::InstructionLimit(limit).at(start));
                }
            }
            let ins = decode(self.code, start)?;
            if let Some((lo, hi)) = self.trace {
                if (lo..=hi).contains(&start) {
                    let top = self.stack.top_values(12);
                    eprintln!(
                        "NCS {start:06X} {:?} ty={} {:?} | sp={} top6: {top}",
                        ins.opcode, ins.ty, ins.operands, self.stack.sp
                    );
                }
            }
            self.executed += 1;
            self.pc = start + ins.len;
            self.exec(&ins).map_err(|e| e.at(start))?;
        }
        Ok(self.stack.top().cloned().unwrap_or(Variable::Void))
    }

    fn pop2(&mut self) -> Result<(Variable, Variable), Error> {
        let right = self.stack.pop()?;
        let left = self.stack.pop()?;
        Ok((left, right))
    }

    fn ints(&mut self) -> Result<(i32, i32), Error> {
        let (l, r) = self.pop2()?;
        Ok((l.as_int()?, r.as_int()?))
    }

    fn floats(&mut self) -> Result<(f32, f32), Error> {
        let (l, r) = self.pop2()?;
        Ok((l.as_float()?, r.as_float()?))
    }

    fn pop_float(&mut self) -> Result<f32, Error> {
        self.stack.pop()?.as_float()
    }

    fn pop_int(&mut self) -> Result<i32, Error> {
        self.stack.pop()?.as_int()
    }

    fn jump(&mut self, target: i64) -> Result<(), Error> {
        if target < 0 || target as usize > self.code.len() {
            return Err(Error::JumpOutOfRange(target));
        }
        self.pc = target as usize;
        Ok(())
    }

    fn branch_target(ins: &Instruction) -> i64 {
        ins.offset as i64 + i64::from(value_of(ins))
    }

    fn exec(&mut self, ins: &Instruction) -> Result<(), Error> {
        use Opcode as O;
        match ins.opcode {
            O::Nop => {}

            O::CpDownSp => {
                expect_ty(ins, &[ty::DIRECT])?;
                let (offset, size) = frame_of(ins);
                let mut dst = offset;
                let mut src = -i32::from(size);
                let mut left = i32::from(size);
                while left > 0 {
                    let value = self.stack.rel_sp(src)?.clone();
                    self.stack.set_rel_sp(dst, value)?;
                    src += 4;
                    dst += 4;
                    left -= 4;
                }
            }

            O::CpTopSp => {
                expect_ty(ins, &[ty::DIRECT])?;
                let (offset, size) = frame_of(ins);
                // The offset is fixed while the stack grows, so each push
                // reads the next slot up.
                let mut left = i32::from(size);
                while left > 0 {
                    let value = self.stack.rel_sp(offset)?.clone();
                    self.stack.push(value)?;
                    left -= 4;
                }
            }

            O::CpDownBp => {
                expect_ty(ins, &[ty::DIRECT])?;
                let (offset, size) = frame_of(ins);
                let mut dst = checked_offset(offset, -4)?;
                let mut src = -i32::from(size);
                let mut left = i32::from(size);
                while left > 0 {
                    let value = self.stack.rel_sp(src)?.clone();
                    self.stack.set_rel_bp(dst, value)?;
                    src += 4;
                    dst += 4;
                    left -= 4;
                }
            }

            O::CpTopBp => {
                expect_ty(ins, &[ty::DIRECT])?;
                let (offset, size) = frame_of(ins);
                let mut src = checked_offset(offset, -4)?;
                let mut left = i32::from(size);
                while left > 0 {
                    let value = self.stack.rel_bp(src)?.clone();
                    self.stack.push(value)?;
                    src += 4;
                    left -= 4;
                }
            }

            O::RsAdd => {
                let t = rsadd_type(ins)?;
                let value = Variable::default_of(t);
                if let (Variable::Array(array), Some(element)) =
                    (&value, array_element_type(ins.ty))
                {
                    self.array_types
                        .insert(Rc::as_ptr(array) as usize, (Rc::downgrade(array), element));
                }
                self.stack.push(value)?;
            }

            O::Const => {
                let value = match &ins.operands {
                    Operands::Constant(Constant::Int(v)) => Variable::Int(*v),
                    Operands::Constant(Constant::Float(v)) => Variable::Float(*v),
                    Operands::Constant(Constant::String(v)) => Variable::String(v.clone()),
                    Operands::Constant(Constant::Object(raw)) => {
                        Variable::Object(self.resolve_object(*raw)?)
                    }
                    _ => unreachable!("decode produces Constant operands for CONST"),
                };
                self.stack.push(value)?;
            }

            O::Action => {
                let (routine, argc) = match ins.operands {
                    Operands::Action { routine, argc } => (routine, argc),
                    _ => unreachable!("decode produces Action operands for ACTION"),
                };
                expect_ty(ins, &[ty::NONE])?;
                self.action(routine, argc)?;
            }

            O::LogAnd | O::LogOr | O::IncOr | O::ExcOr | O::BoolAnd => {
                expect_ty(ins, &[ty::INT_INT])?;
                let (l, r) = self.ints()?;
                let result = match ins.opcode {
                    O::LogAnd => i32::from(l != 0 && r != 0),
                    O::LogOr => i32::from(l != 0 || r != 0),
                    O::IncOr => l | r,
                    O::ExcOr => l ^ r,
                    _ => l & r,
                };
                self.stack.push(Variable::Int(result))?;
            }

            O::Equal | O::NotEqual => {
                let words = match ins.operands {
                    Operands::Struct { size } => {
                        if size % 4 != 0 {
                            return Err(Error::BadStackOffset(i32::from(size)));
                        }
                        usize::from(size / 4)
                    }
                    _ => 1,
                };
                let mut left = Vec::with_capacity(words);
                for _ in 0..words {
                    left.push(self.stack.pop()?);
                }
                let mut right = Vec::with_capacity(words);
                for _ in 0..words {
                    right.push(self.stack.pop()?);
                }
                let equal = left == right;
                let result = if ins.opcode == O::Equal {
                    equal
                } else {
                    !equal
                };
                self.stack.push(Variable::Int(i32::from(result)))?;
            }

            O::Geq | O::Gt | O::Lt | O::Leq => {
                let (l, r) = self.pop2()?;
                let result = match ins.ty {
                    ty::INT_INT => relate(ins.opcode, l.as_int()?, r.as_int()?),
                    ty::FLOAT_FLOAT => relate(ins.opcode, l.as_float()?, r.as_float()?),
                    _ => return Err(illegal(ins)),
                };
                self.stack.push(Variable::Int(i32::from(result)))?;
            }

            O::ShLeft => {
                expect_ty(ins, &[ty::INT_INT])?;
                let (l, r) = self.ints()?;
                self.stack.push(Variable::Int(l.wrapping_shl(r as u32)))?;
            }

            O::ShRight => {
                expect_ty(ins, &[ty::INT_INT])?;
                let (l, r) = self.ints()?;
                // Signed shift applied to the magnitude, then negated again
                // for negative values (NWScriptLib's description of SHRIGHT).
                let result = if l < 0 {
                    l.wrapping_neg().wrapping_shr(r as u32).wrapping_neg()
                } else {
                    l.wrapping_shr(r as u32)
                };
                self.stack.push(Variable::Int(result))?;
            }

            O::UShRight => {
                expect_ty(ins, &[ty::INT_INT])?;
                let (l, r) = self.ints()?;
                // Despite the name, the original performs an arithmetic shift.
                self.stack.push(Variable::Int(l.wrapping_shr(r as u32)))?;
            }

            O::Add => self.add_sub(ins, true)?,
            O::Sub => self.add_sub(ins, false)?,
            O::Mul | O::Div => self.mul_div(ins)?,

            O::Mod => {
                expect_ty(ins, &[ty::INT_INT])?;
                let (l, r) = self.ints()?;
                if r == 0 {
                    return Err(Error::ModulusByZero);
                }
                if r < 0 || l < 0 {
                    return Err(Error::ModulusNegative);
                }
                self.stack.push(Variable::Int(l % r))?;
            }

            O::Neg => {
                let v = self.stack.pop()?;
                let result = match ins.ty {
                    ty::INT => Variable::Int(v.as_int()?.wrapping_neg()),
                    ty::FLOAT => Variable::Float(-v.as_float()?),
                    _ => return Err(illegal(ins)),
                };
                self.stack.push(result)?;
            }

            O::Comp => {
                expect_ty(ins, &[ty::INT])?;
                let v = self.pop_int()?;
                self.stack.push(Variable::Int(!v))?;
            }

            O::Not => {
                expect_ty(ins, &[ty::INT])?;
                let v = self.pop_int()?;
                self.stack.push(Variable::Int(i32::from(v == 0)))?;
            }

            O::MovSp => {
                expect_ty(ins, &[ty::NONE])?;
                let amount = value_of(ins);
                let target = self
                    .stack
                    .sp_offset()
                    .checked_sub(amount)
                    .ok_or(Error::BadStackOffset(amount))?;
                self.stack.set_sp_offset(target)?;
            }

            O::StoreStateAll => return Err(Error::Unsupported(ins.opcode.name())),

            O::Jmp => {
                expect_ty(ins, &[ty::NONE])?;
                self.jump(Self::branch_target(ins))?;
            }

            O::Jsr => {
                expect_ty(ins, &[ty::NONE])?;
                self.calls.push(self.pc);
                self.jump(Self::branch_target(ins))?;
            }

            O::Jz | O::Jnz => {
                expect_ty(ins, &[ty::NONE])?;
                let v = self.pop_int()?;
                let taken = if ins.opcode == O::Jz { v == 0 } else { v != 0 };
                if taken {
                    self.jump(Self::branch_target(ins))?;
                }
            }

            O::Retn => match self.calls.pop() {
                Some(ret) => self.pc = ret,
                None => self.pc = self.code.len(),
            },

            O::Destruct => {
                let (size, keep_offset, keep_size) = match ins.operands {
                    Operands::Destruct {
                        size,
                        keep_offset,
                        keep_size,
                    } => (
                        i32::from(size),
                        i32::from(keep_offset),
                        i32::from(keep_size),
                    ),
                    _ => unreachable!("decode produces Destruct operands for DESTRUCT"),
                };
                if size % 4 != 0 {
                    return Err(Error::BadStackOffset(size));
                }
                if keep_offset % 4 != 0 {
                    return Err(Error::BadStackOffset(keep_offset));
                }
                if keep_size % 4 != 0 {
                    return Err(Error::BadStackOffset(keep_size));
                }
                // Pop `size` bytes, keeping the slots whose byte distance from
                // the top lies in (keep_offset, keep_offset + keep_size].
                let mut kept = Vec::new();
                let mut remaining = size;
                while remaining > 0 {
                    if remaining <= keep_offset + keep_size && remaining > keep_offset {
                        kept.push(self.stack.top()?.clone());
                    }
                    self.stack.pop()?;
                    remaining -= 4;
                }
                for var in kept.into_iter().rev() {
                    self.stack.push(var)?;
                }
            }

            O::DecSp | O::IncSp => {
                expect_ty(ins, &[ty::INT])?;
                let offset = value_of(ins);
                let v = self.stack.rel_sp(offset)?.as_int()?;
                let delta = if ins.opcode == O::DecSp { -1 } else { 1 };
                self.stack
                    .set_rel_sp(offset, Variable::Int(v.wrapping_add(delta)))?;
            }

            O::DecBp | O::IncBp => {
                expect_ty(ins, &[ty::INT])?;
                let offset = value_of(ins);
                let v = self.stack.rel_bp(offset)?.as_int()?;
                let delta = if ins.opcode == O::DecBp { -1 } else { 1 };
                self.stack
                    .set_rel_bp(offset, Variable::Int(v.wrapping_add(delta)))?;
            }

            O::SaveBp => {
                expect_ty(ins, &[ty::NONE])?;
                let old = self.stack.bp_offset();
                self.stack.push(Variable::Int(old))?;
                self.stack.bp = self.stack.sp;
            }

            O::RestoreBp => {
                expect_ty(ins, &[ty::NONE])?;
                let saved = self.pop_int()?;
                self.stack.set_bp_offset(saved)?;
            }

            O::StoreState => {
                let (bp_size, sp_size) = match ins.operands {
                    Operands::StoreState { bp_size, sp_size } => (bp_size, sp_size),
                    _ => unreachable!("decode produces StoreState operands for STORESTATE"),
                };
                if bp_size % 4 != 0 {
                    return Err(Error::BadStackOffset(bp_size as i32));
                }
                if sp_size % 4 != 0 {
                    return Err(Error::BadStackOffset(sp_size as i32));
                }
                // globals[0] is the slot at BP-4, locals[0] the slot at SP-4.
                let mut globals = Vec::new();
                for k in 1..=bp_size / 4 {
                    let pos = -4 * slot_count(k)?;
                    globals.push(self.stack.rel_bp(pos)?.clone());
                }
                let mut locals = Vec::new();
                for k in 1..=sp_size / 4 {
                    let pos = -4 * slot_count(k)?;
                    locals.push(self.stack.rel_sp(pos)?.clone());
                }
                self.stored = Some(ScriptState {
                    offset: (ins.offset + usize::from(ins.ty)) as u32,
                    globals,
                    locals,
                });
            }

            O::WriteArray => {
                expect_ty(ins, &[ty::DIRECT])?;
                let (offset, size) = frame_of(ins);
                if size != 4 {
                    return Err(Error::BadStackOffset(i32::from(size)));
                }
                // The array slot is resolved before the index is popped.
                let arr_idx = self.stack.sp_index(offset)?;
                let index = self.pop_int()?;
                let value = self.stack.top()?.clone();
                let index = array_index(index)?;
                let array = self.stack.slots[arr_idx].as_array()?.clone();
                let mut elems = array.borrow_mut();
                if let Some(first) = elems.first() {
                    if first.type_of() != value.type_of() {
                        return Err(Error::ArrayTypeMismatch);
                    }
                }
                let wanted = index + 1;
                while elems.len() < wanted {
                    elems.push(Variable::default_of(value.type_of()));
                }
                elems[index] = value;
            }

            O::ReadArray => {
                expect_ty(ins, &[ty::DIRECT])?;
                let (offset, size) = frame_of(ins);
                if size != 4 {
                    return Err(Error::BadStackOffset(i32::from(size)));
                }
                let arr_idx = self.stack.sp_index(offset)?;
                let index = self.pop_int()?;
                let array = self.stack.slots[arr_idx].as_array()?.clone();
                let elems = array.borrow();
                let value = match array_index_in(index, elems.len()) {
                    Ok(at) => elems[at].clone(),
                    Err(_) => {
                        // Forgiving read, as the engine's scripts rely on: the element is
                        // the zero value of the array's element type. An empty array has no
                        // element to ask, so it gives an invalid object, the type the
                        // real scripts read this way.
                        let typed = self
                            .array_types
                            .get(&(Rc::as_ptr(&array) as usize))
                            .filter(|(weak, _)| weak.as_ptr() == Rc::as_ptr(&array))
                            .map(|(_, t)| *t);
                        let default = match (elems.first(), typed) {
                            (Some(first), _) => Variable::default_of(first.type_of()),
                            (None, Some(t)) => Variable::default_of(t),
                            (None, None) => Variable::Object(ObjectId::INVALID),
                        };
                        let message = format!(
                            "READARRAY index {index} out of range (length {}), pushed {:?}",
                            elems.len(),
                            default.type_of()
                        );
                        drop(elems);
                        self.host.warning(&message);
                        default
                    }
                };
                self.stack.push(value)?;
            }

            O::GetRef => {
                expect_ty(ins, &[ty::DIRECT])?;
                let (offset, size) = frame_of(ins);
                if size != 4 {
                    return Err(Error::BadStackOffset(i32::from(size)));
                }
                let idx = self.stack.sp_index(offset)?;
                self.stack
                    .push(Variable::Reference(Some(RefTarget::Stack(idx))))?;
            }

            O::GetRefArray => {
                expect_ty(ins, &[ty::DIRECT])?;
                let (offset, size) = frame_of(ins);
                if size != 4 {
                    return Err(Error::BadStackOffset(i32::from(size)));
                }
                let arr_idx = self.stack.sp_index(offset)?;
                let index = self.pop_int()?;
                let array = self.stack.slots[arr_idx].as_array()?.clone();
                let len = array.borrow().len();
                let index = array_index_in(index, len)?;
                self.stack
                    .push(Variable::Reference(Some(RefTarget::Element(array, index))))?;
            }
        }
        Ok(())
    }

    fn resolve_object(&self, raw: u32) -> Result<ObjectId, Error> {
        match raw {
            // OBJECT_SELF
            0x0000_0000 => Ok(self.owner),
            // The different encodings of OBJECT_INVALID.
            0x0000_0001 | 0xFFFF_FFFF | 0x7F00_0000 => Ok(ObjectId::INVALID),
            _ => Err(Error::IllegalObject(raw)),
        }
    }

    fn add_sub(&mut self, ins: &Instruction, add: bool) -> Result<(), Error> {
        let combine = |a: f32, b: f32| if add { a + b } else { a - b };
        match ins.ty {
            ty::INT_INT => {
                let (l, r) = self.ints()?;
                let result = if add {
                    l.wrapping_add(r)
                } else {
                    l.wrapping_sub(r)
                };
                self.stack.push(Variable::Int(result))
            }
            ty::FLOAT_FLOAT => {
                let (l, r) = self.floats()?;
                self.stack.push(Variable::Float(combine(l, r)))
            }
            ty::INT_FLOAT => {
                let (l, r) = self.pop2()?;
                self.stack
                    .push(Variable::Float(combine(l.as_int()? as f32, r.as_float()?)))
            }
            ty::FLOAT_INT => {
                let (l, r) = self.pop2()?;
                self.stack
                    .push(Variable::Float(combine(l.as_float()?, r.as_int()? as f32)))
            }
            ty::STRING_STRING if add => {
                let (l, r) = self.pop2()?;
                let mut joined = l.as_str()?.to_owned();
                joined.push_str(r.as_str()?);
                self.stack.push(Variable::String(joined))
            }
            ty::VECTOR_VECTOR => {
                // Components are popped top-first (z, y, x). The results are
                // pushed x, y, z so x is deepest and z on top, the same layout
                // as a vector operand. The C++ VM pushes z, y, x here, which
                // swaps x and z; this deliberately deviates from that.
                let op2z = self.pop_float()?;
                let op2y = self.pop_float()?;
                let op2x = self.pop_float()?;
                let op1z = self.pop_float()?;
                let op1y = self.pop_float()?;
                let op1x = self.pop_float()?;
                self.stack.push(Variable::Float(combine(op1x, op2x)))?;
                self.stack.push(Variable::Float(combine(op1y, op2y)))?;
                self.stack.push(Variable::Float(combine(op1z, op2z)))
            }
            _ => Err(illegal(ins)),
        }
    }

    fn mul_div(&mut self, ins: &Instruction) -> Result<(), Error> {
        let mul = ins.opcode == Opcode::Mul;
        match ins.ty {
            ty::INT_INT => {
                let (l, r) = self.ints()?;
                if mul {
                    self.stack.push(Variable::Int(l.wrapping_mul(r)))
                } else {
                    if r == 0 {
                        return Err(Error::DivideByZero);
                    }
                    if l == i32::MIN && r == -1 {
                        return Err(Error::QuotientOverflow);
                    }
                    self.stack.push(Variable::Int(l / r))
                }
            }
            ty::FLOAT_FLOAT => {
                let (l, r) = self.floats()?;
                if !mul && r == 0.0 {
                    return Err(Error::DivideByZero);
                }
                self.stack
                    .push(Variable::Float(if mul { l * r } else { l / r }))
            }
            ty::INT_FLOAT => {
                let (l, r) = self.pop2()?;
                let (l, r) = (l.as_int()? as f32, r.as_float()?);
                if !mul && r == 0.0 {
                    return Err(Error::DivideByZero);
                }
                self.stack
                    .push(Variable::Float(if mul { l * r } else { l / r }))
            }
            ty::FLOAT_INT => {
                let (l, r) = self.pop2()?;
                let (l, r) = (l.as_float()?, r.as_int()?);
                if !mul && r == 0 {
                    return Err(Error::DivideByZero);
                }
                let r = r as f32;
                self.stack
                    .push(Variable::Float(if mul { l * r } else { l / r }))
            }
            ty::VECTOR_FLOAT => {
                // Vector on the stack, scalar on top. Results pushed x, y, z
                // (x deepest); the C++ pushes z, y, x, see VECTOR_VECTOR above.
                let f = self.pop_float()?;
                if !mul && f == 0.0 {
                    return Err(Error::DivideByZero);
                }
                let z = self.pop_float()?;
                let y = self.pop_float()?;
                let x = self.pop_float()?;
                for c in [x, y, z] {
                    let v = if mul { c * f } else { c / f };
                    self.stack.push(Variable::Float(v))?;
                }
                Ok(())
            }
            ty::FLOAT_VECTOR => {
                // Scalar deeper than the vector. Results pushed x, y, z
                // (x deepest); the C++ pushes z, y, x, see VECTOR_VECTOR above.
                let op2z = self.pop_float()?;
                let op2y = self.pop_float()?;
                let op2x = self.pop_float()?;
                let op1 = self.pop_float()?;
                if !mul && (op2x == 0.0 || op2y == 0.0 || op2z == 0.0) {
                    return Err(Error::DivideByZero);
                }
                for c in [op2x, op2y, op2z] {
                    let v = if mul { op1 * c } else { op1 / c };
                    self.stack.push(Variable::Float(v))?;
                }
                Ok(())
            }
            _ => Err(illegal(ins)),
        }
    }

    fn read_target(&self, target: &RefTarget) -> Result<Variable, Error> {
        match target {
            RefTarget::Stack(idx) => self
                .stack
                .slots
                .get(*idx)
                .cloned()
                .ok_or(Error::DanglingReference),
            RefTarget::Element(array, idx) => array
                .borrow()
                .get(*idx)
                .cloned()
                .ok_or(Error::DanglingReference),
        }
    }

    fn write_target(&mut self, target: &RefTarget, value: Variable) -> Result<(), Error> {
        match target {
            RefTarget::Stack(idx) => match self.stack.slots.get_mut(*idx) {
                Some(slot) => {
                    *slot = value;
                    Ok(())
                }
                None => Err(Error::DanglingReference),
            },
            RefTarget::Element(array, idx) => match array.borrow_mut().get_mut(*idx) {
                Some(slot) => {
                    *slot = value;
                    Ok(())
                }
                None => Err(Error::DanglingReference),
            },
        }
    }

    fn action(&mut self, routine: u16, argc: u8) -> Result<(), Error> {
        let owned;
        let sig: &dyn StaticSignature = if let Some(sig) = self.host.static_signature(routine) {
            sig
        } else {
            owned = self.host.signature(routine).ok_or(Error::UnknownRoutine(routine))?;
            owned.validate()?;
            &owned
        };
        let argc = usize::from(argc);
        let types = sig.parameters();
        let min = sig.minimum_args();
        let max = types.len();
        let return_type = sig.return_type();
        if argc < min || argc > max {
            return Err(Error::ArgCount {
                name: sig.name().to_owned(),
                given: argc,
                min,
                max,
            });
        }

        let mut params = Vec::with_capacity(max);
        // Arguments were pushed last-first, so argument 0 is on top.
        let mut refs = Vec::new();
        for (i, &declared) in types[..argc].iter().enumerate() {
            let popped = match declared {
                Type::Vector => {
                    let z = self.pop_float()?;
                    let y = self.pop_float()?;
                    let x = self.pop_float()?;
                    Variable::Vector([x, y, z])
                }
                Type::ScriptState => {
                    let state = self.stored.take().ok_or(Error::NoStoredState)?;
                    Variable::ScriptState(Box::new(state))
                }
                _ => self.stack.pop()?,
            };
            let (value, by_ref) = match popped {
                Variable::Reference(Some(target))
                    if matches!(declared, Type::Reference | Type::Any) =>
                {
                    let current = self.read_target(&target)?;
                    refs.push((i, target));
                    (current, true)
                }
                other => (other, false),
            };
            if declared == Type::Reference && !by_ref {
                return Err(Error::TypeMismatch {
                    expected: Type::Reference,
                    found: value.type_of(),
                });
            }
            if !matches!(declared, Type::Any | Type::Reference) && value.type_of() != declared {
                return Err(Error::TypeMismatch {
                    expected: declared,
                    found: value.type_of(),
                });
            }
            params.push(value);
        }

        sig.append_defaults(argc, &mut params);

        let mut ctx = FunctionContext {
            params,
            params_specified: argc,
            ret: Variable::default_of(return_type),
            caller: self.owner,
            triggerer: self.triggerer,
            env: &mut *self.env,
        };
        self.host.call(routine, &mut ctx)?;
        let FunctionContext { params, ret, .. } = ctx;

        for (i, target) in &refs {
            self.write_target(target, params[*i].clone())?;
        }

        if ret.type_of() != return_type {
            return Err(Error::TypeMismatch {
                expected: return_type,
                found: ret.type_of(),
            });
        }
        match ret {
            Variable::Void => Ok(()),
            // Pushed x, y, z, so z ends up on top, matching the pop order above.
            Variable::Vector([x, y, z]) => {
                self.stack.push(Variable::Float(x))?;
                self.stack.push(Variable::Float(y))?;
                self.stack.push(Variable::Float(z))
            }
            other => self.stack.push(other),
        }
    }
}

fn illegal(ins: &Instruction) -> Error {
    Error::IllegalType {
        opcode: ins.opcode.name(),
        ty: ins.ty,
    }
}

/// The element type of the array an RSADD of type code `code` makes, if it makes an array.
fn array_element_type(code: u8) -> Option<Type> {
    Some(match code {
        ty::INT_ARRAY => Type::Int,
        ty::FLOAT_ARRAY => Type::Float,
        ty::STRING_ARRAY | ty::RESOURCE_ARRAY => Type::String,
        ty::OBJECT_ARRAY => Type::Object,
        t if (ty::ENGINE0_ARRAY..=ty::ENGINE5_ARRAY).contains(&t) => Type::EngineType,
        _ => return None,
    })
}

/// The element type RSADD pushes for each type code.
fn rsadd_type(ins: &Instruction) -> Result<Type, Error> {
    Ok(match ins.ty {
        ty::INT => Type::Int,
        ty::FLOAT => Type::Float,
        ty::STRING | ty::RESOURCE => Type::String,
        ty::OBJECT => Type::Object,
        t if (ty::ENGINE0..=ty::ENGINE5).contains(&t) => Type::EngineType,
        t if (ty::INT_ARRAY..=ty::RESOURCE_ARRAY).contains(&t)
            || (ty::ENGINE0_ARRAY..=ty::ENGINE5_ARRAY).contains(&t) =>
        {
            Type::Array
        }
        _ => return Err(illegal(ins)),
    })
}

/// Slot count `k` as an i32 for offset arithmetic; an absurd size is an
/// out-of-range offset rather than a wrap-around.
fn slot_count(k: u32) -> Result<i32, Error> {
    i32::try_from(k).map_err(|_| Error::BadStackOffset(i32::MAX))
}

fn array_index(index: i32) -> Result<usize, Error> {
    if index < 0 || index as usize >= MAX_ARRAY_LEN {
        return Err(Error::ArrayIndex {
            index,
            len: MAX_ARRAY_LEN,
        });
    }
    Ok(index as usize)
}

fn array_index_in(index: i32, len: usize) -> Result<usize, Error> {
    if index < 0 || index as usize >= len {
        return Err(Error::ArrayIndex { index, len });
    }
    Ok(index as usize)
}
