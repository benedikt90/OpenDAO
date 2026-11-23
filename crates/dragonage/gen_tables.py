#!/usr/bin/env python3
"""Generate src/script/tables.rs from the C++ engine script function tables.

Reads kFunctionPointers, kFunctionSignatures and kFunctionDefaults from the
Dragon Age: Origins and Dragon Age II headers, cross-checks them, and writes
the Rust module the dragonage crate compiles. Python standard library only.

    python3 src-rs/crates/dragonage/gen_tables.py          # rewrite tables.rs
    python3 src-rs/crates/dragonage/gen_tables.py --check  # exit 1 if stale

The output is committed. Nothing runs this at build time.
"""

import argparse
import pathlib
import re
import shutil
import subprocess
import sys

CRATE = pathlib.Path(__file__).resolve().parent
REPO = CRATE.parents[2]
OUTPUT = CRATE / "src" / "script" / "tables.rs"

# (header relative to the repo root, static name, expected entry count)
GAMES = [
    (
        "src/engines/dragonage/script/function_tables.h",
        "DAO_FUNCTIONS",
        863,
    ),
    (
        "src/engines/dragonage2/script/function_tables.h",
        "DA2_FUNCTIONS",
        938,
    ),
]

# kTypeX from the C++ headers -> nwscript::Type variant.
TYPES = {
    "kTypeVoid": "Void",
    "kTypeInt": "Int",
    "kTypeFloat": "Float",
    "kTypeString": "String",
    "kTypeObject": "Object",
    "kTypeVector": "Vector",
    "kTypeEngineType": "EngineType",
    "kTypeArray": "Array",
    "kTypeScriptState": "ScriptState",
    "kTypeReference": "Reference",
    "kTypeAny": "Any",
}
# The VM refuses these as return types, and Void as a parameter type.
BAD_RETURN = {"Any", "Reference", "ScriptState"}
BAD_PARAM = {"Void"}

# Object constants used by kDefault* objects -> rust Default variant.
OBJECT_CONSTANTS = {"kObjectTypeInvalid": "ObjectInvalid", "kObjectTypeSelf": "ObjectSelf"}

# Default kind -> the nwscript::Type it must be used for.
KIND_TYPE = {
    "int": "Int",
    "float": "Float",
    "string": "String",
    "vector": "Vector",
    "object": "Object",
}

POINTER_ROW = re.compile(r'\{\s*(\d+)\s*,\s*"([^"]*)"\s*,')
SIGNATURE_ROW = re.compile(r"\{\s*(\d+)\s*,\s*(kType\w+)\s*,\s*\{([^}]*)\}\s*\}")
DEFAULTS_ROW = re.compile(r"\{\s*(\d+)\s*,\s*\{([^}]*)\}\s*\}")
VARIABLE_DEF = re.compile(
    r"^static const Aurora::NWScript::Variable (\w+)\s*\((.*)\);\s*$", re.M
)
OBJECT_DEF = re.compile(r"^static DragonAge\d*::Object (\w+)\s*\((\w+)\);\s*$", re.M)


class GenError(Exception):
    pass


def wrap_int32(value):
    """C's (int32_t) conversion of an unsigned or oversized literal."""
    return ((value + 2**31) % 2**32) - 2**31


def parse_value(name, args, objects):
    """Parse the constructor arguments of one kDefault* variable.

    VARIABLE_DEF has already removed the constructor's own parentheses, so
    `args` is e.g. `(int32_t) -1` or `Common::UString("")`. Returns (kind,
    value) where kind is one of the KIND_TYPE keys.
    """
    inner = args.strip()

    if inner.startswith("&"):
        target = inner[1:]
        if target not in objects:
            raise GenError(f"{name}: unknown object {target}")
        return "object", objects[target]

    m = re.fullmatch(r'Common::UString\("((?:[^"\\]|\\.)*)"\)', inner)
    if m:
        if "\\" in m.group(1):
            raise GenError(f"{name}: escape sequences are not supported")
        return "string", m.group(1)

    compact = re.sub(r"\s+", "", inner)
    m = re.fullmatch(r"\(int32_t\)(-?\d+)U?", compact)
    if m:
        return "int", wrap_int32(int(m.group(1)))
    m = re.fullmatch(r"(-?\d+\.\d+)f", compact)
    if m:
        return "float", float(m.group(1))
    m = re.fullmatch(r"(-?\d+\.\d+)f,(-?\d+\.\d+)f,(-?\d+\.\d+)f", compact)
    if m:
        return "vector", [float(g) for g in m.groups()]

    raise GenError(f"{name}: cannot parse initialiser {expr!r}")


def parse_default_values(text):
    """Map each kDefault* name to (kind, value)."""
    objects = {}
    for var, const in OBJECT_DEF.findall(text):
        if const not in OBJECT_CONSTANTS:
            raise GenError(f"unknown object constant {const}")
        objects[var] = OBJECT_CONSTANTS[const]

    values = {}
    for name, expr in VARIABLE_DEF.findall(text):
        values[name] = parse_value(name, expr.strip(), objects)
    return values


def table_body(text, name, path):
    m = re.search(re.escape("Functions::" + name) + r"\[\]\s*=\s*\{(.*?)^\};", text, re.S | re.M)
    if not m:
        raise GenError(f"{path}: no {name} table")
    return m.group(1)


def rs_str(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def rs_float(value):
    return repr(float(value))


def rust_default(kind, value):
    if kind == "object":
        return f"Default::{value}"
    if kind == "int":
        return f"Default::Int({value})"
    if kind == "float":
        return f"Default::Float({rs_float(value)})"
    if kind == "string":
        return f"Default::Str({rs_str(value)})"
    if kind == "vector":
        return "Default::Vector([" + ", ".join(rs_float(v) for v in value) + "])"
    raise GenError(f"unknown default kind {kind}")


def parse_game(path, expected, values):
    """Return one rust FunctionInfo literal per entry, in id order."""
    text = (REPO / path).read_text(encoding="utf-8")
    where = path

    pointers = [
        (int(i), name)
        for i, name in POINTER_ROW.findall(table_body(text, "kFunctionPointers", where))
    ]
    signatures = {}
    for i, ret, params in SIGNATURE_ROW.findall(table_body(text, "kFunctionSignatures", where)):
        if int(i) in signatures:
            raise GenError(f"{where}: duplicate signature {i}")
        signatures[int(i)] = (
            ret,
            [p.strip() for p in params.split(",") if p.strip()],
        )
    defaults = {}
    for i, names in DEFAULTS_ROW.findall(table_body(text, "kFunctionDefaults", where)):
        if int(i) in defaults:
            raise GenError(f"{where}: duplicate defaults {i}")
        defaults[int(i)] = [n.strip().lstrip("&") for n in names.split(",") if n.strip()]

    counts = (len(pointers), len(signatures), len(defaults))
    if counts != (expected, expected, expected):
        raise GenError(f"{where}: table sizes {counts}, expected {expected} each")

    rows = []
    for index, (pid, name) in enumerate(pointers):
        if pid != index or index not in signatures or index not in defaults:
            raise GenError(f"{where}: entry {index} ({name}) is out of step across tables")

        ret, params = signatures[index]
        if ret not in TYPES or TYPES[ret] in BAD_RETURN:
            raise GenError(f"{where}: {name} has bad return type {ret}")
        for p in params:
            if p not in TYPES or TYPES[p] in BAD_PARAM:
                raise GenError(f"{where}: {name} has bad parameter type {p}")

        names = defaults[index]
        if len(names) > len(params):
            raise GenError(f"{where}: {name} has more defaults than parameters")
        first = len(params) - len(names)
        slots = [None] * first
        for dname, ptype in zip(names, params[first:]):
            if dname not in values:
                raise GenError(f"{where}: {name} uses undefined default {dname}")
            kind, value = values[dname]
            want = TYPES[ptype]
            if want != "Any" and KIND_TYPE[kind] != want:
                raise GenError(f"{where}: {name} default {dname} is {kind}, parameter is {want}")
            slots.append(rust_default(kind, value))

        rows.append(
            "    FunctionInfo {{ id: {id}, name: {name}, ret: Type::{ret}, "
            "params: &[{params}], defaults: &[{defaults}] }},".format(
                id=index,
                name=rs_str(name),
                ret=TYPES[ret],
                params=", ".join("Type::" + TYPES[p] for p in params),
                defaults=", ".join("None" if s is None else f"Some({s})" for s in slots),
            )
        )

    return rows


HEADER = """\
//! Engine script function tables for Dragon Age: Origins and Dragon Age II.
//!
//! GENERATED by `src-rs/crates/dragonage/gen_tables.py` from the
//! `kFunctionPointers`, `kFunctionSignatures` and `kFunctionDefaults` tables in
//! `src/engines/dragonage/script/function_tables.h` and
//! `src/engines/dragonage2/script/function_tables.h`. Edit the generator and
//! rerun it; do not edit this file.

use nwscript::{ObjectId, Signature, Type, Variable};

/// The id that [`Default::ObjectSelf`] takes inside a [`Signature`].
///
/// A signature cannot name the calling object, so OBJECT_SELF defaults carry
/// this placeholder. A host must replace it with the caller when it fills in
/// defaults. `DaHost` does.
pub const OBJECT_SELF: ObjectId = ObjectId(0);

/// A value for a trailing parameter that the script leaves out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Default {
    Int(i32),
    Float(f32),
    Str(&'static str),
    Vector([f32; 3]),
    /// OBJECT_INVALID.
    ObjectInvalid,
    /// OBJECT_SELF, the calling object (see [`OBJECT_SELF`]).
    ObjectSelf,
}

impl Default {
    /// The VM value for this default. `ObjectSelf` becomes [`OBJECT_SELF`].
    pub fn to_variable(self) -> Variable {
        match self {
            Default::Int(v) => Variable::Int(v),
            Default::Float(v) => Variable::Float(v),
            Default::Str(v) => Variable::String(v.to_owned()),
            Default::Vector(v) => Variable::Vector(v),
            Default::ObjectInvalid => Variable::Object(ObjectId::INVALID),
            Default::ObjectSelf => Variable::Object(OBJECT_SELF),
        }
    }
}

/// One engine script routine: its ACTION id, name and signature.
#[derive(Clone, Copy, Debug)]
pub struct FunctionInfo {
    /// ACTION routine number. Equal to the entry's index in its table.
    pub id: u16,
    /// NWScript name, e.g. `"GetObjectByTag"`.
    pub name: &'static str,
    pub ret: Type,
    pub params: &'static [Type],
    /// One slot per parameter. Defaults are right-aligned: the `Some` slots
    /// form a suffix, as in the C++ tables where only trailing parameters
    /// may have defaults.
    pub defaults: &'static [Option<Default>],
}

impl FunctionInfo {
    /// The VM signature: parameter types and the trailing default values.
    pub fn signature(&self) -> Signature {
        let defaults = self
            .defaults
            .iter()
            .skip_while(|d| d.is_none())
            .flatten()
            .map(|d| d.to_variable())
            .collect();
        Signature::new(self.name, self.ret, self.params.to_vec()).with_defaults(defaults)
    }
}

/// The Dragon Age: Origins routine with this id.
pub fn dao_function(id: u16) -> Option<&'static FunctionInfo> {
    lookup(DAO_FUNCTIONS, id)
}

/// The Dragon Age II routine with this id.
pub fn da2_function(id: u16) -> Option<&'static FunctionInfo> {
    lookup(DA2_FUNCTIONS, id)
}

/// The Dragon Age: Origins signature for `id`.
pub fn dao_signature(id: u16) -> Option<Signature> {
    dao_function(id).map(FunctionInfo::signature)
}

fn lookup(table: &'static [FunctionInfo], id: u16) -> Option<&'static FunctionInfo> {
    table
        .binary_search_by_key(&id, |f| f.id)
        .ok()
        .map(|i| &table[i])
}

"""

TESTS = """
#[cfg(test)]
mod tests {
    use super::*;

    fn default_fits(d: Default, ty: Type) -> bool {
        matches!(
            (d, ty),
            (Default::Int(_), Type::Int)
                | (Default::Float(_), Type::Float)
                | (Default::Str(_), Type::String)
                | (Default::Vector(_), Type::Vector)
                | (Default::ObjectInvalid | Default::ObjectSelf, Type::Object)
                | (_, Type::Any)
        )
    }

    fn assert_routine(id: u16, name: &str, ret: Type, params: &[Type]) {
        let f = dao_function(id).unwrap_or_else(|| panic!("no DA:O routine {id}"));
        assert_eq!((f.name, f.ret, f.params), (name, ret, params));
    }

    #[test]
    fn table_sizes_match_the_cpp_headers() {
        assert_eq!(DAO_FUNCTIONS.len(), @DAO_COUNT@);
        assert_eq!(DA2_FUNCTIONS.len(), @DA2_COUNT@);
    }

    #[test]
    fn ids_are_their_indices() {
        for table in [DAO_FUNCTIONS, DA2_FUNCTIONS] {
            for (i, f) in table.iter().enumerate() {
                assert_eq!(usize::from(f.id), i, "{}", f.name);
            }
        }
    }

    #[test]
    fn defaults_are_a_typed_suffix() {
        for table in [DAO_FUNCTIONS, DA2_FUNCTIONS] {
            for f in table {
                assert_eq!(f.defaults.len(), f.params.len(), "{}", f.name);
                let tail = f.defaults.iter().skip_while(|d| d.is_none());
                assert!(tail.clone().all(Option::is_some), "{}: gap", f.name);
                for (d, &ty) in f.defaults.iter().zip(f.params) {
                    if let Some(d) = d {
                        assert!(default_fits(*d, ty), "{}: {:?} for {:?}", f.name, d, ty);
                    }
                }
            }
        }
    }

    #[test]
    fn spot_checks_against_the_dao_header() {
        assert_routine(0, "PrintInteger", Type::Void, &[Type::Int, Type::Int]);
        assert_routine(2, "PrintString", Type::Void, &[Type::String, Type::Int]);
        assert_routine(5, "PrintToLog", Type::Void, &[Type::String]);
        let m2da = [Type::Int, Type::String, Type::Int, Type::String];
        assert_routine(9, "GetM2DAString", Type::String, &m2da);
        assert_routine(11, "GetM2DARows", Type::Int, &[Type::Int, Type::String]);
        assert_routine(12, "GetM2DAColumns", Type::Int, &[Type::Int]);
        assert_routine(13, "GetM2DAResource", Type::String, &m2da);
        assert_routine(14, "GetTlkTableString", Type::String, &[Type::Int, Type::Int]);
        assert_routine(21, "GetPosition", Type::Vector, &[Type::Object]);
        assert_routine(26, "abs", Type::Int, &[Type::Int]);
        assert_routine(41, "Vector", Type::Vector, &[Type::Float, Type::Float, Type::Float]);
        assert_routine(211, "GetObjectByTag", Type::Object, &[Type::String, Type::Int]);
        assert_routine(502, "GetHero", Type::Object, &[]);
    }

    #[test]
    fn spot_checks_of_the_defaults() {
        let defaults = |id| dao_function(id).unwrap().defaults;
        assert_eq!(defaults(0), &[None, Some(Default::Int(0))][..]);
        assert_eq!(defaults(9), &[None, None, None, Some(Default::Str(""))][..]);
        assert_eq!(defaults(14), &[None, Some(Default::Int(1))][..]);
        assert_eq!(defaults(41), &[Some(Default::Float(0.0)); 3][..]);
        assert_eq!(defaults(211), &[None, Some(Default::Int(0))][..]);
    }

    #[test]
    fn signatures_carry_the_trailing_defaults() {
        let sig = dao_signature(9).unwrap();
        assert_eq!(sig.name, "GetM2DAString");
        assert_eq!(sig.params.len(), 4);
        assert_eq!(sig.defaults, vec![Variable::String(String::new())]);

        assert_eq!(dao_signature(41).unwrap().defaults.len(), 3);
        assert!(dao_signature(0xFFFF).is_none());
        assert_eq!(da2_function(0).unwrap().name, "PrintInteger");
    }
}
"""


# Routines the C++ table leaves as InvalidFunction<id> but DAOrigins.exe registers with a live handler
# (src-rs/crates/dragonage/src/script/handlers.rs). The names are the engine's own (COMMAND_ADDTOPARTY, ...); the
# arities are what the handlers pop. Applied to DAO_FUNCTIONS only.
EXE_OVERRIDES = {
    # id: (name, return type, parameter types)
    396: ("AddToParty", "Void", ["Object", "Object"]),
    397: ("RemoveFromParty", "Void", ["Object"]),
    398: ("GetPartySize", "Int", ["Object"]),
}


def apply_overrides(rows):
    for index, (name, ret, params) in EXE_OVERRIDES.items():
        placeholder = f'    FunctionInfo {{ id: {index}, name: "InvalidFunction{index}"'
        if not rows[index].startswith(placeholder):
            raise GenError(f"override {index} ({name}) does not replace a placeholder")
        rows[index] = (
            f"    FunctionInfo {{ id: {index}, name: {rs_str(name)}, ret: Type::{ret}, "
            f"params: &[{', '.join('Type::' + p for p in params)}], "
            f"defaults: &[{', '.join('None' for _ in params)}] }},"
        )
    return rows


def generate():
    out = [HEADER]
    for path, static_name, expected in GAMES:
        text = (REPO / path).read_text(encoding="utf-8")
        table = parse_game(path, expected, parse_default_values(text))
        if static_name == "DAO_FUNCTIONS":
            table = apply_overrides(table)
        out.append(
            f"/// Engine routines from {path}, indexed by id. {expected} entries.\n"
            "#[rustfmt::skip]\n"
            f"pub static {static_name}: &[FunctionInfo] = &[\n"
            + "\n".join(table)
            + "\n];\n\n"
        )
    tests = TESTS.replace("@DAO_COUNT@", str(GAMES[0][2])).replace(
        "@DA2_COUNT@", str(GAMES[1][2])
    )
    out.append(tests.lstrip("\n"))
    return format_rust("".join(out).rstrip("\n") + "\n")


def format_rust(text):
    """Run the output through rustfmt when it is installed, so the committed file is fmt-clean."""
    rustfmt = shutil.which("rustfmt")
    if rustfmt is None:
        print("gen_tables.py: rustfmt not found; output is not formatted", file=sys.stderr)
        return text
    proc = subprocess.run(
        [rustfmt, "--edition", "2021"],
        input=text,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise GenError(f"rustfmt failed: {proc.stderr.strip()}")
    return proc.stdout


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[1])
    parser.add_argument(
        "--check", action="store_true", help="exit 1 if the committed tables.rs is stale"
    )
    args = parser.parse_args(argv)

    text = generate()
    if args.check:
        current = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
        if current != text:
            print(f"{OUTPUT} is stale; rerun gen_tables.py", file=sys.stderr)
            return 1
        return 0

    OUTPUT.write_text(text, encoding="utf-8")
    for _, static_name, expected in GAMES:
        print(f"{static_name}: {expected} entries")
    print(f"wrote {OUTPUT}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except GenError as err:
        print(f"gen_tables.py: {err}", file=sys.stderr)
        sys.exit(2)
