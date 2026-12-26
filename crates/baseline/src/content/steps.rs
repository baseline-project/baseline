//! The steps of a Steps section. A step is text; one with a line break in it has a title, its
//! first line:
//!
//! ```text
//! Prepare your application
//! Use the checklist to gather your vessel details.
//! ```
//!
//! The admin form has one box for every step, a line for each ([`to_box`]). There a step's
//! second line starts with a space, so it is read back as part of the step above it
//! ([`from_box`]) and not as a step of its own.

use super::html::escape;
use super::schema::{FieldDef, FieldKind};
use serde_json::Value;

/// The section type's machine name, and its field.
pub const TYPE: &str = "steps";
pub const FIELD: &str = "steps";

/// Whether a section type is Baseline's Steps.
pub fn is_steps(section_type: &str, fields: &[FieldDef]) -> bool {
    section_type == TYPE
        && fields.iter().any(|f| {
            f.name == FIELD && f.cardinality != 1 && matches!(f.kind, FieldKind::Text { .. })
        })
}

/// One step, as the inside of its `<li>`. Without a line break it is its text and nothing else.
pub fn html(step: &str) -> String {
    match step.trim().split_once('\n') {
        Some((title, rest)) => {
            let words: Vec<&str> = rest.split_whitespace().collect();
            format!(
                "<strong class=\"step-title\">{}</strong> {}",
                escape(title.trim()),
                escape(&words.join(" "))
            )
        }
        None => escape(step),
    }
}

/// The steps as the form shows them: a line for each, and under a title its text, indented.
pub fn to_box(steps: Option<&Value>) -> String {
    let mut out: Vec<String> = Vec::new();
    for s in steps
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        for (i, line) in s.trim().lines().enumerate() {
            let line = line.trim();
            if i == 0 {
                out.push(line.to_owned());
            } else if !line.is_empty() {
                out.push(format!("  {line}"));
            }
        }
    }
    out.join("\n")
}

/// The steps in the form's box: a line for each, and an indented line joins the step above it.
/// Indented as the first line is does not count, so a list pasted with its indents is one step
/// a line.
pub fn from_box(text: &str) -> Vec<String> {
    let indent = |l: &str| l.chars().take_while(|c| c.is_whitespace()).count();
    let mut out: Vec<String> = Vec::new();
    let mut first = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let words = line.trim();
        match out.last_mut() {
            None => {
                first = indent(line);
                out.push(words.to_owned());
            }
            Some(step) if indent(line) > first => {
                step.push('\n');
                step.push_str(words);
            }
            _ => out.push(words.to_owned()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_line_break_makes_a_title() {
        assert_eq!(
            html("Fill in & sign the form."),
            "Fill in &amp; sign the form."
        );
        assert_eq!(html(" as it was "), " as it was ");
        assert_eq!(
            html("Prepare <it>\nUse the checklist\r\n  to gather your details."),
            "<strong class=\"step-title\">Prepare &lt;it&gt;</strong> Use the checklist to gather your details."
        );
        // Nothing under the first line, or nothing before the second: no title.
        assert_eq!(html("Just this\n "), "Just this\n ");
        assert_eq!(html("\nJust this"), "\nJust this");
    }

    #[test]
    fn the_form_keeps_a_steps_lines_together() {
        let steps = json!([
            "Find the service.",
            "Prepare\nUse the checklist.\nBring it.",
            "Pay"
        ]);
        let text = to_box(Some(&steps));
        assert_eq!(
            text,
            "Find the service.\nPrepare\n  Use the checklist.\n  Bring it.\nPay"
        );
        assert_eq!(json!(from_box(&text)), steps);
        assert_eq!(
            from_box("One\r\n\r\nTwo\r\n  more\r\n"),
            ["One", "Two\nmore"]
        );
        // Pasted with an indent of its own.
        assert_eq!(
            from_box("  One\n  Two\n    more\nThree"),
            ["One", "Two\nmore", "Three"]
        );
        assert!(from_box(" \n").is_empty());
        assert_eq!(to_box(None), "");
    }
}
