//! Scoring the ways a wallet could realize what the user has asked it to do.

#[cfg_attr(not(test), expect(dead_code, reason = "nothing scores a plan yet"))]
pub mod action;
pub mod batch;
pub mod blockspace;
pub(crate) mod decision_space;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "nothing walks or builds the tree yet")
)]
pub(crate) mod decision_tree;
pub mod intent;
pub mod payoff;
pub mod plan;
pub mod queue;
pub mod selection;
pub mod self_spend;
pub mod wallet;

/// Keeps a public trait implementable only inside this crate.
mod sealed {
    pub trait Sealed {}
}
