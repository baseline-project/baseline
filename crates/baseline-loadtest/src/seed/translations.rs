//! Translation (migration 0860): Spanish, live, with a third of the published pages translated
//! and published; Portuguese, not live yet, with a few drafts.
//!
//! Fixed rows the route manifest uses as samples:
//! - `id content 0` (`/about`) is translated into Spanish and published: `/es/about`. Its
//!   contact section is left untranslated and its steps (if any) part done, so C13 shows
//!   every part state.
//!
//! The translations are made from the published revisions the content seeder wrote, word by
//! word from a small dictionary (anything not in it stays as it is), so the pages read as
//! Spanish enough to see which language is which.
use super::{BoxFuture, Outcome, SeedCx, Seeder};
use serde_json::{Map, Value};
use uuid::Uuid;

pub struct Translations;

const WORDS: &[(&str, &str)] = &[
    ("council", "concejo"),
    ("park", "parque"),
    ("library", "biblioteca"),
    ("permit", "permiso"),
    ("water", "agua"),
    ("budget", "presupuesto"),
    ("meeting", "reunión"),
    ("service", "servicio"),
    ("road", "carretera"),
    ("school", "escuela"),
    ("health", "salud"),
    ("housing", "vivienda"),
    ("recycling", "reciclaje"),
    ("museum", "museo"),
    ("garden", "jardín"),
    ("notice", "aviso"),
    ("planning", "planificación"),
    ("community", "comunidad"),
    ("transport", "transporte"),
    ("safety", "seguridad"),
    ("festival", "festival"),
    ("river", "río"),
    ("market", "mercado"),
    ("license", "licencia"),
    ("election", "elección"),
    ("volunteer", "voluntario"),
    ("grant", "subvención"),
    ("report", "informe"),
    ("survey", "encuesta"),
    ("district", "distrito"),
    ("harbour", "puerto"),
    ("station", "estación"),
    ("trail", "sendero"),
    ("bridge", "puente"),
    ("archive", "archivo"),
    ("court", "tribunal"),
    ("clinic", "clínica"),
    ("youth", "juventud"),
    ("senior", "mayores"),
    ("energy", "energía"),
    ("climate", "clima"),
    ("street", "calle"),
    ("event", "evento"),
    ("program", "programa"),
    ("office", "oficina"),
    ("hours", "horario"),
    ("access", "acceso"),
    ("support", "apoyo"),
    ("public", "público"),
    ("local", "local"),
    ("about", "acerca de"),
    ("welcome", "bienvenidos"),
    ("to", "a"),
    ("the", "el"),
    ("and", "y"),
    ("of", "de"),
    ("in", "en"),
    ("for", "para"),
    ("how", "cómo"),
    ("apply", "solicitar"),
    ("related", "relacionado"),
    ("latest", "últimas"),
    ("news", "noticias"),
    ("updated", "actualizado"),
    ("revision", "revisión"),
    ("port", "puerto"),
];

/// Word by word, keeping case, punctuation and markup.
fn spanish(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut word = String::new();
    let mut in_tag = false;
    let flush = |word: &mut String, out: &mut String| {
        if word.is_empty() {
            return;
        }
        let lower = word.to_lowercase();
        match WORDS.iter().find(|(e, _)| *e == lower) {
            Some((_, es)) => {
                if word.chars().next().is_some_and(char::is_uppercase) {
                    let mut c = es.chars();
                    if let Some(f) = c.next() {
                        out.extend(f.to_uppercase());
                        out.push_str(c.as_str());
                    }
                } else {
                    out.push_str(es);
                }
            }
            None => out.push_str(word),
        }
        word.clear();
    };
    for ch in s.chars() {
        match ch {
            '<' => {
                flush(&mut word, &mut out);
                in_tag = true;
                out.push(ch);
            }
            '>' => {
                in_tag = false;
                out.push(ch);
            }
            _ if in_tag => out.push(ch),
            c if c.is_alphabetic() => word.push(c),
            c => {
                flush(&mut word, &mut out);
                out.push(c);
            }
        }
    }
    flush(&mut word, &mut out);
    out
}

fn tr(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(spanish(s)),
        Value::Array(a) => Value::Array(a.iter().map(tr).collect()),
        other => other.clone(),
    }
}

/// Translated fields per section type (the default choices of Settings › Languages).
fn section_fields(t: &str) -> &'static [&'static str] {
    match t {
        "text" => &["body"],
        "steps" => &["heading", "steps"],
        "callout" => &["heading", "message"],
        "contact" => &["name", "phone", "hours"],
        "listing" => &["heading"],
        "related_links" => &["heading"],
        "image" => &["caption"],
        _ => &[],
    }
}

impl Seeder for Translations {
    fn name(&self) -> &'static str {
        "translations"
    }

    fn tables(&self) -> &'static [&'static str] {
        &[
            "content_translation",
            "content_translation_revision",
            "translation_suggestion",
            "translation_request",
            "menu_link_translation",
        ]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            if !cx.table_exists("content_translation").await? {
                return Ok(Outcome::Skipped("translation tables don't exist".into()));
            }
            let site = cx.id("site", 0);
            let author = cx.id("editor", 0);
            sqlx::query(
                "INSERT INTO site_language (site_id, code, name, native_name, live, position)
                 VALUES ($1, 'es', 'Spanish', 'Español', true, 1),
                        ($1, 'pt', 'Portuguese', 'Português', false, 2)
                 ON CONFLICT (site_id, code) DO UPDATE SET live = excluded.live",
            )
            .bind(site)
            .execute(&cx.db)
            .await?;
            sqlx::query(
                "UPDATE site_language SET fallback = '{es}' WHERE site_id = $1 AND code = 'pt'",
            )
            .bind(site)
            .execute(&cx.db)
            .await?;

            // Every published item, in seed order.
            let rows: Vec<(Uuid, Uuid, Value, Value, chrono::DateTime<chrono::Utc>)> =
                sqlx::query_as(
                    "SELECT i.id, r.id, r.field_values, r.sections, coalesce(i.published_at, i.updated_at)
                       FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
                      WHERE i.site_id = $1 ORDER BY i.created_at, i.id",
                )
                .bind(site)
                .fetch_all(&cx.db)
                .await?;
            let about = cx.id("content", 0);
            let home = cx.id("content", 1);

            let (mut t_item, mut t_lang, mut t_title, mut t_rev, mut t_status, mut t_pub) =
                (vec![], vec![], vec![], vec![], vec![], vec![]);
            let (mut r_id, mut r_item, mut r_lang, mut r_title, mut r_values, mut r_sections) =
                (vec![], vec![], vec![], vec![], vec![], vec![]);
            let (mut r_source, mut r_at) = (vec![], vec![]);
            let mut n = 0u64;
            for (k, (item, rev, values, sections, at)) in rows.iter().enumerate() {
                let spanish_page = *item == about || *item == home || k % 3 == 0;
                let portuguese = !spanish_page && k % 50 == 1;
                if !spanish_page && !portuguese {
                    continue;
                }
                let mut tv = Map::new();
                for f in ["title", "summary"] {
                    if let Some(v) = values.get(f).filter(|v| !v.is_null()) {
                        tv.insert(f.into(), tr(v));
                    }
                }
                let mut ts = Map::new();
                for s in sections.as_array().into_iter().flatten() {
                    let (Some(id), Some(t)) = (s["id"].as_str(), s["type"].as_str()) else {
                        continue;
                    };
                    // /about: the contact section is not started, and the steps are part done.
                    if *item == about && t == "contact" {
                        continue;
                    }
                    let mut m = Map::new();
                    for f in section_fields(t) {
                        let Some(v) = s["values"].get(*f).filter(|v| !v.is_null()) else {
                            continue;
                        };
                        let mut v = tr(v);
                        if *item == about
                            && t == "steps"
                            && let Some(a) = v.as_array_mut()
                            && a.len() > 1
                        {
                            a.pop();
                        }
                        m.insert((*f).into(), v);
                    }
                    if !m.is_empty() {
                        ts.insert(id.into(), Value::Object(m));
                    }
                }
                let lang = if spanish_page { "es" } else { "pt" };
                let rid = cx.id("translation_revision", n);
                n += 1;
                let title = tv
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                t_item.push(*item);
                t_lang.push(lang.to_owned());
                t_title.push(title.clone());
                t_rev.push(rid);
                t_status.push(if spanish_page { "published" } else { "draft" }.to_owned());
                t_pub.push(spanish_page.then_some(rid));
                r_id.push(rid);
                r_item.push(*item);
                r_lang.push(lang.to_owned());
                r_title.push(title);
                r_values.push(Value::Object(tv));
                r_sections.push(Value::Object(ts));
                r_source.push(*rev);
                r_at.push(*at);
            }
            let mut tx = cx.db.begin().await?;
            sqlx::query("SET CONSTRAINTS ALL DEFERRED")
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO content_translation_revision (id, item_id, lang, number, title,
                        field_values, sections, source_revision_id, author_id, message, created_at)
                 SELECT id, item, lang, 1, title, v, s, src, $9, 'First translation', at
                   FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::text[], $5::jsonb[],
                               $6::jsonb[], $7::uuid[], $8::timestamptz[])
                        AS x(id, item, lang, title, v, s, src, at)",
            )
            .bind(&r_id)
            .bind(&r_item)
            .bind(&r_lang)
            .bind(&r_title)
            .bind(&r_values)
            .bind(&r_sections)
            .bind(&r_source)
            .bind(&r_at)
            .bind(author)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO content_translation (item_id, lang, site_id, status, title,
                        latest_revision_id, published_revision_id, published_at, revision_count,
                        created_by, updated_by, created_at, updated_at)
                 SELECT item, lang, $7, status, title, rev, pub,
                        CASE WHEN pub IS NULL THEN NULL ELSE at END, 1, $8, $8, at, at
                   FROM unnest($1::uuid[], $2::text[], $3::text[], $4::text[], $5::uuid[],
                               $6::uuid[], $9::timestamptz[])
                        AS x(item, lang, title, status, rev, pub, at)",
            )
            .bind(&t_item)
            .bind(&t_lang)
            .bind(&t_title)
            .bind(&t_status)
            .bind(&t_rev)
            .bind(&t_pub)
            .bind(site)
            .bind(author)
            .bind(&r_at)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;

            // Menu titles in Spanish (the sitebuild seeder's links); "Accessibility" is left
            // in English, so pages show a title marked lang="en".
            let titles: &[(u64, &str)] = &[
                (0, "Servicios"),
                (1, "Permisos"),
                (2, "Basura y reciclaje"),
                (3, "Noticias"),
                (4, "Acerca de"),
                (5, "Contacto"),
                (6, "Acerca de Port Alder"),
                (7, "Contactar con el pueblo"),
                (8, "Noticias"),
            ];
            if cx.table_exists("menu_link_translation").await? {
                for (k, label) in titles {
                    sqlx::query(
                        "INSERT INTO menu_link_translation (link_id, site_id, lang, label)
                         SELECT id, $2, 'es', $3 FROM menu_link WHERE id = $1
                         ON CONFLICT DO NOTHING",
                    )
                    .bind(cx.id("menu_link", *k))
                    .bind(site)
                    .bind(*label)
                    .execute(&cx.db)
                    .await?;
                }
            }

            // An agent's suggested translation of /about's contact (C13 shows it with Accept).
            let contact: Option<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT r.id, (s->>'id')::uuid FROM content_item i
                   JOIN content_revision r ON r.id = i.latest_revision_id,
                        jsonb_array_elements(r.sections) s
                  WHERE i.id = $1 AND s->>'type' = 'contact'",
            )
            .bind(about)
            .fetch_optional(&cx.db)
            .await?;
            if let Some((rev, section)) = contact {
                sqlx::query(
                    "INSERT INTO translation_suggestion (id, item_id, lang, site_id, unit,
                            proposed_values, source_revision_id, note, suggested_by)
                     VALUES ($1, $2, 'es', $3, $4, $5, $6, 'From the town glossary', $7)",
                )
                .bind(cx.id("translation_suggestion", 0))
                .bind(about)
                .bind(site)
                .bind(format!("section:{section}"))
                .bind(serde_json::json!({"name": "Secretaría municipal",
                                         "hours": "De lunes a viernes, de 9 a 5"}))
                .bind(rev)
                .bind(cx.id("agent", 0))
                .execute(&cx.db)
                .await?;
            }
            Ok(Outcome::Seeded(n * 2 + 2 + titles.len() as u64 + 1))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_become_spanish_and_markup_stays() {
        assert_eq!(
            spanish("<p>The Park and Library.</p>"),
            "<p>El Parque y Biblioteca.</p>"
        );
        assert_eq!(
            spanish("Welcome to Port Alder"),
            "Bienvenidos a Puerto Alder"
        );
    }
}
