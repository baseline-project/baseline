-- The accessibility scan no longer reports axe's target-size rule on pages drawn by the raw-HTML
-- theme with no CSS (crate::theme::browser_sized_targets): WCAG 2.2 SC 2.5.8 exempts targets
-- whose size the browser sets. Every visitor page is such a page today (sites cannot add CSS
-- yet), so the findings stored before this go, and the counts R04 and R09 read follow.
-- Counts first, without those rows (one statement cannot see its own DELETE), then the rows.
UPDATE a11y_page_check c
   SET problems = (SELECT count(*) FROM a11y_issue a
                    WHERE a.item_id = c.item_id AND a.rule <> 'axe-target-size')
 WHERE EXISTS (SELECT 1 FROM a11y_issue a WHERE a.item_id = c.item_id AND a.rule = 'axe-target-size');
DELETE FROM a11y_issue WHERE rule = 'axe-target-size';

UPDATE axe_scan s
   SET result = kept.result,
       violations = jsonb_array_length(kept.result),
       nodes = kept.nodes
  FROM (
    SELECT s2.item_id,
           coalesce(jsonb_agg(v) FILTER (WHERE v ->> 'id' <> 'target-size'), '[]'::jsonb) AS result,
           coalesce(sum((v ->> 'nodes')::int) FILTER (WHERE v ->> 'id' <> 'target-size'), 0)::int AS nodes
      FROM axe_scan s2, jsonb_array_elements(s2.result) v
     WHERE s2.result @> '[{"id": "target-size"}]'
     GROUP BY s2.item_id
  ) kept
 WHERE s.item_id = kept.item_id;
