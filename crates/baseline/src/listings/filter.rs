//! A listing that visitors can narrow by one field of its content type: public notices by the
//! kind of notice (docs/theme.md, Listings).
//!
//! The Listing section's `filter` names the field: one whose values come from a set, a list of
//! options or terms. The page has a link for each value its live items have, and `?type=` in its
//! address keeps the items with one. A page asked for that way is drawn for the request and
//! never stored, as a later page of the list is, so what is stored under the plain address is
//! always the whole list.

use super::{DRAWING, Listing, Rule, Status, push_where};
use crate::content::error::Result;
use crate::content::html::{enc, escape};
use crate::content::schema::{FieldDef, FieldKind, RefTarget};
use crate::theme::words;
use crate::timing;
use sqlx::{PgConnection, QueryBuilder};
use std::collections::BTreeSet;
use uuid::Uuid;

/// One value of the field, as visitors choose it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// In an address: `public-hearing`.
    pub slug: String,
    pub label: String,
    /// As an item holds it: an option's value, or a term's id.
    pub value: String,
    /// How many of the list's items have it.
    pub items: i64,
}

/// A listing's field to narrow it by, the values there are and the one asked for.
#[derive(Clone, Debug)]
pub struct Filter {
    pub label: String,
    pub choices: Vec<Choice>,
    /// Which of the choices the address asks for.
    pub chosen: Option<usize>,
    /// How many items the whole list has.
    pub all: i64,
}

/// The field called `name`, when its values come from a set and one can be chosen of them.
pub fn field<'a>(fields: &'a [FieldDef], name: &str) -> Option<&'a FieldDef> {
    fields.iter().find(|f| {
        f.name == name
            && f.group.is_none()
            && matches!(
                f.kind,
                FieldKind::List { .. }
                    | FieldKind::Reference {
                        target: RefTarget::Term,
                        ..
                    }
            )
    })
}

/// A field's value as `content_item.live_choices` has it.
pub(super) fn kept(field: &str, value: &str) -> String {
    format!("{field}={value}")
}

/// Whether `s` can be a value in an address: `public-hearing`.
pub fn is_slug(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The filter a Listing section asks for by the name of a field, and `l` narrowed to the value
/// the address asks for, when its live items have it. `None` when the listing is not of one
/// type with such a field, or there is nothing to choose.
pub async fn of(
    conn: &mut PgConnection,
    site: Uuid,
    l: &mut Listing,
    name: &str,
    deps: &mut BTreeSet<String>,
) -> Result<Option<Filter>> {
    if let Some(t) = &l.content_type {
        // Its options and their labels.
        deps.insert(format!("type:{t}"));
    }
    let Some(fields) = super::calendar::type_fields(conn, site, l).await? else {
        return Ok(None);
    };
    let Some(f) = field(&fields, name) else {
        return Ok(None);
    };
    let asked = DRAWING.try_with(|d| d.narrow.clone()).ok().flatten();
    let filter = load(conn, site, l, f, asked.as_deref()).await?;
    if let Some(filter) = &filter {
        if matches!(f.kind, FieldKind::Reference { .. }) {
            deps.extend(filter.choices.iter().map(|c| format!("term:{}", c.value)));
        }
        if let Some(rule) = filter.rule(name) {
            l.filters.rules.push(rule);
            let _ = DRAWING.try_with(|d| d.narrowed.set(true));
        }
    }
    Ok(filter)
}

/// The address of the page being drawn, in its language; "" when none is (a section on its own
/// in the editor).
pub async fn page_address(conn: &mut PgConnection) -> Result<String> {
    let Some(item) = crate::theme::current_item() else {
        return Ok(String::new());
    };
    let path: Option<String> = timing::db(
        sqlx::query_scalar("SELECT path FROM content_item WHERE id = $1")
            .bind(item)
            .fetch_optional(conn),
    )
    .await?;
    let path = path.unwrap_or_default();
    Ok(crate::theme::page_lang().map_or(path.clone(), |p| p.localize(&path)))
}

/// The filter of `l` by its type's field `f`, with the values its live items have now. `None`
/// with fewer than two: there is nothing to choose.
pub async fn load(
    conn: &mut PgConnection,
    site: Uuid,
    l: &Listing,
    f: &FieldDef,
    asked: Option<&str>,
) -> Result<Option<Filter>> {
    // Kept on the item (migration 1227), so no revision is opened. In one pass: each value with
    // how many items have it, and how many items there are (`NULL`).
    let mut q = QueryBuilder::new("WITH live AS (SELECT i.live_choices AS c, count(*) AS n");
    push_where(conn, &mut q, site, l, Status::Published).await?;
    let of_field = kept(&f.name, "");
    q.push(
        " GROUP BY 1)
         SELECT x.v, sum(live.n)::bigint FROM live CROSS JOIN LATERAL unnest(live.c) AS x (v)
          WHERE starts_with(x.v, ",
    )
    .push_bind(of_field.clone())
    .push(") GROUP BY 1 UNION ALL SELECT NULL, coalesce(sum(n), 0)::bigint FROM live");
    let rows: Vec<(Option<String>, i64)> =
        timing::db(q.build_query_as().fetch_all(&mut *conn)).await?;
    let all = rows.iter().find(|r| r.0.is_none()).map_or(0, |r| r.1);
    let used: Vec<(&str, i64)> = rows
        .iter()
        .filter_map(|(v, n)| Some((v.as_deref()?.strip_prefix(&of_field)?, *n)))
        .collect();
    let choice = |label: &str, value: &str| {
        let (value, items) = *used.iter().find(|(v, _)| *v == value)?;
        Some(Choice {
            slug: crate::content::path::slug(label),
            label: label.to_owned(),
            value: value.to_owned(),
            items,
        })
    };
    let mut choices: Vec<Choice> = match &f.kind {
        // In the order the type has them.
        FieldKind::List { options } => options
            .iter()
            .filter_map(|o| choice(&o.label, &o.value))
            .collect(),
        _ => {
            let ids: Vec<Uuid> = used
                .iter()
                .filter_map(|(v, _)| Uuid::parse_str(v).ok())
                .collect();
            let names = crate::taxonomy::names(conn, &ids).await?;
            let mut all: Vec<Choice> = names
                .iter()
                .filter_map(|(id, name)| choice(name, &id.to_string()))
                .collect();
            all.sort_by(|a, b| {
                (a.label.to_lowercase(), &a.value).cmp(&(b.label.to_lowercase(), &b.value))
            });
            all
        }
    };
    // Two that read the same in an address: the later ones say which they are.
    for i in 1..choices.len() {
        if choices[..i].iter().any(|c| c.slug == choices[i].slug) {
            choices[i].slug = format!("{}-{}", choices[i].slug, i + 1);
        }
    }
    if choices.len() < 2 {
        return Ok(None);
    }
    Ok(Some(Filter {
        label: f.label.clone(),
        chosen: asked.and_then(|a| choices.iter().position(|c| c.slug == a)),
        choices,
        all,
    }))
}

impl Filter {
    /// How many items there are of what the address asks for: the pager's number, with no count
    /// of its own.
    pub fn total(&self) -> i64 {
        self.chosen.map_or(self.all, |i| self.choices[i].items)
    }

    /// The rule that keeps the items with the value asked for.
    pub fn rule(&self, field: &str) -> Option<Rule> {
        Some(Rule::Has {
            field: field.to_owned(),
            value: self.choices[self.chosen?].value.clone(),
        })
    }

    /// `type=public-hearing`, when one is asked for.
    pub fn query(&self) -> Option<String> {
        Some(format!("type={}", enc(&self.choices[self.chosen?].slug)))
    }

    /// `nav.listing-filter`: a link to the whole list at `page`, the page's own address, and one
    /// for each value.
    pub fn html(&self, page: &str, id: &str) -> String {
        let (w, lang) = words::current();
        // The field's name and its values are the site's own words, in its default language.
        let theirs = crate::theme::page_lang()
            .filter(|p| p.lang != p.default)
            .map(|p| format!(" lang=\"{}\"", escape(&p.default)))
            .unwrap_or_default();
        let link = |href: String, words: &str, current: bool, attr: &str| {
            let current = if current {
                " aria-current=\"true\""
            } else {
                ""
            };
            format!(
                "<li><a href=\"{href}\"{current}{attr}>{}</a></li>",
                escape(words)
            )
        };
        let mut li = link(escape(page), w.all, self.chosen.is_none(), &w.attr(&lang));
        for (i, c) in self.choices.iter().enumerate() {
            li.push_str(&link(
                format!("{}?type={}", escape(page), enc(&c.slug)),
                &c.label,
                self.chosen == Some(i),
                &theirs,
            ));
        }
        format!(
            "<nav class=\"listing-filter\" aria-labelledby=\"{id}-filter\"><p id=\"{id}-filter\"{theirs}>{}</p><ul>{li}</ul></nav>\n",
            escape(&self.label)
        )
    }
}
