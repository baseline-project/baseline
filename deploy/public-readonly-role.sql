-- The database role for baseline-public: it can read, and nothing else (docs/public-edition.md).
--
-- Run as the database's owner (or a superuser), in the public box's database:
--
--   psql "$OWNER_URL" -v password="'…'" -f deploy/public-readonly-role.sql
--
-- then give baseline-public DATABASE_URL=postgres://baseline_public:…@host/db. Run it again
-- after loading a snapshot that added tables: the grant covers the tables that exist now, and the
-- default privileges cover tables the owner makes later.
--
-- baseline-public also makes every connection read-only (default_transaction_read_only = on),
-- so a write is refused twice: by the connection, and by the missing grant.

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'baseline_public') THEN
        CREATE ROLE baseline_public LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT
            NOREPLICATION NOBYPASSRLS;
    END IF;
END $$;

ALTER ROLE baseline_public PASSWORD :password;
ALTER ROLE baseline_public SET default_transaction_read_only = on;
ALTER ROLE baseline_public CONNECTION LIMIT 40;

-- Nothing by default: not even what PUBLIC is given.
REVOKE ALL ON SCHEMA public FROM baseline_public;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
REVOKE TEMPORARY ON DATABASE :"DBNAME" FROM PUBLIC;
REVOKE ALL ON DATABASE :"DBNAME" FROM baseline_public;
GRANT CONNECT ON DATABASE :"DBNAME" TO baseline_public;

-- Read every table, sequence value and function there is; write none.
GRANT USAGE ON SCHEMA public TO baseline_public;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO baseline_public;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO baseline_public;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO baseline_public;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON SEQUENCES TO baseline_public;
