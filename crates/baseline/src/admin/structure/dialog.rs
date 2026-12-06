//! Dialogs drawn over a page, with the page behind made `inert` (`_dialog.html`): choosing a
//! field kind (S03), choosing an icon, confirming a destructive change (X04), and naming a new
//! workflow (S17).

/// A hidden form value carried by a dialog.
pub type Hidden = Vec<(String, String)>;

pub enum Dialog {
    Kinds(Kinds),
    Icons(Icons),
    Confirm(Confirm),
    Name(NameDialog),
}

/// Name something new (S17 "New workflow"), with an optional choice to start from.
pub struct NameDialog {
    pub title: String,
    pub action: String,
    pub value: String,
    pub error: String,
    pub help: String,
    /// A select under the name; empty for none.
    pub choices: Vec<baseline_ui::Choice>,
    pub choices_label: String,
    pub button: String,
    pub cancel: String,
}

/// S03: choose a field kind, shown with examples; searchable by GET.
pub struct Kinds {
    pub title: String,
    /// Where the search goes (this dialog again).
    pub search_action: String,
    /// Where "Add … field" goes, with `kind`.
    pub continue_action: String,
    pub q: String,
    pub rows: Vec<KindRow>,
    pub button: String,
    pub cancel: String,
    pub error: String,
}

pub struct KindRow {
    pub code: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
    pub example: &'static str,
    pub selected: bool,
}

/// Choose a Lucide icon (S02 "Change"); searchable by GET.
pub struct Icons {
    pub title: String,
    pub search_action: String,
    pub save_action: String,
    pub q: String,
    pub picker: super::icons::Picker,
    pub cancel: String,
}

/// X04: says exactly what will be lost. `blocked` when it cannot go ahead (only Cancel).
pub struct Confirm {
    pub title: String,
    pub lead: String,
    pub items: Vec<String>,
    pub paragraphs: Vec<String>,
    pub action: String,
    pub hidden: Hidden,
    pub button: String,
    pub cancel: String,
    pub blocked: bool,
    /// Pages to go to instead (label, href), under the lead: "News" for a type in the way.
    pub links: Vec<(String, String)>,
}
