//! Factory's layer for running Claude Code agents.

pub mod browser;
pub mod http_probe;
pub mod managed;
pub mod orphans;
pub mod prompts;
pub mod runner;
pub mod transcript;

#[cfg(test)]
pub(crate) mod testutil;
