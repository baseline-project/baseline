//! The `import.step` job: one page of one collection per job, then the next job.
//!
//! Steps, in order (a plan skips the writing and the `index` steps):
//!
//! | Step | Reads | Writes |
//! |---|---|---|
//! | `structure` | `/jsonapi`, field and type configuration | vocabularies, section types, content types, menus |
//! | `people` | `user--user` | invited people (no passwords; nobody is emailed) |
//! | `terms:<vid>` | the vocabulary's terms, all pages | terms, with their parents and order |
//! | `index:<bundle>` | the node type's titles and aliases | an id and an address for every page, before any is written |
//! | `media:<bundle>` | media with their files | media, with alt text |
//! | `nodes:<bundle>` | nodes with their paragraphs and files | pages: values, sections, revisions, status |
//! | `menus` | `menu_link_content`, all pages | menu links |
//! | `redirects` | `redirect--redirect` | redirects |
//! | `finish` | | the agent's activity line |
//!
//! Because every page has its id and address before the first page is written, links between
//! pages (`/node/12`, `/about-us`, `entity:node/12`) are rewritten in one pass.

use super::html::{self, InlineImage, Piece};
use super::schema::{self, Conv, Existing, FieldMap, Mapping, TypeMap};
use super::source::{Auth, Client, next_link};
use super::write::{self, ItemIn, Types, Written};
use super::{AGENT_ID, JOB, agent};
use crate::auth::crypto::SecretBox;
use crate::content::validate::SectionInput;
use crate::content::{Actor, path, types};
use crate::jobs::{self, Job};
use crate::timing;
use anyhow::{Context, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;
use url::Url;
use uuid::Uuid;

/// Where a run is: the steps and the next page of the current one.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Cursor {
    pub steps: Vec<String>,
    pub at: usize,
    #[serde(default)]
    pub next: Option<String>,
    /// Failed tries of the current page.
    #[serde(default)]
    pub tries: u32,
}

/// Counts for one step: what was read and what became of it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Counter {
    #[serde(default)]
    pub read: i64,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub updated: i64,
    #[serde(default)]
    pub unchanged: i64,
    #[serde(default)]
    pub skipped: i64,
}

impl Counter {
    fn add(&mut self, o: &Counter) {
        self.read += o.read;
        self.created += o.created;
        self.updated += o.updated;
        self.unchanged += o.unchanged;
        self.skipped += o.skipped;
    }
}

const PAGE: &str = "50";

#[derive(sqlx::FromRow)]
struct RunRow {
    mode: String,
    status: String,
    cursor: Value,
    plan: Option<Value>,
    counts: Value,
    source_id: Uuid,
}

#[derive(sqlx::FromRow)]
struct SourceRow {
    site_id: Uuid,
    base_url: String,
    auth_kind: String,
    username: String,
    secret_enc: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
struct MapRow {
    target_id: String,
    target_path: Option<String>,
    hash: String,
}

/// The import map of this source, in memory for one step.
#[derive(Default)]
struct Maps {
    rows: HashMap<(String, String), MapRow>,
    /// (entity, Drupal numeric id) → uuid.
    by_key: HashMap<(String, String), String>,
    /// Drupal alias → Baseline address (pages).
    by_alias: HashMap<String, String>,
    /// File path on the Drupal site → (media id, media URL).
    files: HashMap<String, (String, String)>,
    /// Drupal term id → the term's name here.
    term_names: HashMap<String, String>,
}

impl Maps {
    fn get(&self, entity: &str, uuid: &str) -> Option<&MapRow> {
        self.rows.get(&(entity.to_string(), uuid.to_string()))
    }
    fn target(&self, entity: &str, uuid: &str) -> Option<Uuid> {
        self.get(entity, uuid)
            .and_then(|r| Uuid::parse_str(&r.target_id).ok())
    }
    fn page_by_nid(&self, nid: &str) -> Option<&MapRow> {
        let uuid = self.by_key.get(&("node".to_string(), nid.to_string()))?;
        self.get("node", uuid)
    }
}

/// A piece of formatted text, ready to store.
enum Part {
    /// Cleaned text, and the id its Text section gets.
    Text(String, Uuid),
    Image(SectionInput),
}

struct NewProblem {
    severity: &'static str,
    kind: &'static str,
    subject: String,
    message: String,
    url: String,
    here: String,
}

struct Ctx<'a> {
    db: &'a PgPool,
    run: Uuid,
    source: Uuid,
    site: Uuid,
    dry: bool,
    client: Client,
    mapping: Mapping,
    maps: Maps,
    actor: Actor,
    counts: BTreeMap<String, Counter>,
    problems: Vec<NewProblem>,
    /// Resources read this step (progress).
    read: i64,
    step: String,
    /// The mapping the structure step worked out, to store with the run.
    new_mapping: Option<Mapping>,
    types: Option<Types>,
    /// The thing being worked on, in the admin (for problems' "Open here").
    here: String,
}

fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn attrs(r: &Value) -> &Value {
    r.get("attributes").unwrap_or(&Value::Null)
}

/// `(type, id, meta)` of a relationship's targets.
fn rel(r: &Value, field: &str) -> Vec<(String, String, Value)> {
    let data = r
        .get("relationships")
        .and_then(|x| x.get(field))
        .and_then(|x| x.get("data"))
        .unwrap_or(&Value::Null);
    let one = |d: &Value| {
        let id = s(d, "id");
        (id != "virtual" && id != "missing" && !id.is_empty()).then(|| {
            (
                s(d, "type"),
                id,
                d.get("meta").cloned().unwrap_or(Value::Null),
            )
        })
    };
    match data {
        Value::Array(a) => a.iter().filter_map(one).collect(),
        Value::Object(_) => one(data).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn included(doc: &Value) -> HashMap<String, Value> {
    doc.get("included")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|r| (s(r, "id"), r.clone())).collect())
        .unwrap_or_default()
}

/// A stable id from text (section ids for text cut from a body).
fn derived(seed: &str) -> Uuid {
    let d = Sha256::digest(seed.as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&d[..16]);
    uuid::Builder::from_sha1_bytes(b).into_uuid()
}

fn digest(v: &Value) -> String {
    let d = Sha256::digest(v.to_string().as_bytes());
    d.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// `/About_Us/Our History` → `/about-us/our-history`, if that is a usable address.
pub fn alias_to_path(alias: &str) -> Option<String> {
    let mut out = String::new();
    for seg in alias.trim().split('/').filter(|s| !s.is_empty()) {
        let seg = path::slug(&percent_decode(seg));
        if seg == "untitled" {
            continue;
        }
        out.push('/');
        out.push_str(&seg);
    }
    if out.is_empty() {
        return None;
    }
    path::normalise(&out).ok()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(n) => {
                out.push(n);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A Drupal file address as a lookup key: the path on the source (image styles taken back
/// to the original file), or the whole address for files elsewhere.
fn file_key(client: &Client, u: &Url) -> String {
    if client.same_site(u) {
        let p = u.path();
        // /sites/default/files/styles/large/public/a.png → /sites/default/files/a.png
        if let Some(i) = p.find("/styles/") {
            let (head, tail) = p.split_at(i);
            let mut parts = tail.splitn(5, '/').skip(3);
            if let (Some(_scheme), Some(rest)) = (parts.next(), parts.next()) {
                return format!("{head}/{rest}");
            }
        }
        p.to_string()
    } else {
        let mut u = u.clone();
        u.set_query(None);
        u.set_fragment(None);
        u.to_string()
    }
}

fn is_file_path(p: &str) -> bool {
    (p.contains("/sites/") && p.contains("/files/")) || p.starts_with("/system/files/")
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn plain_problem(p: &crate::content::Problem) -> String {
    let mut s = p.title.clone();
    for e in &p.errors {
        s.push_str(". ");
        s.push_str(&e.message);
    }
    if let Some(d) = &p.detail {
        s.push_str(". ");
        s.push_str(d);
    }
    s
}

// ---- The job --------------------------------------------------------------------------------

pub async fn step(db: &PgPool, payload: &Value, key: Option<[u8; 32]>) -> anyhow::Result<()> {
    let run_id: Uuid = payload
        .get("run")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .context("import.step needs a run id")?;
    super::ensure_agent(db).await?;
    let mut guard = db.begin().await?;
    // One step of a run at a time, whatever the queue does.
    let ours: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 620))")
            .bind(run_id.to_string())
            .fetch_one(&mut *guard)
            .await?;
    if !ours {
        return Ok(());
    }
    let Some(run): Option<RunRow> = sqlx::query_as(
        "SELECT mode, status, cursor, plan, counts, source_id FROM import_run WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(&mut *guard)
    .await?
    else {
        return Ok(());
    };
    if run.status != "queued" && run.status != "running" {
        return Ok(());
    }
    let src: SourceRow = sqlx::query_as(
        "SELECT site_id, base_url, auth_kind, username, secret_enc FROM import_source WHERE id = $1",
    )
    .bind(run.source_id)
    .fetch_one(&mut *guard)
    .await?;
    let cursor: Cursor = serde_json::from_value(run.cursor.clone()).unwrap_or_default();
    let auth = match (src.auth_kind.as_str(), &src.secret_enc, key) {
        ("none", _, _) => Ok(Auth::None),
        (_, Some(enc), Some(k)) => SecretBox::new(&k)
            .decrypt(enc)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map(|secret| {
                if src.auth_kind == "bearer" {
                    Auth::Bearer(secret)
                } else {
                    Auth::Basic(src.username.clone(), secret)
                }
            })
            .map_err(|_| anyhow!("The stored Drupal password could not be read: BASELINE_SECRET_KEY changed. Enter it again.")),
        _ => Err(anyhow!("BASELINE_SECRET_KEY is not set, so the stored Drupal password cannot be used. Set it and restart, or enter the source again without a password.")),
    };
    let client = auth.and_then(|a| Client::new(&src.base_url, a));
    let client = match client {
        Ok(c) => c,
        Err(e) => {
            finish_run(&mut guard, run_id, "failed", &e.to_string()).await?;
            guard.commit().await?;
            return Ok(());
        }
    };
    let mapping = run
        .plan
        .as_ref()
        .and_then(|p| p.get("mapping"))
        .and_then(|m| serde_json::from_value(m.clone()).ok())
        .unwrap_or_default();
    let step_name = cursor
        .steps
        .get(cursor.at)
        .cloned()
        .unwrap_or_else(|| "finish".into());
    let mut ctx = Ctx {
        db,
        run: run_id,
        source: run.source_id,
        site: src.site_id,
        dry: run.mode == "plan",
        client,
        mapping,
        maps: Maps::default(),
        actor: agent(),
        counts: BTreeMap::new(),
        problems: Vec::new(),
        read: 0,
        step: step_name.clone(),
        new_mapping: None,
        types: None,
        here: String::new(),
    };
    sqlx::query("UPDATE import_run SET status = 'running', updated_at = now() WHERE id = $1")
        .bind(run_id)
        .execute(&mut *guard)
        .await?;
    let mut next = cursor.clone();
    next.tries = 0;
    let result = match ctx.load_maps().await {
        Ok(()) => ctx.run_step(&step_name, &mut next).await,
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => {
            let mut counts: BTreeMap<String, Counter> =
                serde_json::from_value(run.counts.clone()).unwrap_or_default();
            for (k, c) in &ctx.counts {
                counts.entry(k.clone()).or_default().add(c);
            }
            write_problems(&mut guard, run_id, &ctx.problems).await?;
            let read = if step_name.starts_with("index:") {
                0
            } else {
                ctx.read
            };
            let finished = next.at >= next.steps.len();
            let mut plan = run.plan.clone().unwrap_or_else(|| json!({}));
            if let Some(m) = &ctx.new_mapping {
                plan["mapping"] = serde_json::to_value(m)?;
            }
            sqlx::query(
                "UPDATE import_run SET cursor = $2, counts = $3, plan = $4, done = done + $5,
                        error = '', updated_at = now()
                  WHERE id = $1 AND status = 'running'",
            )
            .bind(run_id)
            .bind(serde_json::to_value(&next)?)
            .bind(serde_json::to_value(&counts)?)
            .bind(&plan)
            .bind(read as i32)
            .execute(&mut *guard)
            .await?;
            if finished {
                finish_run(&mut guard, run_id, "done", "").await?;
            } else {
                jobs::enqueue(
                    &mut *guard,
                    Job::new(JOB, json!({"run": run_id}))
                        .dedupe(format!("{JOB}:{run_id}"))
                        .attempts(3),
                )
                .await?;
            }
            guard.commit().await?;
            if finished && !ctx.dry {
                ctx.after_import(&counts).await;
            }
        }
        Err(e) => {
            let mut again = cursor.clone();
            again.tries += 1;
            let msg = format!("{e:#}");
            tracing::warn!(run = %run_id, step = %step_name, error = %msg, "import: step failed");
            write_problems(&mut guard, run_id, &ctx.problems).await?;
            if again.tries < 3 {
                sqlx::query(
                    "UPDATE import_run SET cursor = $2, error = $3, updated_at = now()
                      WHERE id = $1 AND status = 'running'",
                )
                .bind(run_id)
                .bind(serde_json::to_value(&again)?)
                .bind(format!("Trying again shortly: {msg}"))
                .execute(&mut *guard)
                .await?;
                jobs::enqueue(
                    &mut *guard,
                    Job::new(JOB, json!({"run": run_id}))
                        .dedupe(format!("{JOB}:{run_id}"))
                        .delay(Duration::from_secs(if cfg!(test) {
                            0
                        } else {
                            20 * u64::from(again.tries)
                        }))
                        .attempts(3),
                )
                .await?;
            } else {
                finish_run(&mut guard, run_id, "failed", &msg).await?;
            }
            guard.commit().await?;
        }
    }
    Ok(())
}

async fn finish_run(
    conn: &mut sqlx::PgConnection,
    run: Uuid,
    status: &str,
    error: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE import_run SET status = $2, error = $3, finished_at = now(), updated_at = now()
          WHERE id = $1 AND status IN ('queued', 'running')",
    )
    .bind(run)
    .bind(status)
    .bind(error)
    .execute(conn)
    .await?;
    Ok(())
}

async fn write_problems(
    conn: &mut sqlx::PgConnection,
    run: Uuid,
    problems: &[NewProblem],
) -> sqlx::Result<()> {
    if problems.is_empty() {
        return Ok(());
    }
    let sev: Vec<&str> = problems.iter().map(|p| p.severity).collect();
    let subj: Vec<&str> = problems.iter().map(|p| p.subject.as_str()).collect();
    let msg: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
    let url: Vec<&str> = problems.iter().map(|p| p.url.as_str()).collect();
    let kind: Vec<&str> = problems.iter().map(|p| p.kind).collect();
    let here: Vec<&str> = problems.iter().map(|p| p.here.as_str()).collect();
    sqlx::query(
        "INSERT INTO import_problem (run_id, severity, subject, message, source_url, kind, target_url)
         SELECT $1, * FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[])",
    )
    .bind(run)
    .bind(&sev)
    .bind(&subj)
    .bind(&msg)
    .bind(&url)
    .bind(&kind)
    .bind(&here)
    .execute(conn)
    .await?;
    Ok(())
}

impl Ctx<'_> {
    fn count(&mut self) -> &mut Counter {
        let k = self.step.clone();
        self.counts.entry(k).or_default()
    }

    fn problem(
        &mut self,
        severity: &'static str,
        subject: impl Into<String>,
        message: impl Into<String>,
        url: impl Into<String>,
    ) {
        let (subject, message) = (subject.into(), message.into());
        self.problems.push(NewProblem {
            severity,
            kind: super::problem_kind(severity, &subject, &message),
            subject,
            message: message.replace("alt=\"\"", "no alt text"),
            url: url.into(),
            here: self.here.clone(),
        });
    }

    async fn load_maps(&mut self) -> anyhow::Result<()> {
        type Row = (
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
            String,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT entity, source_uuid, source_key, source_path, target_id, target_path, hash
                   FROM import_map WHERE source_id = $1",
        )
        .bind(self.source)
        .fetch_all(self.db)
        .await?;
        let mut m = Maps::default();
        for (entity, uuid, key, spath, target, tpath, hash) in rows {
            if let Some(k) = key {
                m.by_key.insert((entity.clone(), k), uuid.clone());
            }
            if let Some(p) = &spath {
                match entity.as_str() {
                    "node" => {
                        if let Some(t) = &tpath {
                            m.by_alias.insert(p.to_lowercase(), t.clone());
                        }
                    }
                    "file" => {
                        m.files.insert(
                            p.clone(),
                            (target.clone(), tpath.clone().unwrap_or_default()),
                        );
                    }
                    _ => {}
                }
            }
            m.rows.insert(
                (entity, uuid),
                MapRow {
                    target_id: target,
                    target_path: tpath,
                    hash,
                },
            );
        }
        let names: Vec<(String, String)> = sqlx::query_as(
            "SELECT m.source_key, t.name FROM import_map m JOIN term t ON t.id::text = m.target_id
              WHERE m.source_id = $1 AND m.entity = 'term' AND m.source_key IS NOT NULL",
        )
        .bind(self.source)
        .fetch_all(self.db)
        .await?;
        m.term_names = names.into_iter().collect();
        self.maps = m;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn map_put(
        &mut self,
        entity: &str,
        uuid: &str,
        key: Option<&str>,
        source_path: Option<&str>,
        target: &str,
        target_path: Option<&str>,
        hash: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO import_map (source_id, entity, source_uuid, source_key, source_path, target_id, target_path, hash)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (source_id, entity, source_uuid) DO UPDATE SET
                source_key = excluded.source_key, source_path = excluded.source_path,
                target_id = excluded.target_id, target_path = excluded.target_path,
                hash = excluded.hash, updated_at = now()",
        )
        .bind(self.source)
        .bind(entity)
        .bind(uuid)
        .bind(key)
        .bind(source_path)
        .bind(target)
        .bind(target_path)
        .bind(hash)
        .execute(self.db)
        .await?;
        if let Some(k) = key {
            self.maps
                .by_key
                .insert((entity.into(), k.into()), uuid.into());
        }
        if let (Some(p), Some(t)) = (source_path, target_path) {
            match entity {
                "node" => {
                    self.maps.by_alias.insert(p.to_lowercase(), t.into());
                }
                "file" => {
                    self.maps.files.insert(p.into(), (target.into(), t.into()));
                }
                _ => {}
            }
        }
        self.maps.rows.insert(
            (entity.into(), uuid.into()),
            MapRow {
                target_id: target.into(),
                target_path: target_path.map(String::from),
                hash: hash.into(),
            },
        );
        Ok(())
    }

    /// The collection's first page: 50 at a time, plus `params`.
    fn first_page(&self, href: &str, params: &[(&str, String)]) -> anyhow::Result<Url> {
        let mut u = self
            .client
            .resolve(href)
            .ok_or_else(|| anyhow!("{href} is not an address"))?;
        {
            let mut q = u.query_pairs_mut();
            q.append_pair("page[limit]", PAGE);
            for (k, v) in params {
                q.append_pair(k, v);
            }
        }
        Ok(u)
    }

    /// Reads the current page of a paged step and moves the cursor on.
    async fn page(
        &mut self,
        cursor: &mut Cursor,
        href: &str,
        params: &[(&str, String)],
    ) -> anyhow::Result<Value> {
        let url = match cursor.next.take() {
            Some(n) => self
                .client
                .resolve(&n)
                .ok_or_else(|| anyhow!("bad next link {n}"))?,
            None => self.first_page(href, params)?,
        };
        let doc = self.client.get(&url).await?;
        match next_link(&doc) {
            Some(n) => cursor.next = Some(n),
            None => {
                cursor.at += 1;
                cursor.next = None;
            }
        }
        Ok(doc)
    }

    async fn run_step(&mut self, name: &str, cursor: &mut Cursor) -> anyhow::Result<()> {
        let (kind, arg) = name.split_once(':').unwrap_or((name, ""));
        match kind {
            "structure" => self.structure(cursor).await,
            "people" => self.people(cursor).await,
            "terms" => self.terms(arg, cursor).await,
            "index" => self.index(arg, cursor).await,
            "media" => self.media(arg, cursor).await,
            "nodes" => self.nodes(arg, cursor).await,
            "menus" => self.menus(cursor).await,
            "redirects" => self.redirects(cursor).await,
            _ => {
                cursor.at = cursor.steps.len();
                Ok(())
            }
        }
    }

    // ---- structure ------------------------------------------------------------------------

    async fn existing(&self) -> anyhow::Result<Existing> {
        let mut conn = self.db.acquire().await?;
        let content_types = types::content_types(&mut conn)
            .await?
            .into_iter()
            .map(|t| (t.ty.machine_name.clone(), t.ty))
            .collect();
        let section_types = types::section_types(&mut conn).await?;
        let vocabularies: Vec<String> =
            sqlx::query_scalar("SELECT machine_name FROM vocabulary WHERE site_id = $1")
                .bind(self.site)
                .fetch_all(&mut *conn)
                .await?;
        let menus: Vec<String> =
            sqlx::query_scalar("SELECT machine_name FROM menu WHERE site_id = $1")
                .bind(self.site)
                .fetch_all(&mut *conn)
                .await?;
        let mut owned = HashMap::new();
        for ((entity, uuid), row) in &self.maps.rows {
            if matches!(
                entity.as_str(),
                "content_type" | "section_type" | "vocabulary" | "menu"
            ) {
                owned.insert((entity.clone(), uuid.clone()), row.target_id.clone());
            }
        }
        Ok(Existing {
            content_types,
            section_types,
            vocabularies: vocabularies.into_iter().collect(),
            menus: menus.into_iter().collect(),
            owned,
        })
    }

    async fn structure(&mut self, cursor: &mut Cursor) -> anyhow::Result<()> {
        let schema = schema::discover(&self.client).await?;
        let existing = self.existing().await?;
        let mut mapping = schema::map(&schema, &existing);
        if !mapping.config_readable {
            self.problem(
                "warning",
                "Field settings",
                "Drupal's field settings could not be read, so each field's kind was worked out from the content. \
                 Sign in as a Drupal administrator for exact fields, list options and limits.",
                "",
            );
        }
        let all: Vec<(String, TypeMap)> = mapping
            .types
            .iter()
            .map(|t| ("content type".to_string(), t.clone()))
            .chain(
                mapping
                    .sections
                    .iter()
                    .map(|t| ("section".to_string(), t.clone())),
            )
            .collect();
        for (what, t) in &all {
            for (label, why) in &t.unmappable {
                self.problem(
                    "unmappable",
                    format!("{label} field on {} ({what})", t.label),
                    format!("{}.", capitalise(why)),
                    "",
                );
            }
            for n in &t.notes {
                self.problem("warning", t.label.clone(), n.clone(), "");
            }
        }
        if !self.dry {
            self.write_structure(&mut mapping).await?;
        }
        let c = self.count();
        c.read = (mapping.types.len()
            + mapping.sections.len()
            + mapping.vocabularies.len()
            + mapping.menus.len()) as i64;
        let steps = steps_for(&mapping, self.dry);
        cursor.steps = steps;
        cursor.at = 1;
        cursor.next = None;
        self.mapping = mapping.clone();
        self.new_mapping = Some(mapping);
        Ok(())
    }

    async fn write_structure(&mut self, mapping: &mut Mapping) -> anyhow::Result<()> {
        let actor = self.actor.clone();
        // Vocabularies.
        for v in mapping.vocabularies.iter_mut() {
            if !v.exists {
                let mut tx = self.db.begin().await?;
                let made = crate::taxonomy::create(
                    &mut tx,
                    self.site,
                    &actor,
                    crate::taxonomy::VocabularyInput {
                        machine_name: v.target.clone(),
                        label: v.label.clone(),
                        description: v.description.clone(),
                    },
                )
                .await;
                match made {
                    Ok(_) => {
                        tx.commit().await?;
                        self.count().created += 1;
                        v.exists = true;
                    }
                    Err(p) => {
                        self.problem(
                            "error",
                            format!("Taxonomy {}", v.label),
                            plain_problem(&p),
                            "",
                        );
                        continue;
                    }
                }
            }
            self.map_put(
                "vocabulary",
                &v.source.clone(),
                None,
                None,
                &v.target.clone(),
                None,
                "",
            )
            .await?;
        }
        // Section types, then content types (which say which sections they take).
        let mut conn = self.db.acquire().await?;
        let mut have_sections = types::section_types(&mut conn).await?;
        let have_types: HashMap<String, crate::content::schema::ContentType> =
            types::content_types(&mut conn)
                .await?
                .into_iter()
                .map(|t| (t.ty.machine_name.clone(), t.ty))
                .collect();
        drop(conn);
        let mut failed_sections = HashSet::new();
        for sm in &mapping.sections {
            let existing = have_sections.get(&sm.target);
            let allowed_on: Vec<String> = mapping
                .types
                .iter()
                .filter(|t| {
                    t.allowed_sections.contains(&sm.target) && have_types.contains_key(&t.target)
                })
                .map(|t| t.target.clone())
                .collect();
            let st = schema::section_type(sm, existing, allowed_on);
            if existing
                .is_some_and(|e| serde_json::to_value(e).ok() == serde_json::to_value(&st).ok())
            {
                self.count().unchanged += 1;
            } else {
                let mut tx = self.db.begin().await?;
                match types::save_section_type(&mut tx, AGENT_ID, st.clone(), existing.is_some())
                    .await
                {
                    Ok((saved, purge)) => {
                        tx.commit().await?;
                        purge.send();
                        if existing.is_some() {
                            self.count().updated += 1;
                        } else {
                            self.count().created += 1;
                        }
                        have_sections.insert(saved.machine_name.clone(), saved);
                    }
                    Err(p) => {
                        self.problem(
                            "error",
                            format!("Section {}", sm.label),
                            plain_problem(&p),
                            "",
                        );
                        failed_sections.insert(sm.target.clone());
                        continue;
                    }
                }
            }
            self.map_put(
                "section_type",
                &sm.bundle.clone(),
                None,
                None,
                &sm.target.clone(),
                None,
                "",
            )
            .await?;
        }
        let mut failed_types = HashSet::new();
        for tm in mapping.types.iter_mut() {
            tm.allowed_sections.retain(|s| !failed_sections.contains(s));
            let existing = have_types.get(&tm.target);
            let ct = schema::content_type(tm, existing);
            if existing
                .is_some_and(|e| serde_json::to_value(e).ok() == serde_json::to_value(&ct).ok())
            {
                self.count().unchanged += 1;
            } else {
                let mut tx = self.db.begin().await?;
                match types::save_content_type(&mut tx, AGENT_ID, ct, existing.is_some()).await {
                    Ok((_, purge)) => {
                        tx.commit().await?;
                        purge.send();
                        if existing.is_some() {
                            self.count().updated += 1;
                        } else {
                            self.count().created += 1;
                        }
                    }
                    Err(p) => {
                        self.problem(
                            "error",
                            format!("Content type {}", tm.label),
                            format!("{}. Its pages are not imported.", plain_problem(&p)),
                            "",
                        );
                        failed_types.insert(tm.bundle.clone());
                        continue;
                    }
                }
            }
            tm.exists = true;
            self.map_put(
                "content_type",
                &tm.bundle.clone(),
                None,
                None,
                &tm.target.clone(),
                None,
                "",
            )
            .await?;
        }
        mapping.types.retain(|t| !failed_types.contains(&t.bundle));
        // Menus.
        for m in mapping.menus.iter_mut() {
            if !m.exists {
                let mut tx = self.db.begin().await?;
                match crate::menus::create(
                    &mut tx,
                    self.site,
                    &actor,
                    crate::menus::MenuInput {
                        machine_name: m.target.clone(),
                        label: m.label.clone(),
                        description: "Imported from Drupal.".into(),
                    },
                )
                .await
                {
                    Ok(_) => {
                        tx.commit().await?;
                        self.count().created += 1;
                        m.exists = true;
                    }
                    Err(p) => {
                        self.problem("error", format!("Menu {}", m.label), plain_problem(&p), "");
                        continue;
                    }
                }
            }
            self.map_put(
                "menu",
                &m.source.clone(),
                None,
                None,
                &m.target.clone(),
                None,
                "",
            )
            .await?;
        }
        Ok(())
    }

    // ---- people ---------------------------------------------------------------------------

    async fn people(&mut self, cursor: &mut Cursor) -> anyhow::Result<()> {
        let href = self.mapping.users.clone().unwrap_or_default();
        let doc = self
            .page(cursor, &href, &[("sort", "drupal_internal__uid".into())])
            .await?;
        let mut no_email = 0;
        for r in doc
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let a = attrs(&r);
            let uid = s(a, "drupal_internal__uid");
            if uid == "0" || uid.is_empty() && s(a, "name").is_empty() {
                continue; // Anonymous
            }
            self.read += 1;
            self.count().read += 1;
            let id = s(&r, "id");
            if self.maps.get("user", &id).is_some() {
                self.count().unchanged += 1;
                continue;
            }
            let mail = s(a, "mail").trim().to_lowercase();
            if mail.is_empty() || !mail.contains('@') {
                no_email += 1;
                self.count().skipped += 1;
                continue;
            }
            if self.dry {
                self.count().created += 1;
                continue;
            }
            let name = {
                let d = s(a, "display_name");
                if d.is_empty() { s(a, "name") } else { d }
            };
            let blocked = a.get("status").and_then(Value::as_bool) == Some(false);
            let mut tx = self.db.begin().await?;
            let found: Option<Uuid> = timing::db(
                sqlx::query_scalar("SELECT id FROM person WHERE lower(email) = $1")
                    .bind(&mail)
                    .fetch_optional(&mut *tx),
            )
            .await?;
            let pid = match found {
                Some(p) => {
                    self.count().unchanged += 1;
                    p
                }
                None => {
                    let p = crate::auth::people::create_person(
                        &mut tx,
                        &name,
                        &mail,
                        if blocked { "suspended" } else { "invited" },
                    )
                    .await
                    .map_err(|e| anyhow!("{}", e.message))?;
                    crate::content::audit::record(
                        &mut tx,
                        AGENT_ID,
                        "person.import",
                        "person",
                        p,
                        None,
                        Some(json!({"name": name, "email": mail, "from": "drupal"})),
                    )
                    .await?;
                    self.count().created += 1;
                    p
                }
            };
            tx.commit().await?;
            self.map_put("user", &id, Some(&uid), None, &pid.to_string(), None, "")
                .await?;
        }
        if no_email > 0 {
            self.problem(
                "unmappable",
                "People",
                format!(
                    "{no_email} Drupal {} no email address Baseline can read, so {} {} added. \
                     Drupal shows email addresses only to administrators.",
                    if no_email == 1 {
                        "account has"
                    } else {
                        "accounts have"
                    },
                    if no_email == 1 { "it" } else { "they" },
                    match (self.dry, no_email == 1) {
                        (true, _) => "will not be",
                        (false, true) => "was not",
                        (false, false) => "were not",
                    }
                ),
                "",
            );
        }
        Ok(())
    }

    // ---- terms ----------------------------------------------------------------------------

    async fn terms(&mut self, vid: &str, cursor: &mut Cursor) -> anyhow::Result<()> {
        cursor.at += 1;
        cursor.next = None;
        let Some(v) = self.mapping.vocabulary(vid).cloned() else {
            return Ok(());
        };
        let first = self.first_page(&v.href, &[("sort", "weight,name".into())])?;
        let all = schema::fetch_all(&self.client, first.as_str()).await?;
        // Parent before child, in Drupal's order.
        let mut by_parent: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
        let ids: HashSet<String> = all.iter().map(|t| s(t, "id")).collect();
        for t in &all {
            let parents = rel(t, "parent");
            if parents.len() > 1 {
                self.problem(
                    "warning",
                    format!("Term {}", s(attrs(t), "name")),
                    "It has more than one parent in Drupal; here it sits under the first one.",
                    "",
                );
            }
            let p = parents
                .first()
                .map(|(_, id, _)| id.clone())
                .filter(|id| ids.contains(id))
                .unwrap_or_default();
            by_parent.entry(p).or_default().push(t);
        }
        for list in by_parent.values_mut() {
            list.sort_by(|a, b| {
                let w = |x: &Value| attrs(x).get("weight").and_then(Value::as_i64).unwrap_or(0);
                w(a).cmp(&w(b))
                    .then_with(|| s(attrs(a), "name").cmp(&s(attrs(b), "name")))
            });
        }
        // Level by level from the roots: a parent always comes before its children, and
        // siblings keep Drupal's order (new terms go at the end of their siblings).
        let mut ordered: Vec<(&Value, String)> = Vec::new();
        let mut seen = HashSet::new();
        let mut frontier = vec![String::new()];
        while !frontier.is_empty() {
            let mut next = Vec::new();
            for p in frontier {
                for c in by_parent.get(&p).map(Vec::as_slice).unwrap_or_default() {
                    let id = s(c, "id");
                    if seen.insert(id.clone()) {
                        ordered.push((*c, p.clone()));
                        next.push(id);
                    }
                }
            }
            frontier = next;
        }
        let actor = self.actor.clone();
        for (t, parent) in ordered {
            self.read += 1;
            self.count().read += 1;
            let id = s(t, "id");
            let name: String = html::plain_text(&s(attrs(t), "name"), false)
                .chars()
                .take(120)
                .collect();
            if name.is_empty() {
                self.count().skipped += 1;
                continue;
            }
            let parent_id = if parent.is_empty() {
                None
            } else {
                self.maps.target("term", &parent)
            };
            let hash = digest(&json!([name, parent_id]));
            match self.maps.get("term", &id).cloned() {
                Some(row) if row.hash == hash => {
                    self.count().unchanged += 1;
                }
                Some(row) if !self.dry => {
                    let tid = Uuid::parse_str(&row.target_id)?;
                    let mut tx = self.db.begin().await?;
                    match crate::taxonomy::update_term(
                        &mut tx,
                        self.site,
                        &actor,
                        tid,
                        Some(&name),
                        Some(parent_id),
                    )
                    .await
                    {
                        Ok(purge) => {
                            tx.commit().await?;
                            purge.send();
                            self.count().updated += 1;
                            self.map_put(
                                "term",
                                &id,
                                Some(&s(attrs(t), "drupal_internal__tid")),
                                None,
                                &row.target_id,
                                None,
                                &hash,
                            )
                            .await?;
                        }
                        Err(p) => {
                            self.problem("error", format!("Term {name}"), plain_problem(&p), "")
                        }
                    }
                }
                Some(_) => self.count().updated += 1,
                None if self.dry => self.count().created += 1,
                None => {
                    let mut tx = self.db.begin().await?;
                    match crate::taxonomy::add_term(
                        &mut tx,
                        self.site,
                        &actor,
                        &v.target,
                        crate::taxonomy::TermInput {
                            name: name.clone(),
                            parent_id,
                        },
                    )
                    .await
                    {
                        Ok((term, purge)) => {
                            tx.commit().await?;
                            purge.send();
                            self.count().created += 1;
                            self.map_put(
                                "term",
                                &id,
                                Some(&s(attrs(t), "drupal_internal__tid")),
                                None,
                                &term.id.to_string(),
                                None,
                                &hash,
                            )
                            .await?;
                        }
                        Err(p) => {
                            self.problem("error", format!("Term {name}"), plain_problem(&p), "")
                        }
                    }
                }
            }
        }
        Ok(())
    }

    // ---- index ----------------------------------------------------------------------------

    async fn free_path(&self, p: &str, uuid: &str) -> anyhow::Result<bool> {
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM content_item WHERE site_id = $1 AND path = $2
                              AND id::text IS DISTINCT FROM (SELECT target_id FROM import_map
                                                              WHERE source_id = $3 AND entity = 'node' AND source_uuid = $4))
                 OR EXISTS (SELECT 1 FROM redirect WHERE site_id = $1 AND from_path = $2)
                 OR EXISTS (SELECT 1 FROM import_map WHERE source_id = $3 AND entity = 'node'
                              AND target_path = $2 AND source_uuid <> $4)",
        )
        .bind(self.site)
        .bind(p)
        .bind(self.source)
        .bind(uuid)
        .fetch_one(self.db)
        .await?;
        Ok(!taken)
    }

    /// A free address for a page: its alias, made to fit, or its title.
    async fn allocate_path(
        &self,
        alias: &str,
        title: &str,
        nid: &str,
        uuid: &str,
    ) -> anyhow::Result<String> {
        let base = alias_to_path(alias)
            .or_else(|| path::normalise(&format!("/{}", path::slug(title))).ok())
            .unwrap_or_else(|| format!("/page-{nid}"));
        for n in 1..200 {
            let cand = if n == 1 {
                base.clone()
            } else {
                format!("{base}-{n}")
            };
            if path::normalise(&cand).is_ok() && self.free_path(&cand, uuid).await? {
                return Ok(cand);
            }
        }
        Ok(format!("/page-{nid}-{}", &uuid[..8.min(uuid.len())]))
    }

    async fn index(&mut self, bundle: &str, cursor: &mut Cursor) -> anyhow::Result<()> {
        let Some(t) = self.mapping.node_type(bundle).cloned() else {
            cursor.at += 1;
            return Ok(());
        };
        let fields = format!("fields[node--{bundle}]");
        let doc = self
            .page(
                cursor,
                &t.href,
                &[
                    (fields.as_str(), "title,path,drupal_internal__nid".into()),
                    ("sort", "drupal_internal__nid".into()),
                ],
            )
            .await?;
        for r in doc
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            self.read += 1;
            self.count().read += 1;
            let uuid = s(&r, "id");
            let a = attrs(&r);
            let nid = s(a, "drupal_internal__nid");
            let alias = a.get("path").map(|p| s(p, "alias")).unwrap_or_default();
            if let Some(row) = self.maps.get("node", &uuid)
                && row.target_path.is_some()
            {
                continue;
            }
            let id = Uuid::now_v7().to_string();
            let p = self
                .allocate_path(&alias, &s(a, "title"), &nid, &uuid)
                .await?;
            let alias = (!alias.is_empty()).then_some(alias);
            self.map_put(
                "node",
                &uuid,
                Some(&nid),
                alias.as_deref(),
                &id,
                Some(&p),
                "",
            )
            .await?;
        }
        Ok(())
    }

    // ---- files and media ------------------------------------------------------------------

    /// Brings one file across as media (once: the map remembers it).
    async fn import_file(
        &mut self,
        file_uuid: &str,
        src: &str,
        alt: &str,
        name: &str,
    ) -> Option<Uuid> {
        if !file_uuid.is_empty()
            && let Some(t) = self.maps.target("file", file_uuid)
        {
            return Some(t);
        }
        let url = self.client.resolve(src)?;
        let key = file_key(&self.client, &url);
        if let Some((id, _)) = self.maps.files.get(&key) {
            return Uuid::parse_str(id).ok();
        }
        if self.dry {
            return None;
        }
        let filename = if name.trim().is_empty() {
            percent_decode(
                url.path_segments()
                    .and_then(|mut s| s.next_back())
                    .unwrap_or("file"),
            )
        } else {
            name.trim().to_string()
        };
        let bytes = match self.client.download(&url, crate::media::max_bytes()).await {
            Ok(b) => b,
            Err(e) => {
                self.problem(
                    "error",
                    format!("File {filename}"),
                    format!("It could not be downloaded: {e}"),
                    url.as_str(),
                );
                return None;
            }
        };
        let input = |alt: &str| crate::media::UploadInput {
            filename: filename.clone(),
            bytes: bytes.clone(),
            alt_text: alt.to_string(),
            ..crate::media::UploadInput::default()
        };
        let mut up = crate::media::upload(self.db, &self.actor, input(alt.trim())).await;
        let mut refused = None;
        if let Err(p) = &up
            && p.kind == "validation"
            && !alt.trim().is_empty()
        {
            refused = Some(
                p.errors
                    .iter()
                    .map(|e| e.message.clone())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            up = crate::media::upload(self.db, &self.actor, input("")).await;
        }
        match up {
            Ok(m) => {
                if refused.is_some() {
                    let before =
                        std::mem::replace(&mut self.here, format!("/admin/media/{}", m.id));
                    self.problem(
                        "warning",
                        filename.clone(),
                        format!(
                            "Its Drupal alt text “{}” does not describe the image, so it was not used.",
                            alt.trim()
                        ),
                        url.as_str(),
                    );
                    self.here = before;
                }
                // Files of Drupal media items are counted as media; these are the rest.
                if !self.step.starts_with("media:") {
                    self.counts.entry("files".into()).or_default().created += 1;
                }
                let id = if file_uuid.is_empty() {
                    format!("url:{key}")
                } else {
                    file_uuid.to_string()
                };
                if let Err(e) = self
                    .map_put(
                        "file",
                        &id,
                        None,
                        Some(&key),
                        &m.id.to_string(),
                        Some(&m.url()),
                        "",
                    )
                    .await
                {
                    tracing::warn!(error = %e, "import: could not record a file");
                }
                Some(m.id)
            }
            Err(p) => {
                self.problem(
                    "error",
                    format!("File {filename}"),
                    format!("It could not be added: {}", plain_problem(&p)),
                    url.as_str(),
                );
                None
            }
        }
    }

    async fn media(&mut self, bundle: &str, cursor: &mut Cursor) -> anyhow::Result<()> {
        let Some(mm) = self.mapping.media_type(bundle).cloned() else {
            cursor.at += 1;
            return Ok(());
        };
        let mut params = vec![("sort", "drupal_internal__mid".to_string())];
        if let Some(sf) = &mm.source_field {
            params.push(("include", sf.clone()));
        }
        let doc = self.page(cursor, &mm.href, &params).await?;
        let inc = included(&doc);
        for r in doc
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            self.read += 1;
            self.count().read += 1;
            let id = s(&r, "id");
            let Some(sf) = &mm.source_field else {
                self.count().skipped += 1;
                let a = attrs(&r);
                let name = html::plain_text(&s(a, "name"), false);
                // Where it lives (YouTube, Vimeo), from the address Drupal keeps for it.
                let from = a
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(_, v)| v.as_str())
                    .filter_map(|v| Url::parse(v).ok())
                    .find_map(|u| {
                        let h = u.host_str()?.trim_start_matches("www.").to_string();
                        Some(match h.as_str() {
                            "youtube.com" | "youtu.be" | "m.youtube.com" => "YouTube".to_string(),
                            "vimeo.com" | "player.vimeo.com" => "Vimeo".to_string(),
                            _ => h,
                        })
                    });
                let what = match (name.is_empty(), from) {
                    (false, Some(f)) => format!("“{name}” ({f})"),
                    (false, None) => format!("“{name}”"),
                    (true, Some(f)) => format!("A {f} video"),
                    (true, None) => format!("A {} item", mm.label.to_lowercase()),
                };
                let mid = s(a, "drupal_internal__mid");
                let url = if mid.is_empty() {
                    String::new()
                } else {
                    self.client
                        .base
                        .join(&format!("media/{mid}"))
                        .map(|u| u.to_string())
                        .unwrap_or_default()
                };
                let message = format!(
                    "{what} {}.",
                    if self.dry {
                        "will be left out"
                    } else {
                        "was left out"
                    }
                );
                self.problem("unmappable", mm.label.clone(), message, url);
                continue;
            };
            if self.maps.get("media", &id).is_some() {
                self.count().unchanged += 1;
                continue;
            }
            let Some((_, fid, meta)) = rel(&r, sf).into_iter().next() else {
                self.count().skipped += 1;
                continue;
            };
            if self.dry {
                self.count().created += 1;
                continue;
            }
            let file = inc.get(&fid);
            let url = file
                .map(|f| attrs(f).get("uri").map(|u| s(u, "url")).unwrap_or_default())
                .unwrap_or_default();
            let filename = file.map(|f| s(attrs(f), "filename")).unwrap_or_default();
            let alt = s(&meta, "alt");
            let target = if url.is_empty() {
                self.maps.target("file", &fid)
            } else {
                self.import_file(&fid, &url, &alt, &filename).await
            };
            match target {
                Some(t) => {
                    self.count().created += 1;
                    self.map_put(
                        "media",
                        &id,
                        Some(&s(attrs(&r), "drupal_internal__mid")),
                        None,
                        &t.to_string(),
                        None,
                        "",
                    )
                    .await?;
                }
                None => self.count().skipped += 1,
            }
        }
        Ok(())
    }

    // ---- links ----------------------------------------------------------------------------

    /// A link's new address: pages to their new address, files to their media, other sites
    /// unchanged. Unknown pages on the old site keep their old path and are noted.
    fn rewrite(&self, href: &str, unresolved: &RefCell<BTreeSet<String>>) -> Option<String> {
        let h = href.trim();
        if h.starts_with('#') || h.starts_with("mailto:") || h.starts_with("tel:") {
            return Some(h.to_string());
        }
        let u = self.client.resolve(h)?;
        if !matches!(u.scheme(), "http" | "https") {
            return None;
        }
        if !self.client.same_site(&u) {
            return Some(u.to_string());
        }
        let base_path = self.client.base.path().trim_end_matches('/');
        let p = u.path().strip_prefix(base_path).unwrap_or(u.path());
        let p = if p.starts_with('/') {
            p.to_string()
        } else {
            format!("/{p}")
        };
        let frag = u.fragment().map(|f| format!("#{f}")).unwrap_or_default();
        if is_file_path(&p) {
            let key = file_key(&self.client, &u);
            return match self.maps.files.get(&key) {
                Some((_, url)) => Some(url.clone()),
                None => Some(format!("{p}{frag}")),
            };
        }
        let trimmed = p.trim_end_matches('/');
        if let Some(nid) = trimmed
            .strip_prefix("/node/")
            .filter(|n| n.chars().all(|c| c.is_ascii_digit()))
        {
            if let Some(t) = self
                .maps
                .page_by_nid(nid)
                .and_then(|r| r.target_path.clone())
            {
                return Some(format!("{t}{frag}"));
            }
        } else if trimmed.is_empty() {
            return Some(format!("/{frag}"));
        } else if let Some(t) = self
            .maps
            .by_alias
            .get(&percent_decode(trimmed).to_lowercase())
        {
            return Some(format!("{t}{frag}"));
        }
        unresolved.borrow_mut().insert(p.clone());
        let q = u.query().map(|q| format!("?{q}")).unwrap_or_default();
        Some(format!("{p}{q}{frag}"))
    }

    /// A Drupal link field's `uri` (`internal:/about`, `entity:node/12`, `route:<front>`).
    fn link_uri(&self, uri: &str, unresolved: &RefCell<BTreeSet<String>>) -> Option<String> {
        if let Some(rest) = uri.strip_prefix("internal:") {
            return self.rewrite(rest, unresolved);
        }
        if let Some(rest) = uri.strip_prefix("entity:") {
            return match rest.strip_prefix("node/") {
                Some(nid) => self
                    .maps
                    .page_by_nid(nid)
                    .and_then(|r| r.target_path.clone())
                    .or_else(|| {
                        unresolved.borrow_mut().insert(format!("/node/{nid}"));
                        None
                    }),
                None => {
                    unresolved.borrow_mut().insert(format!("/{rest}"));
                    None
                }
            };
        }
        if let Some(rest) = uri.strip_prefix("base:") {
            return self.rewrite(&format!("/{}", rest.trim_start_matches('/')), unresolved);
        }
        match uri {
            "route:<front>" => Some("/".into()),
            u if u.starts_with("route:") => None,
            u => self.rewrite(u, unresolved),
        }
    }

    fn note_links(&mut self, subject: &str, url: &str, unresolved: RefCell<BTreeSet<String>>) {
        let list = unresolved.into_inner();
        if list.is_empty() || self.dry {
            return;
        }
        // A term page reads better by the term's name than by its path.
        let shown: Vec<String> = list
            .iter()
            .take(5)
            .map(|p| {
                p.strip_prefix("/taxonomy/term/")
                    .and_then(|tid| self.maps.term_names.get(tid.trim_end_matches('/')))
                    .map(|n| format!("the {n} term page"))
                    .unwrap_or_else(|| {
                        if p.starts_with("/taxonomy/term/") {
                            "a Drupal term page".into()
                        } else {
                            p.clone()
                        }
                    })
            })
            .collect();
        let more = list.len().saturating_sub(5);
        self.problem(
            "warning",
            subject,
            format!(
                "Links to {}{} go to Drupal pages that are not imported, so they keep their old addresses.",
                shown.join(", "),
                if more > 0 { format!(" and {more} more") } else { String::new() }
            ),
            url,
        );
    }

    // ---- pages ----------------------------------------------------------------------------

    /// Fetches the files a text uses (images and linked documents) before it is cleaned.
    async fn prefetch(&mut self, raw: &str) {
        if self.dry {
            return;
        }
        let (images, links) = html::scan(raw);
        for i in images {
            if !i.media_uuid.is_empty() || i.src.is_empty() {
                continue;
            }
            self.import_file(&i.file_uuid, &i.src, &i.alt, "").await;
        }
        for l in links {
            if let Some(u) = self.client.resolve(&l)
                && self.client.same_site(&u)
                && is_file_path(u.path())
            {
                self.import_file("", &l, "", "").await;
            }
        }
    }

    fn image_section(
        &mut self,
        img: &InlineImage,
        id: Uuid,
        subject: &str,
        url: &str,
    ) -> Option<SectionInput> {
        let media = if !img.media_uuid.is_empty() {
            self.maps.target("media", &img.media_uuid)
        } else if !img.file_uuid.is_empty() && self.maps.target("file", &img.file_uuid).is_some() {
            self.maps.target("file", &img.file_uuid)
        } else {
            self.client
                .resolve(&img.src)
                .map(|u| file_key(&self.client, &u))
                .and_then(|k| self.maps.files.get(&k).map(|(id, _)| id.clone()))
                .and_then(|id| Uuid::parse_str(&id).ok())
        };
        let Some(media) = media else {
            if !self.dry {
                self.problem(
                    "warning",
                    subject,
                    format!(
                        "An image in the text ({}) could not be downloaded, so it is left out.",
                        if img.src.is_empty() {
                            "an embedded media item"
                        } else {
                            img.src.as_str()
                        }
                    ),
                    url,
                );
            }
            return None;
        };
        let mut values = Map::new();
        values.insert("image".into(), json!(media.to_string()));
        let caption: String = img.caption.chars().take(300).collect();
        if !caption.is_empty() {
            values.insert("caption".into(), json!(caption));
        }
        Some(SectionInput {
            id: Some(id),
            section_type: "image".into(),
            values,
        })
    }

    /// Formatted text → its parts in order: cleaned text, and Image sections for the images
    /// that left it (ones that could not be brought across are noted and dropped).
    async fn formatted(&mut self, raw: &str, seed: &str, subject: &str, url: &str) -> Vec<Part> {
        self.prefetch(raw).await;
        let unresolved = RefCell::new(BTreeSet::new());
        let clean = {
            let rw = |h: &str| self.rewrite(h, &unresolved);
            html::clean(raw, &rw)
        };
        for n in &clean.notes {
            self.problem("warning", subject, n.clone(), url);
        }
        self.note_links(subject, url, unresolved);
        let mut parts = Vec::new();
        for (i, p) in clean.pieces.into_iter().enumerate() {
            match p {
                Piece::Html(h) => parts.push(Part::Text(h, derived(&format!("{seed}:{i}")))),
                Piece::Image(img) => {
                    if let Some(sec) =
                        self.image_section(&img, derived(&format!("{seed}:{i}")), subject, url)
                    {
                        parts.push(Part::Image(sec));
                    }
                }
            }
        }
        parts
    }

    /// One mapped value of a node or paragraph.
    async fn value(
        &mut self,
        fm: &FieldMap,
        r: &Value,
        inc: &HashMap<String, Value>,
        subject: &str,
        url: &str,
        extra: &mut Vec<SectionInput>,
    ) -> Option<Value> {
        let a = attrs(r);
        let raw = a.get(&fm.source).cloned().unwrap_or(Value::Null);
        let items: Vec<Value> = match &raw {
            Value::Array(v) => v.clone(),
            Value::Null => Vec::new(),
            v => vec![v.clone()],
        };
        let mut out: Vec<Value> = Vec::new();
        match &fm.conv {
            Conv::Text => {
                for v in items {
                    let t = match &v {
                        Value::String(s) => s.clone(),
                        Value::Object(_) => s(&v, "value"),
                        other => other.to_string(),
                    };
                    let t = html::plain_text(&t, true);
                    if !t.is_empty() {
                        out.push(json!(t));
                    }
                }
            }
            Conv::Formatted => {
                for (i, v) in items.iter().enumerate() {
                    let raw = match v {
                        Value::String(s) => s.clone(),
                        _ => s(v, "value"),
                    };
                    let parts = self
                        .formatted(
                            &raw,
                            &format!("{}:{}:{i}", s(r, "id"), fm.source),
                            subject,
                            url,
                        )
                        .await;
                    let mut text = String::new();
                    for p in parts {
                        match p {
                            Part::Text(h, _) => text.push_str(&h),
                            Part::Image(sec) => extra.push(sec),
                        }
                    }
                    if !text.is_empty() {
                        out.push(json!(text));
                    }
                }
            }
            Conv::Number { decimals } => {
                for v in items {
                    let n = match &v {
                        Value::Number(n) => n.as_f64(),
                        Value::String(s) => s.trim().parse::<f64>().ok(),
                        _ => None,
                    };
                    if let Some(n) = n.filter(|n| n.is_finite()) {
                        let f = 10f64.powi(i32::from(*decimals));
                        let n = (n * f).round() / f;
                        if *decimals == 0 {
                            out.push(json!(n as i64));
                        } else {
                            out.push(json!(n));
                        }
                    }
                }
            }
            Conv::Bool => {
                for v in items {
                    if let Some(b) = v.as_bool() {
                        out.push(json!(b));
                    }
                }
            }
            Conv::Date { with_time } | Conv::DateStart { with_time } => {
                for v in items {
                    let raw = match &v {
                        Value::String(s) => s.clone(),
                        _ => s(&v, "value"),
                    };
                    if let Some(d) = date_value(&raw, *with_time) {
                        out.push(json!(d));
                    }
                }
            }
            Conv::Link => {
                let unresolved = RefCell::new(BTreeSet::new());
                for v in items {
                    let uri = s(&v, "uri");
                    let title: String = html::plain_text(&s(&v, "title"), false)
                        .chars()
                        .take(200)
                        .collect();
                    let target = if uri.starts_with("internal:") || uri.starts_with("base:") {
                        let p = uri.split_once(':').map(|x| x.1).unwrap_or_default();
                        if is_file_path(p) && !self.dry {
                            self.import_file("", p, "", "").await;
                        }
                        self.link_uri(&uri, &unresolved)
                    } else {
                        self.link_uri(&uri, &unresolved)
                    };
                    match target {
                        Some(u) if crate::content::html::safe_href(&u) => {
                            let mut l = Map::new();
                            l.insert("url".into(), json!(u));
                            if !title.is_empty() {
                                l.insert("title".into(), json!(title));
                            }
                            out.push(Value::Object(l));
                        }
                        _ if !self.dry => self.problem(
                            "warning",
                            subject,
                            format!(
                                "The {} link “{uri}” has no address here and is left out.",
                                fm.label
                            ),
                            url,
                        ),
                        _ => {}
                    }
                }
                self.note_links(subject, url, unresolved);
            }
            Conv::Email => {
                for v in items {
                    if let Some(e) = v.as_str().map(str::trim).filter(|e| !e.is_empty()) {
                        out.push(json!(e));
                    }
                }
            }
            Conv::List => {
                for v in items {
                    let t = match &v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        _ => continue,
                    };
                    out.push(json!(t));
                }
            }
            Conv::Content | Conv::Term | Conv::Media | Conv::File => {
                let entity = match fm.conv {
                    Conv::Content => "node",
                    Conv::Term => "term",
                    Conv::Media => "media",
                    _ => "file",
                };
                let mut missing = 0;
                for (_, id, meta) in rel(r, &fm.source) {
                    let mut t = self.maps.target(entity, &id);
                    if t.is_none()
                        && entity == "file"
                        && let Some(f) = inc.get(&id)
                    {
                        let furl = attrs(f).get("uri").map(|u| s(u, "url")).unwrap_or_default();
                        if !furl.is_empty() {
                            t = self
                                .import_file(&id, &furl, &s(&meta, "alt"), &s(attrs(f), "filename"))
                                .await;
                        }
                    }
                    match t {
                        Some(t) => out.push(json!(t.to_string())),
                        None => missing += 1,
                    }
                }
                if missing > 0 && !self.dry {
                    let what = match entity {
                        "node" => "a page",
                        "term" => "a term",
                        _ => "a file",
                    };
                    self.problem(
                        "warning",
                        subject,
                        format!(
                            "{}: {missing} {} to {what} that is not imported {} left out.",
                            fm.label,
                            if missing == 1 {
                                "reference"
                            } else {
                                "references"
                            },
                            if missing == 1 { "is" } else { "are" }
                        ),
                        url,
                    );
                }
            }
            Conv::Sections | Conv::Body => {}
        }
        if out.is_empty() {
            None
        } else if fm.many {
            Some(Value::Array(out))
        } else {
            out.into_iter().next()
        }
    }

    /// A paragraph (and the paragraphs inside it) as sections.
    fn paragraph<'b>(
        &'b mut self,
        p: &'b Value,
        inc: &'b HashMap<String, Value>,
        out: &'b mut Vec<SectionInput>,
        depth: usize,
        subject: &'b str,
        url: &'b str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        Box::pin(async move {
            let ty = s(p, "type");
            let bundle = ty.strip_prefix("paragraph--").unwrap_or(&ty).to_string();
            let Some(sm) = self.mapping.section_type(&bundle).cloned() else {
                if !self.dry {
                    self.problem(
                        "unmappable",
                        subject,
                        format!("A {bundle} paragraph has no section type here and is left out."),
                        url,
                    );
                }
                return;
            };
            let mut values = Map::new();
            let mut children = Vec::new();
            let mut extra = Vec::new();
            for fm in &sm.fields {
                match fm.conv {
                    Conv::Sections => {
                        if depth >= 3 {
                            continue;
                        }
                        for (_, cid, _) in rel(p, &fm.source) {
                            if let Some(c) = inc.get(&cid) {
                                self.paragraph(c, inc, &mut children, depth + 1, subject, url)
                                    .await;
                            }
                        }
                    }
                    Conv::Body => {}
                    _ => {
                        if let Some(v) = self.value(fm, p, inc, subject, url, &mut extra).await {
                            values.insert(fm.target.clone(), v);
                        }
                    }
                }
            }
            let id = Uuid::parse_str(&s(p, "id")).unwrap_or_else(|_| derived(&s(p, "id")));
            out.push(SectionInput {
                id: Some(id),
                section_type: sm.target.clone(),
                values,
            });
            out.extend(extra);
            out.extend(children);
        })
    }

    fn includes(&self, t: &TypeMap) -> Vec<String> {
        let mut inc: Vec<String> = Vec::new();
        for fm in &t.fields {
            match fm.conv {
                Conv::Sections => {
                    inc.push(fm.source.clone());
                    for sm in &self.mapping.sections {
                        if !t.allowed_sections.contains(&sm.target) {
                            continue;
                        }
                        for sf in &sm.fields {
                            if matches!(sf.conv, Conv::File | Conv::Sections) {
                                inc.push(format!("{}.{}", fm.source, sf.source));
                            }
                        }
                    }
                }
                Conv::File => inc.push(fm.source.clone()),
                _ => {}
            }
        }
        inc.sort();
        inc.dedup();
        inc
    }

    async fn nodes(&mut self, bundle: &str, cursor: &mut Cursor) -> anyhow::Result<()> {
        let Some(t) = self.mapping.node_type(bundle).cloned() else {
            cursor.at += 1;
            return Ok(());
        };
        let inc_list = self.includes(&t);
        let mut params = vec![("sort", "drupal_internal__nid".to_string())];
        if !inc_list.is_empty() {
            params.push(("include", inc_list.join(",")));
        }
        let before = cursor.clone();
        let doc = match self.page(cursor, &t.href, &params).await {
            Ok(d) => d,
            // Some sites refuse nested includes: ask for the top level only.
            Err(e) if inc_list.iter().any(|i| i.contains('.')) && e.to_string().contains("400") => {
                *cursor = before;
                let top: Vec<String> = inc_list
                    .iter()
                    .filter(|i| !i.contains('.'))
                    .cloned()
                    .collect();
                params.retain(|(k, _)| *k != "include");
                if !top.is_empty() {
                    params.push(("include", top.join(",")));
                }
                self.page(cursor, &t.href, &params).await?
            }
            Err(e) => return Err(e),
        };
        let inc = included(&doc);
        if self.types.is_none() && !self.dry {
            let mut conn = self.db.acquire().await?;
            self.types = Some(Types {
                content: types::content_types(&mut conn)
                    .await?
                    .into_iter()
                    .map(|c| (c.ty.machine_name.clone(), c.ty))
                    .collect(),
                sections: types::section_types(&mut conn).await?,
            });
        }
        for r in doc
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            self.read += 1;
            self.count().read += 1;
            let res = self.node(&t, &r, &inc).await;
            self.here.clear();
            if let Err(e) = res {
                let title = s(attrs(&r), "title");
                self.problem(
                    "error",
                    format!("{}: {title}", t.label),
                    format!("Not imported: {e}"),
                    self.node_url(&r),
                );
                self.count().skipped += 1;
            }
        }
        Ok(())
    }

    fn node_url(&self, r: &Value) -> String {
        let nid = s(attrs(r), "drupal_internal__nid");
        self.client
            .base
            .join(&format!("node/{nid}"))
            .map(|u| u.to_string())
            .unwrap_or_default()
    }

    async fn node(
        &mut self,
        t: &TypeMap,
        r: &Value,
        inc: &HashMap<String, Value>,
    ) -> anyhow::Result<()> {
        let a = attrs(r).clone();
        let uuid = s(r, "id");
        if !self.dry {
            self.here = self
                .maps
                .get("node", &uuid)
                .map(|m| format!("/admin/content/{}/edit", m.target_id))
                .unwrap_or_default();
        }
        let nid = s(&a, "drupal_internal__nid");
        let title = html::plain_text(&s(&a, "title"), false);
        let title = if title.is_empty() {
            "Untitled".to_string()
        } else {
            title
        };
        let subject = format!("{}: {title}", t.label);
        let url = self.node_url(r);
        let mut values = Map::new();
        values.insert("title".into(), json!(title));
        let mut body = Vec::new();
        let mut paras = Vec::new();
        let mut extra = Vec::new();
        for fm in &t.fields {
            match fm.conv {
                Conv::Body => {
                    let raw = match a.get(&fm.source) {
                        Some(Value::Array(v)) => {
                            v.first().map(|x| s(x, "value")).unwrap_or_default()
                        }
                        Some(v @ Value::Object(_)) => s(v, "value"),
                        _ => String::new(),
                    };
                    if raw.trim().is_empty() {
                        continue;
                    }
                    let seed = format!("{uuid}:{}", fm.source);
                    for p in self.formatted(&raw, &seed, &subject, &url).await {
                        match p {
                            Part::Text(h, id) => {
                                let mut v = Map::new();
                                v.insert("body".into(), json!(h));
                                body.push(SectionInput {
                                    id: Some(id),
                                    section_type: "text".into(),
                                    values: v,
                                });
                            }
                            Part::Image(sec) => body.push(sec),
                        }
                    }
                }
                Conv::Sections => {
                    for (_, pid, _) in rel(r, &fm.source) {
                        if let Some(p) = inc.get(&pid) {
                            self.paragraph(p, inc, &mut paras, 0, &subject, &url).await;
                        } else if !self.dry {
                            self.problem(
                                "warning",
                                subject.clone(),
                                format!(
                                    "A paragraph in {} could not be read, so it is left out.",
                                    fm.label
                                ),
                                url.clone(),
                            );
                        }
                    }
                }
                _ => {
                    if let Some(v) = self.value(fm, r, inc, &subject, &url, &mut extra).await {
                        values.insert(fm.target.clone(), v);
                    }
                }
            }
        }
        let mut sections = body;
        sections.extend(paras);
        sections.extend(extra);
        let published = a.get("status").and_then(Value::as_bool).unwrap_or(false);
        let alias = a.get("path").map(|p| s(p, "alias")).unwrap_or_default();
        let row = self.maps.get("node", &uuid).cloned();
        if self.dry {
            match row {
                Some(_) => self.count().updated += 1,
                None => self.count().created += 1,
            }
            return Ok(());
        }
        let (id, target_path) = match row
            .as_ref()
            .and_then(|r| Some((Uuid::parse_str(&r.target_id).ok()?, r.target_path.clone()?)))
        {
            Some(x) => x,
            None => {
                let p = self.allocate_path(&alias, &title, &nid, &uuid).await?;
                let id = Uuid::now_v7();
                self.here = format!("/admin/content/{id}/edit");
                (id, p)
            }
        };
        let canon = json!({
            "type": t.target, "values": values,
            "sections": sections.iter().map(|s| json!({"id": s.id, "type": s.section_type, "values": s.values})).collect::<Vec<_>>(),
            "published": published,
        });
        let hash = digest(&canon);
        if row.as_ref().is_some_and(|r| r.hash == hash) {
            // Unchanged since the last run; it may still be missing if someone deleted it here.
            let there: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM content_item WHERE id = $1 AND site_id = $2)",
            )
            .bind(id)
            .bind(self.site)
            .fetch_one(self.db)
            .await?;
            if there {
                self.count().unchanged += 1;
                return Ok(());
            }
        }
        let user = |rel_name: &str, me: &Self| {
            rel(r, rel_name)
                .first()
                .and_then(|(_, uid, _)| me.maps.target("user", uid))
        };
        let created_by = user("uid", self).unwrap_or(AGENT_ID);
        let author = user("revision_uid", self)
            .or(user("uid", self))
            .unwrap_or(AGENT_ID);
        let ts = |k: &str| {
            a.get(k)
                .and_then(Value::as_str)
                .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
                .map(|d| d.with_timezone(&chrono::Utc))
        };
        let item = ItemIn {
            id,
            type_name: t.target.clone(),
            values,
            sections,
            path: target_path.clone(),
            published,
            created: ts("created"),
            changed: ts("changed"),
            created_by,
            author,
            message: format!("Imported from Drupal (node {nid})."),
        };
        let mut notes = Vec::new();
        let types = self
            .types
            .as_ref()
            .ok_or_else(|| anyhow!("types not loaded"))?;
        let written = write::save(self.db, AGENT_ID, self.site, types, item, &mut notes)
            .await
            .map_err(|p| anyhow!("{}", plain_problem(&p)))?;
        for n in notes {
            self.problem("warning", subject.clone(), n, url.clone());
        }
        match written {
            Written::Created => {
                self.count().created += 1;
                // The old address keeps working when it had to change to fit here.
                if !alias.is_empty()
                    && let Ok(old) = path::normalise_legacy(&alias)
                    && old != target_path
                    && let Err(p) = crate::content::redirects::create(
                        self.db,
                        &self.actor,
                        crate::content::redirects::CreateInput {
                            from_path: old.clone(),
                            to_path: target_path.clone(),
                            status_code: 301,
                        },
                    )
                    .await
                    && p.kind != "conflict"
                    && p.kind != "exists"
                    && p.kind != "path_taken"
                {
                    self.problem(
                        "warning",
                        subject.clone(),
                        format!("No redirect from {old}: {}", plain_problem(&p)),
                        url.clone(),
                    );
                }
            }
            Written::Updated => self.count().updated += 1,
            Written::Skipped(why) => {
                self.count().skipped += 1;
                self.problem("warning", subject.clone(), why, url.clone());
            }
        }
        let alias = (!alias.is_empty()).then_some(alias);
        self.map_put(
            "node",
            &uuid,
            Some(&nid),
            alias.as_deref(),
            &id.to_string(),
            Some(&target_path),
            &hash,
        )
        .await?;
        Ok(())
    }

    // ---- menus ----------------------------------------------------------------------------

    async fn menus(&mut self, cursor: &mut Cursor) -> anyhow::Result<()> {
        cursor.at += 1;
        cursor.next = None;
        let href = self.mapping.menu_links.clone().unwrap_or_default();
        let first = self.first_page(&href, &[("sort", "weight".into())])?;
        let all = schema::fetch_all(&self.client, first.as_str()).await?;
        let by_uuid: HashMap<String, &Value> = all.iter().map(|l| (s(l, "id"), l)).collect();
        // menu_link_content:<uuid> → the top-level link above it.
        let parent_of = |l: &Value| -> Option<String> {
            attrs(l)
                .get("parent")
                .and_then(Value::as_str)
                .and_then(|p| p.strip_prefix("menu_link_content:"))
                .map(String::from)
                .filter(|p| by_uuid.contains_key(p))
        };
        let top_of = |l: &Value| -> (Option<String>, usize) {
            let mut depth = 0;
            let mut cur = parent_of(l);
            let mut top = None;
            while let Some(p) = cur {
                depth += 1;
                top = Some(p.clone());
                cur = by_uuid.get(&p).and_then(|x| parent_of(x));
                if depth > 10 {
                    break;
                }
            }
            (top, depth)
        };
        let mut deep: BTreeMap<String, usize> = BTreeMap::new();
        let mut order: Vec<(&Value, Option<String>)> = Vec::new();
        for l in &all {
            if attrs(l).get("enabled").and_then(Value::as_bool) == Some(false) {
                let title = html::plain_text(&s(attrs(l), "title"), false);
                let message = format!(
                    "“{title}” is turned off in Drupal, so it {}.",
                    if self.dry {
                        "will be left out"
                    } else {
                        "was left out"
                    }
                );
                self.problem("unmappable", "Menu links", message, "");
                continue;
            }
            let (top, depth) = top_of(l);
            if depth > 1 {
                *deep.entry(s(attrs(l), "menu_name")).or_default() += 1;
            }
            order.push((l, top));
        }
        // Top-level links first, each group in Drupal's weight order (the sort above).
        order.sort_by_key(|(_, top)| top.is_some());
        let actor = self.actor.clone();
        for (l, top) in order {
            self.read += 1;
            self.count().read += 1;
            let a = attrs(l);
            let id = s(l, "id");
            let menu_name = s(a, "menu_name");
            let Some(menu) = self.menu_for(&menu_name).await? else {
                self.count().skipped += 1;
                continue;
            };
            let label: String = html::plain_text(&s(a, "title"), false)
                .chars()
                .take(80)
                .collect();
            let uri = a.get("link").map(|x| s(x, "uri")).unwrap_or_default();
            let unresolved = RefCell::new(BTreeSet::new());
            // A page link follows its page; anything else is an address.
            let page = uri
                .strip_prefix("entity:node/")
                .or_else(|| uri.strip_prefix("internal:/node/"))
                .and_then(|nid| self.maps.page_by_nid(nid.trim_end_matches('/')))
                .and_then(|r| Uuid::parse_str(&r.target_id).ok())
                .or_else(|| {
                    let p = uri.strip_prefix("internal:")?;
                    let path = self
                        .maps
                        .by_alias
                        .get(&p.trim_end_matches('/').to_lowercase())?;
                    self.maps
                        .rows
                        .iter()
                        .find(|((e, _), r)| e == "node" && r.target_path.as_deref() == Some(path))
                        .and_then(|(_, r)| Uuid::parse_str(&r.target_id).ok())
                });
            let address = if page.is_some() {
                None
            } else {
                self.link_uri(&uri, &unresolved)
            };
            if label.is_empty() || (page.is_none() && address.is_none()) {
                self.count().skipped += 1;
                if !self.dry {
                    self.problem(
                        "warning",
                        format!("Menu link {label}"),
                        format!(
                            "It goes to “{uri}”, which has no address here, so it is left out."
                        ),
                        "",
                    );
                }
                continue;
            }
            self.note_links(&format!("Menu link {label}"), "", unresolved);
            if self.dry {
                match self.maps.get("menu_link", &id) {
                    Some(_) => self.count().unchanged += 1,
                    None => self.count().created += 1,
                }
                continue;
            }
            let parent_id = top.as_ref().and_then(|t| self.maps.target("menu_link", t));
            let hash = digest(&json!([menu, label, page, address, parent_id]));
            let input = crate::menus::LinkInput {
                label: label.clone(),
                item_id: page,
                url: address.clone(),
                parent_id,
                translations: None,
            };
            let row = self.maps.get("menu_link", &id).cloned();
            let mut tx = self.db.begin().await?;
            let res = match &row {
                Some(r) if r.hash == hash => {
                    self.count().unchanged += 1;
                    continue;
                }
                Some(r) => {
                    let lid = Uuid::parse_str(&r.target_id)?;
                    crate::menus::update_link(&mut tx, self.site, &actor, lid, input)
                        .await
                        .map(|p| (lid, p))
                }
                None => crate::menus::add_link(&mut tx, self.site, &actor, &menu, input)
                    .await
                    .map(|(l, p)| (l.id, p)),
            };
            match res {
                Ok((lid, purge)) => {
                    tx.commit().await?;
                    purge.send();
                    if row.is_some() {
                        self.count().updated += 1;
                    } else {
                        self.count().created += 1;
                    }
                    self.map_put("menu_link", &id, None, None, &lid.to_string(), None, &hash)
                        .await?;
                }
                Err(p) => {
                    self.problem("error", format!("Menu link {label}"), plain_problem(&p), "")
                }
            }
        }
        for (menu, n) in deep {
            let label = self
                .mapping
                .menus
                .iter()
                .find(|m| m.source == menu)
                .map(|m| m.label.clone())
                .unwrap_or_else(|| schema::humanise(&menu));
            self.problem(
                "warning",
                format!("Menu {label}"),
                format!(
                    "{n} {} deeper than two levels; here {} under {} top-level link.",
                    if n == 1 { "link sits" } else { "links sit" },
                    if n == 1 { "it sits" } else { "they sit" },
                    if n == 1 { "its" } else { "their" }
                ),
                "",
            );
        }
        Ok(())
    }

    /// The Baseline menu for a Drupal menu, made when Drupal's menu list could not be read.
    async fn menu_for(&mut self, menu_name: &str) -> anyhow::Result<Option<String>> {
        if let Some(m) = self.mapping.menus.iter().find(|m| m.source == menu_name) {
            return Ok(Some(m.target.clone()));
        }
        if let Some(r) = self.maps.get("menu", menu_name) {
            return Ok(Some(r.target_id.clone()));
        }
        let target = schema::machine(menu_name);
        if self.dry {
            return Ok(Some(target));
        }
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM menu WHERE site_id = $1 AND machine_name = $2)",
        )
        .bind(self.site)
        .bind(&target)
        .fetch_one(self.db)
        .await?;
        if !exists {
            let mut tx = self.db.begin().await?;
            let label: String = schema::humanise(menu_name).chars().take(80).collect();
            match crate::menus::create(
                &mut tx,
                self.site,
                &self.actor.clone(),
                crate::menus::MenuInput {
                    machine_name: target.clone(),
                    label,
                    description: "Imported from Drupal.".into(),
                },
            )
            .await
            {
                Ok(_) => tx.commit().await?,
                Err(p) => {
                    self.problem("error", format!("Menu {menu_name}"), plain_problem(&p), "");
                    return Ok(None);
                }
            }
        }
        self.map_put("menu", menu_name, None, None, &target, None, "")
            .await?;
        Ok(Some(target))
    }

    // ---- redirects ------------------------------------------------------------------------

    async fn redirects(&mut self, cursor: &mut Cursor) -> anyhow::Result<()> {
        let href = self.mapping.redirects.clone().unwrap_or_default();
        let doc = self.page(cursor, &href, &[]).await?;
        for r in doc
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            self.read += 1;
            self.count().read += 1;
            let a = attrs(&r);
            let id = s(&r, "id");
            if self.maps.get("redirect", &id).is_some() {
                self.count().unchanged += 1;
                continue;
            }
            let from = a
                .get("redirect_source")
                .map(|x| s(x, "path"))
                .unwrap_or_default();
            let uri = a
                .get("redirect_redirect")
                .map(|x| s(x, "uri"))
                .unwrap_or_default();
            let code = a.get("status_code").and_then(Value::as_i64).unwrap_or(301);
            let unresolved = RefCell::new(BTreeSet::new());
            let to = self.link_uri(&uri, &unresolved);
            let from = path::normalise_legacy(&format!("/{}", from.trim_start_matches('/')));
            let (Ok(from), Some(to)) = (from, to) else {
                self.count().skipped += 1;
                if !self.dry {
                    self.problem(
                        "warning",
                        "Redirect",
                        format!("The redirect to “{uri}” has no address here, so it is left out."),
                        "",
                    );
                }
                continue;
            };
            if self.dry {
                self.count().created += 1;
                continue;
            }
            match crate::content::redirects::create(
                self.db,
                &self.actor,
                crate::content::redirects::CreateInput {
                    from_path: from.clone(),
                    to_path: to.clone(),
                    status_code: if code == 302 || code == 307 { 302 } else { 301 },
                },
            )
            .await
            {
                Ok(made) => {
                    self.count().created += 1;
                    self.map_put("redirect", &id, None, None, &made.id.to_string(), None, "")
                        .await?;
                }
                Err(p) => {
                    self.count().skipped += 1;
                    self.problem("warning", format!("Redirect {from}"), plain_problem(&p), "");
                }
            }
        }
        Ok(())
    }

    // ---- finish ---------------------------------------------------------------------------

    /// After an import: listings show the new pages, and People › Agents shows what it did.
    async fn after_import(&self, counts: &BTreeMap<String, Counter>) {
        if let Ok(mut conn) = self.db.acquire().await
            && let Ok(p) = crate::content::render::invalidate(
                &mut conn,
                Some(self.site),
                &["listing:*".into()],
            )
            .await
        {
            p.send();
        }
        let pages: i64 = counts
            .iter()
            .filter(|(k, _)| k.starts_with("nodes:"))
            .map(|(_, c)| c.created + c.updated)
            .sum();
        crate::agents::calls::record(
            self.db,
            crate::agents::calls::Call {
                agent_id: AGENT_ID,
                via: crate::agents::Via::Http,
                tool: "import.run",
                write: true,
                args: Some(json!({"pages": pages})),
                target_type: Some("import_run"),
                target_id: Some(self.run.to_string()),
                result: crate::agents::calls::DONE,
                status_code: 200,
                error: None,
                duration: Duration::ZERO,
                approval_id: None,
                approved_by: None,
            },
        )
        .await;
    }
}

/// Every step a run takes, once the mapping is known (also shown before it starts).
pub fn steps_for(mapping: &Mapping, dry: bool) -> Vec<String> {
    let mut steps = vec!["structure".to_string()];
    if mapping.users.is_some() {
        steps.push("people".into());
    }
    for v in &mapping.vocabularies {
        steps.push(format!("terms:{}", v.source));
    }
    if !dry {
        for t in &mapping.types {
            steps.push(format!("index:{}", t.bundle));
        }
    }
    for m in &mapping.media {
        steps.push(format!("media:{}", m.source));
    }
    for t in &mapping.types {
        steps.push(format!("nodes:{}", t.bundle));
    }
    if mapping.menu_links.is_some() {
        steps.push("menus".into());
    }
    if mapping.redirects.is_some() {
        steps.push("redirects".into());
    }
    steps.push("finish".into());
    steps
}

/// A Drupal date as Baseline stores it: `YYYY-MM-DD`, or RFC 3339 with a time.
fn date_value(raw: &str, with_time: bool) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if with_time {
        if chrono::DateTime::parse_from_rfc3339(raw).is_ok() {
            return Some(raw.to_string());
        }
        // Drupal stores datetimes without a zone, in UTC.
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S") {
            return Some(d.and_utc().to_rfc3339());
        }
        if let Ok(d) = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
            return Some(d.and_hms_opt(0, 0, 0)?.and_utc().to_rfc3339());
        }
        None
    } else {
        let day = raw.get(..10)?;
        chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
            .ok()
            .map(|_| day.to_string())
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn aliases_become_addresses() {
        assert_eq!(
            alias_to_path("/About_Us/Our History").as_deref(),
            Some("/about-us/our-history")
        );
        assert_eq!(
            alias_to_path("/news/2024/caf%C3%A9").as_deref(),
            Some("/news/2024/cafe")
        );
        assert_eq!(alias_to_path("/admin/x"), None);
        assert_eq!(alias_to_path(""), None);
    }

    #[test]
    fn dates() {
        assert_eq!(
            date_value("2024-01-15T10:00:00+00:00", false).as_deref(),
            Some("2024-01-15")
        );
        assert_eq!(
            date_value("2024-01-15T10:00:00", true).as_deref(),
            Some("2024-01-15T10:00:00+00:00")
        );
        assert_eq!(
            date_value("2024-01-15", true).as_deref(),
            Some("2024-01-15T00:00:00+00:00")
        );
        assert_eq!(date_value("nope", false), None);
    }

    #[test]
    fn file_keys() {
        let c = Client::new("https://old.example.org", Auth::None).unwrap();
        let u = Url::parse(
            "https://old.example.org/sites/default/files/styles/large/public/2024/a.png?itok=x",
        )
        .unwrap();
        assert_eq!(file_key(&c, &u), "/sites/default/files/2024/a.png");
        let u = Url::parse("https://cdn.example.org/a.png?x").unwrap();
        assert_eq!(file_key(&c, &u), "https://cdn.example.org/a.png");
    }
}
