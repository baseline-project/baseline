//! BCP 47 language tag validation (RFC 5646 syntax, plus a check that a
//! two-letter primary language is a real ISO 639-1 code).

/// ISO 639-1 codes (two-letter primary languages), plus `iw`, `in`, `ji` and
/// `mo`, which are deprecated but still in the registry.
const ISO_639_1: &[&str] = &[
    "aa", "ab", "ae", "af", "ak", "am", "an", "ar", "as", "av", "ay", "az", "ba", "be", "bg", "bh",
    "bi", "bm", "bn", "bo", "br", "bs", "ca", "ce", "ch", "co", "cr", "cs", "cu", "cv", "cy", "da",
    "de", "dv", "dz", "ee", "el", "en", "eo", "es", "et", "eu", "fa", "ff", "fi", "fj", "fo", "fr",
    "fy", "ga", "gd", "gl", "gn", "gu", "gv", "ha", "he", "hi", "ho", "hr", "ht", "hu", "hy", "hz",
    "ia", "id", "ie", "ig", "ii", "ik", "in", "io", "is", "it", "iu", "iw", "ja", "ji", "jv", "ka",
    "kg", "ki", "kj", "kk", "kl", "km", "kn", "ko", "kr", "ks", "ku", "kv", "kw", "ky", "la", "lb",
    "lg", "li", "ln", "lo", "lt", "lu", "lv", "mg", "mh", "mi", "mk", "ml", "mn", "mo", "mr", "ms",
    "mt", "my", "na", "nb", "nd", "ne", "ng", "nl", "nn", "no", "nr", "nv", "ny", "oc", "oj", "om",
    "or", "os", "pa", "pi", "pl", "ps", "pt", "qu", "rm", "rn", "ro", "ru", "rw", "sa", "sc", "sd",
    "se", "sg", "sh", "si", "sk", "sl", "sm", "sn", "so", "sq", "sr", "ss", "st", "su", "sv", "sw",
    "ta", "te", "tg", "th", "ti", "tk", "tl", "tn", "to", "tr", "ts", "tt", "tw", "ty", "ug", "uk",
    "ur", "uz", "ve", "vi", "vo", "wa", "wo", "xh", "yi", "yo", "za", "zh", "zu",
];

const GRANDFATHERED: &[&str] = &[
    "en-gb-oed",
    "i-ami",
    "i-bnn",
    "i-default",
    "i-enochian",
    "i-hak",
    "i-klingon",
    "i-lux",
    "i-mingo",
    "i-navajo",
    "i-pwn",
    "i-tao",
    "i-tay",
    "i-tsu",
    "sgn-be-fr",
    "sgn-be-nl",
    "sgn-ch-de",
    "art-lojban",
    "cel-gaulish",
    "no-bok",
    "no-nyn",
    "zh-guoyu",
    "zh-hakka",
    "zh-min",
    "zh-min-nan",
    "zh-xiang",
];

fn alpha(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_alphabetic())
}
fn digit(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_digit())
}
fn alnum(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_alphanumeric())
}

/// Is `tag` a well-formed BCP 47 language tag with a known primary language?
pub(crate) fn is_valid(tag: &str) -> bool {
    let tag = tag.trim();
    if tag.is_empty() || tag.len() > 64 {
        return false;
    }
    let lower = tag.to_ascii_lowercase();
    if GRANDFATHERED.contains(&lower.as_str()) {
        return true;
    }
    let parts: Vec<&str> = lower.split('-').collect();
    if parts.iter().any(|p| p.is_empty() || !alnum(p)) {
        return false;
    }
    let mut i = 0;
    // Private use only: x-foo
    if parts[0] == "x" {
        return parts.len() > 1 && parts[1..].iter().all(|p| (1..=8).contains(&p.len()));
    }
    // Primary language: 2-3 letters (we reject the reserved 4 and the
    // registered-but-unused 5-8 lengths, which in practice are typos like "english").
    let lang = parts[0];
    if !alpha(lang) || !(2..=3).contains(&lang.len()) {
        return false;
    }
    if lang.len() == 2 && !ISO_639_1.contains(&lang) {
        return false;
    }
    i += 1;
    // extlang: up to three 3-letter subtags
    let mut ext = 0;
    while i < parts.len() && ext < 3 && parts[i].len() == 3 && alpha(parts[i]) {
        i += 1;
        ext += 1;
    }
    // script
    if i < parts.len() && parts[i].len() == 4 && alpha(parts[i]) {
        i += 1;
    }
    // region
    if i < parts.len()
        && ((parts[i].len() == 2 && alpha(parts[i])) || (parts[i].len() == 3 && digit(parts[i])))
    {
        i += 1;
    }
    // variants
    while i < parts.len() {
        let p = parts[i];
        let variant =
            ((5..=8).contains(&p.len())) || (p.len() == 4 && p.as_bytes()[0].is_ascii_digit());
        if !variant {
            break;
        }
        i += 1;
    }
    // extensions
    while i < parts.len() && parts[i].len() == 1 && parts[i] != "x" {
        i += 1;
        let start = i;
        while i < parts.len() && (2..=8).contains(&parts[i].len()) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    // private use
    if i < parts.len() && parts[i] == "x" {
        i += 1;
        let start = i;
        while i < parts.len() && (1..=8).contains(&parts[i].len()) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == parts.len()
}

/// The primary language subtag, lower-cased.
pub(crate) fn primary(tag: &str) -> String {
    tag.trim()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid() {
        for t in [
            "en",
            "en-US",
            "fr-CA",
            "zh-Hant",
            "zh-Hant-TW",
            "es-419",
            "sr-Latn-RS",
            "de-CH-1996",
            "ast",
            "x-klingon",
            "en-US-x-twain",
            "i-klingon",
            "sgn-BE-FR",
            "en-a-bbb-x-a-ccc",
        ] {
            assert!(is_valid(t), "{t}");
        }
    }

    #[test]
    fn invalid() {
        for t in [
            "", "english", "en_US", "e", "en-", "-en", "qq", "en--us", "en-US-", "123", "en us",
            "fr-a",
        ] {
            assert!(!is_valid(t), "{t}");
        }
    }
}
