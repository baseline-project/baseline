//! The Table section's rows: what an editor pastes from a spreadsheet, as a table visitors read.
//!
//! The section keeps its rows as lines of text (the `rows` field, like a Steps section's
//! steps): one line per row, the first line the column names. A line's cells are split at its
//! tabs, which is what a spreadsheet puts on the clipboard, or at `|` when it has no tab, which
//! is what a person can type:
//!
//! ```text
//! Item | Amount
//! Annual permit | $75
//! ```
//!
//! [`read`] turns lines into a [`Grid`], forgiving what pasting leaves behind: spaces around a
//! cell, blank lines, columns with nothing in them, the `|---|---|` line of a Markdown table,
//! and rows that are too short (filled with empty cells). [`tidy`] writes the grid back as
//! lines, so what is stored reads the same however it came in; every save goes through it
//! (`validate::check_revision`). [`check`] says what is wrong with a table, and [`html`] draws
//! it.
//!
//! Cells are plain text: whatever is in one shows as it was typed. A cell that is a phone
//! number and nothing else is a link to call it.

use super::error::FieldError;
use super::html::escape;
use super::schema::{FieldDef, FieldKind};
use super::validate::Mode;
use serde_json::{Map, Value};

/// The section type's machine name.
pub const TYPE: &str = "table";
/// The field that holds the rows.
pub const ROWS: &str = "rows";

/// The most rows (the column names included), columns, and characters in one cell.
pub const MAX_ROWS: usize = 200;
pub const MAX_COLUMNS: usize = 12;
pub const MAX_CELL: usize = 300;

/// Whether a section type is Baseline's own table: its name, with rows of text. A site that
/// made a type called `table` before Baseline had one keeps its own.
pub fn is_table(section_type: &str, fields: &[FieldDef]) -> bool {
    section_type == TYPE
        && fields.iter().any(|f| {
            f.name == ROWS && f.cardinality != 1 && matches!(f.kind, FieldKind::Text { .. })
        })
}

/// A table's cells, every row as long as the longest. The first row is the column names.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Grid(pub Vec<Vec<String>>);

impl Grid {
    pub fn rows(&self) -> usize {
        self.0.len()
    }
    pub fn columns(&self) -> usize {
        self.0.first().map_or(0, Vec::len)
    }
}

/// The text of a `rows` value: a list of lines, or one text with a line for each row (an agent
/// may send either).
fn text(rows: Option<&Value>) -> String {
    let all = match rows {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let all = all.replace("\r\n", "\n").replace('\r', "\n");
    if all.contains('\t') && all.contains('"') {
        one_line_cells(&all)
    } else {
        all
    }
}

/// A spreadsheet copies a cell with a line break in it in quotes (`"8 a.m.\nto noon"`, a quote
/// inside doubled). Such a cell is put on one line. Any other quote is part of its cell.
fn one_line_cells(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut at_cell_start = true;
    while let Some(c) = rest.chars().next() {
        if c == '"'
            && at_cell_start
            && let Some((cell, after)) = quoted_cell(&rest[1..])
        {
            out.push_str(&cell);
            rest = after;
            at_cell_start = false;
            continue;
        }
        at_cell_start = matches!(c, '\t' | '\n');
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The cell whose opening quote has just been read, on one line, and what follows it: only one
/// that has a line break in it and ends where a cell can end.
fn quoted_cell(s: &str) -> Option<(String, &str)> {
    let mut from = 0;
    loop {
        let q = from + s[from..].find('"')?;
        if s[from..q].contains('\t') {
            return None;
        }
        let after = &s[q + 1..];
        if after.starts_with('"') {
            from = q + 2;
            continue;
        }
        let cell = &s[..q];
        return ((after.is_empty() || after.starts_with(['\t', '\n'])) && cell.contains('\n'))
            .then(|| (one_line(cell).replace("\"\"", "\""), after));
    }
}

/// A no-break space, wide or narrow, or a word joiner: what keeps "7:15 a.m." on one line.
fn is_joiner(c: char) -> bool {
    matches!(c, '\u{a0}' | '\u{202f}' | '\u{2060}')
}

/// A cell's text on one line, with one space between its words and none at its ends. A no-break
/// space somebody put between two words stays.
fn one_line(cell: &str) -> String {
    cell.split(|c: char| c.is_whitespace() && !is_joiner(c))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c.is_whitespace() || is_joiner(c))
        .to_owned()
}

/// One line's cells, each with its spaces tidied.
fn cells(line: &str) -> Vec<String> {
    let by = if line.contains('\t') { '\t' } else { '|' };
    line.split(by).map(one_line).collect()
}

/// The line under a Markdown table's column names: `---|:---:`.
fn is_rule(row: &[String]) -> bool {
    let mut any = false;
    row.iter().filter(|c| !c.is_empty()).all(|c| {
        any = true;
        let dashes = c.trim_start_matches(':').trim_end_matches(':');
        dashes.len() >= 3 && dashes.bytes().all(|b| b == b'-')
    }) && any
}

/// Reads the `rows` value as a table.
pub fn read(rows: Option<&Value>) -> Grid {
    let mut grid: Vec<Vec<String>> = text(rows)
        .lines()
        .map(cells)
        .filter(|r| r.iter().any(|c| !c.is_empty()) && !is_rule(r))
        .collect();
    let width = grid.iter().map(Vec::len).max().unwrap_or(0);
    for r in &mut grid {
        r.resize(width, String::new());
    }
    let used: Vec<bool> = (0..width)
        .map(|c| grid.iter().any(|r| !r[c].is_empty()))
        .collect();
    if used.contains(&false) {
        for r in &mut grid {
            let mut keep = used.iter();
            r.retain(|_| *keep.next().unwrap_or(&true));
        }
    }
    Grid(grid)
}

/// The table's lines as they are stored: cells with ` | ` between them, or tabs for a row that
/// has a `|` in a cell (only a spreadsheet can have sent one).
pub fn to_lines(grid: &Grid) -> Vec<String> {
    grid.0
        .iter()
        .map(|r| {
            if r.iter().any(|c| c.contains('|')) {
                r.join("\t")
            } else {
                r.join(" | ").trim().to_owned()
            }
        })
        .collect()
}

/// Puts a section's rows in their stored form before they are checked. Anything that is not
/// lines of text is left for the check to name.
pub fn tidy(values: &mut Map<String, Value>) {
    let text = match values.get(ROWS) {
        Some(Value::String(_)) => true,
        Some(Value::Array(a)) => a.iter().all(Value::is_string),
        _ => false,
    };
    if !text {
        return;
    }
    let out: Vec<Value> = to_lines(&read(values.get(ROWS)))
        .into_iter()
        .map(Value::String)
        .collect();
    values.insert(ROWS.to_owned(), Value::Array(out));
}

/// What stops these rows being a table yet, for an editor: `None` for a table, and for no rows
/// at all.
pub fn unfinished(grid: &Grid) -> Option<&'static str> {
    if grid.rows() == 0 {
        None
    } else if grid.columns() < 2 {
        Some(
            "This is one column, and a table needs two or more. Paste the cells from a spreadsheet, \
             or put | between them, like: Annual permit | $75. For one column, use a list.",
        )
    } else if grid.rows() < 2 {
        Some(
            "This is one row, and the first row is the column names. Add a row for each thing in \
             the table under it.",
        )
    } else {
        None
    }
}

/// Checks a table's rows under `path`. A draft may be unfinished (one row or one column so
/// far); a table that is too big for a page is refused at once.
pub fn check(path: &str, values: &Map<String, Value>, errors: &mut Vec<FieldError>, mode: Mode) {
    let at = format!("{path}.{ROWS}");
    let grid = read(values.get(ROWS));
    if mode == Mode::Complete
        && let Some(why) = unfinished(&grid)
    {
        errors.push(FieldError::new(&at, "table", why));
    }
    if grid.rows() > MAX_ROWS {
        errors.push(FieldError::new(
            &at,
            "max_rows",
            format!(
                "The table has {} rows; the most is {MAX_ROWS}. Split it into two tables, or link to the file.",
                grid.rows()
            ),
        ));
    }
    if grid.columns() > MAX_COLUMNS {
        errors.push(FieldError::new(
            &at,
            "max_columns",
            format!(
                "The table has {} columns; the most is {MAX_COLUMNS}. Leave out the ones visitors don't need.",
                grid.columns()
            ),
        ));
    }
    if let Some((r, c, n)) = grid.0.iter().enumerate().find_map(|(r, row)| {
        row.iter()
            .enumerate()
            .map(|(c, cell)| (r, c, cell.chars().count()))
            .find(|x| x.2 > MAX_CELL)
    }) {
        errors.push(FieldError::new(
            &at,
            "max_length",
            format!(
                "Row {}, column {} is {n} characters; the most in one cell is {MAX_CELL}.",
                r + 1,
                c + 1
            ),
        ));
    }
}

/// The number a phone link calls: the digits, with a `+` in front if it was given one.
pub fn tel(phone: &str) -> String {
    phone
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '+')
        .collect()
}

/// Whether some text is a phone number and nothing else: `207-555-0146`, `(207) 555-0146`,
/// `+1 207 555 0146`, or another country's number written with its `+`. Words around the
/// number, an extension or a range of figures make it text, and so do figures that only look
/// like one: no area code or exchange in North America starts with 0 or 1, as parcel and
/// account numbers do.
pub fn is_phone(cell: &str) -> bool {
    let cell = cell.trim();
    if !cell.chars().all(|c| {
        c.is_ascii_digit() || is_joiner(c) || matches!(c, '+' | '-' | '.' | ' ' | '(' | ')')
    }) {
        return false;
    }
    let abroad = cell.starts_with('+');
    if cell.trim_start_matches('+').contains('+') {
        return false;
    }
    let groups: Vec<&str> = cell
        .split(|c: char| !c.is_ascii_digit())
        .filter(|g| !g.is_empty())
        .collect();
    let local = |area: &str, exchange: &str, line: &str| {
        (area.len(), exchange.len(), line.len()) == (3, 3, 4)
            && [area, exchange].iter().all(|g| g.as_bytes()[0] >= b'2')
    };
    match groups.as_slice() {
        [a, b, c] if !abroad => local(a, b, c),
        ["1", a, b, c] => local(a, b, c),
        _ if abroad && groups.first() != Some(&"1") => {
            (8..=15).contains(&groups.iter().map(|g| g.len()).sum::<usize>())
        }
        _ => false,
    }
}

/// Plain text as it is drawn in a table's cell, in a page's details and in a listing's fields:
/// a phone number and nothing else ([`is_phone`]) is a link to call it, and an email address and
/// nothing else a link to write to it (`html::email_link`).
pub fn text_or_link(text: &str) -> String {
    if is_phone(text) {
        format!("<a href=\"tel:{}\">{}</a>", tel(text), escape(text))
    } else if super::validate::valid_email(text) {
        super::html::email_link(text)
    } else {
        escape(text)
    }
}

/// Whether a cell is a number or an amount and nothing else: `12`, `1,250`, `12.5%`, `$75`,
/// `-$1,250.00`. A range, a unit or a word beside the figures makes it text.
fn is_number(cell: &str) -> bool {
    let s = cell.strip_prefix(['-', '\u{2212}']).unwrap_or(cell);
    let s = s.strip_prefix(['$', '€', '£']).unwrap_or(s);
    let s = s.strip_suffix('%').unwrap_or(s);
    let (whole, part) = s.split_once('.').unwrap_or((s, "0"));
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    // Commas only between thousands.
    let mut groups = whole.split(',');
    let first = groups.next().unwrap_or("");
    let rest: Vec<&str> = groups.collect();
    digits(part)
        && digits(first)
        && (rest.is_empty() || first.len() <= 3)
        && rest.iter().all(|g| g.len() == 3 && digits(g))
}

/// The table: its column names, then a row for each line under them. With `row_headers` the
/// first cell of each row names the row. A heading with no words is drawn as an empty cell: a
/// screen reader has nothing to read out for it. Nothing for no rows.
///
/// A stylesheet may stack the rows on a narrow screen: each cell carries its column's name in
/// `data-label`, and the roles are written out, because a browser may stop treating an element
/// drawn another way (`display: block`) as a part of its table. A column of nothing but numbers
/// and amounts ([`is_number`]) has the class `num`, to line them up at the right.
pub fn html(grid: &Grid, row_headers: bool) -> String {
    let Some((names, rows)) = grid.0.split_first() else {
        return String::new();
    };
    let mut out = String::from(
        "<div class=\"table-wrap\"><table role=\"table\">\n<thead role=\"rowgroup\"><tr role=\"row\">",
    );
    let num: Vec<&str> = (0..names.len())
        .map(|c| {
            let mut filled = rows.iter().map(|r| r[c].as_str()).filter(|x| !x.is_empty());
            // At least one, and every one.
            let numbers = filled.next().is_some_and(is_number) && filled.all(is_number);
            if numbers { " class=\"num\"" } else { "" }
        })
        .collect();
    for (n, num) in names.iter().zip(&num) {
        if n.is_empty() {
            out.push_str("<td role=\"cell\"></td>");
        } else {
            out.push_str(&format!(
                "<th scope=\"col\" role=\"columnheader\"{num}>{}</th>",
                escape(n)
            ));
        }
    }
    out.push_str("</tr></thead>\n<tbody role=\"rowgroup\">");
    for (r, row) in rows.iter().enumerate() {
        out.push_str(if r == 0 { "" } else { "\n" });
        out.push_str("<tr role=\"row\">");
        for (c, cell) in row.iter().enumerate() {
            let label = match names.get(c) {
                Some(n) if !n.is_empty() => format!(" data-label=\"{}\"", escape(n)),
                _ => String::new(),
            };
            let (words, num) = (text_or_link(cell), num[c]);
            out.push_str(&if c == 0 && row_headers && !cell.is_empty() {
                format!("<th scope=\"row\" role=\"rowheader\"{num}{label}>{words}</th>")
            } else {
                format!("<td role=\"cell\"{num}{label}>{words}</td>")
            });
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody>\n</table></div>\n");
    out
}

/// "3 rows, 2 columns" (the column names are not a row), or what the table still needs: the
/// editors' line about it.
#[cfg(feature = "manage")]
pub fn note(values: &Map<String, Value>) -> String {
    let grid = read(values.get(ROWS));
    if grid.rows() == 0 {
        return "Empty".into();
    }
    if grid.columns() < 2 {
        return "One column: a table needs two".into();
    }
    if grid.rows() < 2 {
        return "Only the column names so far".into();
    }
    format!(
        "{}, {}",
        crate::fmt::count(grid.rows() as i64 - 1, "row", "rows"),
        crate::fmt::count(grid.columns() as i64, "column", "columns")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn grid(rows: Value) -> Vec<Vec<String>> {
        read(Some(&rows)).0
    }

    fn errors(rows: Value, mode: Mode) -> Vec<(String, &'static str, String)> {
        let mut values = Map::new();
        values.insert(ROWS.into(), rows);
        tidy(&mut values);
        let mut e = Vec::new();
        check("sections[0].values", &values, &mut e, mode);
        e.into_iter().map(|e| (e.path, e.code, e.message)).collect()
    }

    #[test]
    fn a_no_break_space_stays_inside_a_cell() {
        let read = |s: &str| read(Some(&json!(s))).0;
        // Spaces and tabs around it are tidied, and none is left at a cell's ends.
        assert_eq!(
            read(
                "Leaves |  Boat \u{a0}\n 7:15\u{a0}a.m.  |\u{a0} the   Swift\u{202f}II\u{2060}\n\u{a0} | \u{202f}"
            ),
            [
                ["Leaves", "Boat"],
                ["7:15\u{a0}a.m.", "the Swift\u{202f}II"]
            ]
        );
        // In a spreadsheet's cell of two lines, too.
        assert_eq!(
            read("Leaves\tBoat\n\"7:15\u{a0}a.m.\n or  later\"\tSwift"),
            [["Leaves", "Boat"], ["7:15\u{a0}a.m. or later", "Swift"]]
        );
        // Stored as read, and drawn as stored.
        let grid = Grid(read(
            "Leaves | Call\n7:15\u{a0}a.m. | 207\u{a0}555\u{a0}0146",
        ));
        assert_eq!(
            to_lines(&grid)[1],
            "7:15\u{a0}a.m. | 207\u{a0}555\u{a0}0146"
        );
        let html = html(&grid, false);
        assert!(html.contains(">7:15\u{a0}a.m.</td>"), "{html}");
        assert!(
            html.contains("<a href=\"tel:2075550146\">207\u{a0}555\u{a0}0146</a>"),
            "{html}"
        );
        // An amount is a number with a no-break space at its end, as with any space.
        let html = super::html(
            &Grid(read("Item | Fee\nTag | $75\u{a0}\nMooring | $1,250")),
            false,
        );
        assert_eq!(html.matches("class=\"num\"").count(), 3, "{html}");
    }

    #[test]
    fn cells_are_split_at_tabs_or_bars() {
        let want = vec![vec!["Item", "Amount"], vec!["Annual permit", "$75"]];
        assert_eq!(grid(json!(["Item\tAmount", "Annual permit\t$75"])), want);
        assert_eq!(
            grid(json!(["Item | Amount", "  Annual   permit|$75 "])),
            want
        );
        // One text, and lines within a line, are rows too.
        assert_eq!(grid(json!("Item\tAmount\r\nAnnual permit\t$75\r\n")), want);
        assert_eq!(grid(json!(["Item | Amount\nAnnual permit | $75"])), want);
        // A line with tabs is a spreadsheet's: a bar in it belongs to its cell.
        assert_eq!(
            grid(json!(["When\tOpen", "Weekdays\t8 | 9 a.m."])),
            vec![vec!["When", "Open"], vec!["Weekdays", "8 | 9 a.m."]]
        );
    }

    #[test]
    fn what_pasting_leaves_behind_is_tidied() {
        // Ragged rows are filled, whichever is the longest.
        assert_eq!(
            grid(json!(["A | B | C", "1", "1 | 2 | 3 | 4"])),
            vec![
                vec!["A", "B", "C", ""],
                vec!["1", "", "", ""],
                vec!["1", "2", "3", "4"]
            ]
        );
        // Blank lines and columns nobody filled in go; a Markdown table is read as one.
        assert_eq!(
            grid(json!([
                "| Item | Amount |",
                "|:---|---:|",
                "",
                "| Annual permit | $75 |",
                " \t \t "
            ])),
            vec![vec!["Item", "Amount"], vec!["Annual permit", "$75"]]
        );
        // The empty corner of a table with names on two sides stays.
        assert_eq!(
            grid(json!(["\tResident\tVisitor", "Launch\t$5\t$10"])),
            vec![vec!["", "Resident", "Visitor"], vec!["Launch", "$5", "$10"]]
        );
        // A dash in a cell is not a Markdown line.
        assert_eq!(grid(json!(["A | B", "- | --"])).len(), 2);
        assert_eq!(read(None), Grid::default());
        assert_eq!(read(Some(&json!(7))), Grid::default());
    }

    #[test]
    fn a_cell_with_a_line_break_is_one_cell() {
        // What Excel puts on the clipboard for a cell typed on two lines.
        assert_eq!(
            grid(json!(
                "Day\tOpen\nTuesday\t\"8 a.m.\n\nto \"\"noon\"\"\"\n\"Saturday\nonly\"\t9"
            )),
            vec![
                vec!["Day", "Open"],
                vec!["Tuesday", "8 a.m. to \"noon\""],
                vec!["Saturday only", "9"]
            ]
        );
        // The same text as a list of lines, as a form sends it.
        assert_eq!(
            grid(json!(["Day\tOpen", "Tuesday\t\"8 a.m.", "to noon\""]))[1],
            ["Tuesday", "8 a.m. to noon"]
        );
        // Quotes that are the cell's own stay.
        assert_eq!(
            grid(json!([
                "\"Old\" rate\t$5",
                "\"Quoted\"\t5\" pipe",
                "\"Open\t$6",
                "a\tb\""
            ])),
            vec![
                vec!["\"Old\" rate", "$5"],
                vec!["\"Quoted\"", "5\" pipe"],
                vec!["\"Open", "$6"],
                vec!["a", "b\""]
            ]
        );
    }

    #[test]
    fn rows_are_stored_one_way_and_read_back_the_same() {
        for (given, kept) in [
            (
                json!("Item\tAmount\nAnnual  permit\t$75"),
                json!(["Item | Amount", "Annual permit | $75"]),
            ),
            (
                json!(["\tResident\tVisitor", "Launch\t$5"]),
                json!(["| Resident | Visitor", "Launch | $5 |"]),
            ),
            (
                json!(["When\tOpen", "Weekdays\t8|9"]),
                json!(["When | Open", "Weekdays\t8|9"]),
            ),
            (json!([" ", ""]), json!([])),
        ] {
            let mut v = Map::new();
            v.insert(ROWS.into(), given.clone());
            tidy(&mut v);
            assert_eq!(v[ROWS], kept);
            assert_eq!(read(v.get(ROWS)), read(Some(&given)), "nothing lost");
            let once = v.clone();
            tidy(&mut v);
            assert_eq!(v, once, "the stored form is a fixed point");
        }
        // Not text: left as it is, for the check to name.
        let mut v = Map::new();
        v.insert(ROWS.into(), json!([["Item", "Amount"]]));
        tidy(&mut v);
        assert_eq!(v[ROWS], json!([["Item", "Amount"]]));
    }

    #[test]
    fn one_row_or_one_column_is_not_a_table() {
        let one_column = errors(json!(["Item", "Annual permit"]), Mode::Complete);
        assert_eq!(one_column.len(), 1);
        assert_eq!(one_column[0].0, "sections[0].values.rows");
        assert!(one_column[0].2.contains("one column"), "{one_column:?}");
        assert!(one_column[0].2.contains("put | between"), "{one_column:?}");
        let one_row = errors(json!(["Item | Amount"]), Mode::Complete);
        assert_eq!(one_row.len(), 1);
        assert!(one_row[0].2.contains("one row"), "{one_row:?}");
        // While it is being written it may be either.
        assert!(errors(json!(["Item"]), Mode::Draft).is_empty());
        assert!(errors(json!(["Item | Amount"]), Mode::Draft).is_empty());
        assert!(errors(json!(["Item | Amount", "Permit | $75"]), Mode::Complete).is_empty());
    }

    #[test]
    fn a_table_has_limits() {
        let rows: Vec<String> = (0..=MAX_ROWS).map(|i| format!("{i} | x")).collect();
        assert!(errors(json!(rows[1..]), Mode::Draft).is_empty());
        assert_eq!(errors(json!(rows), Mode::Draft)[0].1, "max_rows");
        let wide = ["x"; MAX_COLUMNS].join(" | ");
        assert!(errors(json!([wide, wide]), Mode::Draft).is_empty());
        let wider = format!("{wide} | x");
        assert_eq!(
            errors(json!([wide, wider]), Mode::Draft)[0].1,
            "max_columns"
        );
        let full = "é".repeat(MAX_CELL);
        assert!(errors(json!([format!("a | {full}"), "b | c"]), Mode::Draft).is_empty());
        let e = errors(json!(["a | b", format!("c | {full}é")]), Mode::Draft);
        assert_eq!(e[0].1, "max_length");
        assert!(e[0].2.starts_with("Row 2, column 2 is 301"), "{e:?}");
    }

    #[test]
    fn the_table_is_drawn() {
        let g = read(Some(&json!(["Item | Amount", "Annual permit | $75"])));
        assert_eq!(
            html(&g, true),
            "<div class=\"table-wrap\"><table role=\"table\">\n\
             <thead role=\"rowgroup\"><tr role=\"row\">\
             <th scope=\"col\" role=\"columnheader\">Item</th>\
             <th scope=\"col\" role=\"columnheader\" class=\"num\">Amount</th></tr></thead>\n\
             <tbody role=\"rowgroup\"><tr role=\"row\">\
             <th scope=\"row\" role=\"rowheader\" data-label=\"Item\">Annual permit</th>\
             <td role=\"cell\" class=\"num\" data-label=\"Amount\">$75</td></tr></tbody>\n\
             </table></div>\n"
        );
        assert!(html(&g, false).contains(
            "<tr role=\"row\"><td role=\"cell\" data-label=\"Item\">Annual permit</td>\
             <td role=\"cell\" class=\"num\" data-label=\"Amount\">$75</td></tr>"
        ));
        assert_eq!(html(&Grid::default(), true), "");
    }

    #[test]
    fn a_column_of_numbers_is_marked() {
        for yes in [
            "0",
            "12",
            "1,250",
            "1250",
            "12.5%",
            "$75",
            "$0",
            "-$1,250.00",
            "\u{2212}3",
            "£5",
            "€1,000,000",
        ] {
            assert!(is_number(yes), "{yes}");
        }
        for no in [
            "",
            "$",
            "%",
            "free",
            "$5 to $10",
            "8-12",
            "1,25",
            "12,50",
            "1,2500",
            "1.",
            ".5",
            "5 ft",
            "$5/day",
            "207-555-0146",
            "2027-01-04",
            "9:40",
            "1.2.3",
            "--5",
        ] {
            assert!(!is_number(no), "{no}");
        }
        let g = read(Some(&json!([
            "Item | Fee | Due | Notes",
            "Permit | $75 | March 15 |",
            "Late fee | | 30 |",
            "Launch | 1,250 | 60 |  "
        ])));
        // `Notes` has nothing in it: named, but no numbers.
        let h = html(&g, true);
        assert!(h.contains("class=\"num\">Fee</th>"), "{h}");
        assert!(h.contains("<td role=\"cell\" class=\"num\" data-label=\"Fee\"></td>"));
        assert_eq!(
            h.matches("class=\"num\"").count(),
            4,
            "one column of four: {h}"
        );
        assert!(h.contains("role=\"columnheader\">Due</th>"));
        assert!(h.contains("role=\"columnheader\">Notes</th>"));
    }

    #[test]
    fn cells_are_text() {
        let g = read(Some(&json!([
            "<b>Item</b> | \"Amount\"",
            "<script>alert(1)</script> | <a href=\"javascript:x\">y</a>"
        ])));
        let h = html(&g, true);
        assert!(
            !h.contains("<b>") && !h.contains("<script") && !h.contains("<a "),
            "{h}"
        );
        assert!(h.contains("role=\"columnheader\">&lt;b&gt;Item&lt;/b&gt;</th>"));
        assert!(h.contains("data-label=\"&quot;Amount&quot;\""), "{h}");
    }

    #[test]
    fn empty_headings_are_plain_cells() {
        let g = read(Some(&json!(["| Resident", "| $5", "Launch | $6"])));
        let h = html(&g, true);
        assert!(h.contains(
            "<tr role=\"row\"><td role=\"cell\"></td>\
             <th scope=\"col\" role=\"columnheader\" class=\"num\">Resident</th></tr></thead>"
        ));
        assert!(h.contains(
            "<tr role=\"row\"><td role=\"cell\"></td><td role=\"cell\" class=\"num\" data-label=\"Resident\">$5</td></tr>"
        ));
        assert!(
            h.contains("<th scope=\"row\" role=\"rowheader\">Launch</th>"),
            "{h}"
        );
        assert!(!h.contains("></th>"), "{h}");
    }

    #[test]
    fn phone_numbers_are_links() {
        for yes in [
            "207-555-0146",
            "(207) 555-0146",
            "207.555.0146",
            "1-207-555-0146",
            "+1 207 555 0146",
            "+44 20 7946 0958",
        ] {
            assert!(is_phone(yes), "{yes}");
        }
        for no in [
            "$75",
            "2027-2028",
            "2027-01-04",
            "04553-1234",
            "555-0146",
            "8-12",
            "207-555-0146 ext. 4",
            "Call 207-555-0146",
            "9-207-555-0146",
            "123-456-7890",
            "207-055-0146",
            "+1 012 555 0146",
            "2075550146",
            "+1+2",
            "",
        ] {
            assert!(!is_phone(no), "{no}");
        }
        let g = read(Some(&json!(["Office | Phone", "Harbor | (207) 555-0146"])));
        assert!(
            html(&g, true).contains(
                "data-label=\"Phone\"><a href=\"tel:2075550146\">(207) 555-0146</a></td>"
            )
        );
    }
}
