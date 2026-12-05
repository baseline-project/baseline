-- S05 "Origin": section types that ship with Baseline ("Built in") and ones a site builder
-- made ("Made here").
ALTER TABLE section_type ADD COLUMN built_in boolean NOT NULL DEFAULT false;
UPDATE section_type SET built_in = true
 WHERE machine_name IN ('page_head', 'text', 'steps', 'image', 'callout', 'contact', 'listing',
                        'related_links');
