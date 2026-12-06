//! The People screens: P01 People, P02 Person, P03 Invite people, P04 Roles, P05 Role
//! permissions, P06 Who can do this?, P11 Audit log. Role mapping (P12) is in `admin::sso`;
//! the agent screens (P07–P10, R07) are in `admin::agents`.
//!
//! Agents are actors here like people: every list of "who" names both, an agent with the bot
//! mark (`_ui.html`'s `avatar`).
//!
//! JSON for agents and scripts: `GET /api/v1/people/audit` (`people.audit.list`) and
//! `GET /api/v1/people/who-can` (`people.who_can`); the rest of these screens sit on the
//! existing `/api/v1/people…` routes in `auth::people`.
use crate::manifest::Routes;

pub mod audit;
pub mod fmt;
pub mod invite;
pub mod list;
pub mod person;
pub mod roles;
#[cfg(test)]
mod site_tests;

pub fn routes(r: Routes) -> Routes {
    let r = list::routes(r);
    let r = invite::routes(r);
    let r = roles::routes(r);
    let r = audit::routes(r);
    // Last: `/admin/people/{id}` after the fixed addresses above.
    person::routes(r)
}

/// Form posts from the people screens.
pub(crate) const FORM: &str = "application/x-www-form-urlencoded";
