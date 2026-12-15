//! Outgoing mail: invitations and access resets.
use std::{future::Future, pin::Pin, sync::Mutex};

#[derive(Clone, Debug)]
pub struct Email {
    pub to: String,
    pub subject: String,
    pub text: String,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Mailer: Send + Sync {
    fn send(&self, email: Email) -> BoxFuture<'_, anyhow::Result<()>>;
}

/// SMTP via lettre. Configured with `BASELINE_SMTP_URL`, for example
/// `smtps://user:pass@smtp.example.org:465` or
/// `smtp://user:pass@smtp.example.org:587?tls=required`.
pub struct SmtpMailer {
    transport: lettre::AsyncSmtpTransport<lettre::Tokio1Executor>,
    from: lettre::message::Mailbox,
}

impl SmtpMailer {
    pub fn new(url: &str, from: &str) -> anyhow::Result<Self> {
        Ok(Self {
            transport: lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::from_url(url)?.build(),
            from: from
                .parse()
                .map_err(|e| anyhow::anyhow!("BASELINE_MAIL_FROM: {e}"))?,
        })
    }
}

impl Mailer for SmtpMailer {
    fn send(&self, email: Email) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async move {
            use lettre::AsyncTransport;
            let msg = lettre::Message::builder()
                .from(self.from.clone())
                .to(email
                    .to
                    .parse()
                    .map_err(|e| anyhow::anyhow!("bad address: {e}"))?)
                .subject(email.subject)
                .body(email.text)?;
            self.transport.send(msg).await?;
            Ok(())
        })
    }
}

/// Development mailer: logs each message and keeps it in memory, so tests
/// can read the link out of it.
#[derive(Default)]
pub struct ConsoleMailer {
    outbox: Mutex<Vec<Email>>,
}

impl ConsoleMailer {
    pub fn sent(&self) -> Vec<Email> {
        self.outbox.lock().map(|o| o.clone()).unwrap_or_default()
    }
}

impl Mailer for ConsoleMailer {
    fn send(&self, email: Email) -> BoxFuture<'_, anyhow::Result<()>> {
        tracing::info!(to = %email.to, subject = %email.subject, "mail (console):\n{}", email.text);
        if let Ok(mut o) = self.outbox.lock() {
            // The last hundred: a server without SMTP would otherwise keep every message
            // it ever "sent" in memory.
            if o.len() >= 100 {
                o.remove(0);
            }
            o.push(email);
        }
        Box::pin(async { Ok(()) })
    }
}
