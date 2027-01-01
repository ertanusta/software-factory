//! Slot lifecycle: leasing, worktree, app processes, test/commit, cleanup and watchdog.

pub mod env;
pub mod lease;
pub mod worktree;
#[cfg(test)]
pub mod testutil;
pub mod procs;
pub mod runner;
pub mod teardown;
pub mod watchdog;
pub mod routes;
