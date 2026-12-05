//! Media: captions for video, transcripts for audio.

use super::{Rule, Sink};
use crate::Context;
use crate::doc::Doc;

pub(crate) struct VideoCaptions;
impl Rule for VideoCaptions {
    fn id(&self) -> &'static str {
        "video-captions"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let videos = doc.tagged("video");
        out.examined(videos.len());
        for &v in videos {
            let e = &doc.els[v];
            // Hidden, or muted (background loops): nothing to caption.
            if e.hidden || e.has("muted") {
                continue;
            }
            let captioned = e.children.iter().any(|&c| {
                let t = &doc.els[c];
                t.name == "track"
                    && t.attr("src").is_some_and(|s| !s.trim().is_empty())
                    // A track with no kind is "subtitles".
                    && t.attr("kind").is_none_or(|k| {
                        let k = k.trim().to_ascii_lowercase();
                        k == "captions" || k == "subtitles"
                    })
            });
            if !captioned {
                out.at(v, &[]);
            }
        }
    }
}

/// Does `text` mention a transcript?
fn mentions_transcript(text: &str) -> bool {
    let l = text.to_lowercase();
    l.contains("transcript") || l.contains("text version")
}

pub(crate) struct AudioTranscript;
impl Rule for AudioTranscript {
    fn id(&self) -> &'static str {
        "audio-transcript"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for &a in doc.tagged("audio") {
            let e = &doc.els[a];
            if e.hidden {
                continue;
            }
            // Look in the audio's describedby target, then outward: the
            // nearest figure/section/article, else the parent and its neighbours.
            if let Some(ids) = e.attr("aria-describedby")
                && ids
                    .split_ascii_whitespace()
                    .filter_map(|id| doc.by_id(id).first())
                    .any(|&d| mentions_transcript(&doc.text(d)))
            {
                continue;
            }
            let scope = e
                .section
                .or_else(|| doc.closest(a, &["figure", "section", "article", "details"]));
            let found = match scope {
                Some(s) => {
                    mentions_transcript(&doc.text(s))
                        || doc
                            .descendants(s)
                            .any(|d| doc.els[d].attr("href").is_some_and(mentions_transcript))
                }
                None => {
                    let parent = e.parent.unwrap_or(a);
                    let mut near: Vec<usize> = vec![parent];
                    if let Some(gp) = doc.els[parent].parent {
                        let sibs = &doc.els[gp].children;
                        if let Some(pos) = sibs.iter().position(|&s| s == parent) {
                            near.extend(
                                sibs.get(pos.saturating_sub(1)..(pos + 2).min(sibs.len()))
                                    .unwrap_or(&[]),
                            );
                        }
                    }
                    near.iter().any(|&n| {
                        mentions_transcript(&doc.text(n))
                            || doc
                                .descendants(n)
                                .any(|d| doc.els[d].attr("href").is_some_and(mentions_transcript))
                    })
                }
            };
            if !found {
                out.at(a, &[]);
            }
        }
    }
}
