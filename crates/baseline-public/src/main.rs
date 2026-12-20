//! `baseline-public`: the read-only public edition of Baseline. See docs/public-edition.md.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    baseline::public::main().await
}
