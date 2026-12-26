//! Content: content types, sections, items, revisions, workflow, suggestions, addresses and
//! the rendered-page store. The JSON API is in `routes::content`.
//!
//! Drupal parallels: content types are node types, sections are Paragraphs, items are nodes,
//! and revisions are node revisions (always on, and immutable).
//!
//! - `schema`: field kinds and the shape of content and section type definitions
//! - `details`: an item's own fields, as a list on its page
//! - `validate`, `html`: checking values (formatted text is a strict HTML subset)
//! - `types`: storing content and section types
//! - `steps`: a Steps section's steps, which may have titles
//! - `table`: the rows of a Table section, read from what a spreadsheet pastes
//! - `fields`: one field at a time, and what deleting or re-kinding one would lose (S02–S04)
//! - `items`: items, revisions, workflow transitions, addresses, trash, lists and counts
//! - `workflow`: the five status shapes and the v1 actions between them
//! - `workflows`: custom workflows (S17, S18): named states, moves and who may make them
//! - `suggestions`: agent suggestions on a section (C08)
//! - `redirects`: redirects and conflicts (S14)
//! - `dates`: when and where an item happens, read from its type's fields
//! - `ics`: calendar files, one for each item with a date and a feed for each calendar
//! - `render`: rendered pages, dependency-based invalidation, the `EdgePurger` hook, and the
//!   public page handler with its not-found page
//! - `diff`: compare two revisions (C12)
//! - `review`: the review queue (C14): what waits on whom, what was decided, what changed
//! - `audit`: the append-only audit trail
//! - `actor`: who is acting (placeholder until the auth work lands)
//! - `languages`: the site's languages, fallbacks and what gets translated (T02)
//! - `translations`: translations of items, part by part, through the workflow (C13)
//! - `seed`: bulk seeding for tests and load checks

pub mod actor;
pub mod audit;
pub mod dates;
pub mod details;
pub mod diff;
#[cfg(all(test, feature = "manage"))]
mod email_tests;
pub mod error;
pub mod fields;
pub mod html;
pub mod ics;
#[cfg(all(test, feature = "manage"))]
mod ics_tests;
pub mod items;
pub mod languages;
#[cfg(feature = "manage")]
pub mod page;
pub mod path;
pub mod plain;
pub mod redirects;
pub mod render;
#[cfg(feature = "manage")]
pub mod review;
pub mod schema;
pub mod seed;
pub mod since;
pub mod steps;
#[cfg(feature = "manage")]
pub mod suggestions;
pub mod table;
#[cfg(feature = "manage")]
pub mod translate_api;
pub mod translations;
pub mod types;
pub mod validate;
#[cfg(feature = "manage")]
pub mod views;
pub mod workflow;
pub mod workflows;

#[cfg(all(test, feature = "manage"))]
mod file_field_tests;
#[cfg(all(test, feature = "manage"))]
pub(crate) mod live_settings_tests;
#[cfg(all(test, feature = "manage"))]
mod not_found_tests;
#[cfg(all(test, feature = "manage"))]
mod parts_tests;
#[cfg(all(test, feature = "manage"))]
mod redirect_tests;
#[cfg(all(test, feature = "manage"))]
mod scheduler_tests;
#[cfg(all(test, feature = "manage"))]
mod site_tests;
#[cfg(all(test, feature = "manage"))]
mod tests;
#[cfg(all(test, feature = "manage"))]
mod translation_site_tests;
#[cfg(all(test, feature = "manage"))]
mod trash_tests;
#[cfg(all(test, feature = "manage"))]
mod unpublish_tests;

pub use actor::Actor;
pub use error::Problem;
#[cfg(feature = "manage")]
pub use items::spawn_scheduler;
pub use render::{EdgePurger, NoopPurger, set_edge_purger};
