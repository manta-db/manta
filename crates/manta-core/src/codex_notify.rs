//! Read-only look at the user's Codex `notify` setting, so Manta's hook can chain to it.
//! shortcut: parses only the one-line `notify = [..]` form by hand (no `toml` crate);
//! anything else that assigns `notify` is `Unreadable` and Manta adds no hook.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserNotify {
    Unset,
    Set(Vec<String>),
    Unreadable,
}

/// Fail-safe: `Set` only when exactly one line in the whole file assigns `notify`, it is a plain
/// top-level one-line array, and no multi-line string opens before it. `Unset` only when no line
/// anywhere looks like a `notify` assignment. Everything else is `Unreadable` (Manta adds no hook).
pub fn parse_codex_notify(config: &str) -> UserNotify {
    let config = config.trim_start_matches('\u{feff}');
    let mut found: Option<(usize, &str)> = None;
    for (i, line) in config.lines().enumerate() {
        let line = line.trim();
        let key = line.strip_prefix(['"', '\'']).unwrap_or(line);
        let Some(rest) = key.strip_prefix("notify") else {
            continue;
        };
        let rest = rest.strip_prefix(['"', '\'']).unwrap_or(rest).trim_start();
        if rest.starts_with('.') {
            return UserNotify::Unreadable; // dotted key assigns into notify
        }
        let Some(value) = rest.strip_prefix('=') else {
            continue; // a different key that merely starts with "notify"
        };
        if key.len() != line.len() {
            return UserNotify::Unreadable; // quoted key: not parsed, but not unset either
        }
        if found.replace((i, value.trim())).is_some() {
            return UserNotify::Unreadable; // two assignments: cannot tell which is live
        }
    }
    let Some((at, value)) = found else {
        return UserNotify::Unset;
    };
    let before: Vec<&str> = config.lines().take(at).collect();
    let in_table_or_string = before.iter().any(|l| {
        let l = l.trim();
        l.starts_with('[') || l.contains("\"\"\"") || l.contains("\'\'\'")
    });
    if in_table_or_string {
        return UserNotify::Unreadable;
    }
    match parse_string_array(value) {
        // `notify = []` means no notifier, so Unset is safe.
        Some(argv) if argv.is_empty() => UserNotify::Unset,
        Some(argv) => UserNotify::Set(argv),
        None => UserNotify::Unreadable,
    }
}

/// `["a", 'b']` on one line, optional trailing comma and trailing `# comment`.
fn parse_string_array(s: &str) -> Option<Vec<String>> {
    let mut chars = s.strip_prefix('[')?.chars().peekable();
    let mut out = Vec::new();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.next()? {
            ']' => break,
            q @ ('"' | '\'') => {
                let mut item = String::new();
                loop {
                    match chars.next()? {
                        c if c == q => break,
                        '\\' if q == '"' => match chars.next()? {
                            '"' => item.push('"'),
                            '\\' => item.push('\\'),
                            _ => return None,
                        },
                        c => item.push(c),
                    }
                }
                out.push(item);
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                match chars.next()? {
                    ',' => {}
                    ']' => break,
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    let tail: String = chars.collect();
    let tail = tail.trim();
    (tail.is_empty() || tail.starts_with('#')).then_some(out)
}

/// `CODEX_HOME` from the account env, else the process env, else `$HOME/.codex`, plus `config.toml`.
pub fn codex_config_path(account_env: &[(String, String)]) -> Option<PathBuf> {
    let from_account = account_env
        .iter()
        .find(|(k, v)| k == "CODEX_HOME" && !v.is_empty())
        .map(|(_, v)| PathBuf::from(v));
    let home = from_account
        .or_else(|| {
            std::env::var_os("CODEX_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".codex"))
        })?;
    Some(home.join("config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_when_absent() {
        assert_eq!(parse_codex_notify(""), UserNotify::Unset);
        assert_eq!(
            parse_codex_notify("model = \"x\"\nnotifyx = 1\n"),
            UserNotify::Unset
        );
    }

    #[test]
    fn reads_single_line_array() {
        let cfg = "model = \"x\"\nnotify = [\"python3\", \"/a/n.py\"]  # mine\n";
        assert_eq!(
            parse_codex_notify(cfg),
            UserNotify::Set(vec!["python3".into(), "/a/n.py".into()])
        );
    }

    #[test]
    fn ignores_notify_inside_tables() {
        // Coverage loss is the safe direction: a table-scoped notify is not trusted as unset.
        let cfg = "[tui]\nnotify = [\"x\"]\n";
        assert_eq!(parse_codex_notify(cfg), UserNotify::Unreadable);
    }

    #[test]
    fn quoted_key_is_unreadable() {
        assert_eq!(
            parse_codex_notify("\"notify\" = [\"a\"]\n"),
            UserNotify::Unreadable
        );
        assert_eq!(
            parse_codex_notify("'notify' = [\"a\"]\n"),
            UserNotify::Unreadable
        );
    }

    #[test]
    fn bom_first_line_is_not_unset() {
        let got = parse_codex_notify("\u{feff}notify = [\"a\"]\n");
        assert_eq!(got, UserNotify::Set(vec!["a".into()]));
    }

    #[test]
    fn nested_array_before_notify_is_not_unset() {
        let cfg = "foo = [\n  [1, 2],\n]\nnotify = [\"a\"]\n";
        assert_ne!(parse_codex_notify(cfg), UserNotify::Unset);
    }

    #[test]
    fn multiline_string_before_notify_is_unreadable() {
        let cfg = "developer_instructions = \"\"\"\n[link](x)\n\"\"\"\nnotify = [\"a\"]\n";
        assert_eq!(parse_codex_notify(cfg), UserNotify::Unreadable);
    }

    #[test]
    fn notify_inside_multiline_string_is_not_set() {
        let cfg = "x = \"\"\"\nnotify = [\"fake\"]\n\"\"\"\n";
        assert_ne!(
            parse_codex_notify(cfg),
            UserNotify::Set(vec!["fake".into()])
        );
        assert_eq!(parse_codex_notify(cfg), UserNotify::Unreadable);
    }

    #[test]
    fn multiline_is_unreadable() {
        assert_eq!(
            parse_codex_notify("notify = [\n \"a\",\n]\n"),
            UserNotify::Unreadable
        );
        assert_eq!(
            parse_codex_notify("notify = { cmd = \"a\" }\n"),
            UserNotify::Unreadable
        );
        assert_eq!(parse_codex_notify("notify = [1]\n"), UserNotify::Unreadable);
        assert_eq!(
            parse_codex_notify("notify = \"a\"\n"),
            UserNotify::Unreadable
        );
    }

    #[test]
    fn literal_and_escaped_strings() {
        let cfg = r#"notify = ['C:\bin\n.exe', "say \"hi\" \\ there",]"#;
        assert_eq!(
            parse_codex_notify(cfg),
            UserNotify::Set(vec![r"C:\bin\n.exe".into(), r#"say "hi" \ there"#.into()])
        );
    }
}
