//! Auth events in the shared append-only `audit_event` table (owned by content,
//! migration 0202). One row per sign-in, sign-out and change to people, roles,
//! sign-in methods and single sign-on settings. Never secrets.
use super::ApiResult;
use serde_json::Value;
use uuid::Uuid;

pub async fn record<'e, E: sqlx::PgExecutor<'e>>(
    db: E,
    actor: Uuid,
    action: &str,
    target_type: &str,
    target_id: impl ToString,
    after: Option<Value>,
) -> ApiResult<()> {
    crate::timing::db(
        sqlx::query(
            "INSERT INTO audit_event (id, actor_id, action, target_type, target_id, after)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(actor)
        .bind(action)
        .bind(target_type)
        .bind(target_id.to_string())
        .bind(after)
        .execute(db),
    )
    .await?;
    Ok(())
}
