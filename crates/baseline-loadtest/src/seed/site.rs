//! The `site` table (migration 0001). The reference site is site 0.
use super::{BoxFuture, Outcome, SeedCx, Seeder};

pub struct Site;

impl Seeder for Site {
    fn name(&self) -> &'static str {
        "site"
    }

    fn tables(&self) -> &'static [&'static str] {
        &["site"]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            let mut rng = cx.rng(self.name());
            let mut w = cx
                .copy("site", &["id", "name", "origin", "time_zone", "created_at"])
                .await?;
            let zones = [
                "UTC",
                "America/Toronto",
                "Europe/London",
                "Australia/Sydney",
            ];
            for n in 0..cx.profile.sites {
                let (name, origin, zone) = if n == 0 {
                    (
                        "Baseline Reference Site".to_owned(),
                        "http://localhost:8090".to_owned(),
                        "UTC",
                    )
                } else {
                    (
                        rng.title(2, 4),
                        format!("https://site-{n}.example.test"),
                        *rng.pick(&zones),
                    )
                };
                w.uuid(cx.id("site", n))
                    .text(&name)
                    .text(&origin)
                    .text(zone)
                    .timestamp(rng.time_before(cx.epoch, 365));
                w.end_row().await?;
            }
            Ok(Outcome::Seeded(w.finish().await?))
        })
    }
}
