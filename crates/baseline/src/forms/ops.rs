//! Form operations (`super::api`), for agents.
use crate::auth::permissions::{FORMS_CHANGE, FORMS_SUBMISSIONS_VIEW};
use crate::manifest::Method;
use crate::mcp::registry::{Effect, Op, array, boolean, integer, obj, one_of, string, uuid};
use serde_json::{Value, json};

fn definition() -> Value {
    json!({
        "label": string("The form's name, e.g. Report a pothole"),
        "machine_name": string("Lower case letters, digits and underscores (made from the label when left out)"),
        "status": one_of("Draft forms show nothing on pages", &["draft", "published"]),
        "questions": array(
            "In order. Each: {id?: short lower-case id (kept when changing a form), kind: short_text | \
             long_text | email | phone | number | date | single | multiple | checkbox | file, label, \
             help?, required?, options?: [choices, for single and multiple], max_mb?: 1-25 (file), \
             show_if?: {question: id of an earlier question, equals: the answer that shows this one; \
             \"yes\" or \"no\" for a checkbox}}",
            json!({"type": "object"}),
        ),
        "confirmation": string("What people see after sending. Blank lines start new paragraphs."),
        "submit_label": string("The send button's words (default Send)"),
        "email_to": array("Addresses each answer is emailed to (by a background job)", json!({"type": "string"})),
        "store": boolean("Keep answers to read under Forms (required for file questions)"),
        "keep_days": integer("Days to keep answers; leave out for the site's setting, which is also the most"),
        "spam_check": boolean("The hidden honeypot field and the too-fast check (default true)"),
    })
}

fn named(extra: Value, required: &[&str]) -> Value {
    let mut p = json!({"name": string("The form's machine name, e.g. report_a_pothole")});
    if let Value::Object(m) = extra {
        for (k, v) in m {
            p[k] = v;
        }
    }
    let mut req = vec!["name"];
    req.extend_from_slice(required);
    obj(p, &req)
}

pub const OPS: &[Op] = &[
    Op {
        name: "forms.list",
        title: "List forms",
        description: "Every form with its status, where answers go and how many answers it has (new and total).",
        path: "/api/v1/forms",
        ..Op::GET
    },
    Op {
        name: "forms.create",
        title: "Create a form",
        description: "Saves a form. Show it on a page with a Form section whose form is the machine name.",
        path: "/api/v1/forms",
        permission: Some(FORMS_CHANGE),
        input: || obj(definition(), &["label"]),
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "forms.get",
        title: "Get a form",
        description: "One form's definition and counts.",
        path: "/api/v1/forms/{name}",
        input: || named(json!({}), &[]),
        ..Op::GET
    },
    Op {
        name: "forms.update",
        title: "Change a form",
        description: "Replaces a form's definition. Pages showing it are rebuilt. Keep question ids to keep their answers lined up.",
        method: Method::Put,
        path: "/api/v1/forms/{name}",
        permission: Some(FORMS_CHANGE),
        input: || {
            let mut d = definition();
            d.as_object_mut().map(|m| m.remove("machine_name"));
            named(d, &["label"])
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "forms.delete",
        title: "Delete a form",
        description: "Deletes a form and every answer sent with it. Form sections that name it show nothing.",
        method: Method::Delete,
        path: "/api/v1/forms/{name}",
        permission: Some(FORMS_CHANGE),
        input: || named(json!({}), &[]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "forms.submissions.list",
        title: "List answers",
        description: "What people sent with a form, newest first, 25 at a time. Pass next_before from one page to get the next. Answers can hold personal details: use them only for the task at hand.",
        path: "/api/v1/forms/{name}/submissions",
        permission: Some(FORMS_SUBMISSIONS_VIEW),
        input: || {
            named(
                json!({"before": uuid("Continue after this submission id (next_before)"),
                       "limit": integer("How many, 1 to 100 (default 25)")}),
                &[],
            )
        },
        ..Op::GET
    },
    Op {
        name: "forms.submissions.get",
        title: "Read an answer",
        description: "One submission, question by question. Reading it marks it read for people too.",
        path: "/api/v1/forms/{name}/submissions/{id}",
        permission: Some(FORMS_SUBMISSIONS_VIEW),
        input: || named(json!({"id": string("The submission's id")}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "forms.submissions.delete",
        title: "Delete an answer",
        description: "Deletes one submission and its files.",
        method: Method::Delete,
        path: "/api/v1/forms/{name}/submissions/{id}",
        permission: Some(FORMS_SUBMISSIONS_VIEW),
        input: || named(json!({"id": string("The submission's id")}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
];
