//! Forms (migration 0600): six forms, 50,000 answers and two pages that show a form.
//!
//! `baseline-loadtest id form <n>`: 0 Report a pothole, 1 Request a public record, 2 Contact
//! the Clerk, 3 Volunteer sign-up (draft), 4 Dog license renewal, 5 Website feedback (saved
//! here only; the public POST's load-test sample). `id form_submission 0` is a pothole answer.
//! Answers are dated in the year before the real now, so retention keeps them.
use super::{BoxFuture, Outcome, SeedCx, Seeder};
use serde_json::{Value, json};

pub struct Forms;

/// How many answers the reference profile gets.
pub const SUBMISSIONS: u64 = 50_000;

struct Def {
    machine: &'static str,
    label: &'static str,
    published: bool,
    email: &'static [&'static str],
    /// Share of the answers, in thousandths.
    share: u64,
    /// How many of the newest are unread.
    unread: u64,
    questions: Value,
    confirmation: &'static str,
}

fn defs() -> Vec<Def> {
    vec![
        Def {
            machine: "report_a_pothole",
            label: "Report a pothole",
            published: true,
            email: &["inspections@portalder.gov"],
            share: 400,
            unread: 6,
            questions: json!([
                {"id": "qwhere01", "kind": "short_text", "label": "Where is it?", "required": true,
                 "help": "A street address, or the nearest corner."},
                {"id": "qwhat001", "kind": "long_text", "label": "What do you see?", "required": true,
                 "help": "Size, and where in the lane."},
                {"id": "qblock01", "kind": "single", "label": "Is it blocking traffic?", "required": true,
                 "options": ["Yes", "No"]},
                {"id": "qlane001", "kind": "single", "label": "Which lane?", "options": ["Left", "Right", "Both"],
                 "show_if": {"question": "qblock01", "equals": "Yes"}},
                {"id": "qphoto1", "kind": "file", "label": "Photo", "max_mb": 10},
                {"id": "qemail01", "kind": "email", "label": "Your email",
                 "help": "We write when it is fixed."}
            ]),
            confirmation: "Thanks. We have your report. A crew checks new reports every weekday. If you gave an email address, we will write when it is fixed.",
        },
        Def {
            machine: "request_a_public_record",
            label: "Request a public record",
            published: true,
            email: &["clerk@portalder.gov"],
            share: 160,
            unread: 3,
            questions: json!([
                {"id": "qname001", "kind": "short_text", "label": "Your name", "required": true},
                {"id": "qemail01", "kind": "email", "label": "Your email", "required": true},
                {"id": "qphone01", "kind": "phone", "label": "Your phone"},
                {"id": "qrecord1", "kind": "long_text", "label": "Which records?", "required": true,
                 "help": "Dates, addresses and names help us find them."},
                {"id": "qfrom001", "kind": "date", "label": "From"},
                {"id": "qhow0001", "kind": "single", "label": "How would you like them?",
                 "options": ["By email", "On paper"], "required": true},
                {"id": "qagree01", "kind": "checkbox", "label": "I understand copies cost 25 cents a page", "required": true}
            ]),
            confirmation: "Thank you. The Clerk answers most requests within ten working days.",
        },
        Def {
            machine: "contact_the_clerk",
            label: "Contact the Clerk",
            published: true,
            email: &["clerk@portalder.gov"],
            share: 240,
            unread: 1,
            questions: json!([
                {"id": "qname001", "kind": "short_text", "label": "Your name", "required": true},
                {"id": "qemail01", "kind": "email", "label": "Your email", "required": true},
                {"id": "qtopic01", "kind": "single", "label": "What is it about?", "required": true,
                 "options": ["Elections", "Records", "Licences", "Something else"]},
                {"id": "qmsg0001", "kind": "long_text", "label": "Your message", "required": true}
            ]),
            confirmation: "Thanks. We answer within two working days.",
        },
        Def {
            machine: "volunteer_sign_up",
            label: "Volunteer sign-up",
            published: false,
            email: &[],
            share: 0,
            unread: 0,
            questions: json!([
                {"id": "qname001", "kind": "short_text", "label": "Your name", "required": true},
                {"id": "qemail01", "kind": "email", "label": "Your email", "required": true},
                {"id": "qphone01", "kind": "phone", "label": "Your phone"},
                {"id": "qdays001", "kind": "multiple", "label": "Which days suit you?",
                 "options": ["Weekdays", "Saturdays", "Sundays"], "required": true},
                {"id": "qwhat001", "kind": "multiple", "label": "What would you like to do?",
                 "options": ["Parks", "Library", "Events"]},
                {"id": "qage0001", "kind": "checkbox", "label": "I am 16 or older", "required": true}
            ]),
            confirmation: "Thank you for offering to help. We will be in touch.",
        },
        Def {
            machine: "dog_license_renewal",
            label: "Dog license renewal",
            published: true,
            email: &["licensing@portalder.gov"],
            share: 180,
            unread: 2,
            questions: json!([
                {"id": "qowner01", "kind": "short_text", "label": "Owner's name", "required": true},
                {"id": "qdog0001", "kind": "short_text", "label": "Dog's name", "required": true},
                {"id": "qtag0001", "kind": "number", "label": "Tag number", "required": true},
                {"id": "qrabies1", "kind": "date", "label": "Rabies shot given on", "required": true},
                {"id": "qemail01", "kind": "email", "label": "Your email"}
            ]),
            confirmation: "Thanks. Your new tag comes by post within a week.",
        },
        Def {
            machine: "website_feedback",
            label: "Website feedback",
            published: true,
            email: &[],
            share: 20,
            unread: 0,
            questions: json!([
                {"id": "qhelp01", "kind": "single", "label": "Did you find what you needed?",
                 "options": ["Yes", "No"], "required": true},
                {"id": "qtext01", "kind": "long_text", "label": "What could be better?"}
            ]),
            confirmation: "Thank you. We read every answer.",
        },
    ]
}

/// A plausible answer for one question.
fn answer(rng: &mut super::Rng, q: &Value) -> Option<Value> {
    let kind = q["kind"].as_str().unwrap_or("");
    let required = q["required"].as_bool().unwrap_or(false);
    if !required && rng.chance(0.3) {
        return None;
    }
    let opts: Vec<&str> = q["options"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    Some(match kind {
        "short_text" => json!(rng.title(2, 3)),
        "long_text" => json!(rng.sentence()),
        "email" => json!(format!("{}@example.org", rng.word())),
        "phone" => json!(format!("+1 555 {:04}", rng.below(10_000))),
        "number" => json!(rng.range(1000, 9999).to_string()),
        "date" => json!(format!(
            "2026-{:02}-{:02}",
            rng.range(1, 12),
            rng.range(1, 28)
        )),
        "single" => json!(rng.pick(&opts)),
        "multiple" => json!([rng.pick(&opts)]),
        "checkbox" => json!("yes"),
        _ => return None, // no files in the store
    })
}

impl Seeder for Forms {
    fn name(&self) -> &'static str {
        "forms"
    }

    fn tables(&self) -> &'static [&'static str] {
        &["form_submission", "form"]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            if !cx.table_exists("form").await? {
                return Ok(Outcome::Skipped("the form tables don't exist".into()));
            }
            let mut rng = cx.rng(self.name());
            let site = cx.id("site", 0);
            let editor = cx.id("editor", 0);
            let defs = defs();
            let mut rows = 0u64;
            let mut tx = cx.db.begin().await?;
            for (k, d) in defs.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO form (id, site_id, machine_name, label, status, questions, confirmation,
                                       email_to, store, updated_by, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, true, $9, $10, $10)",
                )
                .bind(cx.id("form", k as u64))
                .bind(site)
                .bind(d.machine)
                .bind(d.label)
                .bind(if d.published { "published" } else { "draft" })
                .bind(&d.questions)
                .bind(d.confirmation)
                .bind(d.email.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                .bind(editor)
                .bind(cx.epoch)
                .execute(&mut *tx)
                .await?;
                rows += 1;
            }
            // Two pages with a form: the pothole report and the feedback form.
            let pages = [
                (
                    "Report a pothole",
                    "/services/report-a-pothole",
                    "<p>Tell us where a road needs fixing. It takes two minutes.</p>",
                    "report_a_pothole",
                ),
                (
                    "Website feedback",
                    "/services/website-feedback",
                    "<p>Tell us what works on this site, and what doesn't.</p>",
                    "website_feedback",
                ),
            ];
            for (k, (title, path, summary, form)) in pages.iter().enumerate() {
                let id = cx.id("forms_page", k as u64);
                let rev = cx.id("forms_revision", k as u64);
                let at = cx.epoch - chrono::Duration::days(k as i64 + 1);
                let sections = json!([
                    {"id": cx.id("forms_section", k as u64 * 4), "type": "page_head", "values": {}},
                    {"id": cx.id("forms_section", k as u64 * 4 + 1), "type": "form", "values": {"form": form, "heading": "Tell us"}}
                ]);
                sqlx::query(
                    "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                         published_revision_id, published_at, revision_count, created_by, updated_by,
                         created_at, updated_at)
                     VALUES ($1, $2, 'page', 'published', $3, $4, $5, $5, $6, 1, $7, $7, $6, $6)",
                )
                .bind(id)
                .bind(site)
                .bind(title)
                .bind(path)
                .bind(rev)
                .bind(at)
                .bind(editor)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id, message, created_at)
                     VALUES ($1, $2, 1, $3, $4, $5, $6, 'First draft', $7)",
                )
                .bind(rev)
                .bind(id)
                .bind(title)
                .bind(json!({"title": title, "summary": summary}))
                .bind(&sections)
                .bind(editor)
                .bind(at)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO content_publication (revision_id, item_id, published_by, published_at) VALUES ($1, $2, $3, $4)",
                )
                .bind(rev)
                .bind(id)
                .bind(editor)
                .bind(at)
                .execute(&mut *tx)
                .await?;
                rows += 3;
            }
            tx.commit().await?;

            // The answers, newest first per form, so the first id is the pothole form's newest.
            let total = SUBMISSIONS * cx.profile.content_items / 10_000;
            let mut w = cx
                .copy(
                    "form_submission",
                    &[
                        "id",
                        "form_id",
                        "created_at",
                        "answers",
                        "file_keys",
                        "page_path",
                        "read_at",
                    ],
                )
                .await?;
            let mut n = 0u64;
            for (k, d) in defs.iter().enumerate() {
                let count = total * d.share / 1000;
                let questions = d.questions.as_array().cloned().unwrap_or_default();
                let page = match d.machine {
                    "report_a_pothole" => "/services/report-a-pothole",
                    "website_feedback" => "/services/website-feedback",
                    _ => "",
                };
                for j in 0..count {
                    // Evenly spread over the last 300 days, newest first.
                    let at = cx.recent
                        - chrono::Duration::seconds((j * 300 * 86_400 / count.max(1)) as i64 + 60);
                    let mut answers = serde_json::Map::new();
                    for q in &questions {
                        let id = q["id"].as_str().unwrap_or("").to_owned();
                        // Rules: an answer only where the question shows.
                        if let Some(rule) = q.get("show_if") {
                            let src = rule["question"].as_str().unwrap_or("");
                            if answers.get(src).and_then(Value::as_str) != rule["equals"].as_str() {
                                continue;
                            }
                        }
                        if let Some(v) = answer(&mut rng, q) {
                            answers.insert(id, v);
                        }
                    }
                    w.uuid(cx.id("form_submission", n))
                        .uuid(cx.id("form", k as u64))
                        .timestamp(at)
                        .json(&Value::Object(answers))
                        .plain("{}")
                        .text(page);
                    if j < d.unread {
                        w.null();
                    } else {
                        w.timestamp(at + chrono::Duration::hours(20));
                    }
                    w.end_row().await?;
                    n += 1;
                }
            }
            rows += w.finish().await?;
            Ok(Outcome::Seeded(rows))
        })
    }
}
