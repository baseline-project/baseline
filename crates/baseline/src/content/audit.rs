//! Append-only audit trail (`audit_event`). Every workflow transition and editing action
//! writes one row in the same transaction as the change it records.

use super::error::Result;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn record(
    conn: &mut PgConnection,
    actor: Uuid,
    action: &str,
    target_type: &str,
    target_id: impl ToString,
    before: Option<Value>,
    after: Option<Value>,
) -> Result<()> {
    crate::timing::db(
        sqlx::query(
            "INSERT INTO audit_event (id, actor_id, action, target_type, target_id, before, after, site_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(actor)
        .bind(action)
        .bind(target_type)
        .bind(target_id.to_string())
        .bind(before)
        .bind(after)
        .bind(crate::sites::current())
        .execute(conn),
    )
    .await?;
    Ok(())
}
