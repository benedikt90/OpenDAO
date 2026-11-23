//! Hash maps and sets with a fixed hasher. The standard library seeds its hasher per process, so the order a
//! `HashMap` iterates in changes from run to run; any loop over one that picks a target, a dispatch, a spawn
//! or a resource then made a scripted run differ from the last. These aliases hash with `DefaultHasher::new()`,
//! which always uses the same keys, so the same operations iterate in the same order in every run. The engine's
//! own order is not known: this only makes the port repeatable. The dragonage crate re-exports these names.

use std::hash::{BuildHasherDefault, DefaultHasher};

/// A `HashMap` with the fixed hasher (use `HashMap::default()`, not `new`).
pub type HashMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<DefaultHasher>>;

/// A `HashSet` with the fixed hasher (use `HashSet::default()`, not `new`).
pub type HashSet<T> = std::collections::HashSet<T, BuildHasherDefault<DefaultHasher>>;

#[cfg(test)]
mod tests {
    use super::{HashMap, HashSet};

    /// Two maps with the same keys inserted in the same order iterate in the same order, in every process.
    #[test]
    fn the_order_is_the_same_for_the_same_inserts() {
        let order = |keys: &[u32]| {
            let mut map: HashMap<u32, u32> = HashMap::default();
            for &k in keys {
                map.insert(k, k * 2);
            }
            map.keys().copied().collect::<Vec<u32>>()
        };
        let keys: Vec<u32> = (0..64).map(|i| i * 7919).collect();
        assert_eq!(order(&keys), order(&keys));
        let set: HashSet<u32> = keys.iter().copied().collect();
        assert_eq!(set.len(), keys.len());
    }
}
