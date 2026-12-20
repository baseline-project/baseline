//! Settings the public pages read as well as the admin: the stored values ([`store`]) and the
//! per-site copy kept in memory ([`runtime`]). The Settings screens are `admin::settings`, which
//! re-exports these.
pub mod runtime;
pub mod store;
