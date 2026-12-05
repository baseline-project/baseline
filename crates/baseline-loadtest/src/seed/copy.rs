//! Batched `COPY ... FROM STDIN` in Postgres text format.
use sqlx::Postgres;
use sqlx::pool::PoolConnection;
use sqlx::postgres::PgCopyIn;

const FLUSH_AT: usize = 1 << 20;

/// Write fields in column order, then [`CopyWriter::end_row`]. Rows are
/// streamed to Postgres in ~1MiB batches.
pub struct CopyWriter {
    copy: PgCopyIn<PoolConnection<Postgres>>,
    buf: Vec<u8>,
    row_start: bool,
}

impl CopyWriter {
    pub(super) fn new(copy: PgCopyIn<PoolConnection<Postgres>>) -> Self {
        Self {
            copy,
            buf: Vec::with_capacity(FLUSH_AT + 4096),
            row_start: true,
        }
    }

    fn sep(&mut self) {
        if !self.row_start {
            self.buf.push(b'\t');
        }
        self.row_start = false;
    }

    pub fn text(&mut self, s: &str) -> &mut Self {
        self.sep();
        for b in s.bytes() {
            match b {
                b'\\' => self.buf.extend_from_slice(b"\\\\"),
                b'\t' => self.buf.extend_from_slice(b"\\t"),
                b'\n' => self.buf.extend_from_slice(b"\\n"),
                b'\r' => self.buf.extend_from_slice(b"\\r"),
                _ => self.buf.push(b),
            }
        }
        self
    }

    /// A value whose `Display` needs no escaping (numbers, uuids, timestamps).
    pub fn plain(&mut self, v: impl std::fmt::Display) -> &mut Self {
        use std::io::Write;
        self.sep();
        let _ = write!(self.buf, "{v}");
        self
    }

    pub fn uuid(&mut self, v: uuid::Uuid) -> &mut Self {
        self.plain(v)
    }

    pub fn int(&mut self, v: i64) -> &mut Self {
        self.plain(v)
    }

    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.plain(if v { "t" } else { "f" })
    }

    pub fn timestamp(&mut self, v: chrono::DateTime<chrono::Utc>) -> &mut Self {
        self.plain(v.to_rfc3339())
    }

    pub fn json(&mut self, v: &serde_json::Value) -> &mut Self {
        self.text(&v.to_string())
    }

    pub fn null(&mut self) -> &mut Self {
        self.sep();
        self.buf.extend_from_slice(b"\\N");
        self
    }

    pub async fn end_row(&mut self) -> anyhow::Result<()> {
        self.buf.push(b'\n');
        self.row_start = true;
        if self.buf.len() >= FLUSH_AT {
            self.copy.send(std::mem::take(&mut self.buf)).await?;
            self.buf.reserve(FLUSH_AT + 4096);
        }
        Ok(())
    }

    /// Sends what's left and returns the rows Postgres took.
    pub async fn finish(mut self) -> anyhow::Result<u64> {
        if !self.buf.is_empty() {
            self.copy.send(std::mem::take(&mut self.buf)).await?;
        }
        Ok(self.copy.finish().await?)
    }
}
