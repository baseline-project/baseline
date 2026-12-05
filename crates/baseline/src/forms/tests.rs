use super::*;

fn q(id: &str, kind: Kind, label: &str, required: bool) -> Question {
    Question {
        id: id.into(),
        kind,
        label: label.into(),
        help: String::new(),
        required,
        options: if kind.has_options() {
            vec!["Yes".into(), "No".into()]
        } else {
            Vec::new()
        },
        max_mb: (kind == Kind::File).then_some(1),
        show_if: None,
    }
}

fn pothole() -> Form {
    let mut blocking = q("blocking", Kind::Single, "Is it blocking traffic?", true);
    blocking.options = vec!["Yes".into(), "No".into()];
    let mut lane = q("lane", Kind::ShortText, "Which lane?", true);
    lane.show_if = Some(Rule {
        question: "blocking".into(),
        equals: "Yes".into(),
    });
    let mut cones = q("cones", Kind::Checkbox, "Cones are out", false);
    cones.show_if = Some(Rule {
        question: "lane".into(),
        equals: "left".into(),
    });
    Form {
        id: Uuid::now_v7(),
        machine_name: "report_a_pothole".into(),
        label: "Report a pothole".into(),
        status: Status::Published,
        questions: vec![
            q("where", Kind::ShortText, "Where is it?", true),
            q("email", Kind::Email, "Your email", false),
            blocking,
            lane,
            cones,
            q("photo", Kind::File, "Photo", false),
        ],
        ..Form::default()
    }
}

fn entry(pairs: &[(&str, &str)]) -> Entry {
    Entry {
        values: pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        files: Vec::new(),
    }
}

#[test]
fn rules_show_and_hide_in_a_chain() {
    let f = pothole();
    let e = entry(&[("blocking", "No"), ("lane", "left")]);
    assert_eq!(shown(&f, &e), vec![true, true, true, false, false, true]);
    let e = entry(&[("blocking", "Yes"), ("lane", " LEFT ")]);
    assert_eq!(shown(&f, &e), vec![true, true, true, true, true, true]);
}

#[test]
fn hidden_questions_are_not_required_or_kept() {
    let f = pothole();
    let e = entry(&[("where", "Main St"), ("blocking", "No"), ("lane", "x")]);
    let c = validate(&f, &e).ok().unwrap();
    assert_eq!(c.answers.get("where").unwrap(), "Main St");
    assert!(c.answers.get("lane").is_none());
    let e = entry(&[("where", "Main St"), ("blocking", "Yes")]);
    let errs = validate(&f, &e).err().unwrap();
    assert_eq!(errs.len(), 1);
    assert_eq!(errs[0].0, "lane");
}

#[test]
fn a_rule_can_ask_for_any_answer() {
    let mut f = pothole();
    f.questions[4].show_if = Some(Rule {
        question: "where".into(),
        equals: String::new(),
    });
    assert!(check(&f).is_ok());
    assert!(!shown(&f, &entry(&[("where", " ")]))[4]);
    assert!(shown(&f, &entry(&[("where", "Main St")]))[4]);
}

#[test]
fn answers_are_checked() {
    let f = pothole();
    let e = entry(&[("where", ""), ("email", "nope"), ("blocking", "Maybe")]);
    let errs = validate(&f, &e).err().unwrap();
    let ids: Vec<&str> = errs.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(ids, vec!["where", "email", "blocking"]);
    assert!(errs[0].1.contains("Where is it?"));
}

#[test]
fn files_are_sniffed_and_sized() {
    let f = pothole();
    let mut e = entry(&[("where", "x"), ("blocking", "No")]);
    e.files.push(Upload {
        name: "photo".into(),
        filename: "a.html".into(),
        bytes: axum::body::Bytes::from_static(b"<html>"),
    });
    let errs = validate(&f, &e).err().unwrap();
    assert_eq!(errs[0].0, "photo");
    e.files[0].bytes = axum::body::Bytes::from(vec![0u8; 2_000_001]);
    assert!(validate(&f, &e).err().unwrap()[0].1.contains("1 MB"));
    e.files[0].bytes = axum::body::Bytes::from_static(b"%PDF-1.7 hello");
    let c = validate(&f, &e).ok().unwrap();
    assert_eq!(c.files.len(), 1);
    assert_eq!(c.files[0].2.ext, "pdf");
}

#[test]
fn definitions_are_checked() {
    let mut f = pothole();
    assert!(check(&f).is_ok());
    f.questions[3].show_if = Some(Rule {
        question: "photo".into(),
        equals: "x".into(),
    });
    let e = check(&f).unwrap_err();
    assert!(e.errors.iter().any(|x| x.path == "questions[3].show_if"));
    let mut f = pothole();
    f.store = false;
    f.email_to = vec!["clerk@example.org".into(), "bad".into()];
    let e = check(&f).unwrap_err();
    let paths: Vec<&str> = e.errors.iter().map(|x| x.path.as_str()).collect();
    assert!(paths.contains(&"store"), "{paths:?}");
    assert!(paths.contains(&"email_to[1]"), "{paths:?}");
}

#[test]
fn references_round_trip() {
    let id = Uuid::parse_str("01938a00-0000-7000-8000-00007f3a2c9d").unwrap();
    assert_eq!(reference(id), "7F3A-2C9D");
    assert_eq!(reference_hex("7f3a-2c9d").as_deref(), Some("7f3a2c9d"));
    assert_eq!(reference_hex("7F3A2C9D").as_deref(), Some("7f3a2c9d"));
    assert_eq!(reference_hex("pothole"), None);
    assert_eq!(days_words(730), "2 years");
    assert_eq!(days_words(90), "90 days");
}

#[test]
fn destinations_read_well() {
    let mut f = Form::default();
    assert_eq!(f.destination(), "Saved here only");
    f.email_to = vec!["inspections@example.org".into()];
    assert_eq!(
        f.destination(),
        "Email to inspections@example.org, and saved here"
    );
    f.store = false;
    assert_eq!(f.destination(), "Email to inspections@example.org only");
}
