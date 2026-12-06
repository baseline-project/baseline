//! The agent call log (`agent_call`): one append-only row per call an agent makes, over MCP,
//! plain HTTP, or replayed when a person approves it. Agent activity (R07) and "Everything it
//! has done" (P09) read it. Changes themselves are also in `audit_event`, with the agent as
//! actor, written by the module that made them.
use super::Via;
use crate::auth::ApiResult;
use serde_json::{Map, Value};
use std::time::Duration;
use uuid::Uuid;

/// Result words, as R07 shows them.
pub const DONE: &str = "done";
pub const WAITING: &str = "waiting";
pub const SUGGESTED: &str = "suggested";
pub const DECLINED: &str = "declined";
pub const DENIED: &str = "denied";
pub const ERROR: &str = "error";

pub struct Call<'a> {
    pub agent_id: Uuid,
    pub via: Via,
    pub tool: &'a str,
    pub write: bool,
    pub args: Option<Value>,
    pub target_type: Option<&'a str>,
    pub target_id: Option<String>,
    pub result: &'static str,
    pub status_code: u16,
    pub error: Option<String>,
    pub duration: Duration,
    pub approval_id: Option<Uuid>,
    pub approved_by: Option<Uuid>,
}

/// Writes one row. A failure is logged, not returned: the call itself already happened.
pub async fn record(db: &sqlx::PgPool, c: Call<'_>) {
    let r = crate::timing::db(
        sqlx::query(
            "INSERT INTO agent_call (id, agent_id, via, tool, write, args, target_type, target_id,
                                     result, status_code, error, duration_us, approval_id, approved_by, site_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                     COALESCE($15::uuid, site_only()))",
        )
        .bind(Uuid::now_v7())
        .bind(c.agent_id)
        .bind(c.via.as_str())
        .bind(c.tool)
        .bind(c.write)
        .bind(c.args)
        .bind(c.target_type)
        .bind(c.target_id)
        .bind(c.result)
        .bind(c.status_code as i32)
        .bind(c.error.map(|e| truncate(&e, 500)))
        .bind(c.duration.as_micros().min(i32::MAX as u128) as i32)
        .bind(c.approval_id)
        .bind(c.approved_by)
        .bind(crate::sites::current())
        .execute(db),
    )
    .await;
    if let Err(e) = r {
        tracing::error!(error = %e, tool = c.tool, "could not log an agent call");
    }
}

/// Writes in the last hour that went through or are waiting, for `actions_per_hour`.
pub async fn writes_last_hour(db: &sqlx::PgPool, agent_id: Uuid) -> ApiResult<i64> {
    Ok(crate::timing::db(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM agent_call
              WHERE agent_id = $1 AND at > now() - interval '1 hour' AND write
                AND via <> 'approval' AND result IN ('done', 'waiting', 'suggested')",
        )
        .bind(agent_id)
        .fetch_one(db),
    )
    .await?)
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    ["secret", "password", "token", "code_verifier"]
        .iter()
        .any(|w| k.contains(w))
}

/// A short copy of the arguments for the log: long text cut to 120 characters, long lists to
/// 10 entries, nesting to 3 levels, and anything that looks like a secret replaced.
pub fn summarize(args: &Map<String, Value>) -> Value {
    fn walk(v: &Value, depth: usize) -> Value {
        match v {
            Value::String(s) => Value::String(truncate(s, 120)),
            Value::Array(a) if depth >= 3 => Value::String(format!("[{} items]", a.len())),
            Value::Object(o) if depth >= 3 => Value::String(format!("{{{} fields}}", o.len())),
            Value::Array(a) => {
                let mut out: Vec<Value> = a.iter().take(10).map(|x| walk(x, depth + 1)).collect();
                if a.len() > 10 {
                    out.push(Value::String(format!("… {} more", a.len() - 10)));
                }
                Value::Array(out)
            }
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| {
                        let x = if secret(k) {
                            Value::String("[hidden]".into())
                        } else {
                            walk(x, depth + 1)
                        };
                        (k.clone(), x)
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    walk(&Value::Object(args.clone()), 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn summaries_are_short_and_hide_secrets() {
        let long = "x".repeat(500);
        let args = json!({
            "id": "abc",
            "client_secret": "hunter2",
            "values": {"body": long, "list": (0..30).collect::<Vec<_>>()},
        });
        let s = summarize(args.as_object().unwrap());
        assert_eq!(s["client_secret"], "[hidden]");
        assert_eq!(s["id"], "abc");
        assert!(s["values"]["body"].as_str().unwrap().chars().count() <= 121);
        assert_eq!(s["values"]["list"].as_array().unwrap().len(), 11);
        assert_eq!(truncate("héllo", 2), "h…");
    }
}
