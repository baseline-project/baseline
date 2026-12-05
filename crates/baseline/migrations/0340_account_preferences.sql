-- My account (H04): a person's own preferences. Owned by `admin::account`. Range 0340–0359.
-- No row means the defaults below.
CREATE TABLE account_preference (
    person_id      uuid PRIMARY KEY REFERENCES person (id) ON DELETE CASCADE,
    theme          text NOT NULL DEFAULT 'system' CHECK (theme IN ('light', 'dark', 'system')),
    email_review   boolean NOT NULL DEFAULT true,
    email_mention  boolean NOT NULL DEFAULT true,
    email_agent    boolean NOT NULL DEFAULT true,
    email_checks   boolean NOT NULL DEFAULT false,
    updated_at     timestamptz NOT NULL DEFAULT now()
);
