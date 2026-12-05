-- Content permissions (content::actor) on the starting roles. The administrator role has
-- '*' already. Editors write and review; publishers also publish, schedule and archive.
-- Deleting for good stays with administrators. The editor id matches baseline-loadtest's.
INSERT INTO role (id, slug, name, description, permissions) VALUES
    ('01938a00-0000-7000-8000-00000000e001', 'editor', 'Editor',
     'Writes and changes content, and sends it for review.',
     '{content.view,content.edit,content.review,people.view}'),
    ('01938a00-0000-7000-8000-00000000e002', 'publisher', 'Publisher',
     'Everything an editor does, and publishes, schedules and archives.',
     '{content.view,content.edit,content.review,content.publish,people.view}')
ON CONFLICT (slug) DO UPDATE SET permissions =
    (SELECT array_agg(DISTINCT p ORDER BY p) FROM unnest(role.permissions || excluded.permissions) AS p);
