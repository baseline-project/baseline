//! The Lucide icon picker (S06, and S02's "Change"): a grid of radio tiles, searched by GET so
//! it needs no script. It offers the icons the admin kit carries.

/// What the grid shows before anyone searches: the frame's picks, in its order.
const FIRST: &[&str] = &[
    "megaphone",
    "info",
    "triangle-alert",
    "bell",
    "star",
    "heart",
    "phone",
    "mail",
    "clock",
    "calendar",
    "map-pin",
    "users",
    "landmark",
    "link",
    "quote",
    "table",
    "video",
    "file-down",
    "image",
    "list-ordered",
    "type",
    "contact",
    "layout-list",
    "columns-2",
];

pub struct Tile {
    pub name: &'static str,
    pub checked: bool,
}

pub struct Picker {
    pub tiles: Vec<Tile>,
    /// How many icons there are in all.
    pub total: usize,
    /// How many more a "Show all" would add (0 when everything is shown or a search is on).
    pub more: usize,
}

/// The tiles for a search `q` (words match parts of icon names), with `selected` first.
pub fn picker(q: &str, selected: &str, all: bool) -> Picker {
    let names: Vec<&'static str> = baseline_ui::icon_names().collect();
    let total = names.len();
    let words: Vec<String> = q
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut shown: Vec<&'static str> = if !words.is_empty() {
        names
            .iter()
            .copied()
            .filter(|n| words.iter().all(|w| n.contains(w.as_str())))
            .collect()
    } else if all {
        names.clone()
    } else {
        FIRST
            .iter()
            .copied()
            .filter(|n| baseline_ui::icon_body(n).is_some())
            .collect()
    };
    if let Some(s) = names.iter().copied().find(|n| *n == selected)
        && !shown.contains(&s)
    {
        shown.insert(0, s);
    }
    let more = if words.is_empty() && !all {
        total.saturating_sub(shown.len())
    } else {
        0
    };
    Picker {
        tiles: shown
            .into_iter()
            .map(|name| Tile {
                name,
                checked: name == selected,
            })
            .collect(),
        total,
        more,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_and_keeps_the_choice() {
        let p = picker("calendar", "megaphone", false);
        assert!(
            p.tiles
                .iter()
                .all(|t| t.name.contains("calendar") || t.checked)
        );
        assert_eq!(p.tiles[0].name, "megaphone");
        assert_eq!(p.more, 0);
        let p = picker("", "megaphone", false);
        assert_eq!(p.tiles.len(), FIRST.len());
        assert!(p.more > 0);
        assert_eq!(picker("", "", true).tiles.len(), p.total);
        assert!(picker("no-such-icon-anywhere", "", false).tiles.is_empty());
    }
}
