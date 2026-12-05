//! Placeholders for tables other modules are still building. Each reports
//! what it would seed and is skipped until its owner replaces it with a real
//! [`Seeder`] (copy `site.rs`).
use super::{BoxFuture, Outcome, Profile, SeedCx, Seeder};

pub struct Pending {
    pub name: &'static str,
    pub table: &'static str,
    pub rows: fn(&Profile) -> u64,
    pub owner: &'static str,
}

impl Seeder for Pending {
    fn name(&self) -> &'static str {
        self.name
    }

    /// Nothing to truncate on `--reset` until the seeder is real.
    fn tables(&self) -> &'static [&'static str] {
        &[]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            let exists = cx.table_exists(self.table).await?;
            Ok(Outcome::Skipped(format!(
                "{} rows pending: table `{}` {}; the {} owner implements this seeder",
                (self.rows)(&cx.profile),
                self.table,
                if exists {
                    "exists"
                } else {
                    "doesn't exist yet"
                },
                self.owner
            )))
        })
    }
}
