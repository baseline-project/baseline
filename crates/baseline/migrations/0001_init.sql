-- Baseline core. Ranges: 0001–0099 core and install, 0100–0199 auth and people, 0200–0299 content.
CREATE TABLE site (
    id          uuid PRIMARY KEY,
    name        text NOT NULL,
    origin      text NOT NULL,
    time_zone   text NOT NULL DEFAULT 'UTC',
    created_at  timestamptz NOT NULL DEFAULT now()
);
