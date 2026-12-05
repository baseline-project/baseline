//! People and agents for the People screens (P01–P11): roles beside `editor`, real-looking
//! names, invited and turned-off accounts, a single sign-on provider with groups and
//! departments, and the agents (`cx.id("agent", n)`) that content suggestions point at.
//! Runs after `editors` and before `content`.
//!
//! Fixed: `id agent 0` is "Permit Desk agent" (suggest only), 1 "Meeting clerk" (draft), 2
//! "Link checker" (read only), 3 "Migration importer" (act alone, its token expired).
use super::{BoxFuture, Outcome, SeedCx, Seeder, editors::EDITOR_ROLE_ID};
use chrono::Duration;
use uuid::Uuid;

pub struct People;

/// name, connects as, description, policy, role, departments, content types, actions per hour.
type AgentSeed = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Uuid,
    &'static [&'static str],
    &'static [&'static str],
    i32,
);

/// The single sign-on provider seeded people sign in with.
pub const PROVIDER_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_00000000a440);

const FIRST: &[&str] = &[
    "Dana", "Luis", "Priya", "Tom", "Marisol", "Aisha", "Jon", "Ruth", "Helen", "Omar", "Ben",
    "Carla", "Grace", "Samir", "Lena", "Victor", "Nora", "Kwame", "Ines", "Paul", "Mei", "Tariq",
    "Rosa", "Felix", "Hana",
];
const LAST: &[&str] = &[
    "Okafor",
    "Ferreira",
    "Raman",
    "Whitlock",
    "Vega",
    "Karim",
    "Pruitt",
    "Delacroix",
    "Marsh",
    "Haddad",
    "Hallett",
    "Nunez",
    "Lindqvist",
    "Osei",
    "Tanaka",
    "Moreau",
    "Brennan",
    "Abara",
];
pub const DEPARTMENTS: &[&str] = &[
    "Clerk's office",
    "Public Works",
    "Parks and Recreation",
    "Library",
    "Planning",
    "Harbor",
    "Services",
];
const GROUPS: &[&str] = &[
    "WEB-Editors-DPW",
    "WEB-Reviewers",
    "WEB-Editors-Clerk",
    "WEB-Authors",
];

/// (n, slug, name, description, permissions)
pub const ROLES: &[(u64, &str, &str, &str, &str)] = &[
    (
        0,
        "site_builder",
        "Site builder",
        "Can change how the site is built: content types, sections, menus and listings. Cannot manage people.",
        "{content.view,content.edit,content.publish,structure.change,media.view,media.upload,media.edit,people.view}",
    ),
    (
        1,
        "author",
        "Author",
        "Can write and edit their own content. Someone else publishes it.",
        "{content.view,content.edit,media.view,media.upload}",
    ),
    (
        2,
        "reviewer",
        "Reviewer",
        "Can read everything and approve or send back content. Cannot edit.",
        "{content.view,content.review,content.publish,agents.review,people.view,audit.view}",
    ),
    (
        4,
        "reader",
        "Reader",
        "Can read content and suggest changes. Cannot publish.",
        "{content.view,content.edit}",
    ),
    (
        3,
        "read_only",
        "Read only",
        "Can see content and reports. Cannot change anything.",
        "{content.view,media.view,people.view}",
    ),
];

impl Seeder for People {
    fn name(&self) -> &'static str {
        "people"
    }

    /// People and agents go with `principal` (the editors seeder truncates it).
    fn tables(&self) -> &'static [&'static str] {
        &[]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            let mut rng = cx.rng(self.name());
            let now = cx.recent;
            let mut rows = 0u64;
            let mut tx = cx.db.begin().await?;
            sqlx::query(
                "UPDATE role SET description = 'Can create, edit and publish content in their departments.',
                                 permissions = '{content.view,content.edit,content.review,content.publish,media.view,media.upload,media.edit,people.view,agents.review,audit.view}'
                  WHERE id = $1",
            )
            .bind(EDITOR_ROLE_ID)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE role SET description = 'Can do everything, including people, settings and who can do what.'
                  WHERE slug = 'administrator'",
            )
            .execute(&mut *tx)
            .await?;
            for (n, slug, name, desc, perms) in ROLES {
                sqlx::query(
                    "INSERT INTO role (id, slug, name, description, permissions) VALUES ($1, $2, $3, $4, $5::text[])
                     ON CONFLICT (slug) DO UPDATE SET name = EXCLUDED.name, description = EXCLUDED.description,
                                                      permissions = EXCLUDED.permissions",
                )
                .bind(cx.id("role", *n))
                .bind(slug)
                .bind(name)
                .bind(desc)
                .bind(perms)
                .execute(&mut *tx)
                .await?;
                rows += 1;
            }
            sqlx::query(
                "INSERT INTO oidc_provider (id, name, vendor, issuer_url, client_id, redirect_url, enabled)
                 VALUES ($1, 'Town staff', 'Microsoft Entra ID', 'https://login.microsoftonline.invalid/port-alder/v2.0',
                         'reference-site', 'http://localhost:8090/sso/callback', true)
                 ON CONFLICT (id) DO NOTHING",
            )
            .bind(PROVIDER_ID)
            .execute(&mut *tx)
            .await?;

            // Editors: real names, departments, how they sign in, when they were last seen.
            let n = cx.profile.editors;
            let role_of = |i: u64| -> Uuid {
                match i % 10 {
                    0 => cx.id("role", 0), // site builder
                    1 | 2 => cx.id("role", 1),
                    3 => cx.id("role", 2),
                    4 => cx.id("role", 3),
                    _ => EDITOR_ROLE_ID,
                }
            };
            for i in 0..n {
                let id = cx.id("editor", i);
                let first = FIRST[(i as usize) % FIRST.len()];
                let last = LAST[(i as usize * 7 + i as usize / FIRST.len()) % LAST.len()];
                let name = format!("{first} {last}");
                let email = format!(
                    "{}.{}{}@reference.test",
                    first.to_lowercase(),
                    last.to_lowercase(),
                    if i >= FIRST.len() as u64 {
                        (i / FIRST.len() as u64).to_string()
                    } else {
                        String::new()
                    }
                );
                let status = match i {
                    5 | 6 => "invited",
                    7 => "suspended",
                    _ => "active",
                };
                let sso = status != "invited" && i % 4 != 3;
                let seen = now - Duration::minutes(rng.below(60 * 24 * 40) as i64 + 1);
                let groups: Vec<String> = if sso {
                    vec![
                        GROUPS[(i as usize) % GROUPS.len()].to_owned(),
                        GROUPS[(i as usize + 1) % GROUPS.len()].to_owned(),
                    ]
                } else {
                    vec![]
                };
                sqlx::query(
                    "UPDATE person SET name = $2, email = $3, status = $4,
                            sso_provider_id = $5, sso_subject = $6, sso_groups = $7,
                            last_sign_in_at = $8, last_sign_in_method = $9,
                            password_hash = $10
                      WHERE id = $1",
                )
                .bind(id)
                .bind(&name)
                .bind(&email)
                .bind(status)
                .bind(sso.then_some(PROVIDER_ID))
                .bind(sso.then(|| format!("subject-{i}")))
                .bind(&groups)
                .bind((status != "invited").then_some(seen))
                .bind((status != "invited").then_some(if sso { "sso" } else { "password" }))
                .bind((status != "invited" && !sso).then_some(
                    "$argon2id$v=19$m=8,t=1,p=1$c2VlZHNlZWRzZWVk$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                ))
                .execute(&mut *tx)
                .await?;
                let deps: Vec<String> = if i % 10 == 0 || i % 10 == 3 || i % 10 == 4 {
                    vec![]
                } else {
                    let a = DEPARTMENTS[(i as usize) % DEPARTMENTS.len()];
                    let b = DEPARTMENTS[(i as usize + 3) % DEPARTMENTS.len()];
                    if i % 3 == 0 {
                        vec![a.to_owned(), b.to_owned()]
                    } else {
                        vec![a.to_owned()]
                    }
                };
                sqlx::query(
                    "UPDATE principal_role SET role_id = $2, departments = $3,
                            source = $4, provider_id = $5
                      WHERE principal_id = $1",
                )
                .bind(id)
                .bind(role_of(i))
                .bind(&deps)
                .bind(if sso { "sso" } else { "manual" })
                .bind(sso.then_some(PROVIDER_ID))
                .execute(&mut *tx)
                .await?;
                if status == "invited" {
                    sqlx::query(
                        "INSERT INTO invitation (id, person_id, token_hash, expires_at, created_at)
                         VALUES ($1, $2, $3, $4, $5)",
                    )
                    .bind(cx.id("invitation", i))
                    .bind(id)
                    .bind(cx.id("invitation-token", i).as_bytes().to_vec())
                    .bind(now + Duration::days(5))
                    .bind(now - Duration::days(2 + i as i64 - 5))
                    .execute(&mut *tx)
                    .await?;
                }
                if i < 2 && status == "active" {
                    for (k, (ua, ago)) in [
                        ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15", 2i64),
                        ("Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1", 60 * 15),
                    ]
                    .iter()
                    .enumerate()
                    {
                        sqlx::query(
                            "INSERT INTO auth_session (id, principal_id, token_hash, method, provider_id, user_agent,
                                                       created_at, last_seen_at, expires_at)
                             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                        )
                        .bind(cx.id("session", i * 2 + k as u64))
                        .bind(id)
                        .bind(cx.id("session-token", i * 2 + k as u64).as_bytes().to_vec())
                        .bind(if sso { "sso" } else { "password" })
                        .bind(sso.then_some(PROVIDER_ID))
                        .bind(ua)
                        .bind(now - Duration::minutes(*ago + 240))
                        .bind(now - Duration::minutes(*ago))
                        .bind(now + Duration::days(10))
                        .execute(&mut *tx)
                        .await?;
                    }
                }
                rows += 1;
            }

            // Agents: principals with a role and a policy.
            let agents: [AgentSeed; 4] = [
                (
                    "Permit Desk agent",
                    "Claude, over MCP",
                    "Answers questions about building permits by checking the Services pages, and suggests fixes when a page is out of date.",
                    "suggest",
                    EDITOR_ROLE_ID,
                    &["Clerk's office", "Planning"],
                    &["page"],
                    30,
                ),
                (
                    "Meeting clerk",
                    "Claude, over MCP",
                    "Drafts meeting notices and agendas from the town calendar.",
                    "draft",
                    cx.id("role", 1),
                    &["Clerk's office"],
                    &["news"],
                    60,
                ),
                (
                    "Link checker",
                    "Scheduled job, API token",
                    "Checks every link on the site each night.",
                    "read_only",
                    cx.id("role", 3),
                    &[],
                    &[],
                    0,
                ),
                (
                    "Migration importer",
                    "CLI, API token",
                    "Imported the old site's pages.",
                    "act_alone",
                    cx.id("role", 0),
                    &[],
                    &[],
                    0,
                ),
            ];
            for (k, (name, via, desc, policy, role, deps, types, per_hour)) in
                agents.iter().enumerate()
            {
                let id = cx.id("agent", k as u64);
                sqlx::query(
                    // The editors seeder makes agent 0 too (for content suggestions).
                    "INSERT INTO principal (id, kind, created_at) VALUES ($1, 'agent', $2)
                     ON CONFLICT (id) DO NOTHING",
                )
                .bind(id)
                .bind(now - Duration::days(60 - k as i64 * 10))
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO agent (id, name, connects_as, description, policy, departments,
                                        content_types, actions_per_hour, created_by, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10)
                     ON CONFLICT (id) DO UPDATE SET name = excluded.name, connects_as = excluded.connects_as,
                        description = excluded.description, policy = excluded.policy,
                        departments = excluded.departments, content_types = excluded.content_types,
                        actions_per_hour = excluded.actions_per_hour, created_by = excluded.created_by,
                        created_at = excluded.created_at, updated_at = excluded.updated_at",
                )
                .bind(id)
                .bind(name)
                .bind(via)
                .bind(desc)
                .bind(policy)
                .bind(deps.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                .bind(types.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                .bind(per_hour)
                .bind(cx.id("editor", 2))
                .bind(now - Duration::days(60 - k as i64 * 10))
                .execute(&mut *tx)
                .await?;
                sqlx::query("INSERT INTO principal_role (principal_id, role_id, departments) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                    .bind(id)
                    .bind(role)
                    .bind(if *role == EDITOR_ROLE_ID { vec!["Services".to_owned()] } else { vec![] })
                    .execute(&mut *tx)
                    .await?;
                // One token each; the importer's ran out.
                let expires = if k == 3 {
                    now - Duration::days(4)
                } else {
                    now + Duration::days(87)
                };
                sqlx::query(
                    "INSERT INTO agent_token (id, agent_id, token_hash, hint, kind, created_by, created_at, expires_at, last_used_at)
                     VALUES ($1, $2, $3, $4, 'api', $5, $6, $7, $8)",
                )
                .bind(cx.id("agent-token", k as u64))
                .bind(id)
                .bind(cx.id("agent-token-hash", k as u64).as_bytes().to_vec())
                .bind(["Fe6J", "q8Ld", "Zt3m", "x0Ra"][k])
                .bind(cx.id("editor", 2))
                .bind(expires - Duration::days(90))
                .bind(expires)
                .bind(now - Duration::minutes(12 + k as i64 * 90))
                .execute(&mut *tx)
                .await?;
                rows += 1;
            }
            tx.commit().await?;
            Ok(Outcome::Seeded(rows))
        })
    }
}
