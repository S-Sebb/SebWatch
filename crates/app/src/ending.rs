//! End and Kill: what a selected row stands for, and the platform's way of stopping it
//! (`platform::ending`).

use sebwatch_core::model::GroupKey;

pub use crate::platform::ending::{Plan, System};

/// What a row stands for, as far as ending it goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Endable {
    /// An app or one of its groups.
    Groups(Vec<GroupKey>),
    Process(u32),
    /// Nothing to end, and why.
    Nothing(String),
}
