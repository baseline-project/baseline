//! Baseline's origin load test and reference-site seed generator.
//!
//! - [`load`]: starts the release binary (or uses a running one), drives every
//!   route in the manifest at fixed concurrency and gates on p99 server time.
//! - [`seed`]: pluggable, deterministic seeders that build the reference site.
pub mod args;
pub mod client;
pub mod load;
pub mod seed;
pub mod stats;
