-- The items of one type in the site search, read from the index alone. Owned by `search`, made
-- with the calendars. Range 1220–1239.
--
-- A search that matches more than it reads counts each type that is not settled from that type's
-- own documents (`search::visitors`, REST). A document is wide, so with the index of 1221, which
-- has the type and no item, Postgres read the whole table once for each type instead.
CREATE INDEX search_published_type_item ON search_published (site_id, type, item_id);
DROP INDEX search_published_type;
