//! Editors (auth migration 0100): `principal` and `person` rows with ids
//! `cx.id("editor", n)`, so content authors point at real people, each holding
//! the `editor` role. The load test's own session comes from
//! `baseline session-cookie` (a separate administrator), run after seeding.
//! Also the agent `cx.id("agent", 0)`, "Permit Desk agent", which made the seeded
//! suggestions (C08 draws an agent's suggestion with the bot).
use super::{BoxFuture, Outcome, SeedCx, Seeder};

pub struct Editors;

/// The role every seeded editor holds.
pub const EDITOR_ROLE_ID: uuid::Uuid =
    uuid::Uuid::from_u128(0x01938a00_0000_7000_8000_00000000e001);

impl Seeder for Editors {
    fn name(&self) -> &'static str {
        "editors"
    }

    /// Truncating `principal` cascades to people, agents, role grants and sessions.
    fn tables(&self) -> &'static [&'static str] {
        &["principal"]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            let mut rng = cx.rng(self.name());
            let n = cx.profile.editors;
            let created: Vec<_> = (0..n)
                .map(|i| (cx.id("editor", i), rng.time_before(cx.epoch, 365)))
                .collect();
            let mut w = cx.copy("principal", &["id", "kind", "created_at"]).await?;
            for (id, at) in &created {
                w.uuid(*id).text("person").timestamp(*at);
                w.end_row().await?;
            }
            w.finish().await?;
            let mut w = cx
                .copy(
                    "person",
                    &["id", "name", "email", "status", "created_at", "updated_at"],
                )
                .await?;
            for (i, (id, at)) in created.iter().enumerate() {
                let name = rng.title(2, 2);
                w.uuid(*id)
                    .text(&name)
                    .text(&format!("editor{i}@reference.test"))
                    .text("active")
                    .timestamp(*at)
                    .timestamp(*at);
                w.end_row().await?;
            }
            let rows = w.finish().await?;
            let agent = cx.id("agent", 0);
            sqlx::query("INSERT INTO principal (id, kind, created_at) VALUES ($1, 'agent', $2)")
                .bind(agent)
                .bind(cx.epoch)
                .execute(&cx.db)
                .await?;
            sqlx::query(
                "INSERT INTO agent (id, name, created_at, updated_at) VALUES ($1, 'Permit Desk agent', $2, $2)",
            )
            .bind(agent)
            .bind(cx.epoch)
            .execute(&cx.db)
            .await?;
            sqlx::query(
                "INSERT INTO role (id, slug, name, description, permissions)
                 VALUES ($1, 'editor', 'Editor', 'Writes and changes content.', '{content.view,content.edit,content.review,people.view}')
                 ON CONFLICT (slug) DO NOTHING",
            )
            .bind(EDITOR_ROLE_ID)
            .execute(&cx.db)
            .await?;
            let ids: Vec<uuid::Uuid> = created.iter().map(|(id, _)| *id).collect();
            sqlx::query(
                "INSERT INTO principal_role (principal_id, role_id)
                 SELECT p, r.id FROM unnest($1::uuid[]) AS p, role r WHERE r.slug = 'editor'",
            )
            .bind(&ids)
            .execute(&cx.db)
            .await?;
            Ok(Outcome::Seeded(rows))
        })
    }
}
