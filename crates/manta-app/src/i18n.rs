//! App languages. The English text is the key: `tr("New query")` looks it up in the catalog of
//! the current language (`locales/<tag>.json`) and returns the text itself when there is no
//! entry. Rules and workflow: `docs/features/app-languages.md`.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

type Catalog = HashMap<&'static str, &'static str>;

macro_rules! languages {
    ($($variant:ident, $tag:literal, $name:literal;)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum Language {
            #[serde(rename = "en")]
            English,
            $(#[serde(rename = $tag)] $variant,)+
        }

        impl Language {
            pub const ALL: &'static [Self] = &[Self::English, $(Self::$variant,)+];

            /// BCP 47 tag, also the catalog's file name.
            pub const fn tag(self) -> &'static str {
                match self {
                    Self::English => "en",
                    $(Self::$variant => $tag,)+
                }
            }

            /// The language's own name, the same in every UI language.
            pub const fn native_name(self) -> &'static str {
                match self {
                    Self::English => "English",
                    $(Self::$variant => $name,)+
                }
            }

            /// The embedded catalog as JSON; English has none.
            pub const fn catalog_json(self) -> &'static str {
                match self {
                    Self::English => "{}",
                    $(Self::$variant => include_str!(concat!("../locales/", $tag, ".json")),)+
                }
            }
        }
    };
}

languages! {
    Vietnamese, "vi", "Tiếng Việt";
    ChineseSimplified, "zh-CN", "简体中文";
    ChineseTraditional, "zh-TW", "繁體中文";
    Japanese, "ja", "日本語";
    Korean, "ko", "한국어";
    Spanish, "es", "Español";
    PortugueseBrazil, "pt-BR", "Português (Brasil)";
    French, "fr", "Français";
    German, "de", "Deutsch";
    Russian, "ru", "Русский";
    Ukrainian, "uk", "Українська";
    Turkish, "tr", "Türkçe";
    Arabic, "ar", "العربية";
}

impl Language {
    /// The supported language closest to a system locale such as `pt_PT.UTF-8` or `zh-Hant-HK`.
    pub fn from_locale(locale: &str) -> Option<Self> {
        let locale = locale.split(['.', '@']).next()?.to_ascii_lowercase();
        let mut parts = locale.split(['-', '_']);
        let base = parts.next()?;
        if base == "zh" {
            let traditional = parts.any(|p| matches!(p, "hant" | "tw" | "hk" | "mo"));
            return Some(if traditional {
                Self::ChineseTraditional
            } else {
                Self::ChineseSimplified
            });
        }
        Self::ALL
            .iter()
            .copied()
            .find(|l| l.tag().split('-').next() == Some(base))
    }

    /// The operating system's language, or English when Manta does not speak it.
    pub fn system() -> Self {
        sys_locale::get_locale()
            .and_then(|l| Self::from_locale(&l))
            .unwrap_or(Self::English)
    }

    fn catalog(self) -> &'static Catalog {
        static CATALOGS: [OnceLock<Catalog>; Language::ALL.len()] =
            [const { OnceLock::new() }; Language::ALL.len()];
        CATALOGS[self as usize].get_or_init(|| {
            // Read once per language and kept for good, so `tr` can return `&'static str`.
            let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
            serde_json::from_str::<HashMap<String, String>>(self.catalog_json())
                .map(|m| m.into_iter().map(|(k, v)| (leak(k), leak(v))).collect())
                .unwrap_or_else(|e| {
                    log::warn!("could not read the {} catalog: {e}", self.tag());
                    Catalog::new()
                })
        })
    }
}

/// Index into [`Language::ALL`]. English until the app applies the user's choice, so tests and
/// the library read English.
static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn language() -> Language {
    Language::ALL[CURRENT.load(Ordering::Relaxed) as usize]
}

/// Sets the language of every later [`tr`]; `None` follows the operating system.
pub fn set_language(choice: Option<Language>) {
    let language = choice.unwrap_or_else(Language::system);
    CURRENT.store(language as u8, Ordering::Relaxed);
}

/// `text` in the current language.
pub fn tr(text: &'static str) -> &'static str {
    match language() {
        Language::English => text,
        l => l.catalog().get(text).copied().unwrap_or(text),
    }
}

/// Marks English text in a `const` for the catalogs. Show it with `tr`.
pub const fn mark(text: &'static str) -> &'static str {
    text
}

/// [`tr`] with `{name}` placeholders: `trf!("Delete {n} rows", n = count)`. `{{` and `}}` are
/// literal braces, as in `format!`.
#[macro_export]
macro_rules! trf {
    ($text:literal $(, $name:ident = $value:expr)+ $(,)?) => {
        $crate::i18n::fill(
            $crate::i18n::tr($text),
            &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+],
        )
    };
}

/// Puts `args` into the placeholders of `template`. An unknown placeholder stays as written.
pub fn fill(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let brace = &rest[i..i + 1];
        rest = &rest[i + 1..];
        if let Some(after) = rest.strip_prefix(brace) {
            out.push_str(brace);
            rest = after;
            continue;
        }
        let arg = (brace == "{")
            .then(|| rest.split_once('}'))
            .flatten()
            .and_then(|(name, after)| {
                let value = args.iter().find(|(n, _)| *n == name)?.1;
                Some((value, after))
            });
        match arg {
            Some((value, after)) => {
                out.push_str(&value.to_string());
                rest = after;
            }
            None => out.push_str(brace),
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_locales_map_to_supported_languages() {
        for (locale, want) in [
            ("vi_VN.UTF-8", Some(Language::Vietnamese)),
            ("en-US", Some(Language::English)),
            ("zh-Hans-CN", Some(Language::ChineseSimplified)),
            ("zh_HK", Some(Language::ChineseTraditional)),
            ("zh-Hant-TW", Some(Language::ChineseTraditional)),
            ("pt_PT", Some(Language::PortugueseBrazil)),
            ("C", None),
            ("nl-NL", None),
        ] {
            assert_eq!(Language::from_locale(locale), want, "{locale}");
        }
    }

    #[test]
    fn fill_replaces_names_and_unescapes_braces() {
        let n = 3;
        assert_eq!(trf!("{n} of {total} rows", n = n, total = "5"), "3 of 5 rows");
        assert_eq!(fill("a {{b}} {n}", &[("n", &1)]), "a {b} 1");
        assert_eq!(fill("{other} {n} {", &[("n", &1)]), "{other} 1 {");
        // A value with braces is not filled again.
        assert_eq!(fill("{a}{b}", &[("a", &"{b}"), ("b", &2)]), "{b}2");
    }
}
