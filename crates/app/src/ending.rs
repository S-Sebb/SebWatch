//! End and Kill: what a selected row stands for, and the platform's way of stopping it
//! (`platform::ending`).

use sebwatch_core::model::GroupKey;

pub use crate::platform::ending::{Plan, System};

/// What a row stands for, as far as ending it goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Endable {
    /// An app or one of its groups.
    Groups(Vec<GroupKey>),
    /// A process by its PID and its start as the reading saw it ([`ProcessRow::start`]), which
    /// tells it from a later process under the same PID.
    ///
    /// [`ProcessRow::start`]: sebwatch_core::model::ProcessRow::start
    Process { pid: u32, start: u64 },
    /// Nothing to end, and why.
    Nothing(String),
}
