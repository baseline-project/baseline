//! `/sitemap.xml` and `/rss.xml`, from the live pages (`snapshot::feeds`). Both editions serve
//! them.
use crate::AppState;
use crate::manifest::{Kind, Route, Routes};
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/sitemap.xml",
            kind: Kind::Text,
            ..Route::GET
        },
        get(sitemap),
    )
    .add(
        Route {
            path: "/rss.xml",
            kind: Kind::Text,
            ..Route::GET
        },
        get(rss),
    )
}

async fn sitemap(State(s): State<AppState>) -> Response {
    feed(&s, "application/xml; charset=utf-8", false).await
}

async fn rss(State(s): State<AppState>) -> Response {
    feed(&s, "application/rss+xml; charset=utf-8", true).await
}

async fn feed(s: &AppState, content_type: &'static str, rss: bool) -> Response {
    let drawn = async {
        let mut conn = s.db.acquire().await?;
        let site = match crate::sites::id(&mut *conn).await {
            Ok(id) => id,
            Err(crate::sites::IdError::NoSite(n)) => return Ok::<_, sqlx::Error>(Err(n.status())),
            Err(crate::sites::IdError::Db(e)) => return Err(e),
        };
        let xml = if rss {
            crate::snapshot::feeds::rss(&mut conn, site).await?
        } else {
            crate::snapshot::feeds::sitemap(&mut conn, site).await?
        };
        Ok(Ok(xml))
    };
    match crate::timing::db(drawn).await {
        Ok(Ok(xml)) => (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "public, max-age=300"),
            ],
            xml,
        )
            .into_response(),
        // No site here (404), or none yet (503).
        Ok(Err(status)) => status.into_response(),
        Err(e) => {
            tracing::error!(error = %e, "feeds: could not be drawn");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}
