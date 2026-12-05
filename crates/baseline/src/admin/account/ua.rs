//! "Safari on MacBook" from a User-Agent, for the session list (H04).

/// (label, Lucide icon) for a User-Agent string.
pub fn describe(ua: &str) -> (String, &'static str) {
    let browser = if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("Firefox/") || ua.contains("FxiOS") {
        "Firefox"
    } else if ua.contains("Chrome/") || ua.contains("CriOS") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else if ua.is_empty() {
        ""
    } else {
        "A browser"
    };
    let (device, icon) = if ua.contains("iPhone") {
        ("iPhone", "smartphone")
    } else if ua.contains("iPad") {
        ("iPad", "tablet")
    } else if ua.contains("Android") {
        ("Android", "smartphone")
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        ("Mac", "laptop")
    } else if ua.contains("Windows") {
        ("Windows", "monitor")
    } else if ua.contains("Linux") || ua.contains("CrOS") {
        ("Linux", "monitor")
    } else {
        ("", "monitor")
    };
    let label = match (browser, device) {
        ("", "") => "Unknown device".to_string(),
        ("", d) => d.to_string(),
        (b, "") => b.to_string(),
        (b, d) => format!("{b} on {d}"),
    };
    (label, icon)
}

#[cfg(test)]
mod tests {
    use super::describe;

    #[test]
    fn common_browsers() {
        let mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
        assert_eq!(describe(mac), ("Safari on Mac".into(), "laptop"));
        let win = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
        assert_eq!(describe(win), ("Chrome on Windows".into(), "monitor"));
        let ios = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
        assert_eq!(describe(ios), ("Safari on iPhone".into(), "smartphone"));
        assert_eq!(describe("").0, "Unknown device");
    }
}
