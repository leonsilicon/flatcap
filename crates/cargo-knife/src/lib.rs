//! Decides which modules of a crate go into which slice, for `cargo knife`. The README has the command.

mod cut;

pub use cut::{cut, groups, Module};
