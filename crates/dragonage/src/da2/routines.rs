//! Dragon Age II script routine coverage, by NWScript name.
//!
//! Dragon Age II numbers its routines differently from Dragon Age: Origins, so the Origins
//! implementations are bound by name. A name binds only if the Dragon Age II routine of that name
//! has the same signature (parameter types, return type and trailing defaults). Everything else is
//! reported here: the Origins implementations that did not bind, and the Dragon Age II routines
//! that have no implementation.

use std::sync::Arc;

use aurora::hash::HashAlgo;
use aurora::resman::ResMan;

use crate::script::host::{DaHost, Unbound};
use crate::script::tables::{DA2_FUNCTIONS, DAO_FUNCTIONS};
use crate::world::World;

/// How the Origins implementations cover the Dragon Age II routine table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coverage {
    /// Dragon Age II routines bound to an Origins implementation.
    pub implemented: usize,
    /// Routines in the Dragon Age II table.
    pub total: usize,
    /// The bound routines, in Dragon Age II table order.
    pub bound: Vec<String>,
    /// Dragon Age II routines with no binding, in table order. Includes the Dragon Age II-only ones.
    pub unbound: Vec<String>,
    /// Origins implementations whose Dragon Age II routine has a different signature. Not bound.
    pub signature_mismatch: Vec<String>,
    /// Origins implementations with no Dragon Age II routine of that name. Not bound.
    pub origins_only: Vec<String>,
    /// Dragon Age II routines whose name the Origins table does not have, in table order.
    pub dragon2_only: Vec<String>,
}

impl Coverage {
    /// The coverage as text: the counts, then the names in each list.
    pub fn summary(&self) -> String {
        let pct = if self.total == 0 {
            0.0
        } else {
            100.0 * self.implemented as f64 / self.total as f64
        };
        let mut out = format!(
            "Dragon Age II routines bound to an Origins implementation: {} of {} ({pct:.1}%)\n",
            self.implemented, self.total
        );
        for (title, names) in [
            (
                "Origins implementations with a different Dragon Age II signature",
                &self.signature_mismatch,
            ),
            (
                "Origins implementations with no Dragon Age II routine of that name",
                &self.origins_only,
            ),
            (
                "Dragon Age II routines with no implementation",
                &self.unbound,
            ),
            (
                "Dragon Age II-only routines (no Origins name)",
                &self.dragon2_only,
            ),
        ] {
            out.push_str(&format!("{title}: {}\n", names.len()));
        }
        out
    }
}

/// The routine coverage of Dragon Age II, against the Origins implementations.
pub fn coverage() -> Coverage {
    let mut world = World::new(Arc::new(ResMan::new(HashAlgo::Fnv64)));
    coverage_in(&mut world)
}

/// [`coverage`] over `world`, which the hosts borrow while they are built.
pub(crate) fn coverage_in(world: &mut World) -> Coverage {
    let host = DaHost::da2(world);
    let (implemented, total) = host.coverage();

    let mut signature_mismatch = Vec::new();
    let mut origins_only = Vec::new();
    for (name, why) in host.unbound() {
        match why {
            Unbound::SignatureMismatch => signature_mismatch.push(name.clone()),
            Unbound::Absent => origins_only.push(name.clone()),
        }
    }
    // Some names are registered by two modules. Both registrations share a signature, so they
    // agree, and one entry is enough.
    signature_mismatch.sort_unstable();
    signature_mismatch.dedup();
    origins_only.sort_unstable();
    origins_only.dedup();

    let dragon2_only = DA2_FUNCTIONS
        .iter()
        .filter(|f| !DAO_FUNCTIONS.iter().any(|o| o.name == f.name))
        .map(|f| f.name.to_string())
        .collect();

    Coverage {
        implemented,
        total,
        bound: host.implemented().into_iter().map(String::from).collect(),
        unbound: host.unregistered().into_iter().map(String::from).collect(),
        signature_mismatch,
        origins_only,
        dragon2_only,
    }
}

#[cfg(test)]
mod tests {
    use nwscript::Variable;

    use super::*;
    use crate::script::host::testing::invoke;

    fn same_signature(
        a: &crate::script::tables::FunctionInfo,
        b: &crate::script::tables::FunctionInfo,
    ) -> bool {
        a.ret == b.ret && a.params == b.params && a.defaults == b.defaults
    }

    #[test]
    fn counts_add_up_against_both_tables() {
        let c = coverage();
        assert_eq!(c.total, DA2_FUNCTIONS.len());
        assert_eq!(c.total, 938);
        assert_eq!(c.implemented, c.bound.len());
        assert_eq!(c.implemented + c.unbound.len(), c.total);

        // Every Origins implementation is bound, mismatched, or missing from Dragon Age II.
        let origins = DaHost::dao(&mut World::new(Arc::new(ResMan::new(HashAlgo::Fnv64))))
            .implemented()
            .len();
        let bound_from_origins = c
            .bound
            .iter()
            .filter(|n| DAO_FUNCTIONS.iter().any(|o| &o.name == n))
            .count();
        assert_eq!(
            origins,
            bound_from_origins + c.signature_mismatch.len() + c.origins_only.len()
        );
    }

    #[test]
    fn bound_routines_have_matching_signatures() {
        let c = coverage();
        for name in &c.bound {
            let a = DA2_FUNCTIONS.iter().find(|f| f.name == name).unwrap();
            let o = DAO_FUNCTIONS
                .iter()
                .find(|f| f.name == name)
                .expect("bound name is in Origins");
            assert!(
                same_signature(a, o),
                "{name} bound with a different signature"
            );
        }
    }

    #[test]
    fn mismatches_really_differ_and_are_not_bound() {
        let c = coverage();
        for name in &c.signature_mismatch {
            let a = DA2_FUNCTIONS.iter().find(|f| f.name == name);
            let o = DAO_FUNCTIONS.iter().find(|f| f.name == name).unwrap();
            if let Some(a) = a {
                assert!(
                    !same_signature(a, o),
                    "{name} reported as mismatched but matches"
                );
            }
            assert!(!c.bound.contains(name));
        }
    }

    #[test]
    fn dragon2_only_names_are_not_in_origins() {
        let c = coverage();
        assert!(!c.dragon2_only.is_empty());
        for name in &c.dragon2_only {
            assert!(!DAO_FUNCTIONS.iter().any(|o| o.name == name));
            assert!(c.unbound.contains(name), "{name} has no implementation");
        }
    }

    #[test]
    fn da2_host_runs_a_bound_origins_routine() {
        let mut world = World::new(Arc::new(ResMan::new(HashAlgo::Fnv64)));
        let mut host = DaHost::da2(&mut world);
        assert!(host.implemented().contains(&"IntToString"));
        assert_eq!(
            invoke(&mut host, "IntToString", vec![Variable::Int(42)]),
            Variable::String("42".into())
        );
        assert!(!world.stats().unimplemented.contains_key("IntToString"));
    }

    #[test]
    fn da2_host_counts_an_unbound_routine_as_unimplemented() {
        let name = coverage().dragon2_only[0].clone();
        let mut world = World::new(Arc::new(ResMan::new(HashAlgo::Fnv64)));
        invoke(&mut DaHost::da2(&mut world), &name, vec![]);
        assert_eq!(world.stats().unimplemented.get(&name), Some(&1));
    }

    #[test]
    fn summary_lists_the_counts() {
        let text = coverage().summary();
        assert!(text.starts_with("Dragon Age II routines bound to an Origins implementation: "));
        assert!(text.contains("Dragon Age II-only routines (no Origins name): "));
    }
}
