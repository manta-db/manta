//! Relaxed MQL / MongoDB shell JSON normalizer.
//!
//! Converts MongoDB shell-style object/array literals (unquoted keys, single-quoted strings,
//! trailing commas, `//` and `/* ... */` comments, and BSON shell constructors such as
//! `ObjectId(...)`, `ISODate(...)`, `NumberLong(...)`, `NumberInt(...)`, `NumberDecimal(...)`,
//! and `UUID(...)`) into strict Extended JSON parseable by `serde_json` and `bson`, without
//! mutating string contents.

/// Container context tracked while normalizing relaxed MQL JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Container {
    Object { expect_key: bool },
    Array,
}

/// Normalizes a relaxed MQL JSON expression into strict Extended JSON.
///
/// Handles:
/// - Unquoted object keys (`{ status: 'active', $gte: 10 }`)
/// - Single-quoted strings (`'active'`, `'it\'s "ok"'`)
/// - Trailing commas in objects and arrays (`{ a: 1, }`, `[1, 2,]`)
/// - `//` line comments and `/* ... */` block comments outside strings
/// - BSON shell constructors (with optional `new ` prefix):
///   - `ObjectId("hex")` -> `{"$oid":"hex"}`
///   - `ISODate("iso")` -> `{"$date":"iso"}`
///   - `NumberLong(n | "n")` -> `{"$numberLong":"n"}`
///   - `NumberInt(n | "n")` -> `{"$numberInt":"n"}`
///   - `NumberDecimal("d" | d)` -> `{"$numberDecimal":"d"}`
///   - `UUID("uuid")` -> `{"$uuid":"uuid"}`
pub fn normalize_relaxed_mql_json(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 32);
    let mut stack: Vec<Container> = Vec::new();
    let mut pos = 0usize;

    while pos < len {
        let b = bytes[pos];

        // Whitespace: preserve as-is.
        if b.is_ascii_whitespace() {
            out.push(b as char);
            pos += 1;
            continue;
        }

        // Line comment: `// ...`
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'/' {
            pos = skip_line_comment(bytes, pos);
            continue;
        }

        // Block comment: `/* ... */`
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'*' {
            pos = skip_block_comment(bytes, pos)?;
            continue;
        }

        // Double-quoted string: copy verbatim (ensuring termination).
        if b == b'"' {
            let end = scan_double_quoted_string(input, pos, &mut out)?;
            pos = end;
            continue;
        }

        // Single-quoted string: convert to valid JSON double-quoted string.
        if b == b'\'' {
            let end = scan_single_quoted_string(input, pos, &mut out)?;
            pos = end;
            continue;
        }

        match b {
            b'{' => {
                out.push('{');
                stack.push(Container::Object { expect_key: true });
                pos += 1;
            }
            b'}' => {
                match stack.pop() {
                    Some(Container::Object { .. }) => {}
                    _ => return Err("unexpected `}` in MQL JSON".into()),
                }
                out.push('}');
                pos += 1;
            }
            b'[' => {
                out.push('[');
                stack.push(Container::Array);
                pos += 1;
            }
            b']' => {
                match stack.pop() {
                    Some(Container::Array) => {}
                    _ => return Err("unexpected `]` in MQL JSON".into()),
                }
                out.push(']');
                pos += 1;
            }
            b':' => {
                out.push(':');
                if let Some(Container::Object { expect_key }) = stack.last_mut() {
                    *expect_key = false;
                }
                pos += 1;
            }
            b',' => {
                // Drop trailing comma when immediately followed by `}` or `]` (ignoring ws/comments).
                let next = skip_ws_and_comments(input, pos + 1)?;
                let is_trailing = next < len
                    && match stack.last() {
                        Some(Container::Object { .. }) => bytes[next] == b'}',
                        Some(Container::Array) => bytes[next] == b']',
                        None => false,
                    };
                if !is_trailing {
                    out.push(',');
                    if let Some(Container::Object { expect_key }) = stack.last_mut() {
                        *expect_key = true;
                    }
                }
                pos += 1;
            }
            _ if is_ident_start(b) => {
                let ident_end = scan_ident_end(bytes, pos);
                let ident = &input[pos..ident_end];

                // Unquoted object key when inside an object before `:`.
                if matches!(stack.last(), Some(Container::Object { expect_key: true })) {
                    let after = skip_ws_and_comments(input, ident_end)?;
                    if after < len && bytes[after] == b':' {
                        out.push('"');
                        out.push_str(ident);
                        out.push('"');
                        pos = ident_end;
                        continue;
                    }
                }

                // Optional `new <Constructor>(...)` syntax.
                if ident == "new" {
                    let after_new = skip_ws_and_comments(input, ident_end)?;
                    if after_new > ident_end && after_new < len && is_ident_start(bytes[after_new])
                    {
                        let ctor_end = scan_ident_end(bytes, after_new);
                        let ctor = &input[after_new..ctor_end];
                        if is_bson_constructor(ctor) {
                            let after_ctor = skip_ws_and_comments(input, ctor_end)?;
                            if after_ctor < len && bytes[after_ctor] == b'(' {
                                pos = emit_bson_constructor(input, ctor, after_ctor, &mut out)?;
                                continue;
                            }
                        }
                    }
                }

                // Bare BSON shell constructor: `ObjectId(...)`, `ISODate(...)`, etc.
                if is_bson_constructor(ident) {
                    let after_ident = skip_ws_and_comments(input, ident_end)?;
                    if after_ident < len && bytes[after_ident] == b'(' {
                        pos = emit_bson_constructor(input, ident, after_ident, &mut out)?;
                        continue;
                    }
                }

                // Literal keywords (`true`, `false`, `null`) or other tokens pass through verbatim.
                out.push_str(ident);
                pos = ident_end;
            }
            _ => {
                let ch = input[pos..].chars().next().unwrap();
                out.push(ch);
                pos += ch.len_utf8();
            }
        }
    }

    if !stack.is_empty() {
        return Err("unclosed `{` or `[` in MQL JSON".into());
    }

    Ok(out)
}

/// Skips ASCII whitespace, `//` line comments, and `/* ... */` block comments starting at `pos`.
pub(crate) fn skip_ws_and_comments(input: &str, mut pos: usize) -> Result<usize, String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    while pos < len {
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
            pos += 1;
        } else if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'/' {
            pos = skip_line_comment(bytes, pos);
        } else if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'*' {
            pos = skip_block_comment(bytes, pos)?;
        } else {
            break;
        }
    }
    Ok(pos)
}

fn skip_line_comment(bytes: &[u8], mut pos: usize) -> usize {
    pos += 2;
    while pos < bytes.len() && bytes[pos] != b'\n' {
        pos += 1;
    }
    pos
}

fn skip_block_comment(bytes: &[u8], mut pos: usize) -> Result<usize, String> {
    pos += 2;
    while pos + 1 < bytes.len() {
        if bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
            return Ok(pos + 2);
        }
        pos += 1;
    }
    Err("unterminated block comment in MQL input".into())
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn scan_ident_end(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && is_ident_continue(bytes[pos]) {
        pos += 1;
    }
    pos
}

fn is_bson_constructor(name: &str) -> bool {
    matches!(
        name,
        "ObjectId" | "ISODate" | "NumberLong" | "NumberInt" | "NumberDecimal" | "UUID"
    )
}

fn scan_double_quoted_string(input: &str, start: usize, out: &mut String) -> Result<usize, String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    out.push('"');
    let mut pos = start + 1;
    let mut escaped = false;
    while pos < len {
        let ch = input[pos..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        out.push(ch);
        pos += ch_len;
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Ok(pos);
        }
    }
    Err("unterminated double-quoted string in MQL JSON".into())
}

fn scan_single_quoted_string(input: &str, start: usize, out: &mut String) -> Result<usize, String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    out.push('"');
    let mut pos = start + 1;
    while pos < len {
        let ch = input[pos..].chars().next().unwrap();
        pos += ch.len_utf8();
        if ch == '\\' {
            if pos >= len {
                return Err("unterminated escape sequence in single-quoted string".into());
            }
            let next = input[pos..].chars().next().unwrap();
            pos += next.len_utf8();
            match next {
                '\'' => out.push('\''),
                '"' => out.push_str("\\\""),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else if ch == '"' {
            out.push_str("\\\"");
        } else if ch == '\'' {
            out.push('"');
            return Ok(pos);
        } else {
            out.push(ch);
        }
    }
    Err("unterminated single-quoted string in MQL JSON".into())
}

fn emit_bson_constructor(
    input: &str,
    ctor: &str,
    open_paren: usize,
    out: &mut String,
) -> Result<usize, String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let arg_start = skip_ws_and_comments(input, open_paren + 1)?;
    if arg_start >= len {
        return Err(format!("unterminated `{ctor}(...)` constructor"));
    }

    let (ext_key, allow_number, allow_decimal) = match ctor {
        "ObjectId" => ("$oid", false, false),
        "ISODate" => ("$date", false, false),
        "UUID" => ("$uuid", false, false),
        "NumberLong" => ("$numberLong", true, false),
        "NumberInt" => ("$numberInt", true, false),
        "NumberDecimal" => ("$numberDecimal", true, true),
        _ => unreachable!(),
    };

    let mut json_arg = String::new();
    let after_arg = match bytes[arg_start] {
        b'"' => scan_double_quoted_string(input, arg_start, &mut json_arg)?,
        b'\'' => scan_single_quoted_string(input, arg_start, &mut json_arg)?,
        _ if allow_number => {
            let end = scan_numeric_literal(bytes, arg_start, allow_decimal).ok_or_else(|| {
                format!("`{ctor}(...)` expects a numeric or string literal argument")
            })?;
            json_arg.push('"');
            json_arg.push_str(&input[arg_start..end]);
            json_arg.push('"');
            end
        }
        _ => {
            return Err(format!(
                "`{ctor}(...)` expects a quoted string literal argument"
            ));
        }
    };

    if json_arg == "\"\"" {
        return Err(format!("`{ctor}(...)` argument cannot be empty"));
    }

    let close_paren = skip_ws_and_comments(input, after_arg)?;
    if close_paren >= len || bytes[close_paren] != b')' {
        return Err(format!(
            "`{ctor}(...)` expects a single argument followed by `)`"
        ));
    }

    out.push_str("{\"");
    out.push_str(ext_key);
    out.push_str("\":");
    out.push_str(&json_arg);
    out.push('}');
    Ok(close_paren + 1)
}

fn scan_numeric_literal(bytes: &[u8], start: usize, allow_decimal: bool) -> Option<usize> {
    let mut pos = start;
    if pos < bytes.len() && bytes[pos] == b'-' {
        pos += 1;
    }
    let digits_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    if pos == digits_start {
        return None;
    }
    if allow_decimal {
        if pos < bytes.len() && bytes[pos] == b'.' {
            pos += 1;
            let frac_start = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            if pos == frac_start {
                return None;
            }
        }
        if pos < bytes.len() && (bytes[pos] == b'e' || bytes[pos] == b'E') {
            pos += 1;
            if pos < bytes.len() && (bytes[pos] == b'+' || bytes[pos] == b'-') {
                pos += 1;
            }
            let exp_start = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            if pos == exp_start {
                return None;
            }
        }
    }
    Some(pos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn parse_normalized(input: &str) -> Value {
        let norm = normalize_relaxed_mql_json(input).expect("normalize_relaxed_mql_json failed");
        serde_json::from_str(&norm)
            .unwrap_or_else(|e| panic!("invalid JSON `{norm}` from `{input}`: {e}"))
    }

    #[test]
    fn normalizes_unquoted_keys_single_quotes_and_trailing_commas() {
        let v = parse_normalized(
            r#"{
                status: 'active',
                $and: [
                    { age: { $gte: 18, }, },
                    { note: 'it\'s "fine"', },
                ],
                flag: true,
                empty: null,
            }"#,
        );
        assert_eq!(
            v,
            json!({
                "status": "active",
                "$and": [
                    { "age": { "$gte": 18 } },
                    { "note": "it's \"fine\"" }
                ],
                "flag": true,
                "empty": null
            })
        );
    }

    #[test]
    fn normalizes_all_bson_shell_constructors() {
        let v = parse_normalized(
            r#"{
                _id: ObjectId("507f1f77bcf86cd799439011"),
                altId: new ObjectId('507f1f77bcf86cd799439012'),
                createdAt: ISODate("2025-01-02T03:04:05Z"),
                updatedAt: new ISODate('2025-06-07T08:09:10Z'),
                bigNum: NumberLong(9007199254740993),
                negLong: NumberLong("-42"),
                smallInt: NumberInt(7),
                price: NumberDecimal("19.99"),
                rate: NumberDecimal(0.05),
                traceId: UUID("550e8400-e29b-41d4-a716-446655440000"),
            }"#,
        );
        assert_eq!(
            v,
            json!({
                "_id": { "$oid": "507f1f77bcf86cd799439011" },
                "altId": { "$oid": "507f1f77bcf86cd799439012" },
                "createdAt": { "$date": "2025-01-02T03:04:05Z" },
                "updatedAt": { "$date": "2025-06-07T08:09:10Z" },
                "bigNum": { "$numberLong": "9007199254740993" },
                "negLong": { "$numberLong": "-42" },
                "smallInt": { "$numberInt": "7" },
                "price": { "$numberDecimal": "19.99" },
                "rate": { "$numberDecimal": "0.05" },
                "traceId": { "$uuid": "550e8400-e29b-41d4-a716-446655440000" }
            })
        );
    }

    #[test]
    fn leaves_string_contents_and_urls_untouched() {
        let v = parse_normalized(
            r#"{
                literal: "ObjectId('507f1f77bcf86cd799439011') { foo: 'bar', }",
                single: 'ISODate("2025-01-01") // not a comment /* nope */',
                url: "https://example.com/a//b/*c*/"
            }"#,
        );
        assert_eq!(
            v,
            json!({
                "literal": "ObjectId('507f1f77bcf86cd799439011') { foo: 'bar', }",
                "single": "ISODate(\"2025-01-01\") // not a comment /* nope */",
                "url": "https://example.com/a//b/*c*/"
            })
        );
    }

    #[test]
    fn strips_comments_outside_strings_and_rejects_unclosed() {
        let v = parse_normalized(
            r#"{
                // line comment
                a: 1, /* block comment */
                b: [1, /* inline */ 2,]
            }"#,
        );
        assert_eq!(v, json!({ "a": 1, "b": [1, 2] }));

        assert!(normalize_relaxed_mql_json("{ a: 1 /* unclosed }").is_err());
        assert!(normalize_relaxed_mql_json("{ a: 'unterminated }").is_err());
        assert!(normalize_relaxed_mql_json("{ a: \"unterminated }").is_err());
        assert!(normalize_relaxed_mql_json("{ a: ObjectId() }").is_err());
        assert!(normalize_relaxed_mql_json("{ a: ObjectId(123) }").is_err());
        assert!(normalize_relaxed_mql_json("{ a: 1 ").is_err());
    }
}
