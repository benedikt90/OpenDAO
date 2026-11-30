//! The Dragon Age script host: resolves ACTION routines through the generated
//! tables and dispatches the ones implemented so far.
//!
//! Two kinds of routine can be registered. A pure routine only reads its
//! arguments and sets its result (the math and string modules). A world
//! routine also gets the [`World`] the script runs in (the object, event and
//! module modules). The host borrows the world for as long as it runs. A
//! routine that runs another script builds a new host over the same world.

use crate::det::HashMap;
use std::sync::OnceLock;

use nwscript::{Error, FunctionContext, Host, Signature, Variable};

use super::funcs_actions;
use super::funcs_ai;
use super::funcs_audit;
use super::funcs_combat;
use super::funcs_creature;
use super::funcs_effects;
use super::funcs_event;
use super::funcs_game;
use super::funcs_group;
use super::funcs_items;
use super::funcs_math;
use super::funcs_misc;
use super::funcs_module;
use super::funcs_object;
use super::funcs_patrol;
use super::funcs_projectile;
use super::funcs_query;
use super::funcs_rules;
use super::funcs_sound;
use super::funcs_state;
use super::funcs_string;
use super::tables::{Default as ScriptDefault, FunctionInfo, DA2_FUNCTIONS, DAO_FUNCTIONS};
use crate::da2::GameVariant;
use crate::world::World;

/// Whether `DAO_TRACE` is set: every routine call a script makes is then printed to stderr.
pub fn trace_enabled() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("DAO_TRACE").is_some())
}

/// The script-name filter of `DAO_TRACE`. `DAO_TRACE=<text>` prints only the calls made while a
/// script whose name contains `<text>` runs (`DAO_TRACE=1`, or an empty value, prints every call).
fn trace_filter() -> Option<&'static str> {
    static FILTER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FILTER
        .get_or_init(|| {
            let text = std::env::var("DAO_TRACE").ok()?;
            (!text.is_empty() && text != "1").then_some(text)
        })
        .as_deref()
}

/// Whether a call made by the running script `script` is printed under `filter` (see `trace_filter`).
fn trace_matches(filter: Option<&str>, script: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(name) => script.is_some_and(|script| script.contains(name)),
    }
}

#[cfg(test)]
mod trace_filter_tests {
    use super::trace_matches;

    #[test]
    fn no_filter_prints_every_call() {
        assert!(trace_matches(None, None));
        assert!(trace_matches(None, Some("cli000ar_army_deployment.ncs")));
    }

    #[test]
    fn a_filter_prints_only_the_named_script() {
        let f = Some("cli000ar_army_deployment");
        assert!(trace_matches(f, Some("cli000ar_army_deployment.ncs")));
        assert!(!trace_matches(f, Some("cli000cr_army_ds.ncs")));
        assert!(!trace_matches(f, None));
    }
}

/// A pure routine. It reads `ctx.params` and sets `ctx.ret`.
pub type RoutineFn = fn(&mut FunctionContext<'_>) -> Result<(), Error>;

/// A routine that needs the game state. It also reads and writes the world.
pub type WorldRoutineFn = fn(&mut World, &mut FunctionContext<'_>) -> Result<(), Error>;

#[derive(Clone, Copy)]
enum Routine {
    Pure(RoutineFn),
    World(WorldRoutineFn),
}

/// What registering every routine leaves in a host: see [`DaHost::registered`].
struct Registration {
    routines: HashMap<u16, Routine>,
    unbound: Vec<(String, Unbound)>,
    duplicates: Vec<&'static str>,
}

/// A `nwscript::Host` backed by one engine's routine table, running against `world`.
pub struct DaHost<'w> {
    table: &'static [FunctionInfo],
    routines: HashMap<u16, Routine>,
    world: &'w mut World,
    /// Set for a host over another game's table. Its name registrations bind into `table` only
    /// when the signature matches this reference table's (Dragon Age: Origins).
    reference: Option<&'static [FunctionInfo]>,
    /// Name registrations that did not bind, in registration order. Lenient hosts only.
    unbound: Vec<(String, Unbound)>,
    /// Routines registered for an id that already had one, in registration order. A later
    /// registration replaces the earlier one, so this is a mistake to fix, not a choice.
    duplicates: Vec<&'static str>,
}

/// Why a name registration in a lenient host did not bind a routine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unbound {
    /// The table has no routine of this name.
    Absent,
    /// The table's routine of this name has a different signature from the one the
    /// implementation was written for. Binding it would pass the script's arguments wrongly.
    SignatureMismatch,
}

impl<'w> DaHost<'w> {
    /// A host for `table` with no routines registered.
    pub fn new(table: &'static [FunctionInfo], world: &'w mut World) -> Self {
        DaHost {
            table,
            routines: HashMap::default(),
            world,
            reference: None,
            unbound: Vec::new(),
            duplicates: Vec::new(),
        }
    }

    /// The Dragon Age: Origins host, with every ported routine registered.
    pub fn dao(world: &'w mut World) -> Self {
        static REGISTERED: OnceLock<Registration> = OnceLock::new();
        Self::registered(&REGISTERED, DaHost::new(DAO_FUNCTIONS, world))
    }

    /// The Dragon Age II host. Every routine that Dragon Age: Origins implements is bound by
    /// name, where the Dragon Age II table has a routine of that name with the same signature.
    /// See [`crate::da2`] for what that covers and [`DaHost::unbound`] for what it does not.
    pub fn da2(world: &'w mut World) -> Self {
        static REGISTERED: OnceLock<Registration> = OnceLock::new();
        let mut host = DaHost::new(DA2_FUNCTIONS, world);
        host.reference = Some(DAO_FUNCTIONS);
        Self::registered(&REGISTERED, host)
    }

    /// `host` with every ported routine registered. The registration is the same on every
    /// call and binds only function pointers, so the first call's result is kept in `cache`
    /// and later hosts copy it. Building it per script run cost more than the run itself.
    fn registered(cache: &'static OnceLock<Registration>, mut host: Self) -> Self {
        if let Some(done) = cache.get() {
            host.routines = done.routines.clone();
            host.unbound = done.unbound.clone();
            host.duplicates = done.duplicates.clone();
            return host;
        }
        register_all(&mut host);
        let _ = cache.set(Registration {
            routines: host.routines.clone(),
            unbound: host.unbound.clone(),
            duplicates: host.duplicates.clone(),
        });
        host
    }

    /// The host for `variant`.
    pub fn for_variant(variant: GameVariant, world: &'w mut World) -> Self {
        match variant {
            GameVariant::Origins => DaHost::dao(world),
            GameVariant::Dragon2 => DaHost::da2(world),
        }
    }

    /// The table entry for `id`.
    pub fn info(&self, id: u16) -> Option<&'static FunctionInfo> {
        self.table.get(usize::from(id)).filter(|f| f.id == id).or_else(|| {
            self.table.binary_search_by_key(&id, |f| f.id).ok().map(|i| &self.table[i])
        })
    }

    /// Register pure `routine` for function `id`. Returns false if the table has no such id.
    pub fn register(&mut self, id: u16, routine: RoutineFn) -> bool {
        self.insert(id, Routine::Pure(routine))
    }

    /// Register world `routine` for function `id`. Returns false if the table has no such id.
    pub fn register_world(&mut self, id: u16, routine: WorldRoutineFn) -> bool {
        self.insert(id, Routine::World(routine))
    }

    /// Register pure `routine` under its NWScript name. Returns false if the table has no such name.
    /// A lenient host records a missing name in [`DaHost::unbound`] and returns true instead.
    pub fn register_by_name(&mut self, name: &str, routine: RoutineFn) -> bool {
        if self.reference.is_some() {
            return self.bind_by_name(name, Routine::Pure(routine));
        }
        match self.id_of(name) {
            Some(id) => self.register(id, routine),
            None => false,
        }
    }

    /// Register world `routine` under its NWScript name. Returns false if the table has no such name.
    /// A lenient host records a missing name in [`DaHost::unbound`] and returns true instead.
    pub fn register_world_by_name(&mut self, name: &str, routine: WorldRoutineFn) -> bool {
        if self.reference.is_some() {
            return self.bind_by_name(name, Routine::World(routine));
        }
        match self.id_of(name) {
            Some(id) => self.register_world(id, routine),
            None => false,
        }
    }

    /// Whether the routine named `name` has a body registered.
    pub fn is_registered_by_name(&self, name: &str) -> bool {
        self.id_of(name)
            .is_some_and(|id| self.routines.contains_key(&id))
    }

    /// (implemented, total) routines in this table.
    pub fn coverage(&self) -> (usize, usize) {
        (self.routines.len(), self.table.len())
    }

    /// The NWScript names of the table entries with no routine registered, in table order.
    pub fn unregistered(&self) -> Vec<&'static str> {
        self.table
            .iter()
            .filter(|f| !self.routines.contains_key(&f.id))
            .map(|f| f.name)
            .collect()
    }

    /// The NWScript names of the table entries with a routine registered, in table order.
    pub fn implemented(&self) -> Vec<&'static str> {
        self.table
            .iter()
            .filter(|f| self.routines.contains_key(&f.id))
            .map(|f| f.name)
            .collect()
    }

    /// The name registrations of a lenient host that did not bind, in registration order.
    /// Always empty for the Dragon Age: Origins host.
    pub fn unbound(&self) -> &[(String, Unbound)] {
        &self.unbound
    }

    /// The NWScript names registered more than once, in registration order. Always empty when
    /// every routine is registered by one module only.
    pub fn duplicates(&self) -> &[&'static str] {
        &self.duplicates
    }

    fn id_of(&self, name: &str) -> Option<u16> {
        self.table.iter().find(|f| f.name == name).map(|f| f.id)
    }

    /// Bind `routine` to the table entry named `name`, if the reference table has the same
    /// signature for it. Returns true, since the name is expected to be missing in some tables.
    fn bind_by_name(&mut self, name: &str, routine: Routine) -> bool {
        let table = self.table;
        let Some(info) = table.iter().find(|f| f.name == name) else {
            self.unbound.push((name.to_string(), Unbound::Absent));
            return true;
        };
        let same = self
            .reference
            .and_then(|table| table.iter().find(|f| f.name == name))
            .is_some_and(|reference| same_signature(reference, info));
        if same {
            self.insert(info.id, routine);
        } else {
            self.unbound
                .push((name.to_string(), Unbound::SignatureMismatch));
        }
        true
    }

    fn insert(&mut self, id: u16, routine: Routine) -> bool {
        let Some(info) = self.info(id) else {
            return false;
        };
        if self.routines.insert(id, routine).is_some() {
            self.duplicates.push(info.name);
        }
        true
    }
}

/// Register every ported routine module, in the order the host has always used.
fn register_all(host: &mut DaHost<'_>) {
    funcs_math::register(host);
    funcs_string::register(host);
    funcs_object::register(host);
    funcs_event::register(host);
    funcs_module::register(host);
    funcs_creature::register(host);
    funcs_misc::register(host);
    funcs_group::register(host);
    funcs_state::register(host);
    funcs_rules::register(host);
    funcs_query::register(host);
    funcs_game::register(host);
    funcs_actions::register(host);
    funcs_items::register(host);
    funcs_ai::register(host);
    funcs_effects::register(host);
    funcs_combat::register(host);
    funcs_sound::register(host);
    funcs_projectile::register(host);
    // Last, and additive: it skips what the modules above registered.
    funcs_audit::register(host);
    funcs_patrol::register(host);
}

/// True if `a` and `b` take the same parameter types, return the same type, and have the same
/// defaults for the trailing parameters: the signature a routine implementation relies on.
fn same_signature(a: &FunctionInfo, b: &FunctionInfo) -> bool {
    a.ret == b.ret && a.params == b.params && a.defaults == b.defaults
}

impl nwscript::StaticSignature for FunctionInfo {
    fn name(&self) -> &str {
        self.name
    }
    fn return_type(&self) -> nwscript::Type {
        self.ret
    }
    fn parameters(&self) -> &[nwscript::Type] {
        self.params
    }
    fn minimum_args(&self) -> usize {
        self.defaults.partition_point(Option::is_none)
    }
    fn append_defaults(&self, specified: usize, params: &mut Vec<Variable>) {
        params.extend(self.defaults[specified..].iter().flatten().map(|d| d.to_variable()));
    }
}

impl Host for DaHost<'_> {
    fn warning(&mut self, message: &str) {
        self.world.note_warning_text(message);
    }

    fn signature(&self, routine: u16) -> Option<Signature> {
        self.info(routine).map(FunctionInfo::signature)
    }

    fn static_signature(&self, routine: u16) -> Option<&'static dyn nwscript::StaticSignature> {
        if !std::ptr::eq(self.table, DAO_FUNCTIONS) && !std::ptr::eq(self.table, DA2_FUNCTIONS) {
            return None;
        }
        self.info(routine).map(|info| info as &dyn nwscript::StaticSignature)
    }

    fn call(&mut self, routine: u16, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
        let info = self.info(routine).ok_or(Error::UnknownRoutine(routine))?;
        if crate::profile::names_enabled() {
            crate::profile::count_named(&format!("routine {}", info.name), 1);
        }

        // A signature cannot name the caller, so an OBJECT_SELF default holds a
        // placeholder. Every parameter the script left out gets the caller.
        for (i, default) in info.defaults.iter().enumerate().skip(ctx.params_specified) {
            if matches!(default, Some(ScriptDefault::ObjectSelf)) {
                if let Some(slot) = ctx.params.get_mut(i) {
                    *slot = Variable::Object(ctx.caller);
                }
            }
        }

        let result = match self.routines.get(&routine).copied() {
            Some(Routine::Pure(run)) => run(ctx),
            Some(Routine::World(run)) => run(self.world, ctx),
            None => {
                self.world.note_unimplemented(info.name);
                ctx.ret = Variable::default_of(info.ret);
                Ok(())
            }
        };
        if trace_enabled()
            && trace_matches(
                trace_filter(),
                self.world.script_stack.last().map(String::as_str),
            )
        {
            let depth = self.world.script_stack.len();
            let known = self.routines.contains_key(&routine);
            eprintln!(
                "{:indent$}{}{}({}) -> {:?}",
                "",
                if known { "" } else { "UNIMPL " },
                info.name,
                ctx.params
                    .iter()
                    .take(ctx.params_specified.max(1).min(ctx.params.len()))
                    .map(|p| format!("{p:?}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                ctx.ret,
                indent = depth * 2
            );
        }
        result
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use nwscript::{ObjectId, VariableContainer};

    use super::*;

    /// Call the routine `name` the way the VM does: the given arguments first,
    /// then the signature defaults for the rest.
    pub(crate) fn invoke(host: &mut DaHost<'_>, name: &str, args: Vec<Variable>) -> Variable {
        let id = host
            .table
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("no routine {name}"))
            .id;
        let sig = host.signature(id).expect("signature");

        let argc = args.len();
        let mut params: Vec<Variable> = sig
            .params
            .iter()
            .map(|&t| Variable::default_of(t))
            .collect();
        let first_default = params.len() - sig.defaults.len();
        for (slot, default) in params[first_default..].iter_mut().zip(&sig.defaults) {
            *slot = default.clone();
        }
        for (slot, arg) in params.iter_mut().zip(args) {
            *slot = arg;
        }

        let mut env = VariableContainer::default();
        let mut ctx = FunctionContext {
            params,
            params_specified: argc,
            ret: Variable::default_of(sig.ret),
            caller: ObjectId(0x1234),
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        host.call(id, &mut ctx).expect("call");
        ctx.ret
    }
}

#[cfg(test)]
mod tests {
    use nwscript::{Error, FunctionContext, Host, ObjectId, Variable, VariableContainer};

    use super::testing::invoke;
    use super::*;
    use crate::script::tables::{
        dao_function, DA2_FUNCTIONS, OBJECT_SELF as OBJECT_SELF_PLACEHOLDER,
    };
    use crate::world::World;

    fn unused(_ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
        panic!("should not run")
    }

    fn world_unused(_w: &mut World, _ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
        panic!("should not run")
    }

    fn test_world() -> World {
        World::new(std::sync::Arc::new(aurora::resman::ResMan::new(
            aurora::hash::HashAlgo::Fnv64,
        )))
    }

    #[test]
    fn static_signatures_preserve_the_owned_layout_and_defaults() {
        use nwscript::StaticSignature;

        for info in DAO_FUNCTIONS.iter().chain(DA2_FUNCTIONS) {
            let owned = info.signature();
            assert_eq!(info.minimum_args(), owned.minimum_args(), "{}", info.name);
            assert_eq!(info.defaults.len(), info.params.len(), "{}", info.name);
            assert!(!matches!(info.ret, nwscript::Type::Any | nwscript::Type::Reference | nwscript::Type::ScriptState));
            assert!(!info.params.contains(&nwscript::Type::Void));
            for count in owned.minimum_args()..=info.params.len() {
                let mut expected = Vec::new();
                owned.append_defaults(count, &mut expected);
                let mut actual = Vec::new();
                info.append_defaults(count, &mut actual);
                assert_eq!(actual, expected, "{} with {count} arguments", info.name);
                for (&param, default) in info.params[count..].iter().zip(&actual) {
                    assert!(param == nwscript::Type::Any || default.type_of() == param, "{}", info.name);
                }
            }
        }
    }

    #[test]
    fn dao_host_registers_the_ported_routines() {
        let mut world = test_world();
        let host = DaHost::dao(&mut world);
        let (implemented, total) = host.coverage();
        assert_eq!(total, DAO_FUNCTIONS.len());
        assert!(implemented >= funcs_math::ROUTINES.len() + funcs_string::ROUTINES.len());
    }

    #[test]
    fn every_routine_is_registered_once() {
        let mut world = test_world();
        let dao = DaHost::dao(&mut world);
        assert_eq!(dao.duplicates(), &[] as &[&str]);
        drop(dao);
        let da2 = DaHost::da2(&mut world);
        assert_eq!(da2.duplicates(), &[] as &[&str]);
    }

    #[test]
    fn signature_comes_from_the_table() {
        let mut world = test_world();
        let host = DaHost::dao(&mut world);
        let sig = host.signature(9).expect("GetM2DAString");
        assert_eq!(sig.name, "GetM2DAString");
        assert_eq!(sig.defaults, vec![Variable::String(String::new())]);
        assert!(host.signature(0xFFFF).is_none());
    }

    #[test]
    fn unregistered_routine_returns_a_default_and_is_counted() {
        let mut world = test_world();
        {
            let mut host = DaHost::new(DAO_FUNCTIONS, &mut world);
            assert_eq!(
                invoke(&mut host, "GetHero", vec![]),
                Variable::Object(ObjectId::INVALID)
            );
            assert_eq!(
                invoke(&mut host, "GetHero", vec![]),
                Variable::Object(ObjectId::INVALID)
            );
            assert_eq!(host.coverage(), (0, DAO_FUNCTIONS.len()));
        }
        assert_eq!(world.stats().unimplemented.get("GetHero"), Some(&2));
    }

    #[test]
    fn unknown_id_is_an_error() {
        let mut world = test_world();
        let mut host = DaHost::dao(&mut world);
        let mut env = VariableContainer::default();
        let mut ctx = FunctionContext {
            params: vec![],
            params_specified: 0,
            ret: Variable::Void,
            caller: ObjectId::INVALID,
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        assert!(matches!(
            host.call(0xFFFF, &mut ctx),
            Err(Error::UnknownRoutine(0xFFFF))
        ));
    }

    #[test]
    fn register_rejects_ids_and_names_outside_the_table() {
        let mut world = test_world();
        let mut host = DaHost::new(DAO_FUNCTIONS, &mut world);
        assert!(!host.register(0xFFFF, unused));
        assert!(!host.register_by_name("NoSuchRoutine", unused));
        assert!(!host.register_world_by_name("NoSuchRoutine", world_unused));
        assert!(host.register_by_name("GetHero", unused));
        assert_eq!(host.coverage().0, 1);
    }

    #[test]
    fn omitted_object_self_defaults_become_the_caller() {
        fn check_caller(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            assert!(!ctx
                .params
                .contains(&Variable::Object(OBJECT_SELF_PLACEHOLDER)));
            assert!(ctx.params.contains(&Variable::Object(ctx.caller)));
            Ok(())
        }

        let id = DAO_FUNCTIONS
            .iter()
            .find(|f| f.defaults.contains(&Some(ScriptDefault::ObjectSelf)))
            .expect("a routine with an OBJECT_SELF default")
            .id;
        let mut world = test_world();
        let mut host = DaHost::new(DAO_FUNCTIONS, &mut world);
        assert!(host.register(id, check_caller));

        let sig = host.signature(id).unwrap();
        let mut params: Vec<Variable> = sig
            .params
            .iter()
            .map(|&t| Variable::default_of(t))
            .collect();
        let first_default = params.len() - sig.defaults.len();
        for (slot, default) in params[first_default..].iter_mut().zip(&sig.defaults) {
            *slot = default.clone();
        }
        let mut env = VariableContainer::default();
        let mut ctx = FunctionContext {
            params,
            params_specified: first_default,
            ret: Variable::default_of(sig.ret),
            caller: ObjectId(0x1234),
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        host.call(id, &mut ctx).unwrap();
    }

    /// A reference table (Origins) and a target table (Dragon Age II) that differ in one routine
    /// signature each, and a routine only the target has.
    static REF_TABLE: &[FunctionInfo] = &[
        FunctionInfo {
            id: 0,
            name: "Same",
            ret: nwscript::Type::Int,
            params: &[nwscript::Type::Int],
            defaults: &[None],
        },
        FunctionInfo {
            id: 1,
            name: "Changed",
            ret: nwscript::Type::Int,
            params: &[nwscript::Type::Int],
            defaults: &[None],
        },
        FunctionInfo {
            id: 2,
            name: "Defaulted",
            ret: nwscript::Type::Void,
            params: &[nwscript::Type::Int, nwscript::Type::Int],
            defaults: &[None, Some(ScriptDefault::Int(1))],
        },
    ];

    static TARGET_TABLE: &[FunctionInfo] = &[
        FunctionInfo {
            id: 0,
            name: "Same",
            ret: nwscript::Type::Int,
            params: &[nwscript::Type::Int],
            defaults: &[None],
        },
        FunctionInfo {
            id: 1,
            name: "Changed",
            ret: nwscript::Type::Int,
            params: &[nwscript::Type::String],
            defaults: &[None],
        },
        FunctionInfo {
            id: 2,
            name: "Defaulted",
            ret: nwscript::Type::Void,
            params: &[nwscript::Type::Int, nwscript::Type::Int],
            defaults: &[None, Some(ScriptDefault::Int(2))],
        },
        FunctionInfo {
            id: 3,
            name: "TargetOnly",
            ret: nwscript::Type::Void,
            params: &[],
            defaults: &[],
        },
    ];

    fn noop(_ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
        Ok(())
    }

    #[test]
    fn name_binding_requires_the_same_signature() {
        let mut world = test_world();
        let mut host = DaHost::new(TARGET_TABLE, &mut world);
        host.reference = Some(REF_TABLE);

        // Lenient: a missing name still reports success, and the unbound list says why.
        assert!(host.register_by_name("Same", noop));
        assert!(host.register_by_name("Changed", noop));
        assert!(host.register_by_name("Defaulted", noop));
        assert!(host.register_world_by_name("Missing", world_unused));

        assert_eq!(host.implemented(), vec!["Same"]);
        assert_eq!(
            host.unregistered(),
            vec!["Changed", "Defaulted", "TargetOnly"]
        );
        assert_eq!(
            host.unbound(),
            [
                ("Changed".to_string(), Unbound::SignatureMismatch),
                ("Defaulted".to_string(), Unbound::SignatureMismatch),
                ("Missing".to_string(), Unbound::Absent),
            ]
        );
    }

    #[test]
    fn origins_host_is_strict_about_names() {
        let mut world = test_world();
        let mut host = DaHost::new(TARGET_TABLE, &mut world);
        assert!(!host.register_by_name("Missing", noop));
        assert!(host.unbound().is_empty());
    }

    #[test]
    fn da2_table_is_separate() {
        assert!(dao_function(502).is_some());
        assert_eq!(DA2_FUNCTIONS.len(), 938);
    }
}
