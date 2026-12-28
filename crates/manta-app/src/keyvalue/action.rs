//! Actions on one key: what their forms send, and what to say when that fails.

use crate::i18n::tr;
use crate::trf;
use chrono::{DateTime, Duration, TimeZone};
use manta_core::keyvalue::{
    KvApplyOutcome, KvBytes, KvKeyChange, KvOp, KvType, MAX_TTL_SECS, MAYBE_SAVED,
};

use super::DROPPED_BY_INPUT;
use super::staged::{MAX_EDIT_BYTES, SaveBlock, TextFormat, parse_text, show_text};
use super::value::{check_score, new_entry_id};
use crate::grid::thousands;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyAction {
    New,
    Rename,
    Ttl,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TtlUnit {
    Seconds,
    Minutes,
    Hours,
    Days,
}

impl TtlUnit {
    pub const ALL: [Self; 4] = [Self::Seconds, Self::Minutes, Self::Hours, Self::Days];

    pub fn label(self) -> &'static str {
        match self {
            Self::Seconds => tr("Seconds"),
            Self::Minutes => tr("Minutes"),
            Self::Hours => tr("Hours"),
            Self::Days => tr("Days"),
        }
    }

    fn secs(self) -> u64 {
        match self {
            Self::Seconds => 1,
            Self::Minutes => 60,
            Self::Hours => 3_600,
            Self::Days => 86_400,
        }
    }
}

/// The milliseconds that `input` stands for.
pub fn parse_ttl(input: &str, unit: TtlUnit) -> Result<u64, String> {
    let most = MAX_TTL_SECS / unit.secs();
    let number = input.trim().parse().ok();
    let number: u64 = number.filter(|n| (1..=most).contains(n)).ok_or_else(|| {
        let most = thousands(most);
        match unit {
            TtlUnit::Seconds => {
                trf!("The TTL must be a whole number from 1 to {most} seconds.", most = most)
            }
            TtlUnit::Minutes => {
                trf!("The TTL must be a whole number from 1 to {most} minutes.", most = most)
            }
            TtlUnit::Hours => {
                trf!("The TTL must be a whole number from 1 to {most} hours.", most = most)
            }
            TtlUnit::Days => {
                trf!("The TTL must be a whole number from 1 to {most} days.", most = most)
            }
        }
    })?;
    Ok(number * unit.secs() * 1000)
}

/// When a key with this TTL expires.
pub fn expiry<Tz: TimeZone>(ttl_ms: u64, now: DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    const YEAR_MS: u64 = 365 * 86_400_000;
    let ttl = i64::try_from(ttl_ms)
        .ok()
        .and_then(Duration::try_milliseconds);
    match ttl.and_then(|ttl| now.checked_add_signed(ttl)) {
        Some(at) => trf!(
            "Expires on {date} at {time}",
            date = at.format("%Y-%m-%d"),
            time = at.format("%H:%M:%S"),
        ),
        None => trf!("Expires in {count} years", count = thousands(ttl_ms / YEAR_MS)),
    }
}

/// The format in which a name opens. [`name_text`] works for it.
pub fn name_format(name: &KvBytes) -> TextFormat {
    match name_text(TextFormat::Text, name) {
        Ok(_) => TextFormat::Text,
        Err(_) => TextFormat::Hex,
    }
}

/// [`show_text`] for a box with one line, which would drop line breaks and tabs.
pub fn name_text(format: TextFormat, name: &KvBytes) -> Result<String, String> {
    let text = show_text(format, name)?;
    match format {
        TextFormat::Hex => Ok(text.replace('\n', " ")),
        TextFormat::Text | TextFormat::Json if text.contains(char::is_control) => {
            Err(tr("This name has characters that only Hex can show.").into())
        }
        TextFormat::Text | TextFormat::Json => Ok(text),
    }
}

pub fn parse_name(format: TextFormat, input: &str) -> Result<KvBytes, String> {
    let name = parse_text(format, input)?;
    if name.0.is_empty() {
        return Err(tr("The key needs a name.").into());
    }
    Ok(name)
}

/// What is typed in the form for a new key.
pub struct NewKey<'a> {
    pub name: &'a str,
    pub name_format: TextFormat,
    pub kv_type: &'a KvType,
    /// The name of a hash field or a stream field.
    pub field: &'a str,
    pub score: &'a str,
    /// Of a stream entry.
    pub id: &'a str,
    pub format: TextFormat,
    /// The value, item, member or document.
    pub text: &'a str,
    /// Empty for no expiry.
    pub ttl: &'a str,
    pub unit: TtlUnit,
}

impl NewKey<'_> {
    pub fn change(&self) -> Result<KvKeyChange, String> {
        let key = parse_name(self.name_format, self.name)?;
        let format = match self.kv_type {
            KvType::Json => TextFormat::Json,
            _ => self.format,
        };
        let value = parse_text(format, self.text)?;
        if value.0.len() > MAX_EDIT_BYTES {
            return Err(SaveBlock::TooLarge.message().into());
        }
        let field = || match self.field {
            "" => Err(tr("A field needs a name.")),
            field => Ok(KvBytes(field.into())),
        };
        let first = match self.kv_type {
            KvType::String => KvOp::SetString {
                old: None,
                new: value,
            },
            KvType::Hash => KvOp::HashSet {
                field: field()?,
                old: None,
                new: value,
            },
            KvType::List => KvOp::ListPush {
                value,
                front: false,
            },
            KvType::Set => KvOp::SetAdd { member: value },
            KvType::ZSet => {
                let score = self.score.trim();
                check_score(score)?;
                KvOp::ZSetAdd {
                    member: value,
                    old_score: None,
                    score: score.into(),
                }
            }
            KvType::Stream => {
                let id = Some(self.id.trim()).filter(|id| !matches!(*id, "" | "*"));
                if let Some(id) = id {
                    new_entry_id(id)?;
                }
                KvOp::StreamAdd {
                    id: id.map(String::from),
                    fields: vec![(field()?, value)],
                }
            }
            KvType::Json => {
                // As `kv_apply` checks it, which is stricter than the check of the format.
                serde_json::from_str::<serde_json::Value>(self.text)
                    .map_err(|e| trf!("This is not valid JSON: {err}.", err = e))?;
                KvOp::SetJson {
                    old: None,
                    new: self.text.into(),
                }
            }
            KvType::Other(_) => return Err(tr("Manta cannot create keys of this type.").into()),
        };
        let mut ops = vec![first];
        if !self.ttl.trim().is_empty() {
            ops.push(KvOp::SetTtl {
                ttl_ms: Some(parse_ttl(self.ttl, self.unit)?),
            });
        }
        Ok(KvKeyChange {
            key,
            expected: None,
            ops,
        })
    }
}

/// The exact text of a name, or its display form if it is not text.
pub fn copied_name(name: &KvBytes) -> String {
    name.as_utf8().map_or_else(|| name.display(), String::from)
}

/// The command that reads a key, or the start of a collection.
pub fn read_command(name: &KvBytes, kv_type: &KvType) -> String {
    let (command, rest) = match kv_type {
        KvType::String => ("GET", ""),
        KvType::Hash => ("HSCAN", " 0 COUNT 100"),
        KvType::List => ("LRANGE", " 0 99"),
        KvType::Set => ("SSCAN", " 0 COUNT 100"),
        KvType::ZSet => ("ZRANGE", " 0 99 WITHSCORES"),
        KvType::Stream => ("XREVRANGE", " + - COUNT 100"),
        KvType::Json => ("JSON.GET", ""),
        KvType::Other(_) => ("TYPE", ""),
    };
    format!("{command} {}{rest}", name.to_token())
}

/// Why text cannot be pasted into a box with one line, which would drop its line breaks and tabs.
pub fn paste_refusal(text: &str) -> Option<&'static str> {
    text.contains(DROPPED_BY_INPUT)
        .then_some(tr("Not pasted: the text has a line break or a tab, and this box would drop it."))
}

/// What sending the same change again does, for a user who does not know whether it was saved.
fn again(change: &KvKeyChange) -> &'static str {
    match &change.ops[..] {
        _ if change.expected.is_none() => {
            tr("If the key was created, trying again is refused, but with another name it creates a \
             second key.")
        }
        [KvOp::Rename { .. }] => {
            tr("If the key was renamed, it has the new name, and trying again changes nothing.")
        }
        [KvOp::SetTtl { ttl_ms: Some(_) }] => tr("Trying again sets the same TTL, counted from then."),
        [KvOp::SetTtl { ttl_ms: None }] => {
            tr("Trying again removes the TTL, also one that someone has set since.")
        }
        _ => {
            tr("If the key was deleted, trying again deletes nothing, unless someone has created it \
             again.")
        }
    }
}

/// What to say about a try that changed nothing, or that may have. `None` if it was applied.
/// `sent` is the change, or `None` if the form refused it. `earlier` keeps what trying again does
/// after a try that may have worked.
pub fn failure(
    sent: Option<&KvKeyChange>,
    outcome: Result<KvApplyOutcome, String>,
    earlier: &mut Option<&'static str>,
) -> Option<String> {
    let error = match outcome {
        Ok(KvApplyOutcome::Applied) => return None,
        Ok(KvApplyOutcome::Conflict { reason }) => {
            let (first, rest) = reason.split_at(reason.chars().next().map_or(0, char::len_utf8));
            trf!(
                "{reason}. Nothing was changed.",
                reason = format!("{}{rest}", first.to_uppercase()),
            )
        }
        Err(error) => error,
    };
    let unknown = error.contains(MAYBE_SAVED);
    let sent = sent.filter(|_| unknown || earlier.is_some());
    let Some(again) = sent.map(again).or(*earlier) else {
        return Some(error);
    };
    *earlier = Some(again);
    let error = error.trim_end_matches('.');
    Some(match unknown {
        true => format!("{error}. {again}"),
        false => format!("{error}. {} {again}", tr("An earlier try may have worked.")),
    })
}

#[cfg(test)]
mod tests {
    use manta_core::classifier::redis::parse_cli_args;
    use manta_core::keyvalue::MAX_TTL_SECS;

    use super::*;

    fn bytes(s: &str) -> KvBytes {
        KvBytes(s.as_bytes().to_vec())
    }

    /// Names that a wrong step would change: trimming, `parse_display`, splitting, UTF-8.
    fn names() -> Vec<KvBytes> {
        let texts = [
            "user:42",
            "a b",
            " lead and trail ",
            r#""quoted""#,
            r#"it's "x"\"#,
            r#""\xff""#,
            "a\r\nb",
            "\ttab\n",
            "tên",
            "{\"a\":1}",
            "\0",
        ];
        let mut names: Vec<_> = texts.map(bytes).into();
        names.push(KvBytes(b"bin\xff\x00key".to_vec()));
        names.push(KvBytes((0..=255).collect()));
        names
    }

    fn form(kv_type: &KvType) -> NewKey<'_> {
        NewKey {
            name: "k",
            name_format: TextFormat::Text,
            kv_type,
            field: "f",
            score: "1.5",
            id: "",
            format: TextFormat::Text,
            text: "v",
            ttl: "",
            unit: TtlUnit::Seconds,
        }
    }

    #[test]
    fn each_type_creates_its_first_element() {
        for (kv_type, op) in [
            (
                KvType::String,
                KvOp::SetString {
                    old: None,
                    new: bytes("v"),
                },
            ),
            (
                KvType::Hash,
                KvOp::HashSet {
                    field: bytes("f"),
                    old: None,
                    new: bytes("v"),
                },
            ),
            (
                KvType::List,
                KvOp::ListPush {
                    value: bytes("v"),
                    front: false,
                },
            ),
            (KvType::Set, KvOp::SetAdd { member: bytes("v") }),
            (
                KvType::ZSet,
                KvOp::ZSetAdd {
                    member: bytes("v"),
                    old_score: None,
                    score: "1.5".into(),
                },
            ),
            (
                KvType::Stream,
                KvOp::StreamAdd {
                    id: None,
                    fields: vec![(bytes("f"), bytes("v"))],
                },
            ),
        ] {
            let change = form(&kv_type).change().unwrap();
            let expected = KvKeyChange {
                key: bytes("k"),
                expected: None,
                ops: vec![op.clone()],
            };
            assert_eq!(change, expected);

            let mut with_ttl = form(&kv_type);
            (with_ttl.ttl, with_ttl.unit) = ("2", TtlUnit::Minutes);
            let ttl = KvOp::SetTtl {
                ttl_ms: Some(120_000),
            };
            assert_eq!(with_ttl.change().unwrap().ops, [op, ttl]);
        }
        let mut json = form(&KvType::Json);
        json.text = r#"{"n": 12345678901234567890}"#;
        // Left over from another type: a document is always read as JSON.
        json.format = TextFormat::Hex;
        let op = KvOp::SetJson {
            old: None,
            new: json.text.into(),
        };
        assert_eq!(json.change().unwrap().ops, [op]);
        assert!(form(&KvType::Other("x".into())).change().is_err());
    }

    #[test]
    fn a_new_key_that_the_server_would_refuse_is_refused_in_the_form() {
        type Edit = fn(&mut NewKey);
        let cases: [(KvType, Edit, &str); 11] = [
            (KvType::String, |f| f.name = "", "name"),
            (KvType::Hash, |f| f.field = "", "field"),
            (KvType::Stream, |f| f.field = "", "field"),
            (KvType::ZSet, |f| f.score = "", "score"),
            (KvType::ZSet, |f| f.score = "x", "score"),
            (KvType::Stream, |f| f.id = "0-0", "ID"),
            (KvType::Stream, |f| f.id = "x", "ID"),
            (KvType::Json, |f| f.text = "{", "JSON"),
            (KvType::Json, |f| f.text = "", "JSON"),
            // `kv_apply` refuses it too.
            (KvType::Json, |f| f.text = "1e400", "JSON"),
            (KvType::List, |f| f.ttl = "0", "TTL"),
        ];
        for (kv_type, edit, about) in cases {
            let mut form = form(&kv_type);
            edit(&mut form);
            let error = form.change().unwrap_err();
            assert!(error.contains(about), "{error}");
        }
        let mut large = form(&KvType::String);
        let text = "x".repeat(MAX_EDIT_BYTES + 1);
        large.text = &text;
        assert!(large.change().is_err());
    }

    #[test]
    fn a_value_can_be_empty_or_binary() {
        let mut form = form(&KvType::Set);
        form.text = "";
        assert!(form.change().is_ok());
        (form.text, form.format) = ("ff 00", TextFormat::Hex);
        let member = KvBytes(vec![0xff, 0]);
        assert_eq!(form.change().unwrap().ops, [KvOp::SetAdd { member }]);
        let mut stream = self::form(&KvType::Stream);
        stream.id = " 5-1 ";
        let ops = stream.change().unwrap().ops;
        assert!(matches!(&ops[..], [KvOp::StreamAdd { id: Some(id), .. }] if id == "5-1"));
    }

    #[test]
    fn names_keep_their_bytes() {
        for name in names() {
            let format = name_format(&name);
            let shown = name_text(format, &name).unwrap();
            // The box for a name has one line, and drops these.
            assert!(!shown.contains(['\n', '\r', '\t']), "{name:?}");
            assert_eq!(parse_name(format, &shown).unwrap(), name);
            let hex = name_text(TextFormat::Hex, &name).unwrap();
            assert_eq!(parse_name(TextFormat::Hex, &hex).unwrap(), name);
            if let Some(text) = name.as_utf8() {
                assert_eq!(parse_name(TextFormat::Text, text).unwrap(), name);
            }
            let mut form = form(&KvType::String);
            (form.name, form.name_format) = (&shown, format);
            assert_eq!(form.change().unwrap().key, name);
        }
        assert_eq!(
            name_format(&KvBytes(vec![b'a', 0xff])),
            TextFormat::Hex,
            "not UTF-8"
        );
        assert_eq!(name_format(&bytes("a\r\nb")), TextFormat::Hex);
        assert_eq!(name_format(&bytes("{\"a\":1}")), TextFormat::Text);
        assert!(name_text(TextFormat::Text, &bytes("a\nb")).is_err());
        assert!(parse_name(TextFormat::Text, "").is_err());
        assert!(parse_name(TextFormat::Hex, " ").is_err());
        assert_eq!(parse_name(TextFormat::Text, " ").unwrap(), bytes(" "));
    }

    #[test]
    fn a_ttl_is_a_whole_number_up_to_the_limit_of_the_driver() {
        for (input, unit, ms) in [
            ("1", TtlUnit::Seconds, 1_000),
            (" 90 ", TtlUnit::Seconds, 90_000),
            ("2", TtlUnit::Minutes, 120_000),
            ("3", TtlUnit::Hours, 10_800_000),
            ("4", TtlUnit::Days, 345_600_000),
        ] {
            assert_eq!(parse_ttl(input, unit).unwrap(), ms, "{input}");
        }
        for unit in TtlUnit::ALL {
            let most = MAX_TTL_SECS / unit.secs();
            assert!(parse_ttl(&most.to_string(), unit).unwrap() <= MAX_TTL_SECS * 1000);
            let max = u64::MAX.to_string();
            for input in [
                &*(most + 1).to_string(),
                &max,
                "0",
                "-1",
                "1.5",
                "",
                "x",
                "99999999999999999999",
            ] {
                let error = parse_ttl(input, unit).unwrap_err();
                assert!(error.contains(&thousands(most)), "{input}: {error}");
            }
        }
    }

    #[test]
    fn the_form_says_when_a_key_expires() {
        let now = chrono::Utc
            .with_ymd_and_hms(2026, 12, 31, 23, 59, 0)
            .unwrap();
        assert_eq!(expiry(60_000, now), "Expires on 2027-01-01 at 00:00:00");
        // Later than any date that can be shown.
        assert_eq!(
            expiry(MAX_TTL_SECS * 1000, now),
            "Expires in 285,388,127 years"
        );
    }

    #[test]
    fn commands_read_the_key_and_never_all_of_a_collection() {
        let types = [
            ("GET", KvType::String, ""),
            ("HSCAN", KvType::Hash, "0 COUNT 100"),
            ("LRANGE", KvType::List, "0 99"),
            ("SSCAN", KvType::Set, "0 COUNT 100"),
            ("ZRANGE", KvType::ZSet, "0 99 WITHSCORES"),
            ("XREVRANGE", KvType::Stream, "+ - COUNT 100"),
            ("JSON.GET", KvType::Json, ""),
            ("TYPE", KvType::Other("vectorset".into()), ""),
        ];
        for name in names() {
            for (command, kv_type, rest) in &types {
                let line = read_command(&name, kv_type);
                let mut words = vec![bytes(command), name.clone()];
                words.extend(rest.split_whitespace().map(bytes));
                assert_eq!(parse_cli_args(&line).unwrap(), words, "{line}");
                assert!(!line.contains('\n'), "{line}");
            }
        }
        assert_eq!(
            read_command(&bytes("my key"), &KvType::Hash),
            r#"HSCAN "my key" 0 COUNT 100"#
        );
    }

    #[test]
    fn a_copied_name_is_the_exact_text() {
        for name in names() {
            match name.as_utf8() {
                Some(text) => assert_eq!(copied_name(&name), text),
                None => assert_eq!(copied_name(&name), name.display()),
            }
        }
    }

    #[test]
    fn a_paste_that_the_box_would_change_is_refused() {
        for text in ["a\tb", "a\nb", "a\r\nb", "a\n", "\t"] {
            assert!(paste_refusal(text).is_some(), "{text:?}");
        }
        for text in ["", "a b", " tên ", "\u{a0}", "\u{2028}"] {
            assert_eq!(paste_refusal(text), None, "{text:?}");
        }
    }

    fn sent(expected: Option<KvType>, op: KvOp) -> KvKeyChange {
        KvKeyChange {
            key: bytes("k"),
            expected,
            ops: vec![op],
        }
    }

    #[test]
    fn a_refused_action_says_why() {
        let conflict = |reason: &str| {
            Ok(KvApplyOutcome::Conflict {
                reason: reason.into(),
            })
        };
        let new = sent(None, KvOp::SetAdd { member: bytes("m") });
        let mut earlier = None;
        assert_eq!(
            failure(Some(&new), Ok(KvApplyOutcome::Applied), &mut earlier),
            None
        );
        let exists = conflict("a key with this name already exists");
        assert_eq!(
            failure(Some(&new), exists, &mut earlier).unwrap(),
            "A key with this name already exists. Nothing was changed."
        );
        assert_eq!(
            failure(None, Err("Refused.".into()), &mut earlier).unwrap(),
            "Refused."
        );
        assert_eq!(earlier, None);
    }

    #[test]
    fn after_an_unknown_result_every_answer_says_what_a_second_press_does() {
        let string = || Some(KvType::String);
        let new = KvOp::SetString {
            old: None,
            new: bytes("v"),
        };
        let ttl_ms = Some(1000);
        for (change, hint) in [
            (sent(None, new), "second key"),
            (sent(string(), KvOp::Rename { to: bytes("b") }), "new name"),
            (sent(string(), KvOp::SetTtl { ttl_ms }), "from then"),
            (
                sent(string(), KvOp::SetTtl { ttl_ms: None }),
                "removes the TTL",
            ),
            (sent(string(), KvOp::DeleteKey), "created it again"),
        ] {
            let mut earlier = None;
            let lost = format!("The result is unknown: the change {MAYBE_SAVED}");
            let text = failure(Some(&change), Err(lost.clone()), &mut earlier).unwrap();
            assert!(text.starts_with(&lost) && text.contains(hint), "{text}");
            assert!(!text.contains("earlier try"), "{text}");
            let conflict = KvApplyOutcome::Conflict {
                reason: "the key no longer exists".into(),
            };
            for (sent, outcome) in [
                (None, Err("Refused.".into())),
                (Some(&change), Ok(conflict)),
            ] {
                let text = failure(sent, outcome, &mut earlier).unwrap();
                assert!(text.contains("An earlier try"), "{text}");
                assert!(text.contains(hint), "{text}");
            }
        }
    }

    #[test]
    fn the_hint_is_about_the_last_try() {
        let set = |ttl_ms| sent(Some(KvType::String), KvOp::SetTtl { ttl_ms });
        let mut earlier = None;
        let lost = Err(format!("The change {MAYBE_SAVED}"));
        failure(Some(&set(None)), lost, &mut earlier);
        let refused = || Err("Refused.".into());
        let text = failure(Some(&set(Some(1000))), refused(), &mut earlier).unwrap();
        assert!(text.contains("An earlier try"), "{text}");
        assert!(text.contains("sets the same TTL"), "{text}");
    }
}
