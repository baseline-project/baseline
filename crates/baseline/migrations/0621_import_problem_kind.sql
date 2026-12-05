-- Import problems grouped by kind on the plan and the report (each kind says what to do next),
-- and a link to the thing here where there is one.
ALTER TABLE import_problem
    ADD COLUMN kind       text NOT NULL DEFAULT 'other',
    ADD COLUMN target_url text NOT NULL DEFAULT '';
CREATE INDEX import_problem_kind ON import_problem (run_id, severity, kind, id);
