-- Library search (M01, M06, media.list ?q): file names and alt text by any part of a word,
-- through a trigram index so it stays fast as the library grows.
CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE INDEX media_search ON media USING gin ((filename || ' ' || alt_text) gin_trgm_ops);
