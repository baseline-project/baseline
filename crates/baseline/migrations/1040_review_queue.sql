-- The review queue (C14). Owned by `content::review`. Range 1040–1059.
--
-- The queue is read from what is already kept: content_item says what is in review, and the
-- audit trail says who asked for each review and when, and what was decided. Three partial
-- indexes make those reads cheap, and one small table keeps the line that says what changed.

-- Everything in review on a site, with what the queue sorts and splits it by: read on every
-- load, so from the index alone. It holds only the items in review.
CREATE INDEX content_item_in_review ON content_item (site_id, id)
    INCLUDE (type, state_id, updated_by, updated_at)
    WHERE status = 'in_review' AND trashed_at IS NULL;

-- Who last sent an item for review, and when: the newest of these for the item. The queue asks
-- for every item in review on each load, so the answer has to come from the index alone.
CREATE INDEX audit_event_review_asked ON audit_event (target_id, at DESC) INCLUDE (actor_id)
    WHERE target_type = 'content_item'
      AND (action = 'content.submit' OR (action = 'content.move' AND after ->> 'status' = 'in_review'));

-- What was decided: every move out of a review state, newest first.
CREATE INDEX audit_event_review_decided ON audit_event (at DESC)
    WHERE target_type = 'content_item'
      AND before ->> 'status' = 'in_review'
      AND action IN ('content.publish', 'content.return', 'content.schedule', 'content.archive', 'content.move');

-- "84 words changed in 2 sections": the revision waiting for review against the one visitors
-- see. Comparing two revisions word by word takes too long to do for every row of the list each
-- time it is drawn, so the line is worked out when an item is sent for review, and again when it
-- is saved while it waits. It is only shown while both revisions are still the item's own, so a
-- line can go missing but never go stale. An item that was never published needs no row.
CREATE TABLE content_review_summary (
    item_id                uuid PRIMARY KEY REFERENCES content_item (id) ON DELETE CASCADE,
    revision_id            uuid NOT NULL REFERENCES content_revision (id) ON DELETE CASCADE,
    published_revision_id  uuid NOT NULL REFERENCES content_revision (id) ON DELETE CASCADE,
    summary                text NOT NULL CHECK (length(summary) BETWEEN 1 AND 200),
    created_at             timestamptz NOT NULL DEFAULT now()
);
