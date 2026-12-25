//! GPUI-free models of the key-value screen.

pub mod keys;
pub mod staged;

/// The `SCAN` pattern for what the user typed. Text without a glob matches anywhere in a name.
pub fn search_pattern(input: &str) -> String {
    if input.is_empty() {
        "*".into()
    } else if input.contains(['*', '?', '[']) {
        input.into()
    } else {
        format!("*{}*", input.replace('\\', r"\\"))
    }
}

pub fn format_ttl(ttl_ms: Option<u64>) -> String {
    let Some(ms) = ttl_ms else {
        return "∞".into();
    };
    match ms / 1000 {
        0 => "<1s".into(),
        s @ 1..60 => format!("{s}s"),
        s @ 60..3_600 => format!("{}m", s / 60),
        s @ 3_600..86_400 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_pattern_examples() {
        for (input, pattern) in [
            ("", "*"),
            ("user", "*user*"),
            ("user:*", "user:*"),
            ("user:?", "user:?"),
            ("user:[12]", "user:[12]"),
            (" a ", "* a *"),
            (r"a\b", r"*a\\b*"),
        ] {
            assert_eq!(search_pattern(input), pattern, "{input:?}");
        }
    }

    #[test]
    fn format_ttl_examples() {
        for (ttl_ms, text) in [
            (None, "∞"),
            (Some(0), "<1s"),
            (Some(999), "<1s"),
            (Some(1_999), "1s"),
            (Some(59_000), "59s"),
            (Some(60_000), "1m"),
            (Some(3_540_000), "59m"),
            (Some(3_600_000), "1h"),
            (Some(86_399_999), "23h"),
            (Some(172_800_000), "2d"),
        ] {
            assert_eq!(format_ttl(ttl_ms), text, "{ttl_ms:?}");
        }
    }
}
