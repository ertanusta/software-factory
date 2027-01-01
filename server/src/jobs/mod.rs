//! Job domain: types, stage transition rules, persistent store and panel endpoints.

pub mod chain;
pub mod diff;
pub mod gate;
pub mod lint;
pub mod model;
pub mod routes;
pub mod rules;
pub mod split;
pub mod store;

pub use store::JobStore;
