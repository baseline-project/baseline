-- The database role for baseline-public: it can read, and nothing else (docs/public-edition.md).
--
-- Run as a SUPERUSER (CREATEROLE is not enough: it changes the role's limits, who may connect to
-- the server's other databases and who may run some built-in functions), once in each database
-- the public server reads. With snapshots that is both the blue and the green one
-- (docs/public-edition-snapshots.md); a box set up by hand has one.
--
--   psql -v ON_ERROR_STOP=1 "$SUPERUSER_URL/<db>" -v password="'…'" \
--        -v import_role=baseline_import -f deploy/public-readonly-role.sql
--
-- import_role is the snapshot import's writer role (BASELINE_IMPORT_DATABASE_URL); it keeps the
-- functions taken from everyone else (schema updates take advisory locks). Give it the owner's
-- name when there is no import.
--
-- What the role gets on the tables is renewed by every full snapshot import, which grants
-- SELECT on the database it loads before it goes live; this file need not be run again then.
-- `baseline-public check` (and the import, before a database goes live) checks all of this
-- against the catalogs and refuses on any difference.

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'baseline_public') THEN
        CREATE ROLE baseline_public LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT
            NOREPLICATION NOBYPASSRLS;
    END IF;
END $$;

ALTER ROLE baseline_public LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION
    NOBYPASSRLS CONNECTION LIMIT 40 PASSWORD :password;
-- Defaults for every session. A session can lower these, or raise the first four;
-- temp_file_limit only a superuser can raise, which bounds what a large work_mem can spill.
ALTER ROLE baseline_public SET default_transaction_read_only = on;
ALTER ROLE baseline_public SET statement_timeout = '15s';
ALTER ROLE baseline_public SET idle_in_transaction_session_timeout = '30s';
ALTER ROLE baseline_public SET work_mem = '8MB';
ALTER ROLE baseline_public SET temp_file_limit = '256MB';

-- Nothing by default: not even what PUBLIC is given.
REVOKE ALL ON SCHEMA public FROM baseline_public;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
REVOKE CONNECT, TEMPORARY ON DATABASE :"DBNAME" FROM PUBLIC;
REVOKE ALL ON DATABASE :"DBNAME" FROM baseline_public;
GRANT CONNECT ON DATABASE :"DBNAME" TO baseline_public;

-- No other database: CONNECT is taken from PUBLIC on every other database the role could reach
-- only through PUBLIC (postgres, template1, …). A database granted to baseline_public by name
-- (the other of blue and green, once this file has run there) keeps its grant. Roles that need
-- one of the others get CONNECT on it by name; owners and superusers keep theirs. A database
-- created after this ran lets PUBLIC connect again: run this file again then (`baseline-public
-- check` fails, naming it, until you do).
DO $$
DECLARE d name;
BEGIN
    FOR d IN SELECT datname FROM pg_database
              WHERE datallowconn AND datname <> current_database()
                AND has_database_privilege('baseline_public', oid, 'CONNECT')
                AND NOT EXISTS (SELECT 1 FROM aclexplode(datacl) a
                                 WHERE a.grantee = 'baseline_public'::regrole
                                   AND a.privilege_type = 'CONNECT')
    LOOP
        BEGIN
            EXECUTE format('REVOKE CONNECT ON DATABASE %I FROM PUBLIC', d);
        EXCEPTION WHEN OTHERS THEN
            -- Dropped meanwhile: nothing to take away. Anything else stops the script.
            IF EXISTS (SELECT 1 FROM pg_database WHERE datname = d) THEN
                RAISE;
            END IF;
        END;
    END LOOP;
END $$;

-- Built-in functions that write or hold state whatever the transaction mode: large objects,
-- advisory locks, notifications, and sleeps. Taken from everyone in this database, given back to
-- the import's role.
SELECT set_config('baseline.import_role', :'import_role', false);
DO $$
DECLARE f regprocedure;
BEGIN
    FOR f IN SELECT p.oid::regprocedure FROM pg_proc p
               JOIN pg_namespace n ON n.oid = p.pronamespace AND n.nspname = 'pg_catalog'
              WHERE p.proname ~ '^(lo_.*|lowrite|loread|pg_advisory.*|pg_try_advisory.*|pg_notify|pg_sleep.*)$'
    LOOP
        EXECUTE format('REVOKE EXECUTE ON FUNCTION %s FROM PUBLIC', f);
        EXECUTE format('GRANT EXECUTE ON FUNCTION %s TO %I', f, current_setting('baseline.import_role'));
    END LOOP;
END $$;

-- Read every table and sequence value there is now; write none.
GRANT USAGE ON SCHEMA public TO baseline_public;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO baseline_public;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO baseline_public;
