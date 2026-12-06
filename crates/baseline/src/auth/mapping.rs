//! Role mapping (P12): provider groups to roles and departments.
//!
//! Rules are checked in order; a person in several groups gets every matching
//! role. When nothing matches, the provider's default role applies (none
//! means no access). Re-applied at every SSO sign-in.
//!
//! Rules and the roles they give belong to a site (`crate::sites`): signing in on a site maps
//! roles on that site.
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rule {
    pub group: String,
    pub role_id: Uuid,
    /// Empty means all departments.
    #[serde(default)]
    pub departments: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Grant {
    pub role_id: Uuid,
    /// Empty means all departments.
    pub departments: Vec<String>,
    /// The groups that produced this grant; empty for the default role.
    pub groups: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Outcome {
    pub grants: Vec<Grant>,
    pub used_default: bool,
}

/// Work out the roles a set of groups earns. Pure; no database.
pub fn resolve(rules: &[Rule], default_role: Option<Uuid>, groups: &[String]) -> Outcome {
    let mut grants: Vec<Grant> = Vec::new();
    for rule in rules {
        let group = rule.group.trim();
        if !groups.iter().any(|g| g.trim() == group) {
            continue;
        }
        match grants.iter_mut().find(|g| g.role_id == rule.role_id) {
            Some(g) => {
                // "All" beats a list; otherwise take the union.
                if g.departments.is_empty() || rule.departments.is_empty() {
                    g.departments.clear();
                } else {
                    for d in &rule.departments {
                        if !g.departments.contains(d) {
                            g.departments.push(d.clone());
                        }
                    }
                }
                if !g.groups.iter().any(|x| x == group) {
                    g.groups.push(group.to_string());
                }
            }
            None => grants.push(Grant {
                role_id: rule.role_id,
                departments: rule.departments.clone(),
                groups: vec![group.to_string()],
            }),
        }
    }
    if grants.is_empty()
        && let Some(role_id) = default_role
    {
        return Outcome {
            grants: vec![Grant {
                role_id,
                departments: vec![],
                groups: vec![],
            }],
            used_default: true,
        };
    }
    Outcome {
        grants,
        used_default: false,
    }
}

pub struct Mapping {
    pub groups_claim: String,
    pub default_role_id: Option<Uuid>,
    pub remove_stale_roles: bool,
    pub rules: Vec<Rule>,
}

pub async fn load(db: &PgPool, provider_id: Uuid) -> sqlx::Result<Option<Mapping>> {
    let Some(p) = crate::timing::db(sqlx::query!(
        "SELECT groups_claim, default_role_id, remove_stale_roles FROM oidc_provider WHERE id = $1",
        provider_id
    )
    .fetch_optional(db))
    .await?
    else {
        return Ok(None);
    };
    let rules = crate::timing::db(
        sqlx::query_as::<_, (String, Uuid, Vec<String>)>(
            "SELECT group_name, role_id, departments FROM oidc_role_rule
              WHERE provider_id = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2, site_only())
              ORDER BY position",
        )
        .bind(provider_id)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?
    .into_iter()
    .map(|(group, role_id, departments)| Rule {
        group,
        role_id,
        departments,
    })
    .collect();
    Ok(Some(Mapping {
        groups_claim: p.groups_claim,
        default_role_id: p.default_role_id,
        remove_stale_roles: p.remove_stale_roles,
        rules,
    }))
}

/// Write the outcome to `principal_role`. Hand-given (`manual`) roles are
/// never touched. With `remove_stale`, SSO roles this provider gave before
/// and no longer earns are removed.
pub async fn apply(
    conn: &mut PgConnection,
    principal_id: Uuid,
    provider_id: Uuid,
    outcome: &Outcome,
    remove_stale: bool,
) -> sqlx::Result<()> {
    for g in &outcome.grants {
        crate::timing::db(
            sqlx::query(
                "INSERT INTO principal_role (principal_id, role_id, source, provider_id, departments, site_id)
             VALUES ($1, $2, 'sso', $3, $4, COALESCE($5, site_only()))
             ON CONFLICT (principal_id, role_id, site_id) DO UPDATE
               SET departments = EXCLUDED.departments, provider_id = EXCLUDED.provider_id
               WHERE principal_role.source = 'sso'",
            )
            .bind(principal_id)
            .bind(g.role_id)
            .bind(provider_id)
            .bind(&g.departments)
            .bind(crate::sites::current())
            .execute(&mut *conn),
        )
        .await?;
    }
    if remove_stale {
        let keep: Vec<Uuid> = outcome.grants.iter().map(|g| g.role_id).collect();
        crate::timing::db(
            sqlx::query(
                "DELETE FROM principal_role
             WHERE principal_id = $1 AND source = 'sso'
               AND (provider_id = $2 OR provider_id IS NULL)
               AND NOT (role_id = ANY($3))
               AND site_id IS NOT DISTINCT FROM COALESCE($4, site_only())",
            )
            .bind(principal_id)
            .bind(provider_id)
            .bind(&keep)
            .bind(crate::sites::current())
            .execute(&mut *conn),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }
    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn rules() -> Vec<Rule> {
        vec![
            Rule {
                group: "WEB-Admins".into(),
                role_id: id(1),
                departments: vec![],
            },
            Rule {
                group: "WEB-Editors-DPW".into(),
                role_id: id(2),
                departments: s(&["Public Works", "Parks"]),
            },
            Rule {
                group: "WEB-Editors-Clerk".into(),
                role_id: id(2),
                departments: s(&["Clerk's office"]),
            },
            Rule {
                group: "WEB-Reviewers".into(),
                role_id: id(3),
                departments: vec![],
            },
        ]
    }

    #[test]
    fn several_groups_get_every_matching_role() {
        let o = resolve(
            &rules(),
            Some(id(9)),
            &s(&["WEB-Editors-DPW", "WEB-Reviewers"]),
        );
        assert!(!o.used_default);
        assert_eq!(o.grants.len(), 2);
        assert_eq!(o.grants[0].role_id, id(2));
        assert_eq!(o.grants[0].departments, s(&["Public Works", "Parks"]));
        assert_eq!(o.grants[1].role_id, id(3));
    }

    #[test]
    fn same_role_from_two_groups_merges_departments() {
        let o = resolve(
            &rules(),
            None,
            &s(&["WEB-Editors-DPW", "WEB-Editors-Clerk"]),
        );
        assert_eq!(o.grants.len(), 1);
        assert_eq!(
            o.grants[0].departments,
            s(&["Public Works", "Parks", "Clerk's office"])
        );
        assert_eq!(o.grants[0].groups.len(), 2);
    }

    #[test]
    fn default_role_when_nothing_matches() {
        let o = resolve(&rules(), Some(id(9)), &s(&["Somebody-Else"]));
        assert!(o.used_default);
        assert_eq!(o.grants[0].role_id, id(9));
        let none = resolve(&rules(), None, &s(&["Somebody-Else"]));
        assert!(none.grants.is_empty());
    }
}
