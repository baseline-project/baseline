//! What a file really is, from its first bytes. The name and the browser's content type are
//! never trusted: a `.jpg` that is HTML is refused. Only these types are accepted; SVG, HTML
//! and anything a browser might run are not.

use super::Kind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sniffed {
    pub kind: Kind,
    pub mime: &'static str,
    /// Lower case, no dot. The stored name ends with this.
    pub ext: &'static str,
    /// Shown to people: "JPEG", "PDF".
    pub label: &'static str,
}

const fn s(kind: Kind, mime: &'static str, ext: &'static str, label: &'static str) -> Sniffed {
    Sniffed {
        kind,
        mime,
        ext,
        label,
    }
}

/// Every type that can be uploaded, for the "You can add …" line and the API docs.
pub const ACCEPTED: &[Sniffed] = &[
    s(Kind::Image, "image/jpeg", "jpg", "JPEG"),
    s(Kind::Image, "image/png", "png", "PNG"),
    s(Kind::Image, "image/gif", "gif", "GIF"),
    s(Kind::Image, "image/webp", "webp", "WebP"),
    s(Kind::Image, "image/avif", "avif", "AVIF"),
    s(Kind::Document, "application/pdf", "pdf", "PDF"),
    s(
        Kind::Document,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "docx",
        "Word",
    ),
    s(
        Kind::Document,
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsx",
        "Excel",
    ),
    s(
        Kind::Document,
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "pptx",
        "PowerPoint",
    ),
    s(Kind::Video, "video/mp4", "mp4", "MP4"),
    s(Kind::Video, "video/quicktime", "mov", "QuickTime"),
    s(Kind::Video, "video/webm", "webm", "WebM"),
    s(Kind::Audio, "audio/mpeg", "mp3", "MP3"),
    s(Kind::Audio, "audio/mp4", "m4a", "M4A"),
    s(Kind::Audio, "audio/ogg", "ogg", "Ogg"),
    s(Kind::Audio, "audio/wav", "wav", "WAV"),
    s(Kind::Audio, "audio/flac", "flac", "FLAC"),
];

fn by_ext(ext: &str) -> Option<Sniffed> {
    ACCEPTED.iter().copied().find(|t| t.ext == ext)
}

/// The type for a stored extension (for serving).
pub fn for_ext(ext: &str) -> Option<Sniffed> {
    by_ext(ext)
}

/// The accepted type these bytes are, if any. Needs the first 4 KiB or so.
pub fn sniff(b: &[u8]) -> Option<Sniffed> {
    let at = |off: usize, sig: &[u8]| b.len() >= off + sig.len() && &b[off..off + sig.len()] == sig;
    if at(0, &[0xFF, 0xD8, 0xFF]) {
        return by_ext("jpg");
    }
    if at(0, b"\x89PNG\r\n\x1a\n") {
        return by_ext("png");
    }
    if at(0, b"GIF87a") || at(0, b"GIF89a") {
        return by_ext("gif");
    }
    if at(0, b"RIFF") && at(8, b"WEBP") {
        return by_ext("webp");
    }
    if at(0, b"RIFF") && at(8, b"WAVE") {
        return by_ext("wav");
    }
    if at(0, b"%PDF-") {
        return by_ext("pdf");
    }
    if at(4, b"ftyp") && b.len() >= 12 {
        let brand = &b[8..12];
        return match brand {
            b"avif" | b"avis" => by_ext("avif"),
            b"M4A " | b"M4B " => by_ext("m4a"),
            b"qt  " => by_ext("mov"),
            b"isom" | b"iso2" | b"iso4" | b"iso5" | b"iso6" | b"mp41" | b"mp42" | b"avc1"
            | b"M4V " | b"dash" | b"MSNV" | b"3gp4" | b"3gp5" => by_ext("mp4"),
            _ => None,
        };
    }
    if at(0, &[0x1A, 0x45, 0xDF, 0xA3]) {
        return by_ext("webm");
    }
    if at(0, b"OggS") {
        return by_ext("ogg");
    }
    if at(0, b"fLaC") {
        return by_ext("flac");
    }
    if at(0, b"ID3") || (b.len() >= 2 && b[0] == 0xFF && (b[1] & 0xE0) == 0xE0 && b[1] & 0x06 != 0)
    {
        return by_ext("mp3");
    }
    if at(0, b"PK\x03\x04") {
        // Office files are zips whose first entries name their part folders.
        let head = &b[..b.len().min(8192)];
        let has = |needle: &[u8]| head.windows(needle.len()).any(|w| w == needle);
        if has(b"[Content_Types].xml") || has(b"_rels/") {
            if has(b"word/") {
                return by_ext("docx");
            }
            if has(b"xl/") {
                return by_ext("xlsx");
            }
            if has(b"ppt/") {
                return by_ext("pptx");
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_by_bytes_not_names() {
        assert_eq!(sniff(b"\xFF\xD8\xFF\xE0rest").unwrap().mime, "image/jpeg");
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n....").unwrap().ext, "png");
        assert_eq!(sniff(b"%PDF-1.7\n").unwrap().kind, Kind::Document);
        assert_eq!(sniff(b"\0\0\0\x20ftypisom\0\0").unwrap().ext, "mp4");
        assert_eq!(sniff(b"\0\0\0\x20ftypavif\0\0").unwrap().kind, Kind::Image);
        assert_eq!(sniff(b"\0\0\0\x20ftypM4A \0\0").unwrap().kind, Kind::Audio);
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 ").unwrap().ext, "webp");
        assert_eq!(sniff(b"ID3\x04").unwrap().ext, "mp3");
        assert_eq!(
            sniff(b"PK\x03\x04....[Content_Types].xml....word/document.xml")
                .unwrap()
                .ext,
            "docx"
        );
        for bad in [
            &b"<svg xmlns='http://www.w3.org/2000/svg'>"[..],
            b"<!doctype html><script>",
            b"PK\x03\x04 just a zip",
            b"",
            b"MZ\x90\0",
        ] {
            assert_eq!(sniff(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
    }
}
