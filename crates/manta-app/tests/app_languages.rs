//! Every catalog in `locales/` has exactly the texts the source marks with `tr`, `trf!` and
//! `mark`, with the same placeholders.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use manta_app::i18n::{Language, set_language, tr};
use manta_core::agent::AgentPermissionMode;
use manta_core::connection::EngineKind;
use manta_core::engine_spec::{CloudAuthModeSpec, CloudFieldKind, ConnectionFormKind};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Reads the string literal that `source` starts with, and returns its value.
fn literal(source: &str) -> Option<String> {
    let mut chars = source.trim_start().strip_prefix('"')?.chars().peekable();
    let mut out = String::new();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '\n' => while chars.next_if(|c| c.is_whitespace()).is_some() {},
                'u' => {
                    let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
}

/// The texts to translate, each with a file that uses it.
fn source_texts() -> BTreeMap<String, String> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut texts = BTreeMap::new();
    for file in files.iter().filter(|f| !f.ends_with("i18n.rs")) {
        // Git on Windows may check the sources out with CRLF, which rustc reads as LF.
        let source = std::fs::read_to_string(file).unwrap().replace("\r\n", "\n");
        for call in ["tr(", "trf!(", "mark("] {
            for (at, _) in source.match_indices(call) {
                let before = source[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
                    continue;
                }
                if let Some(text) = literal(&source[at + call.len()..]) {
                    let name = file.strip_prefix(&src).unwrap().display().to_string();
                    texts.entry(text).or_insert(name);
                }
            }
        }
    }
    texts
}

/// The texts that `manta-core` declares and the app shows: the connection form of each engine
/// and the permission modes of agents.
fn core_texts() -> BTreeSet<&'static str> {
    let mut texts = BTreeSet::new();
    let mut add = |label, help: Option<&'static str>, kind: CloudFieldKind| {
        texts.insert(label);
        texts.extend(help);
        if let CloudFieldKind::Select(values) = kind {
            texts.extend(values.iter().map(|(_, label)| *label));
        }
    };
    let mut modes: Vec<&CloudAuthModeSpec> = Vec::new();
    for engine in EngineKind::ALL {
        let spec = engine.spec();
        for field in spec.server_extra_fields {
            add(field.label, field.help, field.kind);
        }
        if let ConnectionFormKind::Cloud(form) = spec.form_kind {
            for field in form.fields {
                add(field.label, field.help, field.kind);
            }
            modes.extend(form.auth_modes);
        }
    }
    for mode in modes {
        texts.insert(mode.label);
        texts.extend(mode.description);
    }
    texts.extend(AgentPermissionMode::ALL_MENU_ORDER.map(AgentPermissionMode::label));
    texts
}

fn placeholders(text: &str) -> BTreeSet<String> {
    let text = text.replace("{{", "").replace("}}", "");
    text.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}'))
        .map(|(name, _)| name.to_string())
        .collect()
}

#[test]
fn catalogs_match_the_source() {
    let mut texts = source_texts();
    for text in core_texts() {
        texts.entry(text.into()).or_insert("manta-core".into());
    }
    assert!(texts.len() > 1000, "found only {} texts", texts.len());
    let mut problems = Vec::new();
    for language in Language::ALL.iter().filter(|l| **l != Language::English) {
        let tag = language.tag();
        let catalog: BTreeMap<String, String> =
            serde_json::from_str(language.catalog_json()).unwrap();
        for (text, file) in &texts {
            match catalog.get(text) {
                None => problems.push(format!("{tag}: missing {text:?} ({file})")),
                Some(t) if t.trim().is_empty() => problems.push(format!("{tag}: empty {text:?}")),
                Some(t) if placeholders(t) != placeholders(text) => {
                    problems.push(format!("{tag}: other placeholders in {t:?} for {text:?}"));
                }
                Some(_) => {}
            }
        }
        for text in catalog.keys().filter(|k| !texts.contains_key(*k)) {
            problems.push(format!("{tag}: no longer used {text:?}"));
        }
    }
    assert!(
        problems.is_empty(),
        "{} problems, the first ones:\n{}",
        problems.len(),
        problems[..problems.len().min(40)].join("\n")
    );
}

#[test]
fn tr_reads_the_catalog_of_the_chosen_language() {
    assert_eq!(tr("Settings"), "Settings");
    for language in Language::ALL.iter().filter(|l| **l != Language::English) {
        set_language(Some(*language));
        assert_ne!(tr("Settings"), "Settings", "{}", language.tag());
        assert_eq!(tr("no such text"), "no such text");
    }
    set_language(Some(Language::English));
    assert_eq!(tr("Settings"), "Settings");
}
