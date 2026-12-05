//! The admin's HTML screens. Each area is its own module with its own routes
//! and templates under `templates/admin/<area>/`.
//!
//! - `gate`: shared by every admin module. The session gate (`SignedIn`), the
//!   same-origin check for form posts, the page shell, and the problem pages
//!   (403 with "who can", 404, 500).
//! - `account`: sign-in, second step, reset, invitations and My account (G01–G04, G08, H04)
//! - `install`: the installer (G05–G07)
//! - `content`: the Content screens (C01–C16) and the accessibility report (R04)
//! - `editor`: the inline editor (C05–C08, C11, C16 inline, X05, X06)
//! - `sso`: Settings › Single sign-on and People › Role mapping (T12, P12)
//! - `media`: the media library, upload, one file, replace and the picker (M01–M04, M06)
//! - `structure`: content types, fields, sections, addresses and redirects (S01–S06, S14)
//! - `home`: Home, search and notifications (H01–H03)
//! - `settings`: Settings (T01, T03–T08, T11; T12 is `sso`)
//! - `reports`: Site status, activity, broken links, not found, PDFs, pages with issues
//!   (R01–R03, R05, R08, R09; R04 is `content`)
//! - `import`: Content › Import, import from Drupal (G07's third choice starts it too)
//! - `sitebuild`: taxonomies, menus, listings and the page frame (S07–S13)
//! - `forms`: the forms list, the form builder and the answers (S15, S16)
use crate::manifest::Routes;

pub mod account;
pub mod agents;
pub mod content;
pub mod editor;
pub mod forms;
pub mod gate;
pub mod home;
pub mod import;
pub mod install;
pub mod media;
pub mod people;
pub mod reports;
pub mod settings;
pub mod sitebuild;
pub mod sso;
pub mod structure;

/// Every admin screen's routes.
pub fn routes(r: Routes) -> Routes {
    let r = account::routes(r);
    let r = install::routes(r);
    let r = content::routes(r);
    let r = import::routes(r);
    let r = editor::routes(r);
    let r = sso::routes(r);
    let r = media::routes(r);
    let r = people::routes(r);
    let r = agents::routes(r);
    let r = home::routes(r);
    let r = settings::routes(r);
    let r = reports::routes(r);
    let r = sitebuild::routes(r);
    let r = forms::routes(r);
    structure::routes(r)
}
