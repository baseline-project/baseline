-- Scan findings in plain words (crate::checks::axe::plain), for rows stored before it.
UPDATE a11y_issue i SET title = w.title,
       message = w.title || substr(i.message, length(i.title) + 1)
  FROM (VALUES
    ('axe-target-size', 'Buttons and links are too small or too close together'),
    ('axe-color-contrast', 'Text does not stand out enough from its background'),
    ('axe-image-alt', 'An image has no text alternative'),
    ('axe-link-name', 'A link has no words that say where it goes'),
    ('axe-button-name', 'A button has no words that say what it does'),
    ('axe-label', 'A form field has no label'),
    ('axe-heading-order', 'A heading skips a level'),
    ('axe-empty-heading', 'A heading is empty'),
    ('axe-document-title', 'The page has no title'),
    ('axe-html-has-lang', 'The page does not say its language'),
    ('axe-list', 'A list holds something other than list items'),
    ('axe-listitem', 'A list item is outside a list'),
    ('axe-duplicate-id-aria', 'Two elements share an id that labels or describes something'),
    ('axe-frame-title', 'An embedded frame has no title'),
    ('axe-video-caption', 'A video has no captions'),
    ('axe-aria-allowed-attr', 'An element has an ARIA attribute it cannot use'),
    ('axe-link-in-text-block', 'A link in text looks the same as the text around it'),
    ('axe-meta-viewport', 'The page stops people zooming in')
  ) AS w(rule, title)
 WHERE i.rule = w.rule AND i.title <> w.title;
