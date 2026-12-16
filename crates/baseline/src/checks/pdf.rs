//! The PDF check (R08): reads each PDF in the media library with `lopdf` (pure Rust) and
//! records what makes it hard to use with assistive technology.
//!
//! What it can tell, from the file's structure:
//!
//! | Check | How |
//! |---|---|
//! | Readable text | a page uses fonts and draws text (`Tj`/`TJ`); a page of images and no text is a scan |
//! | Tags | `/MarkInfo /Marked true` and a `/StructTreeRoot` in the catalog |
//! | Images described | every `/Figure` in the structure tree has `/Alt` (first 2,000 elements) |
//! | Title | a `/Title` in the document info, or `dc:title` in its XMP metadata |
//! | Language | `/Lang` in the catalog |
//! | Form labels | every form field (`/AcroForm /Fields`, with kids) has a `/TU` name |
//!
//! What it cannot tell: whether the tags are in a sensible reading order, whether the alt text
//! says anything useful, colour contrast, table headers, or whether text drawn as text is
//! real words (some scans carry an invisible OCR layer, which passes). Those need a person, or
//! a full validator such as veraPDF. Encrypted files are reported as damaged.
use crate::checks::activity::{self, Level};
use crate::jobs::Handlers;
use lopdf::{Document, Object};
use sqlx::PgPool;
use uuid::Uuid;

pub const JOB_ALL: &str = "pdf.check_all";

pub fn handlers(h: Handlers) -> Handlers {
    h.on(JOB_ALL, |db, _| {
        Box::pin(async move {
            check_all(&db).await?;
            Ok(())
        })
    })
}

/// What the check found in one file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Findings {
    pub pages: i32,
    pub tagged: bool,
    pub has_title: bool,
    pub has_lang: bool,
    pub has_text: bool,
    pub has_images: bool,
    pub figures_without_alt: i32,
    pub form_fields: i32,
    pub unlabeled_fields: i32,
}

impl Findings {
    /// The result word R08 groups by, and what is wrong in words, worst first.
    pub fn verdict(&self) -> (&'static str, Vec<String>) {
        let mut problems = Vec::new();
        if !self.has_text {
            problems.push(if self.has_images {
                "Scanned image, no readable text".to_string()
            } else {
                "No readable text".to_string()
            });
        }
        if self.unlabeled_fields > 0 {
            problems.push("Form fields have no labels".into());
        }
        if !self.tagged {
            problems.push("No tags. Reading order unclear".into());
        }
        if self.figures_without_alt > 0 {
            problems.push(format!(
                "{} without a text description",
                if self.figures_without_alt == 1 {
                    "1 image".to_string()
                } else {
                    format!("{} images", self.figures_without_alt)
                }
            ));
        }
        match (self.has_title, self.has_lang) {
            (false, false) => problems.push("No document title or language".into()),
            (false, true) => problems.push("No document title".into()),
            (true, false) => problems.push("No document language".into()),
            _ => {}
        }
        let result = if !self.has_text {
            "cannot_read"
        } else if self.unlabeled_fields > 0 {
            "cannot_fill"
        } else if !problems.is_empty() {
            "hard_to_follow"
        } else {
            "ok"
        };
        (result, problems)
    }
}

/// The words for a result.
pub fn result_words(r: &str) -> &'static str {
    match r {
        "cannot_read" => "Cannot be read",
        "cannot_fill" => "Cannot be filled in",
        "hard_to_follow" => "Hard to follow",
        "damaged" => "File is damaged",
        "missing" => "File is missing",
        _ => "Passes",
    }
}

fn deref<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a Object> {
    doc.dereference(o).ok().map(|(_, o)| o)
}

fn dict_get<'a>(doc: &'a Document, d: &'a lopdf::Dictionary, key: &[u8]) -> Option<&'a Object> {
    d.get(key).ok().and_then(|o| deref(doc, o))
}

fn as_dict(o: &Object) -> Option<&lopdf::Dictionary> {
    match o {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

fn nonempty_string(o: Option<&Object>) -> bool {
    matches!(o, Some(Object::String(s, _)) if s.iter().any(|b| !b.is_ascii_whitespace() && *b != 0 && *b != 0xfe && *b != 0xff))
}

/// Reads a PDF. `Err` when it cannot be opened (damaged or encrypted).
pub fn inspect(bytes: &[u8]) -> Result<Findings, String> {
    let doc = Document::load_mem(bytes).map_err(|e| e.to_string())?;
    if doc.is_encrypted() {
        return Err("encrypted".into());
    }
    let mut f = Findings::default();
    let pages = doc.get_pages();
    f.pages = pages.len() as i32;
    let catalog = doc.catalog().map_err(|e| e.to_string())?;
    let marked = dict_get(&doc, catalog, b"MarkInfo")
        .and_then(as_dict)
        .and_then(|m| dict_get(&doc, m, b"Marked"))
        .is_some_and(|o| matches!(o, Object::Boolean(true)));
    let tree = dict_get(&doc, catalog, b"StructTreeRoot").and_then(as_dict);
    f.tagged = marked && tree.is_some();
    f.has_lang = nonempty_string(dict_get(&doc, catalog, b"Lang"));
    let info_title = doc
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|o| deref(&doc, o))
        .and_then(as_dict)
        .and_then(|i| dict_get(&doc, i, b"Title"));
    let xmp_title = dict_get(&doc, catalog, b"Metadata").is_some_and(|o| match o {
        Object::Stream(s) => {
            let c = s
                .decompressed_content()
                .unwrap_or_else(|_| s.content.clone());
            let t = String::from_utf8_lossy(&c);
            t.contains("<dc:title>") && !t.contains("<rdf:li xml:lang=\"x-default\"/>")
        }
        _ => false,
    });
    f.has_title = nonempty_string(info_title) || xmp_title;
    // Text and images on the first pages (a scan is a scan throughout).
    for (_, page) in pages.iter().take(5) {
        let fonts = doc
            .get_page_fonts(*page)
            .map(|m| !m.is_empty())
            .unwrap_or(false);
        let content = doc.get_page_content(*page);
        let draws_text = content.windows(2).any(|w| w == b"Tj" || w == b"TJ");
        if fonts && draws_text {
            f.has_text = true;
        }
        if let Ok((res, _)) = doc.get_page_resources(*page)
            && let Some(res) = res
            && let Some(xo) = dict_get(&doc, res, b"XObject").and_then(as_dict)
        {
            for (_, o) in xo.iter() {
                if deref(&doc, o)
                    .and_then(as_dict)
                    .and_then(|d| dict_get(&doc, d, b"Subtype"))
                    .is_some_and(|s| matches!(s, Object::Name(n) if n == b"Image"))
                {
                    f.has_images = true;
                }
            }
        }
    }
    // Figures without alt text, walking the structure tree (bounded).
    if let Some(t) = tree {
        let mut stack: Vec<&Object> = t.get(b"K").ok().into_iter().collect();
        let mut seen = 0;
        while let Some(o) = stack.pop() {
            seen += 1;
            if seen > 2000 {
                break;
            }
            match deref(&doc, o) {
                Some(Object::Array(a)) => stack.extend(a.iter()),
                Some(o) => {
                    if let Some(d) = as_dict(o) {
                        let is_figure = dict_get(&doc, d, b"S")
                            .is_some_and(|s| matches!(s, Object::Name(n) if n == b"Figure"));
                        if is_figure && !nonempty_string(dict_get(&doc, d, b"Alt")) {
                            f.figures_without_alt += 1;
                        }
                        if let Ok(k) = d.get(b"K") {
                            stack.push(k);
                        }
                    }
                }
                None => {}
            }
        }
    }
    // Form fields and their names.
    if let Some(form) = dict_get(&doc, catalog, b"AcroForm").and_then(as_dict)
        && let Some(Object::Array(fields)) = dict_get(&doc, form, b"Fields")
    {
        let mut stack: Vec<&Object> = fields.iter().collect();
        let mut seen = 0;
        while let Some(o) = stack.pop() {
            seen += 1;
            if seen > 5000 {
                break;
            }
            let Some(d) = deref(&doc, o).and_then(as_dict) else {
                continue;
            };
            match dict_get(&doc, d, b"Kids") {
                Some(Object::Array(kids)) if d.get(b"FT").is_err() => stack.extend(kids.iter()),
                _ => {
                    f.form_fields += 1;
                    if !nonempty_string(dict_get(&doc, d, b"TU")) {
                        f.unlabeled_fields += 1;
                    }
                }
            }
        }
    }
    Ok(f)
}

type PdfRow = (Uuid, String, String, String);

/// Checks every PDF whose file changed since its last check. Returns (checked, failing).
/// This site's PDFs only (scheduled once per site, in its scope).
pub async fn check_all(db: &PgPool) -> anyhow::Result<(usize, usize)> {
    let site = crate::sites::id(db).await?;
    let rows: Vec<PdfRow> = sqlx::query_as(
        "SELECT m.id, m.sha256, m.ext, m.filename FROM media m
           LEFT JOIN pdf_check c ON c.media_id = m.id
          WHERE m.site_id = $1 AND m.mime = 'application/pdf'
            AND (c.media_id IS NULL OR c.sha256 <> m.sha256)
          ORDER BY m.created_at DESC LIMIT 2000",
    )
    .bind(site)
    .fetch_all(db)
    .await?;
    let mut failing = 0;
    for (id, sha, ext, _name) in &rows {
        let key = crate::media::keys::original(sha, ext);
        let (result, problems, f) = match crate::media::store().get(&key).await {
            Ok(Some(bytes)) => {
                let bytes = bytes.to_vec();
                let found = tokio::task::spawn_blocking(move || inspect(&bytes)).await?;
                match found {
                    Ok(f) => {
                        let (r, p) = f.verdict();
                        (r, p, Some(f))
                    }
                    Err(e) => (
                        "damaged",
                        vec![format!("The file could not be opened: {e}")],
                        None,
                    ),
                }
            }
            Ok(None) => (
                "missing",
                vec!["The file is missing from storage".to_string()],
                None,
            ),
            Err(e) => return Err(e.into()),
        };
        if result != "ok" {
            failing += 1;
        }
        let f = f.unwrap_or_default();
        crate::admin::reports::cache::forget();
        sqlx::query(
            "INSERT INTO pdf_check (media_id, sha256, pages, tagged, has_title, has_lang, has_text,
                                    form_fields, unlabeled_fields, result, problems)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (media_id) DO UPDATE SET sha256 = excluded.sha256, pages = excluded.pages,
                tagged = excluded.tagged, has_title = excluded.has_title, has_lang = excluded.has_lang,
                has_text = excluded.has_text, form_fields = excluded.form_fields,
                unlabeled_fields = excluded.unlabeled_fields, result = excluded.result,
                problems = excluded.problems, checked_at = now()",
        )
        .bind(id)
        .bind(sha)
        .bind(f.pages)
        .bind(f.tagged)
        .bind(f.has_title)
        .bind(f.has_lang)
        .bind(f.has_text)
        .bind(f.form_fields)
        .bind(f.unlabeled_fields)
        .bind(result)
        .bind(&problems)
        .execute(db)
        .await?;
    }
    if !rows.is_empty() {
        activity::log(
            db,
            if failing > 0 {
                Level::Warning
            } else {
                Level::Info
            },
            "PDF check",
            &format!(
                "PDF check read {}; {} cannot be used by everyone.",
                crate::admin::content::fmt::count(rows.len() as i64, "file", "files"),
                failing
            ),
        )
        .await;
    }
    Ok((rows.len(), failing))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use lopdf::{Dictionary, Stream, dictionary};

    /// A one-page PDF. `text`: draws text with a font; `tags`, `title`, `lang`: as named;
    /// `fields`: form fields, `labeled` of them with a /TU.
    pub fn make(
        text: bool,
        tags: bool,
        title: bool,
        lang: bool,
        fields: u32,
        labeled: u32,
    ) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let content = if text {
            b"BT /F1 24 Tf 72 720 Td (Fees and forms) Tj ET".to_vec()
        } else {
            b"q 100 0 0 100 0 0 cm /Im1 Do Q".to_vec()
        };
        let content_id = doc.add_object(Stream::new(Dictionary::new(), content));
        let image_id = doc.add_object(Stream::new(
            dictionary! {"Type" => "XObject", "Subtype" => "Image", "Width" => 1, "Height" => 1,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8},
            vec![0],
        ));
        let resources = if text {
            dictionary! {"Font" => dictionary! {"F1" => font_id}}
        } else {
            dictionary! {"XObject" => dictionary! {"Im1" => image_id}}
        };
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content_id,
            "Resources" => resources, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! {"Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1},
            ),
        );
        let mut catalog = dictionary! {"Type" => "Catalog", "Pages" => pages_id};
        if tags {
            let fig = doc.add_object(dictionary! {"Type" => "StructElem", "S" => "Figure", "Alt" => Object::string_literal("Map")});
            let root =
                doc.add_object(dictionary! {"Type" => "StructTreeRoot", "K" => vec![fig.into()]});
            catalog.set("StructTreeRoot", root);
            catalog.set("MarkInfo", dictionary! {"Marked" => true});
        }
        if lang {
            catalog.set("Lang", Object::string_literal("en-US"));
        }
        if fields > 0 {
            let mut ids: Vec<Object> = Vec::new();
            for i in 0..fields {
                let mut d =
                    dictionary! {"FT" => "Tx", "T" => Object::string_literal(format!("f{i}"))};
                if i < labeled {
                    d.set("TU", Object::string_literal(format!("Field {i}")));
                }
                ids.push(doc.add_object(d).into());
            }
            catalog.set("AcroForm", dictionary! {"Fields" => ids});
        }
        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", catalog_id);
        if title {
            let info = doc.add_object(dictionary! {"Title" => Object::string_literal("Fees")});
            doc.trailer.set("Info", info);
        }
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn a_good_pdf_passes() {
        let f = inspect(&make(true, true, true, true, 2, 2)).unwrap();
        assert!(f.tagged && f.has_title && f.has_lang && f.has_text, "{f:?}");
        assert_eq!(f.verdict().0, "ok", "{:?}", f.verdict());
    }

    #[test]
    fn a_scan_cannot_be_read() {
        let f = inspect(&make(false, false, false, false, 0, 0)).unwrap();
        assert!(!f.has_text && f.has_images, "{f:?}");
        let (r, p) = f.verdict();
        assert_eq!(r, "cannot_read");
        assert_eq!(p[0], "Scanned image, no readable text");
    }

    #[test]
    fn unlabeled_fields_cannot_be_filled() {
        let f = inspect(&make(true, true, true, true, 3, 1)).unwrap();
        assert_eq!((f.form_fields, f.unlabeled_fields), (3, 2));
        assert_eq!(f.verdict().0, "cannot_fill");
    }

    #[test]
    fn untagged_is_hard_to_follow() {
        let f = inspect(&make(true, false, false, false, 0, 0)).unwrap();
        let (r, p) = f.verdict();
        assert_eq!(r, "hard_to_follow");
        assert!(
            p.contains(&"No document title or language".to_string()),
            "{p:?}"
        );
    }

    #[test]
    fn garbage_is_damaged() {
        assert!(inspect(b"%PDF-1.7 not really").is_err());
    }
}
