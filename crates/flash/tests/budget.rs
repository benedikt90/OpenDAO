//! The frame budget and the caps on what the VM keeps (see `avm::Error::Budget`, `avm::TRACE_LIMIT`).
//!
//! A loop, or a function that calls itself twice (each call makes two more), never ends on its own. The
//! budget cuts it within a frame, the error comes back, and the next frame runs again.

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

use flash::avm::{Bytecode, Error, NullHost, Vm};

const PUSH: u8 = 0x96;
const POP: u8 = 0x17;
const JUMP: u8 = 0x99;
const CALL_FUNCTION: u8 = 0x3D;
const DEFINE_FUNCTION: u8 = 0x9B;

/// An action with its body (the length is written for the actions that have one).
fn act(opcode: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![opcode];
    if opcode >= 0x80 {
        v.extend_from_slice(&(body.len() as u16).to_le_bytes());
    }
    v.extend_from_slice(body);
    v
}

/// `while (true) {}`: a jump back to its own start (the offset is from the end of the 5-byte jump).
fn endless_loop() -> Vec<u8> {
    act(JUMP, &(-5i16).to_le_bytes())
}

/// `name()` for a global function with no arguments: the count (0) and the name are pushed, then called.
fn call(name: &str) -> Vec<u8> {
    let mut body = vec![7, 0, 0, 0, 0, 0];
    body.extend_from_slice(name.as_bytes());
    body.push(0);
    let mut v = act(PUSH, &body);
    v.push(CALL_FUNCTION);
    v
}

/// `function name() { body }`, defined on the global object.
fn function(name: &str, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(name.as_bytes());
    b.push(0);
    b.extend_from_slice(&0u16.to_le_bytes()); // no parameters
    b.extend_from_slice(&(body.len() as u16).to_le_bytes());
    b.extend_from_slice(body);
    act(DEFINE_FUNCTION, &b)
}

/// A function that calls itself twice, then `f()` from the top: about 2^depth calls before the depth limit.
fn branching_program() -> Vec<u8> {
    let body = [call("f"), vec![POP], call("f"), vec![POP]].concat();
    [function("f", &body), call("f"), vec![POP]].concat()
}

#[test]
fn an_endless_loop_is_cut_by_the_budget() {
    let mut vm = Vm::new(NullHost);
    vm.set_step_limit(10_000);
    let result = vm.run(&Bytecode::new(endless_loop()));
    assert!(matches!(result, Err(Error::Budget)), "got {result:?}");
}

#[test]
fn a_branching_call_chain_is_cut_by_the_budget() {
    let mut vm = Vm::new(NullHost);
    vm.set_step_limit(50_000);
    let result = vm.run(&Bytecode::new(branching_program()));
    assert!(matches!(result, Err(Error::Budget)), "got {result:?}");
}

#[test]
fn the_next_frame_has_a_new_budget() {
    let mut vm = Vm::new(NullHost);
    vm.set_step_limit(10_000);
    assert!(vm.run(&Bytecode::new(endless_loop())).is_err());
    // The same work fits in a fresh frame: a short script runs again
    vm.begin_frame();
    let short = [act(PUSH, &[7, 1, 0, 0, 0]), vec![POP]].concat();
    assert!(vm.run(&Bytecode::new(short)).is_ok());
}

/// A writer whose bytes the test can read after the VM has them.
#[derive(Clone, Default)]
struct Shared(Rc<RefCell<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_call_trace_stops_at_its_limit() {
    let mut vm = Vm::new(NullHost);
    let out = Shared::default();
    vm.set_trace(Box::new(out.clone()), 4096);
    vm.set_step_limit(50_000);
    let result = vm.run(&Bytecode::new(branching_program()));
    assert!(matches!(result, Err(Error::Budget)));
    let text = out.0.borrow();
    assert!(
        text.len() <= 4096 + 64,
        "the trace has {} bytes",
        text.len()
    );
    assert!(String::from_utf8_lossy(&text).contains("trace cut"));
}

#[test]
fn a_trace_filter_keeps_only_the_matching_lines() {
    let program = branching_program();
    let run = |filter: Option<&str>| {
        let mut vm = Vm::new(NullHost);
        let out = Shared::default();
        vm.set_trace(Box::new(out.clone()), 1 << 20);
        vm.set_trace_filter(filter.map(str::to_string));
        vm.set_step_limit(2_000);
        let _ = vm.run(&Bytecode::new(program.clone()));
        let text = String::from_utf8_lossy(&out.0.borrow()).to_string();
        text
    };
    let all = run(None);
    assert!(all.lines().count() > 10, "{all}");
    assert_eq!(run(Some("no such text")), "");
    let some = run(Some("enter f"));
    assert!(
        !some.is_empty() && some.lines().all(|l| l.contains("enter f")),
        "{some}"
    );
}

#[test]
fn each_movie_traces_to_a_file_of_its_own() {
    let dir = std::env::temp_dir().join(format!("origins_engine_trace_sink_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut a = flash::avm::trace_sink(&dir, "alpha").unwrap();
    let mut b = flash::avm::trace_sink(&dir, "beta").unwrap();
    a.write_all(b"a1\n").unwrap();
    b.write_all(b"b1\n").unwrap();
    // the same movie opened again appends: it does not truncate its own earlier trace
    let mut a2 = flash::avm::trace_sink(&dir, "alpha").unwrap();
    a2.write_all(b"a2\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("alpha.trace")).unwrap(),
        "a1\na2\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("beta.trace")).unwrap(),
        "b1\n"
    );
    // a plain file is shared by all the movies, a movie's lines marked
    let file = dir.join("all.log");
    let mut c = flash::avm::trace_sink(&file, "gamma").unwrap();
    let mut d = flash::avm::trace_sink(&file, "delta").unwrap();
    c.write_all(b"c1\n").unwrap();
    d.write_all(b"d1\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "[gamma] c1\n[delta] d1\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
