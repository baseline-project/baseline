-- Listings may sort on a date field of their content type: `f:<field>` (soonest first) or
-- `f:<field>:desc` (latest first). The application checks the field is a date field.
ALTER TABLE listing DROP CONSTRAINT IF EXISTS listing_sort_check;
ALTER TABLE listing ADD CONSTRAINT listing_sort_check
    CHECK (sort IN ('newest', 'oldest', 'title', 'title_desc', 'updated')
           OR sort ~ '^f:[a-z][a-z0-9_]{0,63}(:desc)?$');
