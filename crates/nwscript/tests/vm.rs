//! Behavioural spec for the NCS VM. There are no C++ VM tests to port, so each
//! program here is hand-assembled from the opcode semantics in
//! `src/aurora/nwscript/ncsfile.cpp`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use nwscript::{
    disassemble, Engine, Error, FunctionContext, Host, Ncs, ObjectId, ScriptState, Signature, Type,
    Variable, Vm,
};

const START: usize = 13;

// Opcodes.
const CPDOWNSP: u8 = 0x01;
const RSADD: u8 = 0x02;
const CPTOPSP: u8 = 0x03;
const CONST: u8 = 0x04;
const ACTION: u8 = 0x05;
const LOGAND: u8 = 0x06;
const LOGOR: u8 = 0x07;
const INCOR: u8 = 0x08;
const EXCOR: u8 = 0x09;
const BOOLAND: u8 = 0x0A;
const EQUAL: u8 = 0x0B;
const NEQUAL: u8 = 0x0C;
const GEQ: u8 = 0x0D;
const GT: u8 = 0x0E;
const LT: u8 = 0x0F;
const LEQ: u8 = 0x10;
const SHLEFT: u8 = 0x11;
const SHRIGHT: u8 = 0x12;
const USHRIGHT: u8 = 0x13;
const ADD: u8 = 0x14;
const SUB: u8 = 0x15;
const MUL: u8 = 0x16;
const DIV: u8 = 0x17;
const MOD: u8 = 0x18;
const NEG: u8 = 0x19;
const COMP: u8 = 0x1A;
const MOVSP: u8 = 0x1B;
const JMP: u8 = 0x1D;
const JSR: u8 = 0x1E;
const JZ: u8 = 0x1F;
const RETN: u8 = 0x20;
const DESTRUCT: u8 = 0x21;
const NOT: u8 = 0x22;
const DECSP: u8 = 0x23;
const INCSP: u8 = 0x24;
const JNZ: u8 = 0x25;
const CPDOWNBP: u8 = 0x26;
const CPTOPBP: u8 = 0x27;
const DECBP: u8 = 0x28;
const INCBP: u8 = 0x29;
const SAVEBP: u8 = 0x2A;
const RESTOREBP: u8 = 0x2B;
const STORESTATE: u8 = 0x2C;
const WRITEARRAY: u8 = 0x30;
const READARRAY: u8 = 0x32;
const GETREF: u8 = 0x37;
const GETREFARRAY: u8 = 0x39;

// Type bytes.
const DIRECT: u8 = 1;
const INT: u8 = 3;
const FLOAT: u8 = 4;
const STRING: u8 = 5;
const OBJECT: u8 = 6;
const ENGINE0: u8 = 16;
const INT_INT: u8 = 32;
const FLOAT_FLOAT: u8 = 33;
const STRING_STRING: u8 = 35;
const STRUCT_STRUCT: u8 = 36;
const INT_FLOAT: u8 = 37;
const FLOAT_INT: u8 = 38;
const VECTOR_VECTOR: u8 = 58;
const VECTOR_FLOAT: u8 = 59;
const FLOAT_VECTOR: u8 = 60;
const INT_ARRAY: u8 = 64;

/// Byte assembler. Offsets are absolute, counting the 13-byte file header.
#[derive(Default)]
struct Asm {
    code: Vec<u8>,
}

impl Asm {
    fn pos(&self) -> usize {
        START + self.code.len()
    }

    fn raw(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }

    fn op(&mut self, opcode: u8, ty: u8) -> usize {
        let at = self.pos();
        self.raw(&[opcode, ty]);
        at
    }

    fn int(&mut self, v: i32) {
        self.op(CONST, INT);
        self.raw(&v.to_be_bytes());
    }

    fn float(&mut self, v: f32) {
        self.op(CONST, FLOAT);
        self.raw(&v.to_be_bytes());
    }

    fn string(&mut self, s: &str) {
        self.op(CONST, STRING);
        self.raw(&(s.len() as u16).to_be_bytes());
        self.raw(s.as_bytes());
    }

    fn object(&mut self, raw: u32) {
        self.op(CONST, OBJECT);
        self.raw(&raw.to_be_bytes());
    }

    fn frame(&mut self, opcode: u8, offset: i32, size: i16) {
        self.op(opcode, DIRECT);
        self.raw(&offset.to_be_bytes());
        self.raw(&size.to_be_bytes());
    }

    fn movsp(&mut self, bytes: i32) {
        self.op(MOVSP, 0);
        self.raw(&bytes.to_be_bytes());
    }

    fn action(&mut self, routine: u16, argc: u8) {
        self.op(ACTION, 0);
        self.raw(&routine.to_be_bytes());
        self.raw(&[argc]);
    }

    fn store_state(&mut self, resume: u8, bp_size: u32, sp_size: u32) {
        self.op(STORESTATE, resume);
        self.raw(&bp_size.to_be_bytes());
        self.raw(&sp_size.to_be_bytes());
    }

    /// A jump-type instruction with a fixed target.
    fn jump_to(&mut self, opcode: u8, target: usize) {
        let at = self.op(opcode, 0);
        self.raw(&((target as i64 - at as i64) as i32).to_be_bytes());
    }

    /// A jump-type instruction whose target is patched later with [`Asm::patch_here`].
    fn jump_fwd(&mut self, opcode: u8) -> usize {
        let at = self.op(opcode, 0);
        self.raw(&0i32.to_be_bytes());
        at
    }

    fn patch_here(&mut self, at: usize) {
        let offset = (self.pos() as i64 - at as i64) as i32;
        let idx = at - START + 2;
        self.code[idx..idx + 4].copy_from_slice(&offset.to_be_bytes());
    }

    fn finish(self) -> Vec<u8> {
        let mut bytes = b"NCS V1.0".to_vec();
        bytes.push(0x42);
        bytes.extend_from_slice(&((START + self.code.len()) as u32).to_be_bytes());
        bytes.extend(self.code);
        bytes
    }
}

fn script(build: impl FnOnce(&mut Asm)) -> Vec<u8> {
    let mut asm = Asm::default();
    build(&mut asm);
    asm.finish()
}

type Callback = Box<dyn FnMut(&mut FunctionContext<'_>) -> Result<(), Error>>;

#[derive(Default)]
struct TestHost {
    routines: HashMap<u16, (Signature, Callback)>,
    warnings: Vec<String>,
}

impl TestHost {
    fn with(
        mut self,
        id: u16,
        sig: Signature,
        f: impl FnMut(&mut FunctionContext<'_>) -> Result<(), Error> + 'static,
    ) -> Self {
        self.routines.insert(id, (sig, Box::new(f)));
        self
    }
}

impl Host for TestHost {
    fn signature(&self, routine: u16) -> Option<Signature> {
        self.routines.get(&routine).map(|(sig, _)| sig.clone())
    }

    fn call(&mut self, routine: u16, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
        match self.routines.get_mut(&routine) {
            Some((_, f)) => f(ctx),
            None => Err(Error::UnknownRoutine(routine)),
        }
    }

    fn warning(&mut self, message: &str) {
        self.warnings.push(message.to_string());
    }
}

const OWNER: ObjectId = ObjectId(0x1234);

fn run_with(bytes: &[u8], host: TestHost) -> Result<Variable, Error> {
    let ncs = Ncs::parse(bytes)?;
    let mut vm = Vm::new(host);
    vm.run(&ncs, OWNER, ObjectId::INVALID)
}

fn run(bytes: &[u8]) -> Result<Variable, Error> {
    run_with(bytes, TestHost::default())
}

fn run_int(bytes: &[u8]) -> i32 {
    run(bytes)
        .expect("script failed")
        .as_int()
        .expect("not an int")
}

/// `left OP right` for an int-int operator, returning the result.
fn int_bin(opcode: u8, left: i32, right: i32) -> i32 {
    run_int(&script(|a| {
        a.int(left);
        a.int(right);
        a.op(opcode, INT_INT);
    }))
}

/// The error a run produced, with offset annotations stripped, so tests can
/// match on the variant directly.
fn root(result: Result<Variable, Error>) -> Error {
    fn unwrap_at(e: Error) -> Error {
        match e {
            Error::At { source, .. } => unwrap_at(*source),
            other => other,
        }
    }
    match result {
        Ok(v) => panic!("expected an error, got {v:?}"),
        Err(e) => unwrap_at(e),
    }
}

// ---------------------------------------------------------------------------
// Container parsing
// ---------------------------------------------------------------------------

#[test]
fn parse_accepts_well_formed_header_and_bounds_code() {
    let mut bytes = script(|a| {
        a.int(1);
        a.op(RETN, 0);
    });
    let len = bytes.len();
    bytes.extend_from_slice(&[0xEE, 0xEE]); // trailing bytes past the declared size
    let ncs = Ncs::parse(&bytes).unwrap();
    assert_eq!(ncs.code().len(), len);
    assert_eq!(&ncs.code()[..8], b"NCS V1.0");
}

#[test]
fn parse_rejects_bad_magic_version_size_opcode_and_size() {
    let good = script(|a| {
        a.op(RETN, 0);
    });

    let mut bad = good.clone();
    bad[0] = b'X';
    assert!(matches!(Ncs::parse(&bad), Err(Error::BadMagic)));

    let mut bad = good.clone();
    bad[4..8].copy_from_slice(b"V2.0");
    assert!(matches!(
        Ncs::parse(&bad),
        Err(Error::UnsupportedVersion(_))
    ));

    let mut bad = good.clone();
    bad[8] = 0x41;
    assert!(matches!(Ncs::parse(&bad), Err(Error::BadSizeOpcode(0x41))));

    let mut bad = good.clone();
    bad[9..13].copy_from_slice(&1000u32.to_be_bytes());
    assert!(matches!(Ncs::parse(&bad), Err(Error::BadSize { .. })));

    let mut bad = good.clone();
    bad[9..13].copy_from_slice(&5u32.to_be_bytes());
    assert!(matches!(Ncs::parse(&bad), Err(Error::BadSize { .. })));

    assert!(matches!(Ncs::parse(&good[..10]), Err(Error::Truncated)));
}

#[test]
fn constant_string_decodes_with_length_prefix() {
    let bytes = script(|a| a.string("abc"));
    let ncs = Ncs::parse(&bytes).unwrap();
    let ins = nwscript::decode(ncs.code(), START).unwrap();
    assert_eq!(ins.len, 2 + 2 + 3);
    assert_eq!(ins.offset, START);
}

#[test]
fn entry_state_starts_after_header() {
    assert_eq!(Ncs::entry_state().offset, 13);
}

// ---------------------------------------------------------------------------
// Constants and integer arithmetic
// ---------------------------------------------------------------------------

#[test]
fn arithmetic_follows_precedence_of_stack_program() {
    // (2 + 3) * 4 - 1
    let bytes = script(|a| {
        a.int(2);
        a.int(3);
        a.op(ADD, INT_INT);
        a.int(4);
        a.op(MUL, INT_INT);
        a.int(1);
        a.op(SUB, INT_INT);
    });
    assert_eq!(run_int(&bytes), 19);
}

#[test]
fn division_truncates_toward_zero_and_mod_is_remainder() {
    assert_eq!(int_bin(DIV, 7, 2), 3);
    assert_eq!(int_bin(DIV, -7, 2), -3);
    assert_eq!(int_bin(MOD, 7, 3), 1);
}

#[test]
fn integer_overflow_wraps() {
    assert_eq!(int_bin(ADD, i32::MAX, 1), i32::MIN);
    assert_eq!(int_bin(MUL, 1 << 20, 1 << 20), 0);
}

#[test]
fn division_errors() {
    assert!(matches!(
        root(run(&script(|a| {
            a.int(1);
            a.int(0);
            a.op(DIV, INT_INT);
        }))),
        Error::DivideByZero
    ));
    assert!(matches!(
        root(run(&script(|a| {
            a.int(i32::MIN);
            a.int(-1);
            a.op(DIV, INT_INT);
        }))),
        Error::QuotientOverflow
    ));
    assert!(matches!(
        root(run(&script(|a| {
            a.int(-1);
            a.int(3);
            a.op(MOD, INT_INT);
        }))),
        Error::ModulusNegative
    ));
    assert!(matches!(
        root(run(&script(|a| {
            a.int(1);
            a.int(0);
            a.op(MOD, INT_INT);
        }))),
        Error::ModulusByZero
    ));
}

#[test]
fn mixed_int_float_arithmetic() {
    // 3 + 0.5 (INT_FLOAT) and 0.5 + 3 (FLOAT_INT) both give 3.5.
    let a = script(|b| {
        b.int(3);
        b.float(0.5);
        b.op(ADD, INT_FLOAT);
    });
    assert_eq!(run(&a).unwrap().as_float().unwrap(), 3.5);
    let b = script(|bld| {
        bld.float(0.5);
        bld.int(3);
        bld.op(ADD, FLOAT_INT);
    });
    assert_eq!(run(&b).unwrap().as_float().unwrap(), 3.5);
}

#[test]
fn float_arithmetic_and_divide_by_zero() {
    // 1.5 + 2.25 * 2.0 = 6.0
    let bytes = script(|a| {
        a.float(1.5);
        a.float(2.25);
        a.float(2.0);
        a.op(MUL, FLOAT_FLOAT);
        a.op(ADD, FLOAT_FLOAT);
    });
    assert_eq!(run(&bytes).unwrap().as_float().unwrap(), 6.0);

    let bytes = script(|a| {
        a.float(1.0);
        a.float(0.0);
        a.op(DIV, FLOAT_FLOAT);
    });
    assert!(matches!(root(run(&bytes)), Error::DivideByZero));
}

#[test]
fn shifts_and_bitwise_operators() {
    assert_eq!(int_bin(SHLEFT, 1, 4), 16);
    assert_eq!(int_bin(SHRIGHT, -16, 2), -4); // signed shift, sign preserved
    assert_eq!(int_bin(SHRIGHT, 16, 2), 4);
    assert_eq!(int_bin(USHRIGHT, -16, 2), -4); // the original performs an arithmetic shift
    assert_eq!(int_bin(INCOR, 5, 2), 7);
    assert_eq!(int_bin(EXCOR, 5, 1), 4);
    assert_eq!(int_bin(BOOLAND, 6, 3), 2);
}

#[test]
fn logical_and_relational_operators_yield_0_or_1() {
    assert_eq!(int_bin(LOGAND, 2, 3), 1);
    assert_eq!(int_bin(LOGAND, 0, 3), 0);
    assert_eq!(int_bin(LOGOR, 0, 0), 0);
    assert_eq!(int_bin(LOGOR, 0, 9), 1);
    assert_eq!(int_bin(GEQ, 3, 3), 1);
    assert_eq!(int_bin(GT, 3, 2), 1);
    assert_eq!(int_bin(LT, 3, 2), 0);
    assert_eq!(int_bin(LEQ, 2, 2), 1);
    assert_eq!(int_bin(EQUAL, 2, 2), 1);
    assert_eq!(int_bin(NEQUAL, 2, 2), 0);
}

#[test]
fn ordering_compares_left_to_right() {
    // The left operand is the one pushed first (deeper on the stack).
    assert_eq!(int_bin(LT, 1, 2), 1);
    assert_eq!(int_bin(GT, 1, 2), 0);
}

#[test]
fn float_ordering_and_string_equality() {
    let bytes = script(|a| {
        a.float(2.5);
        a.float(1.0);
        a.op(GT, FLOAT_FLOAT);
    });
    assert_eq!(run_int(&bytes), 1);

    let bytes = script(|a| {
        a.string("abc");
        a.string("abc");
        a.op(EQUAL, STRING_STRING);
    });
    assert_eq!(run_int(&bytes), 1);
}

#[test]
fn unary_operators() {
    assert_eq!(
        run_int(&script(|a| {
            a.int(5);
            a.op(NEG, INT);
        })),
        -5
    );
    assert_eq!(
        run_int(&script(|a| {
            a.int(0);
            a.op(COMP, INT);
        })),
        -1
    );
    assert_eq!(
        run_int(&script(|a| {
            a.int(0);
            a.op(NOT, INT);
        })),
        1
    );
    assert_eq!(
        run_int(&script(|a| {
            a.int(5);
            a.op(NOT, INT);
        })),
        0
    );
    assert_eq!(
        run(&script(|a| {
            a.float(1.5);
            a.op(NEG, FLOAT);
        }))
        .unwrap()
        .as_float()
        .unwrap(),
        -1.5
    );
}

#[test]
fn string_concatenation() {
    let bytes = script(|a| {
        a.string("foo");
        a.string("bar");
        a.op(ADD, STRING_STRING);
    });
    assert_eq!(run(&bytes).unwrap().as_str().unwrap(), "foobar");
}

#[test]
fn object_constants_resolve_self_and_invalid_forms() {
    let self_obj = script(|a| a.object(0));
    assert_eq!(run(&self_obj).unwrap().as_object().unwrap(), OWNER);

    for raw in [0x0000_0001, 0xFFFF_FFFF, 0x7F00_0000] {
        let bytes = script(|a| a.object(raw));
        assert_eq!(run(&bytes).unwrap().as_object().unwrap(), ObjectId::INVALID);
    }

    let bad = script(|a| a.object(0x1234));
    assert!(matches!(root(run(&bad)), Error::IllegalObject(0x1234)));
}

// ---------------------------------------------------------------------------
// Control flow
// ---------------------------------------------------------------------------

#[test]
fn jz_takes_branch_when_zero() {
    // if (0) { 1 } else { 2 }
    let bytes = script(|a| {
        a.int(0);
        let jz = a.jump_fwd(JZ);
        a.int(1);
        let end = a.jump_fwd(JMP);
        a.patch_here(jz);
        a.int(2);
        a.patch_here(end);
    });
    assert_eq!(run_int(&bytes), 2);
}

#[test]
fn jnz_skips_when_nonzero() {
    // JNZ pops its condition, so 9 stays underneath as the result.
    let bytes = script(|a| {
        a.int(9);
        a.int(5);
        let jnz = a.jump_fwd(JNZ);
        a.int(1);
        a.patch_here(jnz);
    });
    assert_eq!(run_int(&bytes), 9);
}

#[test]
fn loop_sums_one_to_ten() {
    // Locals: sum at SP-8 (index 0), i at SP-4 (index 1).
    let bytes = script(|a| {
        a.int(0); // sum
        a.int(1); // i
        let top = a.pos();
        a.frame(CPTOPSP, -4, 4); // push i
        a.int(10);
        a.op(LEQ, INT_INT); // i <= 10
        let exit = a.jump_fwd(JZ);
        a.frame(CPTOPSP, -8, 4); // push sum
        a.frame(CPTOPSP, -8, 4); // push i (the slot index shifts up with the stack)
        a.op(ADD, INT_INT);
        a.frame(CPDOWNSP, -12, 4); // sum = sum + i
        a.movsp(-4);
        a.op(INCSP, INT);
        a.raw(&(-4i32).to_be_bytes()); // i += 1
        a.jump_to(JMP, top);
        a.patch_here(exit);
        a.movsp(-4); // drop i, leaving sum
    });
    assert_eq!(run_int(&bytes), 55);
}

#[test]
fn jsr_and_retn_call_subroutines() {
    // main: 21 -> double -> +1 -> 43.  double: x * 2, which calls nothing.
    let bytes = script(|a| {
        a.int(21);
        let call = a.jump_fwd(JSR);
        a.int(1);
        a.op(ADD, INT_INT);
        a.op(RETN, 0); // main returns to the end of the code
        a.patch_here(call);
        a.int(2);
        a.op(MUL, INT_INT);
        a.op(RETN, 0);
    });
    assert_eq!(run_int(&bytes), 43);
}

#[test]
fn nested_jsr_returns_to_the_right_place() {
    // f(x) = g(x) + 1, g(x) = x * 3
    let bytes = script(|a| {
        a.int(4);
        let call_f = a.jump_fwd(JSR);
        a.op(RETN, 0);
        // f
        a.patch_here(call_f);
        let call_g = a.jump_fwd(JSR);
        a.int(1);
        a.op(ADD, INT_INT);
        a.op(RETN, 0);
        // g
        a.patch_here(call_g);
        a.int(3);
        a.op(MUL, INT_INT);
        a.op(RETN, 0);
    });
    assert_eq!(run_int(&bytes), 13);
}

#[test]
fn unconditional_loop_hits_instruction_limit() {
    let bytes = script(|a| {
        let top = a.pos();
        a.jump_to(JMP, top);
    });
    let ncs = Ncs::parse(&bytes).unwrap();
    let mut vm = Vm::new(TestHost::default());
    vm.set_instruction_limit(Some(100));
    let err = vm.run(&ncs, OWNER, ObjectId::INVALID).unwrap_err();
    assert!(matches!(err.root(), Error::InstructionLimit(100)));
}

#[test]
fn jump_outside_script_is_an_error() {
    let bytes = script(|a| {
        let at = a.op(JMP, 0);
        a.raw(&1000i32.to_be_bytes());
        let _ = at;
    });
    assert!(matches!(root(run(&bytes)), Error::JumpOutOfRange(_)));
}

#[test]
fn falling_off_the_end_returns_top_of_stack() {
    let bytes = script(|a| a.int(7));
    assert_eq!(run_int(&bytes), 7);
    let empty = script(|_| {});
    assert!(matches!(run(&empty).unwrap(), Variable::Void));
}

// ---------------------------------------------------------------------------
// Stack and frame operations
// ---------------------------------------------------------------------------

#[test]
fn cpdownsp_copies_top_into_slot_and_movsp_pops() {
    // [1, 2, 3] -> copy 3 into slot 0 -> [3, 2, 3] -> pop two -> [3]
    let bytes = script(|a| {
        a.int(1);
        a.int(2);
        a.int(3);
        a.frame(CPDOWNSP, -12, 4);
        a.movsp(-8);
    });
    assert_eq!(run_int(&bytes), 3);
}

#[test]
fn cptopsp_copies_block_and_vector_arg_reads_it() {
    let host = TestHost::default().with(
        4,
        Signature::new("echo_vec", Type::Float, vec![Type::Vector]),
        |ctx| {
            assert_eq!(ctx.params[0].as_vector().unwrap(), [1.0, 2.0, 3.0]);
            ctx.ret = Variable::Float(0.0);
            Ok(())
        },
    );
    let bytes = script(|a| {
        a.float(1.0);
        a.float(2.0);
        a.float(3.0);
        a.frame(CPTOPSP, -12, 12); // duplicate the vector
        a.action(4, 1); // consumes the copy
    });
    run_with(&bytes, host).unwrap();
}

#[test]
fn destruct_keeps_only_the_requested_slot() {
    // [1, 2, 3]: remove 12 bytes, keeping the middle slot (offset 4, size 4).
    let bytes = script(|a| {
        a.int(1);
        a.int(2);
        a.int(3);
        a.op(DESTRUCT, 0);
        a.raw(&12i16.to_be_bytes());
        a.raw(&4i16.to_be_bytes());
        a.raw(&4i16.to_be_bytes());
    });
    assert_eq!(run_int(&bytes), 2);
}

#[test]
fn rsadd_pushes_zero_values_and_incsp_decsp_adjust_slots() {
    let bytes = script(|a| {
        a.op(RSADD, INT);
        a.op(INCSP, INT);
        a.raw(&(-4i32).to_be_bytes());
    });
    assert_eq!(run_int(&bytes), 1);

    let bytes = script(|a| {
        a.int(10);
        a.op(DECSP, INT);
        a.raw(&(-4i32).to_be_bytes());
    });
    assert_eq!(run_int(&bytes), 9);
}

#[test]
fn savebp_restorebp_round_trip() {
    // With a global at BP-4 (value 100), save and restore BP around pushes.
    let state = ScriptState {
        offset: 13,
        globals: vec![Variable::Int(100)],
        locals: vec![],
    };
    let bytes = script(|a| {
        a.int(7);
        a.op(SAVEBP, 0);
        a.op(RESTOREBP, 0);
        a.frame(CPTOPBP, 0, 4); // operand 0 means BP-4
    });
    let ncs = Ncs::parse(&bytes).unwrap();
    let mut vm = Vm::new(TestHost::default());
    let result = vm.run_from(&ncs, &state, OWNER, ObjectId::INVALID).unwrap();
    assert_eq!(result.as_int().unwrap(), 100);
}

#[test]
fn cpdownbp_and_incbp_write_frame_slots() {
    let state = ScriptState {
        offset: 13,
        globals: vec![Variable::Int(100)],
        locals: vec![],
    };
    let ncs = Ncs::parse(&script(|a| {
        a.int(5);
        a.frame(CPDOWNBP, 0, 4); // global = 5
        a.movsp(-4);
        a.frame(CPTOPBP, 0, 4);
    }))
    .unwrap();
    let mut vm = Vm::new(TestHost::default());
    assert_eq!(
        vm.run_from(&ncs, &state, OWNER, ObjectId::INVALID)
            .unwrap()
            .as_int()
            .unwrap(),
        5
    );

    let ncs = Ncs::parse(&script(|a| {
        a.op(INCBP, INT);
        a.raw(&(-4i32).to_be_bytes());
        a.frame(CPTOPBP, 0, 4);
    }))
    .unwrap();
    assert_eq!(
        vm.run_from(&ncs, &state, OWNER, ObjectId::INVALID)
            .unwrap()
            .as_int()
            .unwrap(),
        101
    );
}

#[test]
fn decbp_decrements_global() {
    let state = ScriptState {
        offset: 13,
        globals: vec![Variable::Int(100)],
        locals: vec![],
    };
    let ncs = Ncs::parse(&script(|a| {
        a.op(DECBP, INT);
        a.raw(&(-4i32).to_be_bytes());
        a.frame(CPTOPBP, 0, 4);
    }))
    .unwrap();
    let mut vm = Vm::new(TestHost::default());
    assert_eq!(
        vm.run_from(&ncs, &state, OWNER, ObjectId::INVALID)
            .unwrap()
            .as_int()
            .unwrap(),
        99
    );
}

// ---------------------------------------------------------------------------
// Vectors
// ---------------------------------------------------------------------------

#[test]
fn vector_add_leaves_componentwise_sum_in_xyz_order() {
    // Vector results are pushed x, y, z (x deepest), matching a vector operand.
    // This deliberately deviates from the C++ VM, which pushes z, y, x and so
    // swaps x and z. (1,2,3) + (10,20,30) must reach the ACTION as (11,22,33).
    let seen = Rc::new(RefCell::new(None));
    let seen2 = Rc::clone(&seen);
    let host = TestHost::default().with(
        4,
        Signature::new("take_vec", Type::Void, vec![Type::Vector]),
        move |ctx| {
            *seen2.borrow_mut() = Some(ctx.params[0].as_vector().unwrap());
            Ok(())
        },
    );
    let bytes = script(|a| {
        for v in [1.0, 2.0, 3.0, 10.0, 20.0, 30.0] {
            a.float(v);
        }
        a.op(ADD, VECTOR_VECTOR);
        a.action(4, 1);
    });
    run_with(&bytes, host).unwrap();
    assert_eq!(*seen.borrow(), Some([11.0, 22.0, 33.0]));
}

#[test]
fn vector_scalar_mul_and_div() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let make_host = |seen: Rc<RefCell<Vec<[f32; 3]>>>| {
        TestHost::default().with(
            4,
            Signature::new("take_vec", Type::Void, vec![Type::Vector]),
            move |ctx| {
                seen.borrow_mut().push(ctx.params[0].as_vector().unwrap());
                Ok(())
            },
        )
    };

    // VECTOR * FLOAT: (1,2,3) * 2 = (2,4,6). Results are pushed x, y, z, so
    // the ACTION reads x=2, y=4, z=6. See vector_add_leaves_componentwise_sum_in_xyz_order
    // for the deliberate deviation from the C++ push order.
    let bytes = script(|a| {
        a.float(1.0);
        a.float(2.0);
        a.float(3.0);
        a.float(2.0);
        a.op(MUL, VECTOR_FLOAT);
        a.action(4, 1);
    });
    run_with(&bytes, make_host(Rc::clone(&seen))).unwrap();

    // FLOAT * VECTOR gives the same block.
    let bytes = script(|a| {
        a.float(2.0);
        a.float(1.0);
        a.float(2.0);
        a.float(3.0);
        a.op(MUL, FLOAT_VECTOR);
        a.action(4, 1);
    });
    run_with(&bytes, make_host(Rc::clone(&seen))).unwrap();

    // VECTOR / FLOAT: (2,4,6) / 2 = (1,2,3), read back as x=1, y=2, z=3.
    let bytes = script(|a| {
        a.float(2.0);
        a.float(4.0);
        a.float(6.0);
        a.float(2.0);
        a.op(DIV, VECTOR_FLOAT);
        a.action(4, 1);
    });
    run_with(&bytes, make_host(Rc::clone(&seen))).unwrap();

    assert_eq!(
        *seen.borrow(),
        vec![[2.0, 4.0, 6.0], [2.0, 4.0, 6.0], [1.0, 2.0, 3.0]]
    );

    let bytes = script(|a| {
        a.float(1.0);
        a.float(1.0);
        a.float(1.0);
        a.float(0.0);
        a.op(DIV, VECTOR_FLOAT);
    });
    assert!(matches!(root(run(&bytes)), Error::DivideByZero));
}

#[test]
fn vector_vector_sub_is_supported_and_mul_is_not() {
    // (5,5,5) - (1,2,3) = (4,3,2), reaching the ACTION in x, y, z order.
    let seen = Rc::new(RefCell::new(None));
    let seen2 = Rc::clone(&seen);
    let host = TestHost::default().with(
        4,
        Signature::new("take_vec", Type::Void, vec![Type::Vector]),
        move |ctx| {
            *seen2.borrow_mut() = Some(ctx.params[0].as_vector().unwrap());
            Ok(())
        },
    );
    let bytes = script(|a| {
        for v in [5.0, 5.0, 5.0, 1.0, 2.0, 3.0] {
            a.float(v);
        }
        a.op(SUB, VECTOR_VECTOR);
        a.action(4, 1);
    });
    run_with(&bytes, host).unwrap();
    assert_eq!(*seen.borrow(), Some([4.0, 3.0, 2.0]));

    let bytes = script(|a| {
        for v in [5.0, 5.0, 5.0, 1.0, 2.0, 3.0] {
            a.float(v);
        }
        a.op(MUL, VECTOR_VECTOR);
    });
    assert!(matches!(root(run(&bytes)), Error::IllegalType { .. }));
}

// ---------------------------------------------------------------------------
// Struct equality
// ---------------------------------------------------------------------------

#[test]
fn struct_equality_compares_word_sequences() {
    let equal = script(|a| {
        a.int(1);
        a.int(2);
        a.int(1);
        a.int(2);
        a.op(EQUAL, STRUCT_STRUCT);
        a.raw(&8u16.to_be_bytes());
    });
    assert_eq!(run_int(&equal), 1);

    let unequal = script(|a| {
        a.int(1);
        a.int(2);
        a.int(2);
        a.int(1);
        a.op(EQUAL, STRUCT_STRUCT);
        a.raw(&8u16.to_be_bytes());
    });
    assert_eq!(run_int(&unequal), 0);

    let not_equal = script(|a| {
        a.int(1);
        a.int(2);
        a.int(2);
        a.int(1);
        a.op(NEQUAL, STRUCT_STRUCT);
        a.raw(&8u16.to_be_bytes());
    });
    assert_eq!(run_int(&not_equal), 1);
}

#[test]
fn struct_size_must_be_word_multiple() {
    let bytes = script(|a| {
        a.int(1);
        a.op(EQUAL, STRUCT_STRUCT);
        a.raw(&6u16.to_be_bytes());
    });
    assert!(matches!(root(run(&bytes)), Error::BadStackOffset(6)));
}

// ---------------------------------------------------------------------------
// ACTION dispatch
// ---------------------------------------------------------------------------

#[test]
fn action_passes_params_top_first_and_returns_value() {
    let seen = Rc::new(RefCell::new(None));
    let seen2 = Rc::clone(&seen);
    let host = TestHost::default().with(
        1,
        Signature::new("combine", Type::Int, vec![Type::Int, Type::Int]),
        move |ctx| {
            *seen2.borrow_mut() = Some((ctx.params_specified, ctx.caller, ctx.triggerer));
            // params[0] was on top of the stack.
            let p0 = ctx.params[0].as_int()?;
            let p1 = ctx.params[1].as_int()?;
            ctx.ret = Variable::Int(p0 * 10 + p1);
            Ok(())
        },
    );
    let bytes = script(|a| {
        a.int(5); // argument 1, deeper
        a.int(2); // argument 0, on top
        a.action(1, 2);
    });
    let result = run_with(&bytes, host).unwrap();
    assert_eq!(result.as_int().unwrap(), 25);
    assert_eq!(*seen.borrow(), Some((2, OWNER, ObjectId::INVALID)));
}

#[test]
fn action_defaults_fill_unspecified_trailing_params() {
    let sig = Signature::new("add_default", Type::Int, vec![Type::Int, Type::Int])
        .with_defaults(vec![Variable::Int(7)]);
    let host = TestHost::default().with(2, sig, |ctx| {
        assert_eq!(ctx.params_specified, 1);
        ctx.ret = Variable::Int(ctx.params[0].as_int()? + ctx.params[1].as_int()?);
        Ok(())
    });
    let bytes = script(|a| {
        a.int(3);
        a.action(2, 1);
    });
    assert_eq!(run_with(&bytes, host).unwrap().as_int().unwrap(), 10);
}

#[test]
fn action_argument_count_is_checked() {
    let sig = Signature::new("needs_one", Type::Void, vec![Type::Int]);
    let host = || TestHost::default().with(3, sig.clone(), |_| Ok(()));
    let bytes = script(|a| a.action(3, 0));
    assert!(matches!(
        root(run_with(&bytes, host())),
        Error::ArgCount {
            given: 0,
            min: 1,
            max: 1,
            ..
        }
    ));
    let bytes = script(|a| a.action(3, 2));
    assert!(matches!(
        root(run_with(&bytes, host())),
        Error::ArgCount { given: 2, .. }
    ));
}

#[test]
fn unknown_action_routine_is_an_error() {
    let bytes = script(|a| a.action(999, 0));
    assert!(matches!(root(run(&bytes)), Error::UnknownRoutine(999)));
}

#[test]
fn host_error_aborts_the_script() {
    let host = TestHost::default().with(12, Signature::new("fail", Type::Void, vec![]), |_| {
        Err(Error::Host("boom".into()))
    });
    let bytes = script(|a| a.action(12, 0));
    match root(run_with(&bytes, host)) {
        Error::Host(msg) => assert_eq!(msg, "boom"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn host_returning_wrong_type_is_an_error() {
    let host = TestHost::default().with(13, Signature::new("liar", Type::Int, vec![]), |ctx| {
        ctx.ret = Variable::Float(1.0);
        Ok(())
    });
    let bytes = script(|a| a.action(13, 0));
    assert!(matches!(
        root(run_with(&bytes, host)),
        Error::TypeMismatch {
            expected: Type::Int,
            found: Type::Float
        }
    ));
}

#[test]
fn action_returning_vector_pushes_three_floats() {
    let host = TestHost::default()
        .with(3, Signature::new("make_vec", Type::Vector, vec![]), |ctx| {
            ctx.ret = Variable::Vector([1.5, 2.5, 3.5]);
            Ok(())
        })
        .with(
            4,
            Signature::new("sum_vec", Type::Float, vec![Type::Vector]),
            |ctx| {
                let [x, y, z] = ctx.params[0].as_vector()?;
                assert_eq!([x, y, z], [1.5, 2.5, 3.5]);
                ctx.ret = Variable::Float(x + y + z);
                Ok(())
            },
        );
    let bytes = script(|a| {
        a.action(3, 0);
        a.action(4, 1);
    });
    let result = run_with(&bytes, host).unwrap();
    assert_eq!(result.as_float().unwrap(), 7.5);
}

#[test]
fn engine_values_round_trip_and_compare_by_handle() {
    let host = TestHost::default()
        .with(
            5,
            Signature::new("make_effect", Type::EngineType, vec![]),
            |ctx| {
                ctx.ret = Variable::EngineType(Some(Engine::new(42u32)));
                Ok(())
            },
        )
        .with(
            6,
            Signature::new("read_effect", Type::Int, vec![Type::EngineType]),
            |ctx| {
                let value = match &ctx.params[0] {
                    Variable::EngineType(Some(e)) => *e.downcast_ref::<u32>().unwrap() as i32,
                    _ => -1,
                };
                ctx.ret = Variable::Int(value);
                Ok(())
            },
        );
    let bytes = script(|a| {
        a.action(5, 0);
        a.action(6, 1);
    });
    assert_eq!(run_with(&bytes, host).unwrap().as_int().unwrap(), 42);

    // A copy of the same handle compares equal; a null engine value does not.
    let host = TestHost::default().with(
        5,
        Signature::new("make_effect", Type::EngineType, vec![]),
        |ctx| {
            ctx.ret = Variable::EngineType(Some(Engine::new(1u8)));
            Ok(())
        },
    );
    let bytes = script(|a| {
        a.action(5, 0);
        a.frame(CPTOPSP, -4, 4);
        a.op(EQUAL, ENGINE0);
    });
    assert_eq!(run_with(&bytes, host).unwrap().as_int().unwrap(), 1);

    let bytes = script(|a| {
        a.op(RSADD, ENGINE0);
        a.op(RSADD, ENGINE0);
        a.op(EQUAL, ENGINE0);
    });
    assert_eq!(run_int(&bytes), 0);
}

#[test]
fn reference_param_writes_back_to_caller_slot() {
    let host = TestHost::default().with(
        11,
        Signature::new("set_out", Type::Void, vec![Type::Reference]),
        |ctx| {
            assert_eq!(ctx.params[0].as_int()?, 3);
            ctx.params[0] = Variable::Int(42);
            Ok(())
        },
    );
    let bytes = script(|a| {
        a.int(3);
        a.frame(GETREF, -4, 4);
        a.action(11, 1);
    });
    assert_eq!(run_with(&bytes, host).unwrap().as_int().unwrap(), 42);
}

#[test]
fn script_state_is_stored_and_resumed() {
    // main: local 5, STORESTATE(resume at +17), ACTION(delay), RETN.
    // The resume block adds 1 to the restored local.
    let captured = Rc::new(RefCell::new(None));
    let captured2 = Rc::clone(&captured);
    let host = TestHost::default().with(
        9,
        Signature::new("delay", Type::Void, vec![Type::ScriptState]),
        move |ctx| {
            match &ctx.params[0] {
                Variable::ScriptState(state) => *captured2.borrow_mut() = Some((**state).clone()),
                other => panic!("expected a script state, got {other:?}"),
            }
            Ok(())
        },
    );
    let bytes = script(|a| {
        a.int(5);
        let s = a.pos();
        a.store_state(17, 0, 4);
        a.action(9, 1);
        a.op(RETN, 0);
        assert_eq!(a.pos() - s, 17);
        a.int(1);
        a.op(ADD, INT_INT);
    });
    let ncs = Ncs::parse(&bytes).unwrap();
    let mut vm = Vm::new(host);
    let first = vm.run(&ncs, OWNER, ObjectId::INVALID).unwrap();
    assert_eq!(first.as_int().unwrap(), 5);

    let state = captured.borrow().clone().expect("state was not stored");
    // The int 5 is 6 bytes, so STORESTATE sits at 19 and resumes 17 bytes later.
    assert_eq!(state.offset, 13 + 6 + 17);
    assert_eq!(state.locals.len(), 1);
    assert_eq!(state.locals[0].as_int().unwrap(), 5);

    let resumed = vm.run_from(&ncs, &state, OWNER, ObjectId::INVALID).unwrap();
    assert_eq!(resumed.as_int().unwrap(), 6);
}

#[test]
fn action_without_stored_state_fails() {
    let host = TestHost::default().with(
        9,
        Signature::new("delay", Type::Void, vec![Type::ScriptState]),
        |_| Ok(()),
    );
    let bytes = script(|a| a.action(9, 1));
    assert!(matches!(root(run_with(&bytes, host)), Error::NoStoredState));
}

#[test]
fn environment_persists_across_runs() {
    let host = TestHost::default().with(13, Signature::new("set_env", Type::Void, vec![]), |ctx| {
        ctx.env.set("flag", Variable::Int(7));
        Ok(())
    });
    let bytes = script(|a| a.action(13, 0));
    let ncs = Ncs::parse(&bytes).unwrap();
    let mut vm = Vm::new(host);
    vm.run(&ncs, OWNER, ObjectId::INVALID).unwrap();
    assert_eq!(vm.environment().get("flag").unwrap().as_int().unwrap(), 7);
}

// ---------------------------------------------------------------------------
// Arrays
// ---------------------------------------------------------------------------

#[test]
fn array_write_then_read_round_trip() {
    let bytes = script(|a| {
        a.op(RSADD, INT_ARRAY); // [arr]
        a.int(10); // value
        a.int(0); // index
        a.frame(WRITEARRAY, -12, 4); // arr[0] = 10; value stays on the stack
        a.movsp(-4);
        a.int(20);
        a.int(1);
        a.frame(WRITEARRAY, -12, 4); // arr[1] = 20
        a.movsp(-4);
        a.int(1); // index
        a.frame(READARRAY, -8, 4); // push arr[1]
    });
    assert_eq!(run_int(&bytes), 20);
}

#[test]
fn array_grows_with_default_fill() {
    let bytes = script(|a| {
        a.op(RSADD, INT_ARRAY);
        a.int(7);
        a.int(2);
        a.frame(WRITEARRAY, -12, 4); // arr[2] = 7, arr[0] and arr[1] default to 0
        a.movsp(-4);
        a.int(0);
        a.frame(READARRAY, -8, 4);
    });
    assert_eq!(run_int(&bytes), 0);
}

#[test]
fn array_out_of_range_read_of_an_empty_declared_array_pushes_its_element_type_and_warns() {
    // RSADD of an int array declares the element type, so the zero value is an int. (An empty
    // array a routine returned declares nothing and reads as an invalid object.)
    let bytes = script(|a| {
        a.op(RSADD, INT_ARRAY);
        a.int(5);
        a.frame(READARRAY, -8, 4);
    });
    let ncs = Ncs::parse(&bytes).expect("parses");
    let mut vm = Vm::new(TestHost::default());
    let value = vm.run(&ncs, OWNER, ObjectId::INVALID).expect("runs");
    assert_eq!(value, Variable::Int(0));
    assert_eq!(vm.host().warnings.len(), 1, "{:?}", vm.host().warnings);
}

#[test]
fn array_out_of_range_read_uses_the_element_type_when_there_is_one() {
    let bytes = script(|a| {
        a.op(RSADD, INT_ARRAY);
        a.int(7);
        a.int(0);
        a.frame(WRITEARRAY, -12, 4); // arr[0] = 7
        a.movsp(-4);
        a.int(3);
        a.frame(READARRAY, -8, 4); // arr[3] is out of range: the int default
    });
    let ncs = Ncs::parse(&bytes).expect("parses");
    let mut vm = Vm::new(TestHost::default());
    let value = vm.run(&ncs, OWNER, ObjectId::INVALID).expect("runs");
    assert_eq!(value, Variable::Int(0));
    assert_eq!(vm.host().warnings.len(), 1);
}

#[test]
fn array_in_range_read_does_not_warn() {
    let bytes = script(|a| {
        a.op(RSADD, INT_ARRAY);
        a.int(7);
        a.int(0);
        a.frame(WRITEARRAY, -12, 4);
        a.movsp(-4);
        a.int(0);
        a.frame(READARRAY, -8, 4);
    });
    let ncs = Ncs::parse(&bytes).expect("parses");
    let mut vm = Vm::new(TestHost::default());
    assert_eq!(
        vm.run(&ncs, OWNER, ObjectId::INVALID).expect("runs"),
        Variable::Int(7)
    );
    assert!(vm.host().warnings.is_empty());
}

#[test]
fn array_element_type_must_match() {
    let bytes = script(|a| {
        a.op(RSADD, INT_ARRAY);
        a.int(1);
        a.int(0);
        a.frame(WRITEARRAY, -12, 4);
        a.movsp(-4);
        a.string("x");
        a.int(0);
        a.frame(WRITEARRAY, -12, 4);
    });
    assert!(matches!(root(run(&bytes)), Error::ArrayTypeMismatch));
}

#[test]
fn getrefarray_writes_through_to_the_element() {
    let host = TestHost::default().with(
        10,
        Signature::new("set_elem", Type::Void, vec![Type::Reference]),
        |ctx| {
            ctx.params[0] = Variable::Int(99);
            Ok(())
        },
    );
    let bytes = script(|a| {
        a.op(RSADD, INT_ARRAY);
        a.int(5);
        a.int(0);
        a.frame(WRITEARRAY, -12, 4);
        a.movsp(-4);
        a.int(0); // index
        a.frame(GETREFARRAY, -8, 4); // [arr, ref]
        a.action(10, 1);
        a.int(0);
        a.frame(READARRAY, -8, 4);
    });
    assert_eq!(run_with(&bytes, host).unwrap().as_int().unwrap(), 99);
}

// ---------------------------------------------------------------------------
// Decoding errors and disassembly
// ---------------------------------------------------------------------------

#[test]
fn unknown_opcode_is_rejected_at_its_offset() {
    let bytes = script(|a| {
        a.int(1);
        a.raw(&[0x7F, 0]);
    });
    let err = run(&bytes).unwrap_err();
    assert!(matches!(err.root(), Error::IllegalOpcode(0x7F)));
    match &err {
        // The int 1 before it is 6 bytes long.
        Error::At { offset, .. } => assert_eq!(*offset, START + 6),
        other => panic!("expected offset annotation, got {other:?}"),
    }
}

#[test]
fn storestateall_is_reported_as_unsupported() {
    let bytes = script(|a| a.raw(&[0x1C, 0]));
    assert!(matches!(
        root(run(&bytes)),
        Error::Unsupported("STORESTATEALL")
    ));
}

#[test]
fn wrong_type_byte_is_rejected() {
    let bytes = script(|a| {
        a.int(1);
        a.op(CPDOWNSP, INT);
        a.raw(&(-4i32).to_be_bytes());
        a.raw(&4i16.to_be_bytes());
    });
    assert!(matches!(
        root(run(&bytes)),
        Error::IllegalType {
            opcode: "CPDOWNSP",
            ty: 3
        }
    ));
}

#[test]
fn stack_underflow_is_reported() {
    let bytes = script(|a| {
        a.op(ADD, INT_INT);
    });
    assert!(matches!(root(run(&bytes)), Error::StackUnderflow));
}

#[test]
fn disassembler_lists_instructions() {
    let bytes = script(|a| {
        a.int(2);
        a.int(3);
        a.op(ADD, INT_INT);
        a.op(RETN, 0);
    });
    let text = disassemble(&bytes);
    assert!(text.contains("CONST"), "{text}");
    assert!(text.contains("ADD"), "{text}");
    assert!(text.contains("int,int"), "{text}");
    assert!(text.contains("RETN"), "{text}");
    assert!(!text.contains("error"), "{text}");
}

#[test]
fn disassembler_reports_bad_input_inline() {
    assert!(disassemble(b"garbage").starts_with("; error:"));
    let bytes = script(|a| a.raw(&[0x7F, 0]));
    assert!(disassemble(&bytes).contains("error"));
}

// ---------------------------------------------------------------------------
// ScriptState serialisation
// ---------------------------------------------------------------------------

#[test]
fn script_state_round_trips_through_bytes() {
    let arr = Variable::Array(Rc::new(RefCell::new(vec![
        Variable::Int(1),
        Variable::Int(2),
    ])));
    let state = ScriptState {
        offset: 0x42,
        globals: vec![Variable::Float(1.5), Variable::String("s".into())],
        locals: vec![
            Variable::Vector([1.0, 2.0, 3.0]),
            arr,
            Variable::Object(ObjectId(7)),
            Variable::Void,
        ],
    };
    let bytes = state.to_bytes().unwrap();
    let back = ScriptState::from_bytes(&bytes).unwrap();
    assert_eq!(back.offset, 0x42);
    assert_eq!(back.globals, state.globals);
    assert_eq!(back.locals[0], state.locals[0]);
    assert_eq!(back.locals[2], state.locals[2]);
    assert_eq!(back.locals[1].as_array().unwrap().borrow().len(), 2);

    assert!(ScriptState::from_bytes(&bytes[..bytes.len() - 1]).is_err());
    let mut extra = bytes.clone();
    extra.push(0);
    assert!(ScriptState::from_bytes(&extra).is_err());
}

#[test]
fn script_state_with_engine_value_cannot_be_serialised() {
    let state = ScriptState {
        offset: 13,
        globals: vec![],
        locals: vec![Variable::EngineType(Some(Engine::new(1u8)))],
    };
    assert!(matches!(state.to_bytes(), Err(Error::Unserializable(_))));
}

#[test]
fn cyclic_array_serialisation_is_bounded() {
    let arr = Rc::new(RefCell::new(Vec::new()));
    arr.borrow_mut().push(Variable::Array(Rc::clone(&arr)));
    let state = ScriptState {
        offset: 13,
        globals: vec![],
        locals: vec![Variable::Array(arr)],
    };
    assert!(matches!(state.to_bytes(), Err(Error::Unserializable(_))));
}
