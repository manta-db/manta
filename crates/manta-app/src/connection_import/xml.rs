//! Minimal, bounded, pure-Rust XML DOM parser for external database client config files
//! (XML plists, DataGrip `dataSources.xml`, Navicat `.ncx`).

use crate::i18n::tr;
use crate::trf;
const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
const MAX_XML_DEPTH: usize = 128;
const MAX_XML_NODES: usize = 65_536;

/// One parsed XML element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlNode {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<XmlNode>,
    pub text: String,
}

impl XmlNode {
    /// Value of attribute `name`, if present.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// First direct child element named `tag`.
    pub fn child(&self, tag: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.tag == tag)
    }

    /// Direct child elements named `tag`.
    pub fn children_named<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children.iter().filter(move |c| c.tag == tag)
    }

    /// Reads `name` from an attribute first, falling back to a direct child element's trimmed text.
    pub fn attr_or_child(&self, name: &str) -> Option<&str> {
        if let Some(v) = self.attr(name) {
            return Some(v);
        }
        self.child(name).map(|c| c.text.trim())
    }
}

/// Parses an XML document and returns its root element.
pub fn parse_xml(input: &str) -> Result<XmlNode, String> {
    if input.len() > MAX_XML_BYTES {
        return Err(tr("XML input exceeds maximum size (16 MiB)").into());
    }
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut parser = Parser {
        src: text,
        pos: 0,
        nodes: 0,
    };
    parser.skip_prolog()?;
    let root = parser.parse_element(0)?;
    Ok(root)
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    nodes: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.rest().chars().next() {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn skip_prolog(&mut self) -> Result<(), String> {
        loop {
            self.skip_ws();
            let rest = self.rest();
            if rest.starts_with("<?") {
                let end = rest
                    .find("?>")
                    .ok_or_else(|| tr("unterminated XML processing instruction").to_string())?;
                self.pos += end + 2;
            } else if rest.starts_with("<!--") {
                let end = rest
                    .find("-->")
                    .ok_or_else(|| tr("unterminated XML comment").to_string())?;
                self.pos += end + 3;
            } else if rest.starts_with("<!DOCTYPE") || rest.starts_with("<!doctype") {
                self.skip_doctype()?;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn skip_doctype(&mut self) -> Result<(), String> {
        let mut depth: usize = 0;
        let mut in_quote: Option<char> = None;
        let bytes = self.src.as_bytes();
        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            self.pos += 1;
            if let Some(q) = in_quote {
                if b as char == q {
                    in_quote = None;
                }
                continue;
            }
            match b {
                b'"' | b'\'' => in_quote = Some(b as char),
                b'<' | b'[' => depth += 1,
                b']' => depth = depth.saturating_sub(1),
                b'>' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Err(tr("unterminated DOCTYPE declaration").into())
    }

    fn parse_element(&mut self, depth: usize) -> Result<XmlNode, String> {
        if depth >= MAX_XML_DEPTH {
            return Err(tr("XML nesting exceeds maximum depth").into());
        }
        self.nodes += 1;
        if self.nodes > MAX_XML_NODES {
            return Err(tr("XML document exceeds maximum element count").into());
        }

        if !self.rest().starts_with('<') {
            return Err(tr("expected '<' at start of XML element").into());
        }
        self.pos += 1;
        let tag = self.read_name()?;
        if tag.is_empty() {
            return Err(tr("empty XML tag name").into());
        }

        let mut attrs = Vec::new();
        let self_closing;
        loop {
            self.skip_ws();
            let rest = self.rest();
            if rest.starts_with("/>") {
                self.pos += 2;
                self_closing = true;
                break;
            }
            if rest.starts_with('>') {
                self.pos += 1;
                self_closing = false;
                break;
            }
            if rest.is_empty() {
                return Err(trf!("unterminated opening tag <{tag}>", tag = tag));
            }
            let attr_name = self.read_name()?;
            if attr_name.is_empty() {
                return Err(trf!("invalid attribute in <{tag}>", tag = tag));
            }
            self.skip_ws();
            if !self.rest().starts_with('=') {
                return Err(trf!("expected '=' after attribute {attr_name} in <{tag}>", attr_name = attr_name, tag = tag));
            }
            self.pos += 1;
            self.skip_ws();
            let value = self.read_quoted_value()?;
            attrs.push((attr_name, unescape_entities(&value)));
        }

        let mut node = XmlNode {
            tag: tag.clone(),
            attrs,
            children: Vec::new(),
            text: String::new(),
        };
        if self_closing {
            return Ok(node);
        }

        loop {
            let rest = self.rest();
            if rest.is_empty() {
                return Err(trf!("unclosed XML element <{tag}>", tag = tag));
            }
            if rest.starts_with("</") {
                self.pos += 2;
                let close_tag = self.read_name()?;
                self.skip_ws();
                if !self.rest().starts_with('>') {
                    return Err(trf!("expected '>' after closing tag </{close_tag}>", close_tag = close_tag));
                }
                self.pos += 1;
                if close_tag != tag {
                    return Err(trf!("mismatched closing tag </{close_tag}> for <{tag}>", close_tag = close_tag, tag = tag));
                }
                return Ok(node);
            }
            if rest.starts_with("<!--") {
                let end = rest
                    .find("-->")
                    .ok_or_else(|| tr("unterminated XML comment").to_string())?;
                self.pos += end + 3;
                continue;
            }
            if let Some(after) = rest.strip_prefix("<![CDATA[") {
                let end = after
                    .find("]]>")
                    .ok_or_else(|| tr("unterminated CDATA section").to_string())?;
                node.text.push_str(&after[..end]);
                self.pos += 9 + end + 3;
                continue;
            }
            if rest.starts_with("<?") {
                let end = rest
                    .find("?>")
                    .ok_or_else(|| tr("unterminated processing instruction").to_string())?;
                self.pos += end + 2;
                continue;
            }
            if rest.starts_with('<') {
                let child = self.parse_element(depth + 1)?;
                node.children.push(child);
                continue;
            }
            // Text content until next '<'.
            let next_lt = rest.find('<').unwrap_or(rest.len());
            let chunk = &rest[..next_lt];
            node.text.push_str(&unescape_entities(chunk));
            self.pos += next_lt;
        }
    }

    fn read_name(&mut self) -> Result<String, String> {
        let start = self.pos;
        while let Some(c) = self.rest().chars().next() {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.') {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn read_quoted_value(&mut self) -> Result<String, String> {
        let rest = self.rest();
        let quote = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => q,
            _ => return Err(tr("expected quoted XML attribute value").into()),
        };
        self.pos += 1;
        let start = self.pos;
        let end = self
            .rest()
            .find(quote)
            .ok_or_else(|| tr("unterminated XML attribute value").to_string())?;
        let val = self.src[start..start + end].to_string();
        self.pos += end + 1;
        Ok(val)
    }
}

/// Decodes XML entities in a single pass without panicking on malformed or out-of-range references.
pub fn unescape_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            out.push_str(after);
            return out;
        };
        let entity = &after[..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        if let Some(ch) = decoded {
            out.push(ch);
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bom_quotes_urls_cdata_comments_and_entities() {
        let doc = "\u{feff}<?xml version='1.0' encoding='UTF-8'?>
            <!DOCTYPE root [ <!ELEMENT root ANY> ]>
            <!-- top comment -->
            <root url='jdbc:postgresql://host:5432/db?ssl=true&amp;app=a/b' single=\"ok/>still\">
                <child name='x'><![CDATA[raw <tag> & text]]></child>
                <empty/>
                <entities>&lt;&gt;&quot;&apos;&#65;&#x42;&#x110000;&unknown;</entities>
            </root>";
        let root = parse_xml(doc).unwrap();
        assert_eq!(root.tag, "root");
        assert_eq!(
            root.attr("url"),
            Some("jdbc:postgresql://host:5432/db?ssl=true&app=a/b")
        );
        assert_eq!(root.attr("single"), Some("ok/>still"));
        assert_eq!(root.child("child").unwrap().text, "raw <tag> & text");
        assert!(root.child("empty").unwrap().children.is_empty());
        assert_eq!(
            root.child("entities").unwrap().text,
            "<>\"'AB&#x110000;&unknown;"
        );
        assert_eq!(root.attr_or_child("url"), root.attr("url"));
        assert_eq!(root.attr_or_child("child"), Some("raw <tag> & text"));
    }

    #[test]
    fn enforces_depth_limit() {
        let open = "<a>".repeat(MAX_XML_DEPTH + 2);
        let close = "</a>".repeat(MAX_XML_DEPTH + 2);
        let err = parse_xml(&format!("{open}{close}")).unwrap_err();
        assert!(err.contains("depth"), "{err}");
    }
}
