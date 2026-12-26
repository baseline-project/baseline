//! Custom workflows (S17, S18): named states, each with one of the five status shapes
//! (`content::workflow::Status`), and the moves between them, with who may make each.
//!
//! - The built-in workflow ("Standard", [`built_in`]) is the v1 workflow exactly. Every content
//!   type uses it until another is chosen (S02), and it cannot be deleted.
//! - Workflows belong to a site (`crate::sites`), like the content types that use them. Every
//!   query here is for the request's site; a new site starts with copies (migration 0880).
//! - `content_item.status` keeps holding the shape, so "is it public?" is the same cheap check
//!   it was before workflows; `content_item.state_id` names the state when a workflow has more
//!   than one of a shape (migration 0840).
//! - A move between two states is the v1 action between their shapes (`publish` from In review
//!   to Published). Two states of one shape can be joined by a plain move (Legal review to
//!   Final review), except Scheduled, which needs a time.
//! - A page with a newer draft is in two places at once: its latest revision in the item's
//!   state, and the revision visitors see, which is Published. [`with_live_page`] adds the live
//!   page's way off the site (the workflow's Unpublish move, with its roles) to the moves of
//!   the item's state. Making it leaves the item in the state it is in.
//! - [`Position::pick`] and [`check_move`] are the only gate: `items::transition` calls them,
//!   and the editor, C09, bulk actions, the API, MCP and approved agent requests all go
//!   through `items::transition`.
//!
//! Who may make a move: `roles` NULL means anyone whose role has the move's permission, as in
//! v1; a list means people holding one of those roles (and the permission). Agents may when
//! `agents` is true, within their own role and policy. The scheduler and tests act as the
//! system and are not held to roles.

use super::actor::{Actor, action_permission};
use super::audit;
use super::error::{FieldError, Problem, Result};
use super::workflow::{self, Action, Status};
use crate::permissions as perm;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// "Standard": the v1 workflow, seeded by migration 0840, on the install's first site. Other
/// sites have their own copy: use [`built_in`].
pub const BUILT_IN: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_0000000f0001);

/// This site's "Standard" workflow.
pub async fn built_in(conn: &mut PgConnection) -> Result<Uuid> {
    crate::timing::db(
        sqlx::query_scalar(
            "SELECT id FROM workflow
              WHERE built_in AND site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())",
        )
        .bind(crate::sites::current())
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Workflow"))
}

/// Longest state and move names.
const NAME_MAX: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct State {
    pub id: Uuid,
    pub name: String,
    pub shape: Status,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Transition {
    pub id: Uuid,
    pub name: String,
    pub from: Uuid,
    pub to: Uuid,
    /// `None`: anyone whose role has the permission the move needs.
    pub roles: Option<Vec<Uuid>>,
    pub agents: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TypeRef {
    pub name: String,
    pub label: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Workflow {
    pub id: Uuid,
    pub name: String,
    pub built_in: bool,
    /// Left to right.
    pub states: Vec<State>,
    pub transitions: Vec<Transition>,
    /// The content types that use it.
    pub content_types: Vec<TypeRef>,
}

impl Workflow {
    pub fn state(&self, id: Uuid) -> Option<&State> {
        self.states.iter().find(|s| s.id == id)
    }
}

// --- Reading ---------------------------------------------------------------------------------

type StateRow = (Uuid, Uuid, String, String);
type TransitionRow = (Uuid, Uuid, String, Uuid, Uuid, Option<Vec<Uuid>>, bool);

fn shape(s: &str) -> Status {
    Status::parse(s).unwrap_or(Status::Draft)
}

/// Every workflow, by name, the built-in one first. Four small queries, however many there are.
pub async fn list(conn: &mut PgConnection) -> Result<Vec<Workflow>> {
    load(conn, None).await
}

/// One workflow.
pub async fn get(conn: &mut PgConnection, id: Uuid) -> Result<Workflow> {
    load(conn, Some(id))
        .await?
        .pop()
        .ok_or_else(|| Problem::not_found("Workflow"))
}

async fn load(conn: &mut PgConnection, only: Option<Uuid>) -> Result<Vec<Workflow>> {
    let heads: Vec<(Uuid, String, bool)> = crate::timing::db(
        sqlx::query_as(
            "SELECT id, name, built_in FROM workflow
              WHERE ($1::uuid IS NULL OR id = $1)
                AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())
              ORDER BY built_in DESC, lower(name), id",
        )
        .bind(only)
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?;
    let ids: Vec<Uuid> = heads.iter().map(|h| h.0).collect();
    let states: Vec<StateRow> = crate::timing::db(
        sqlx::query_as(
            "SELECT id, workflow_id, name, shape FROM workflow_state
              WHERE workflow_id = ANY($1) ORDER BY workflow_id, position, id",
        )
        .bind(&ids)
        .fetch_all(&mut *conn),
    )
    .await?;
    let transitions: Vec<TransitionRow> = crate::timing::db(
        sqlx::query_as(
            "SELECT id, workflow_id, name, from_state, to_state, roles, agents
               FROM workflow_transition
              WHERE workflow_id = ANY($1) ORDER BY workflow_id, position, id",
        )
        .bind(&ids)
        .fetch_all(&mut *conn),
    )
    .await?;
    let types: Vec<(Uuid, String, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT workflow_id, machine_name, label FROM content_type
              WHERE workflow_id = ANY($1) ORDER BY label",
        )
        .bind(&ids)
        .fetch_all(&mut *conn),
    )
    .await?;
    let mut out: Vec<Workflow> = heads
        .into_iter()
        .map(|(id, name, built_in)| Workflow {
            id,
            name,
            built_in,
            states: Vec::new(),
            transitions: Vec::new(),
            content_types: Vec::new(),
        })
        .collect();
    let at: HashMap<Uuid, usize> = out.iter().enumerate().map(|(i, w)| (w.id, i)).collect();
    for (id, wf, name, sh) in states {
        if let Some(&i) = at.get(&wf) {
            out[i].states.push(State {
                id,
                name,
                shape: shape(&sh),
            });
        }
    }
    for (id, wf, name, from, to, roles, agents) in transitions {
        if let Some(&i) = at.get(&wf) {
            out[i].transitions.push(Transition {
                id,
                name,
                from,
                to,
                roles,
                agents,
            });
        }
    }
    for (wf, name, label) in types {
        if let Some(&i) = at.get(&wf) {
            out[i].content_types.push(TypeRef { name, label });
        }
    }
    Ok(out)
}

/// The workflow a content type uses (its id).
pub async fn of_type(conn: &mut PgConnection, type_name: &str) -> Result<Uuid> {
    crate::timing::db(
        sqlx::query_scalar(
            "SELECT workflow_id FROM content_type
              WHERE machine_name = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        )
        .bind(type_name)
        .bind(crate::sites::current())
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Content type"))
}

// --- Where an item is, and where it can go ---------------------------------------------------

/// One move an item can make now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Move {
    /// The workflow's move; `None` when the item is in a shape its workflow has no state for
    /// and is offered the v1 way out.
    pub id: Option<Uuid>,
    pub name: String,
    /// The state it goes to (`None` only on the way out, when the workflow has no such state).
    pub to: Option<Uuid>,
    pub to_name: String,
    /// The shape it goes to: what `status` becomes.
    pub status: Status,
    /// The v1 action between the two shapes; `None` for a move between two states of a shape.
    pub action: Option<Action>,
    #[serde(skip)]
    pub roles: Option<Vec<Uuid>>,
    #[serde(skip)]
    pub agents: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StateRef {
    pub id: Uuid,
    pub name: String,
}

/// An item's place in its workflow.
#[derive(Clone, Debug)]
pub struct Position {
    pub status: Status,
    /// `None` when the workflow has no state of the item's shape.
    pub state: Option<StateRef>,
    pub moves: Vec<Move>,
}

type PositionRow = (
    Uuid,
    String,
    Option<Uuid>,
    Option<String>,
    Option<Uuid>,
    Option<String>,
    Option<String>,
    Option<Vec<Uuid>>,
    Option<bool>,
);

/// Where an item of `type_name` in `status` (and `state_id`) is, and the moves out of there.
/// One query; a second only for an item stranded in a shape its workflow has no state for.
pub async fn position(
    conn: &mut PgConnection,
    type_name: &str,
    status: Status,
    state_id: Option<Uuid>,
) -> Result<Position> {
    let rows: Vec<PositionRow> = crate::timing::db(
        sqlx::query_as(
            // The function in a subquery runs once; as a bare filter it ran for every state and
            // every transition.
            "WITH cur AS (SELECT s.id, s.name FROM workflow_state s
                           WHERE s.id = (SELECT workflow_item_state(COALESCE($4::uuid, site_only()), $1, $2, $3)))
             SELECT cur.id, cur.name, t.id, t.name, ts.id, ts.name, ts.shape, t.roles, t.agents
               FROM cur
               LEFT JOIN workflow_transition t ON t.from_state = cur.id
               LEFT JOIN workflow_state ts ON ts.id = t.to_state
              ORDER BY t.position, ts.position",
        )
        .bind(type_name)
        .bind(status.as_str())
        .bind(state_id)
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?;
    if let Some(pos) = placed(status, rows) {
        return Ok(pos);
    }
    stranded(conn, type_name, status).await
}

/// [`position`] for several items at once, in the order asked: `at` is each one's content type
/// and `state_id`. One query for them all, however many (the review queue asks about every
/// type and state it lists); one more for each that is stranded.
pub async fn positions(
    conn: &mut PgConnection,
    status: Status,
    at: &[(String, Option<Uuid>)],
) -> Result<Vec<Position>> {
    if at.is_empty() {
        return Ok(Vec::new());
    }
    let types: Vec<&str> = at.iter().map(|a| a.0.as_str()).collect();
    let states: Vec<Option<Uuid>> = at.iter().map(|a| a.1).collect();
    let rows: Vec<(i64, PositionRow)> = crate::timing::db(
        sqlx::query_as::<_, PlacedRow>(
            // Materialized, so the function runs once for each item asked about.
            "WITH k AS MATERIALIZED (
                 SELECT u.ord, workflow_item_state(COALESCE($4::uuid, site_only()), u.type, $3, u.state) AS cur
                   FROM unnest($1::text[], $2::uuid[]) WITH ORDINALITY AS u(type, state, ord))
             SELECT k.ord, cur.id, cur.name, t.id, t.name, ts.id, ts.name, ts.shape, t.roles, t.agents
               FROM k
               JOIN workflow_state cur ON cur.id = k.cur
               LEFT JOIN workflow_transition t ON t.from_state = cur.id
               LEFT JOIN workflow_state ts ON ts.id = t.to_state
              ORDER BY k.ord, t.position, ts.position",
        )
        .bind(&types)
        .bind(&states)
        .bind(status.as_str())
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?
    .into_iter()
    .map(|r| (r.0, (r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8, r.9)))
    .collect();
    let mut by_ord: HashMap<i64, Vec<PositionRow>> = HashMap::new();
    for (ord, row) in rows {
        by_ord.entry(ord).or_default().push(row);
    }
    let mut out = Vec::with_capacity(at.len());
    for (i, (type_name, _)) in at.iter().enumerate() {
        // WITH ORDINALITY counts from one.
        let found = by_ord
            .remove(&(i as i64 + 1))
            .and_then(|rows| placed(status, rows));
        out.push(match found {
            Some(pos) => pos,
            None => stranded(conn, type_name, status).await?,
        });
    }
    Ok(out)
}

/// [`PositionRow`] with the place it was asked for in front.
type PlacedRow = (
    i64,
    Uuid,
    String,
    Option<Uuid>,
    Option<String>,
    Option<Uuid>,
    Option<String>,
    Option<String>,
    Option<Vec<Uuid>>,
    Option<bool>,
);

/// The position the rows of one state and its moves describe; `None` when there are none (the
/// workflow has no state of the item's shape).
fn placed(status: Status, rows: Vec<PositionRow>) -> Option<Position> {
    let first = rows.first()?;
    let state = StateRef {
        id: first.0,
        name: first.1.clone(),
    };
    let moves = rows
        .into_iter()
        .filter_map(|(_, _, tid, tname, to, to_name, to_shape, roles, agents)| {
            let to_shape = shape(&to_shape?);
            Some(Move {
                id: Some(tid?),
                name: tname?,
                to,
                to_name: to_name?,
                status: to_shape,
                action: workflow::action_between(status, to_shape),
                roles,
                agents: agents.unwrap_or(true),
            })
        })
        .collect();
    Some(Position {
        status,
        state: Some(state),
        moves,
    })
}

/// Stranded: the type changed to a workflow with no state of this shape (or the state was
/// removed). Offer the v1 moves into shapes the workflow has, and always back to draft, so
/// nothing is ever stuck.
async fn stranded(conn: &mut PgConnection, type_name: &str, status: Status) -> Result<Position> {
    let states: Vec<(Uuid, String, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT s.id, s.name, s.shape FROM content_type ct
               JOIN workflow_state s ON s.workflow_id = ct.workflow_id
              WHERE ct.machine_name = $1
                AND ct.site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())
              ORDER BY s.position",
        )
        .bind(type_name)
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?;
    let moves = workflow::allowed(status)
        .into_iter()
        .filter_map(|a| {
            let to_shape = workflow::transition(status, a)?;
            let target = states.iter().find(|s| shape(&s.2) == to_shape);
            if target.is_none() && to_shape != Status::Draft {
                return None;
            }
            Some(Move {
                id: None,
                name: a.label().to_owned(),
                to: target.map(|t| t.0),
                to_name: target.map_or(to_shape.label().to_owned(), |t| t.1.clone()),
                status: to_shape,
                action: Some(a),
                roles: None,
                agents: true,
            })
        })
        .collect();
    Ok(Position {
        status,
        state: None,
        moves,
    })
}

/// Adds the live page's own move to `pos`, the position of an item that has a published
/// revision under a newer one: the Unpublish a Published item of this type is offered (from the
/// workflow's first Published state, as for any item whose state is not named), under its name
/// and with its roles and agents setting. It goes to the state the item is in, since it moves
/// nothing but the live page. Adds nothing when the workflow has no such move, so the page
/// follows the same rule with a newer draft as without one.
pub async fn with_live_page(
    conn: &mut PgConnection,
    type_name: &str,
    pos: &mut Position,
) -> Result<()> {
    if pos.status == Status::Published {
        return Ok(());
    }
    let live = position(conn, type_name, Status::Published, None).await?;
    if let Some(m) = live
        .moves
        .into_iter()
        .find(|m| m.action == Some(Action::Unpublish))
    {
        pos.moves.push(Move {
            to: pos.state.as_ref().map(|s| s.id),
            to_name: pos
                .state
                .as_ref()
                .map_or(pos.status.label().to_owned(), |s| s.name.clone()),
            status: pos.status,
            ..m
        });
    }
    Ok(())
}

impl Position {
    /// Whether `m` takes down the live page and leaves the item where it is
    /// ([`with_live_page`]).
    pub fn stays(&self, m: &Move) -> bool {
        self.status != Status::Published && m.action == Some(Action::Unpublish)
    }

    /// The v1 actions the workflow allows from here, in the usual order (for `allowed_actions`
    /// and the editor's buttons).
    pub fn actions(&self) -> Vec<Action> {
        Action::ALL
            .into_iter()
            .filter(|a| self.moves.iter().any(|m| m.action == Some(*a)))
            .collect()
    }

    /// The move asked for: by action (the first move of that action, so the leftmost state of
    /// the shape), by target state, or both. `409 transition_not_allowed` when the workflow has
    /// no such move from here.
    ///
    /// Unpublishing a page with a newer draft goes to no other state, so it is asked for by its
    /// action: naming the state the item is in already is still a conflict.
    pub fn pick(&self, action: Option<Action>, to: Option<Uuid>) -> Result<Move> {
        let from = self.status;
        let found = self.moves.iter().find(|m| {
            action.is_none_or(|a| m.action == Some(a))
                && to.is_none_or(|t| m.to == Some(t))
                && (action.is_some() || !self.stays(m))
        });
        if let Some(m) = found
            && (action.is_some() || to.is_some())
        {
            return Ok(m.clone());
        }
        let here = self
            .state
            .as_ref()
            .map_or(from.label().to_owned(), |s| s.name.clone());
        let allowed: Vec<String> = self
            .moves
            .iter()
            .map(|m| format!("{} (to {})", m.name, m.to_name))
            .collect();
        let detail = if allowed.is_empty() {
            format!("Nothing can move out of {here} in this workflow.")
        } else {
            format!("Allowed from {here}: {}.", allowed.join(", "))
        };
        let title = match (action, to) {
            (None, None) => "Say which action to take, or which state to move to.".to_owned(),
            (Some(a), _) if workflow::transition(from, a).is_none() => {
                format!("A {} item cannot be sent to {}.", from.as_str(), a.as_str())
            }
            (Some(a), _) => format!("This workflow has no {} move from {here}.", a.as_str()),
            (None, Some(_)) => format!("This workflow has no move from {here} to that state."),
        };
        Err(Problem::conflict("transition_not_allowed", title).detail(detail))
    }
}

/// The permission a move needs: its action's, or for a move between two states of one shape,
/// the permission that shape's work needs.
pub fn move_permission(m: &Move) -> &'static str {
    match m.action {
        Some(a) => action_permission(a),
        None => match m.status {
            Status::Draft => perm::CONTENT_EDIT,
            Status::InReview => perm::CONTENT_REVIEW,
            _ => perm::CONTENT_PUBLISH,
        },
    }
}

/// `Ok` if `actor` may make `m`: the move's permission, then the workflow's roles or its
/// agents setting.
pub async fn check_move(conn: &mut PgConnection, actor: &Actor, m: &Move) -> Result<()> {
    Mover::default().check(conn, actor, m).await
}

/// [`check_move`] for someone asking about several moves (the review queue asks about every
/// move out of every state it lists): the same check, with who they are read once, and only
/// when a move's own rules need it.
#[derive(Debug, Default)]
pub struct Mover {
    /// The actor's kind (`person` or `agent`) and the roles held on this site.
    who: Option<(String, Vec<Uuid>)>,
}

impl Mover {
    /// `Ok` if `actor` may make `m`: the move's permission, then the workflow's roles or its
    /// agents setting. Ask about one actor only.
    pub async fn check(&mut self, conn: &mut PgConnection, actor: &Actor, m: &Move) -> Result<()> {
        actor.require(move_permission(m))?;
        if actor.is_system() || (m.roles.is_none() && m.agents) {
            return Ok(());
        }
        let (kind, held): &(String, Vec<Uuid>) = match self.who {
            Some(ref who) => who,
            None => {
                let who: Option<(String, Vec<Uuid>)> = crate::timing::db(
                    sqlx::query_as(
                        "SELECT p.kind, ARRAY(SELECT role_id FROM principal_role
                                               WHERE principal_id = p.id
                                                 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only()))
                           FROM principal p WHERE p.id = $1",
                    )
                    .bind(actor.id)
                    .bind(crate::sites::current())
                    .fetch_optional(conn),
                )
                .await?;
                self.who
                    .insert(who.unwrap_or_else(|| ("person".into(), Vec::new())))
            }
        };
        let ok = if kind == "agent" {
            m.agents
        } else {
            m.roles
                .as_ref()
                .is_none_or(|roles| roles.iter().any(|r| held.contains(r)))
        };
        if ok {
            return Ok(());
        }
        Err(Problem::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            format!("Your role cannot make the move \u{201c}{}\u{201d}", m.name),
        )
        .detail(if kind == "agent" {
            "This workflow does not let agents make this move. Ask a person to make it, or ask a site administrator to tick Agents for it in Structure \u{203a} Workflows.".to_owned()
        } else {
            "This workflow lets other roles make this move. Ask a site administrator to tick your role for it in Structure \u{203a} Workflows.".to_owned()
        }))
    }
}

// --- Changing workflows ----------------------------------------------------------------------

/// A state as sent to [`update`]. A state without an `id` is new.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StateInput {
    #[serde(default)]
    pub id: Option<Uuid>,
    pub name: String,
    pub shape: Status,
}

/// A move as sent to [`update`]. `from` and `to` name a state by id, or by its name (for a
/// state new in the same request).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct TransitionInput {
    #[serde(default)]
    pub name: Option<String>,
    pub from: String,
    pub to: String,
    /// Role ids; leave out for "anyone with the permission".
    #[serde(default)]
    pub roles: Option<Vec<Uuid>>,
    #[serde(default)]
    pub agents: Option<bool>,
}

/// A change to a workflow. Left out: unchanged. `states` and `transitions` replace the lists
/// whole (a state left out is removed, and items in it move to the first state of its shape).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct WorkflowInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub states: Option<Vec<StateInput>>,
    #[serde(default)]
    pub transitions: Option<Vec<TransitionInput>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CreateInput {
    pub name: String,
    /// Start from a copy of this workflow (the built-in one when left out).
    #[serde(default)]
    pub copy_of: Option<Uuid>,
}

fn clean_name(path: &str, raw: &str, max: usize, errors: &mut Vec<FieldError>) -> String {
    let name = raw.trim().to_owned();
    if name.is_empty() {
        errors.push(FieldError::new(path, "required", "Give it a name."));
    } else if name.chars().count() > max {
        errors.push(FieldError::new(
            path,
            "too_long",
            format!("Use {max} characters or fewer."),
        ));
    }
    name
}

async fn name_taken(conn: &mut PgConnection, name: &str, not: Option<Uuid>) -> Result<bool> {
    Ok(crate::timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM workflow WHERE lower(name) = lower($1)
                              AND ($2::uuid IS NULL OR id <> $2)
                              AND site_id IS NOT DISTINCT FROM COALESCE($3::uuid, site_only()))",
        )
        .bind(name)
        .bind(not)
        .bind(crate::sites::current())
        .fetch_one(conn),
    )
    .await?)
}

/// A new workflow, starting as a copy of `copy_of` (or the built-in one).
pub async fn create(
    conn: &mut PgConnection,
    actor: &Actor,
    input: CreateInput,
) -> Result<Workflow> {
    actor.require(perm::STRUCTURE_CHANGE)?;
    let mut errors = Vec::new();
    let name = clean_name("name", &input.name, 80, &mut errors);
    if errors.is_empty() && name_taken(conn, &name, None).await? {
        errors.push(FieldError::new(
            "name",
            "taken",
            "Another workflow has this name.",
        ));
    }
    Problem::from_errors(errors)?;
    let from = match input.copy_of {
        Some(w) => w,
        None => built_in(conn).await?,
    };
    let from = get(conn, from).await?;
    let id = Uuid::now_v7();
    crate::timing::db(
        sqlx::query(
            "INSERT INTO workflow (id, name, site_id) VALUES ($1, $2, COALESCE($3::uuid, site_only()))",
        )
        .bind(id)
        .bind(&name)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    let mut new_ids = HashMap::new();
    for (i, s) in from.states.iter().enumerate() {
        let sid = Uuid::now_v7();
        new_ids.insert(s.id, sid);
        insert_state(conn, id, sid, &s.name, s.shape, i as i32).await?;
    }
    for (i, t) in from.transitions.iter().enumerate() {
        insert_transition(
            conn,
            id,
            &t.name,
            new_ids[&t.from],
            new_ids[&t.to],
            t.roles.as_deref(),
            t.agents,
            i as i32,
        )
        .await?;
    }
    audit::record(
        conn,
        actor.id,
        "workflow.create",
        "workflow",
        id,
        None,
        Some(json!({"name": name, "copy_of": from.id})),
    )
    .await?;
    get(conn, id).await
}

async fn insert_state(
    conn: &mut PgConnection,
    workflow: Uuid,
    id: Uuid,
    name: &str,
    shape: Status,
    position: i32,
) -> Result<()> {
    crate::timing::db(
        sqlx::query(
            "INSERT INTO workflow_state (id, workflow_id, name, shape, position)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(workflow)
        .bind(name)
        .bind(shape.as_str())
        .bind(position)
        .execute(conn),
    )
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn insert_transition(
    conn: &mut PgConnection,
    workflow: Uuid,
    name: &str,
    from: Uuid,
    to: Uuid,
    roles: Option<&[Uuid]>,
    agents: bool,
    position: i32,
) -> Result<()> {
    crate::timing::db(
        sqlx::query(
            "INSERT INTO workflow_transition
                    (id, workflow_id, name, from_state, to_state, roles, agents, position)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(workflow)
        .bind(name)
        .bind(from)
        .bind(to)
        .bind(roles)
        .bind(agents)
        .bind(position)
        .execute(conn),
    )
    .await?;
    Ok(())
}

/// Whether a move between two shapes is one Baseline can make.
pub fn shapes_can_move(from: Status, to: Status) -> bool {
    if from == to {
        from != Status::Scheduled
    } else {
        workflow::action_between(from, to).is_some()
    }
}

/// Renames a workflow and replaces its states and moves. Validation problems come back as
/// `422` with paths such as `states[2].name` and `transitions[0].to`.
pub async fn update(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    input: WorkflowInput,
) -> Result<Workflow> {
    actor.require(perm::STRUCTURE_CHANGE)?;
    let before = get(conn, id).await?;
    let mut errors = Vec::new();

    let name = match &input.name {
        Some(n) => {
            let n = clean_name("name", n, 80, &mut errors);
            if !n.is_empty() && name_taken(conn, &n, Some(id)).await? {
                errors.push(FieldError::new(
                    "name",
                    "taken",
                    "Another workflow has this name.",
                ));
            }
            n
        }
        None => before.name.clone(),
    };

    // States: (id, name, shape), in order.
    let states: Vec<(Uuid, String, Status, bool)> = match &input.states {
        None => before
            .states
            .iter()
            .map(|s| (s.id, s.name.clone(), s.shape, false))
            .collect(),
        Some(list) => {
            if list.is_empty() {
                errors.push(FieldError::new(
                    "states",
                    "required",
                    "A workflow needs at least one state.",
                ));
            }
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for (i, s) in list.iter().enumerate() {
                let path = format!("states[{i}].name");
                let n = clean_name(&path, &s.name, NAME_MAX, &mut errors);
                if !n.is_empty() && !seen.insert(n.to_lowercase()) {
                    errors.push(FieldError::new(path, "taken", "Two states have this name."));
                }
                let (sid, new) = match s.id {
                    Some(sid) if before.state(sid).is_some() => (sid, false),
                    Some(_) => {
                        errors.push(FieldError::new(
                            format!("states[{i}].id"),
                            "unknown_state",
                            "That state is not in this workflow.",
                        ));
                        (Uuid::now_v7(), true)
                    }
                    None => (Uuid::now_v7(), true),
                };
                out.push((sid, n, s.shape, new));
            }
            out
        }
    };

    let find = |r: &str| -> Option<Uuid> {
        let r = r.trim();
        if let Ok(u) = Uuid::parse_str(r)
            && states.iter().any(|s| s.0 == u)
        {
            return Some(u);
        }
        states
            .iter()
            .find(|s| s.1.eq_ignore_ascii_case(r))
            .map(|s| s.0)
    };
    let shape_of = |u: Uuid| states.iter().find(|s| s.0 == u).map(|s| s.2);

    // Moves: (name, from, to, roles, agents).
    type Row = (String, Uuid, Uuid, Option<Vec<Uuid>>, bool);
    let rows: Vec<Row> = match &input.transitions {
        None => before
            .transitions
            .iter()
            .filter(|t| shape_of(t.from).is_some() && shape_of(t.to).is_some())
            .map(|t| (t.name.clone(), t.from, t.to, t.roles.clone(), t.agents))
            .collect(),
        Some(list) => {
            let known_roles: Vec<Uuid> =
                crate::timing::db(sqlx::query_scalar("SELECT id FROM role").fetch_all(&mut *conn))
                    .await?;
            let mut pairs = HashSet::new();
            let mut out = Vec::new();
            for (i, t) in list.iter().enumerate() {
                let from = find(&t.from);
                let to = find(&t.to);
                if from.is_none() {
                    errors.push(FieldError::new(
                        format!("transitions[{i}].from"),
                        "unknown_state",
                        "Choose a state this move starts from.",
                    ));
                }
                if to.is_none() {
                    errors.push(FieldError::new(
                        format!("transitions[{i}].to"),
                        "unknown_state",
                        "Choose a state this move goes to.",
                    ));
                }
                let (Some(from), Some(to)) = (from, to) else {
                    continue;
                };
                let (fs, ts) = (shape_of(from).unwrap(), shape_of(to).unwrap());
                if from == to {
                    errors.push(FieldError::new(
                        format!("transitions[{i}].to"),
                        "same_state",
                        "A move has to go to a different state.",
                    ));
                    continue;
                }
                if !shapes_can_move(fs, ts) {
                    errors.push(FieldError::new(
                        format!("transitions[{i}].to"),
                        "not_a_move",
                        format!(
                            "Content cannot go straight from {} to {}. Go through Draft.",
                            fs.label(),
                            ts.label()
                        ),
                    ));
                    continue;
                }
                if !pairs.insert((from, to)) {
                    errors.push(FieldError::new(
                        format!("transitions[{i}].to"),
                        "duplicate",
                        "There is already a move between these two states.",
                    ));
                    continue;
                }
                if let Some(roles) = &t.roles
                    && roles.iter().any(|r| !known_roles.contains(r))
                {
                    errors.push(FieldError::new(
                        format!("transitions[{i}].roles"),
                        "unknown_role",
                        "One of these roles does not exist.",
                    ));
                }
                let name = match &t.name {
                    Some(n) if !n.trim().is_empty() => {
                        clean_name(&format!("transitions[{i}].name"), n, NAME_MAX, &mut errors)
                    }
                    _ => default_move_name(fs, ts, &states.iter().find(|s| s.0 == to).unwrap().1),
                };
                out.push((name, from, to, t.roles.clone(), t.agents.unwrap_or(true)));
            }
            out
        }
    };
    Problem::from_errors(errors)?;

    crate::timing::db(
        sqlx::query(
            "UPDATE workflow SET name = $2, updated_at = now()
              WHERE id = $1 AND site_id IS NOT DISTINCT FROM COALESCE($3::uuid, site_only())",
        )
        .bind(id)
        .bind(&name)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    if input.states.is_some() {
        let keep: Vec<Uuid> = states.iter().map(|s| s.0).collect();
        crate::timing::db(
            sqlx::query("DELETE FROM workflow_state WHERE workflow_id = $1 AND NOT (id = ANY($2))")
                .bind(id)
                .bind(&keep)
                .execute(&mut *conn),
        )
        .await?;
        // Names are unique per workflow: clear them first so two states can swap names.
        crate::timing::db(
            sqlx::query("UPDATE workflow_state SET name = id::text WHERE workflow_id = $1")
                .bind(id)
                .execute(&mut *conn),
        )
        .await?;
        for (i, (sid, n, sh, new)) in states.iter().enumerate() {
            if *new {
                insert_state(conn, id, *sid, n, *sh, i as i32).await?;
            } else {
                crate::timing::db(
                    sqlx::query(
                        "UPDATE workflow_state SET name = $2, shape = $3, position = $4 WHERE id = $1",
                    )
                    .bind(sid)
                    .bind(n)
                    .bind(sh.as_str())
                    .bind(i as i32)
                    .execute(&mut *conn),
                )
                .await?;
            }
        }
        // An item whose state changed shape goes to the first state of its own shape.
        crate::timing::db(
            sqlx::query(
                "UPDATE content_item i SET state_id = NULL
                  FROM workflow_state s
                 WHERE i.state_id = s.id AND s.workflow_id = $1 AND s.shape <> i.status",
            )
            .bind(id)
            .execute(&mut *conn),
        )
        .await?;
    }
    if input.states.is_some() || input.transitions.is_some() {
        crate::timing::db(
            sqlx::query("DELETE FROM workflow_transition WHERE workflow_id = $1")
                .bind(id)
                .execute(&mut *conn),
        )
        .await?;
        for (i, (n, from, to, roles, agents)) in rows.iter().enumerate() {
            insert_transition(conn, id, n, *from, *to, roles.as_deref(), *agents, i as i32).await?;
        }
    }
    let after = get(conn, id).await?;
    audit::record(
        conn,
        actor.id,
        "workflow.update",
        "workflow",
        id,
        Some(summary(&before)),
        Some(summary(&after)),
    )
    .await?;
    Ok(after)
}

fn summary(w: &Workflow) -> serde_json::Value {
    json!({
        "name": w.name,
        "states": w.states.iter().map(|s| format!("{} ({})", s.name, s.shape.as_str())).collect::<Vec<_>>(),
        "transitions": w.transitions.len(),
    })
}

/// "Send for review" for Draft to In review; "Move to Legal review" between two states of a
/// shape.
pub fn default_move_name(from: Status, to: Status, to_name: &str) -> String {
    match workflow::action_between(from, to) {
        Some(a) => a.label().to_owned(),
        None => format!("Move to {to_name}"),
    }
}

/// Deletes a workflow no content type uses. The built-in one cannot be deleted.
pub async fn delete(conn: &mut PgConnection, actor: &Actor, id: Uuid) -> Result<()> {
    actor.require(perm::STRUCTURE_CHANGE)?;
    let w = get(conn, id).await?;
    if w.built_in {
        return Err(Problem::conflict(
            "built_in",
            format!(
                "{} is Baseline's own workflow and cannot be deleted",
                w.name
            ),
        )
        .detail(
            "New content types use it. You can still rename it and change its states and moves.",
        ));
    }
    if !w.content_types.is_empty() {
        let names: Vec<&str> = w.content_types.iter().map(|t| t.label.as_str()).collect();
        return Err(Problem::conflict(
            "in_use",
            format!("{} is in use and cannot be deleted", w.name),
        )
        .detail(format!(
            "{} {} it. Choose another workflow for {} first.",
            names.join(", "),
            if names.len() == 1 { "uses" } else { "use" },
            if names.len() == 1 { "it" } else { "them" }
        )));
    }
    crate::timing::db(
        sqlx::query(
            "DELETE FROM workflow
              WHERE id = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "workflow.delete",
        "workflow",
        id,
        Some(summary(&w)),
        None,
    )
    .await?;
    Ok(())
}

/// Chooses the workflow a content type uses. Its items keep their status; each goes to the new
/// workflow's first state of its shape.
pub async fn set_type_workflow(
    conn: &mut PgConnection,
    actor: &Actor,
    type_name: &str,
    workflow_id: Uuid,
) -> Result<()> {
    actor.require(perm::STRUCTURE_CHANGE)?;
    let before = of_type(conn, type_name).await?;
    if before == workflow_id {
        return Ok(());
    }
    let exists: bool = crate::timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM workflow
                             WHERE id = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only()))",
        )
        .bind(workflow_id)
        .bind(crate::sites::current())
        .fetch_one(&mut *conn),
    )
    .await?;
    if !exists {
        return Err(Problem::validation(vec![FieldError::new(
            "workflow",
            "unknown_workflow",
            "There is no such workflow.",
        )]));
    }
    crate::timing::db(
        sqlx::query(
            "UPDATE content_type SET workflow_id = $2, updated_at = now()
              WHERE machine_name = $1 AND site_id IS NOT DISTINCT FROM COALESCE($3::uuid, site_only())",
        )
        .bind(type_name)
        .bind(workflow_id)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        sqlx::query(
            "UPDATE content_item SET state_id = NULL
              WHERE type = $1 AND state_id IS NOT NULL AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(type_name)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "content_type.workflow",
        "content_type",
        type_name,
        Some(json!({"workflow_id": before})),
        Some(json!({"workflow_id": workflow_id})),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(action: Option<Action>, status: Status, to: u128) -> Move {
        Move {
            id: Some(Uuid::from_u128(to + 100)),
            name: "x".into(),
            to: Some(Uuid::from_u128(to)),
            to_name: "x".into(),
            status,
            action,
            roles: None,
            agents: true,
        }
    }

    #[test]
    fn picks_by_action_or_state() {
        let p = Position {
            status: Status::InReview,
            state: Some(StateRef {
                id: Uuid::from_u128(1),
                name: "Legal review".into(),
            }),
            moves: vec![
                m(None, Status::InReview, 2),
                m(Some(Action::Publish), Status::Published, 3),
                m(Some(Action::Return), Status::Draft, 4),
            ],
        };
        assert_eq!(p.actions(), vec![Action::Return, Action::Publish]);
        assert_eq!(
            p.pick(Some(Action::Publish), None).unwrap().to,
            Some(Uuid::from_u128(3))
        );
        assert_eq!(p.pick(None, Some(Uuid::from_u128(2))).unwrap().action, None);
        let e = p.pick(Some(Action::Archive), None).unwrap_err();
        assert_eq!(e.kind, "transition_not_allowed");
        assert!(
            e.title.contains("no archive move from Legal review"),
            "{}",
            e.title
        );
        let e = p.pick(Some(Action::Unarchive), None).unwrap_err();
        assert!(
            e.title.contains("cannot be sent to unarchive"),
            "{}",
            e.title
        );
        assert!(p.pick(None, None).is_err());
        assert!(
            p.pick(Some(Action::Return), Some(Uuid::from_u128(3)))
                .is_err(),
            "action and state must agree"
        );
    }

    #[test]
    fn only_real_moves() {
        assert!(shapes_can_move(Status::Draft, Status::InReview));
        assert!(shapes_can_move(Status::InReview, Status::InReview));
        assert!(!shapes_can_move(Status::Scheduled, Status::Scheduled));
        assert!(!shapes_can_move(Status::Archived, Status::Published));
        assert!(!shapes_can_move(Status::Published, Status::InReview));
        assert_eq!(
            default_move_name(Status::InReview, Status::Published, "Live"),
            "Publish"
        );
        assert_eq!(
            default_move_name(Status::InReview, Status::InReview, "Final review"),
            "Move to Final review"
        );
        assert_eq!(
            move_permission(&m(None, Status::InReview, 1)),
            perm::CONTENT_REVIEW
        );
        assert_eq!(
            move_permission(&m(Some(Action::Submit), Status::InReview, 1)),
            perm::CONTENT_EDIT
        );
    }
}
