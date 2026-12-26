//! The links most visitors want: the menu with the machine name `popular`, drawn where someone
//! has not found what they came for (the not-found page). A site makes it like any other menu;
//! without one, or with nothing in it that visitors can see, nothing is drawn.

use crate::content::error::Result;
use crate::content::html::escape;
use crate::menus::{self, NavLink};
use crate::timing;
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

/// The menu's machine name: what Structure › Menus calls a menu made with the name "Popular".
pub const MENU: &str = "popular";

/// The menu as a short list of links under its own name. Records the menu whether or not the
/// site has one, so a page kept without it is drawn again when it gets its first link.
pub async fn html(
    conn: &mut PgConnection,
    site: Uuid,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    deps.insert(menus::key(MENU));
    let id: Option<Uuid> = timing::db(
        sqlx::query_scalar("SELECT id FROM menu WHERE site_id = $1 AND machine_name = $2")
            .bind(site)
            .bind(MENU)
            .fetch_optional(&mut *conn),
    )
    .await?;
    let Some(id) = id else {
        return Ok(String::new());
    };
    let Some(nav) = menus::nav(conn, site, id, "", deps).await? else {
        return Ok(String::new());
    };
    let li: String = nav
        .links
        .iter()
        .flat_map(|top| std::iter::once(top).chain(&top.children))
        .map(link)
        .collect();
    if li.is_empty() {
        return Ok(String::new());
    }
    // The menu's name is the site's own word, in its default language.
    let lang = super::page_lang()
        .filter(|p| p.lang != p.default)
        .map_or(String::new(), |p| format!(" lang=\"{}\"", p.default));
    Ok(format!(
        "<nav class=\"related-links popular\" aria-labelledby=\"popular-h\">\n\
         <h2 id=\"popular-h\"{lang}>{}</h2>\n<ul>\n{li}</ul>\n</nav>\n",
        escape(&nav.label)
    ))
}

fn link(l: &NavLink) -> String {
    let lang = if l.lang.is_empty() {
        String::new()
    } else {
        format!(" lang=\"{}\"", l.lang)
    };
    format!(
        "<li><a href=\"{}\"{lang}>{}</a></li>\n",
        escape(&l.href),
        escape(&l.label)
    )
}
