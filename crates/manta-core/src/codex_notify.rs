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

pub fn parse_codex_notify(config: &str) -> UserNotify {
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            break; // first table header: later keys are not top-level
        }
        let Some(rest) = line.strip_prefix("notify") else {
            continue;
        };
        let rest = rest.trim_start();
        if rest.starts_with('.') {
            return UserNotify::Unreadable; // dotted key assigns into notify
        }
        let Some(value) = rest.strip_prefix('=') else {
            continue; // a different key that merely starts with "notify"
        };
        return match parse_string_array(value.trim()) {
            Some(argv) if argv.is_empty() => UserNotify::Unset,
            Some(argv) => UserNotify::Set(argv),
            None => UserNotify::Unreadable,
        };
    }
    UserNotify::Unset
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
        let cfg = "[tui]\nnotify = [\"x\"]\n";
        assert_eq!(parse_codex_notify(cfg), UserNotify::Unset);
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
