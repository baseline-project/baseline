//! Permission strings (moved from `auth`, which re-exports them as `auth::permissions`, so the
//! public edition can name them without compiling sign-in).

/// Everything.
pub const ALL: &str = "*";
pub const PEOPLE_VIEW: &str = "people.view";
pub const PEOPLE_INVITE: &str = "people.invite";
/// Change roles and departments, turn accounts off, sign people out.
pub const PEOPLE_MANAGE: &str = "people.manage";
pub const AGENTS_CONNECT: &str = "agents.connect";
/// Site settings, including roles and single sign-on.
pub const SETTINGS_CHANGE: &str = "settings.change";
/// See agent requests and activity, and decide on requests (P10, R07).
pub const AGENTS_REVIEW: &str = "agents.review";
/// See content, its revisions, the trash and redirects.
pub const CONTENT_VIEW: &str = "content.view";
/// Create and change content, send it for review. Move it to and from the trash, and change a
/// page's address, title for search and sharing image, until it is live or scheduled.
pub const CONTENT_EDIT: &str = "content.edit";
/// Send content back to its author from review.
pub const CONTENT_REVIEW: &str = "content.review";
/// Publish, schedule, unpublish and archive. For a page that is live or scheduled, also needed
/// to move it to or from the trash and to change its address, title for search or sharing
/// image (visitors see those at once).
pub const CONTENT_PUBLISH: &str = "content.publish";
/// Delete for good from the trash.
pub const CONTENT_DELETE: &str = "content.delete";
/// Content types, fields, sections, addresses and redirects (the Structure screens).
pub const STRUCTURE_CHANGE: &str = "structure.change";
/// See the media library, a file and where it is used.
pub const MEDIA_VIEW: &str = "media.view";
/// Upload files.
pub const MEDIA_UPLOAD: &str = "media.upload";
/// Change alt text, captions, focal points and crops; replace a file.
pub const MEDIA_EDIT: &str = "media.edit";
/// Delete files.
pub const MEDIA_DELETE: &str = "media.delete";
/// See the audit log (P11): every change by a person or an agent.
pub const AUDIT_VIEW: &str = "audit.view";
/// See the reports: site status, activity, broken links, not found, accessibility (R01–R09).
pub const REPORTS_VIEW: &str = "reports.view";
/// Build forms: questions, rules, where answers go (S16).
pub const FORMS_CHANGE: &str = "forms.change";
/// Read, export and delete what people send with forms (S15).
pub const FORMS_SUBMISSIONS_VIEW: &str = "forms.submissions.view";

/// The catalogue shown when editing a role (P05).
pub const CATALOGUE: &[(&str, &str, &str)] = &[
    (
        "Content",
        CONTENT_VIEW,
        "See content, revisions and the trash",
    ),
    (
        "Content",
        CONTENT_EDIT,
        "Create and change content, and send it for review",
    ),
    ("Content", CONTENT_REVIEW, "Send content back to its author"),
    (
        "Content",
        CONTENT_PUBLISH,
        "Publish, schedule, unpublish and archive, and delete, restore or change the address, title for search or sharing image of a live page",
    ),
    ("Content", CONTENT_DELETE, "Delete content for good"),
    ("Media", MEDIA_VIEW, "See the media library"),
    ("Media", MEDIA_UPLOAD, "Upload files"),
    (
        "Media",
        MEDIA_EDIT,
        "Change alt text, captions and crops, and replace files",
    ),
    ("Media", MEDIA_DELETE, "Delete files"),
    ("People", PEOPLE_VIEW, "See the list of people"),
    ("People", PEOPLE_INVITE, "Invite people"),
    ("People", PEOPLE_MANAGE, "Change roles and departments"),
    ("Settings", AGENTS_CONNECT, "Connect agents"),
    ("Settings", SETTINGS_CHANGE, "Change site settings"),
    ("Settings", AGENTS_REVIEW, "Review what agents ask to do"),
    (
        "Reports",
        REPORTS_VIEW,
        "See site status, activity and the reports",
    ),
    (
        "Structure",
        STRUCTURE_CHANGE,
        "Change content types, sections, taxonomies, menus, listings, the page frame, addresses and redirects",
    ),
    ("Settings", AUDIT_VIEW, "See the audit log"),
    (
        "Structure",
        FORMS_CHANGE,
        "Build forms and choose where answers go",
    ),
    (
        "Structure",
        FORMS_SUBMISSIONS_VIEW,
        "Read, download and delete what people send with forms",
    ),
];
