//! Hash maps and sets with a fixed hasher: the aliases of `aurora::det`, which every crate of the port uses, so that
//! the order a scripted run iterates in is the same in every run (see `aurora::det`).

pub use aurora::det::{HashMap, HashSet};
