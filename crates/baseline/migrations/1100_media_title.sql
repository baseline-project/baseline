-- A file's title (M03): the words visitors read as the link to a file that is not a picture.
-- Owned by `media`. Range 1100–1119.
--
-- A file field draws a document as a link (`media::html::file_link`). Its words were worked
-- out from the name the file was uploaded under, which nobody could change in the admin and
-- which stays on the management side (RT-PUB-12). The title is the editor's own words for the
-- file: it starts as the name worked out from the file's name, is changed on the file's screen
-- (M03), through the API and by agents, and is what a snapshot sends to the public edition in
-- the file name's place. A picture has no title: its words are its alt text.

-- The name a title starts as: `harbor-ferry-dock.pdf` is `Harbor ferry dock`. The file name
-- without its ending, with hyphens, underscores, spaces and dots read as single spaces and a
-- capital first letter (an unaccented one); the whole name when nothing is left. The same
-- answer as `media::title_from_filename`, which a test holds it to. Snapshots use it too, for
-- a file whose title was emptied.
CREATE FUNCTION media_title_from_filename(name text) RETURNS text
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT CASE
               WHEN t = '' THEN name
               ELSE translate(left(t, 1), 'abcdefghijklmnopqrstuvwxyz', 'ABCDEFGHIJKLMNOPQRSTUVWXYZ')
                    || substr(t, 2)
           END
      FROM (SELECT btrim(regexp_replace(regexp_replace(name, '\.[^.]*$', ''), '[-_ .]+', ' ', 'g'),
                         ' ') AS t) AS words
$$;

-- Empty for a picture, and for a file whose title an editor emptied: its link then reads as
-- the name worked out from the file's name, as before.
ALTER TABLE media ADD COLUMN title text NOT NULL DEFAULT '' CHECK (length(title) <= 255);

-- Every file that is not a picture gets the words its links read today. A file name is at
-- most 255 characters, so the name worked out from it always fits.
UPDATE media SET title = media_title_from_filename(filename) WHERE kind <> 'image';

-- A new title is a change visitors see: it bumps the site's publish sequence like the file's
-- other words (migration 1020), so the next snapshot carries it. Made after the update above,
-- which changes nothing a visitor sees.
DROP TRIGGER publish_log_media ON media;
CREATE TRIGGER publish_log_media AFTER UPDATE OF filename, mime, ext, sha256, width, height, alt_text,
    decorative, caption, credit, focal_x, focal_y, crops, derivatives, title
    ON media FOR EACH ROW WHEN (OLD.* IS DISTINCT FROM NEW.*) EXECUTE FUNCTION publish_log_row();
