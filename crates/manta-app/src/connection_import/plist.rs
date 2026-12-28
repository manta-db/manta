//! Pure-Rust parser for Apple Property Lists: supports both XML plists and binary plists
//! (`bplist00`) with cycle detection, depth limits, and node-budget guards.

use crate::i18n::tr;
use crate::trf;
use std::collections::HashSet;

use super::xml::{XmlNode, parse_xml};

const MAX_PLIST_BYTES: usize = 16 * 1024 * 1024;
const MAX_PLIST_DEPTH: usize = 64;
const MAX_PLIST_NODES: usize = 65_536;

/// Decoded property list value.
#[derive(Debug, Clone, PartialEq)]
pub enum PlistValue {
    Dict(Vec<(String, PlistValue)>),
    Array(Vec<PlistValue>),
    String(String),
    Integer(i64),
    Real(f64),
    Bool(bool),
    Data(Vec<u8>),
    Null,
}

impl PlistValue {
    pub fn as_dict(&self) -> Option<&[(String, PlistValue)]> {
        match self {
            Self::Dict(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[PlistValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&PlistValue> {
        self.as_dict()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    pub fn as_str_lossy(&self) -> Option<String> {
        match self {
            Self::String(s) => Some(s.clone()),
            Self::Integer(n) => Some(n.to_string()),
            _ => None,
        }
    }

    pub fn as_u16_lossy(&self) -> Option<u16> {
        match self {
            Self::Integer(n) => u16::try_from(*n).ok().filter(|p| *p != 0),
            Self::String(s) => s.trim().parse::<u16>().ok().filter(|p| *p != 0),
            _ => None,
        }
    }

    pub fn as_bool_lossy(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Integer(n) => Some(*n != 0),
            Self::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" => Some(true),
                "0" | "false" | "no" | "" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Parses either a binary (`bplist00`) or UTF-8 XML property list.
pub fn parse_plist(bytes: &[u8]) -> Result<PlistValue, String> {
    if bytes.len() > MAX_PLIST_BYTES {
        return Err(tr("plist exceeds maximum size (16 MiB)").into());
    }
    if bytes.starts_with(b"bplist00") {
        parse_binary_plist(bytes)
    } else {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| tr("plist is neither bplist00 nor valid UTF-8 XML").to_string())?;
        parse_xml_plist(text)
    }
}

// --------------------------------------------------------------------------- XML plist

fn parse_xml_plist(text: &str) -> Result<PlistValue, String> {
    let root = parse_xml(text)?;
    if root.tag != "plist" {
        return Err(trf!("expected <plist> root element, found <{tag}>", tag = root.tag));
    }
    let Some(first) = root.children.first() else {
        return Ok(PlistValue::Null);
    };
    xml_node_to_plist(first, 0)
}

fn xml_node_to_plist(node: &XmlNode, depth: usize) -> Result<PlistValue, String> {
    if depth >= MAX_PLIST_DEPTH {
        return Err(tr("XML plist exceeds maximum depth").into());
    }
    match node.tag.as_str() {
        "dict" => {
            let mut entries = Vec::new();
            let mut idx = 0;
            while idx < node.children.len() {
                let key_node = &node.children[idx];
                if key_node.tag != "key" {
                    return Err(trf!("expected <key> in <dict>, found <{tag}>", tag = key_node.tag));
                }
                let val_node = node
                    .children
                    .get(idx + 1)
                    .ok_or_else(|| trf!("missing value for plist key '{key}'", key = key_node.text))?;
                let val = xml_node_to_plist(val_node, depth + 1)?;
                entries.push((key_node.text.clone(), val));
                idx += 2;
            }
            Ok(PlistValue::Dict(entries))
        }
        "array" => {
            let mut items = Vec::with_capacity(node.children.len());
            for child in &node.children {
                items.push(xml_node_to_plist(child, depth + 1)?);
            }
            Ok(PlistValue::Array(items))
        }
        "string" | "date" => Ok(PlistValue::String(node.text.clone())),
        "integer" => node
            .text
            .trim()
            .parse::<i64>()
            .map(PlistValue::Integer)
            .map_err(|_| trf!("invalid plist integer '{value}'", value = node.text.trim())),
        "real" => node
            .text
            .trim()
            .parse::<f64>()
            .map(PlistValue::Real)
            .map_err(|_| trf!("invalid plist real '{value}'", value = node.text.trim())),
        "true" => Ok(PlistValue::Bool(true)),
        "false" => Ok(PlistValue::Bool(false)),
        "data" => decode_base64(&node.text).map(PlistValue::Data),
        other => Err(trf!("unsupported plist element <{tag}>", tag = other)),
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut vals: Vec<u8> = Vec::with_capacity(input.len());
    let mut padding = 0usize;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return Err(tr("invalid base64 padding in <data>").into());
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(tr("invalid base64 character in <data>").into()),
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i < vals.len() {
        let rem = vals.len() - i;
        if rem == 1 {
            return Err(tr("truncated base64 in <data>").into());
        }
        let a = vals[i];
        let b = vals[i + 1];
        out.push((a << 2) | (b >> 4));
        if rem >= 3 {
            let c = vals[i + 2];
            out.push((b << 4) | (c >> 2));
            if rem >= 4 {
                let d = vals[i + 3];
                out.push((c << 6) | d);
            }
        }
        i += 4;
    }
    Ok(out)
}

// --------------------------------------------------------------------------- Binary plist (`bplist00`)

fn parse_binary_plist(bytes: &[u8]) -> Result<PlistValue, String> {
    if bytes.len() < 40 {
        return Err(tr("binary plist too short").into());
    }
    let trailer = &bytes[bytes.len() - 32..];
    let offset_int_size = trailer[6] as usize;
    let object_ref_size = trailer[7] as usize;
    if !matches!(offset_int_size, 1 | 2 | 4 | 8) || !matches!(object_ref_size, 1 | 2 | 4 | 8) {
        return Err(tr("invalid binary plist trailer integer sizes").into());
    }
    let num_objects = u64::from_be_bytes(trailer[8..16].try_into().unwrap());
    let top_object = u64::from_be_bytes(trailer[16..24].try_into().unwrap());
    let offset_table_offset = u64::from_be_bytes(trailer[24..32].try_into().unwrap());

    let num_objects_usize =
        usize::try_from(num_objects).map_err(|_| tr("binary plist object count overflow"))?;
    if num_objects_usize == 0 || num_objects_usize > MAX_PLIST_NODES {
        return Err(tr("binary plist object count out of bounds").into());
    }
    let top_usize = usize::try_from(top_object).map_err(|_| tr("binary plist top object overflow"))?;
    if top_usize >= num_objects_usize {
        return Err(tr("binary plist top object index out of range").into());
    }
    let table_off =
        usize::try_from(offset_table_offset).map_err(|_| tr("binary plist offset table overflow"))?;
    let table_len = num_objects_usize
        .checked_mul(offset_int_size)
        .ok_or(tr("binary plist offset table size overflow"))?;
    let table_end = table_off
        .checked_add(table_len)
        .ok_or(tr("binary plist offset table end overflow"))?;
    if table_off < 8 || table_end > bytes.len() - 32 {
        return Err(tr("binary plist offset table out of bounds").into());
    }

    let mut offsets = Vec::with_capacity(num_objects_usize);
    for i in 0..num_objects_usize {
        let start = table_off + i * offset_int_size;
        let off = read_be_usize(&bytes[start..start + offset_int_size])?;
        if off < 8 || off >= table_off {
            return Err(tr("binary plist object offset out of bounds").into());
        }
        offsets.push(off);
    }

    let mut ctx = BplistCtx {
        bytes,
        table_off,
        offsets,
        object_ref_size,
        visiting: HashSet::new(),
        decoded_nodes: 0,
    };
    ctx.decode_object(top_usize, 0)
}

struct BplistCtx<'a> {
    bytes: &'a [u8],
    table_off: usize,
    offsets: Vec<usize>,
    object_ref_size: usize,
    visiting: HashSet<usize>,
    decoded_nodes: usize,
}

impl<'a> BplistCtx<'a> {
    fn slice(&self, start: usize, len: usize) -> Result<&'a [u8], String> {
        let end = start
            .checked_add(len)
            .ok_or(tr("binary plist slice overflow"))?;
        if end > self.table_off {
            return Err(tr("binary plist object extends past offset table").into());
        }
        Ok(&self.bytes[start..end])
    }

    fn read_count(&self, pos: usize, info: u8) -> Result<(usize, usize), String> {
        if info != 0x0F {
            return Ok((info as usize, pos));
        }
        let marker = *self.slice(pos, 1)? .first().unwrap();
        if (marker & 0xF0) != 0x10 {
            return Err(tr("expected integer object for extended binary plist length").into());
        }
        let exp = (marker & 0x0F) as u32;
        if exp > 3 {
            return Err(tr("binary plist extended length integer too large").into());
        }
        let byte_len = 1usize << exp;
        let int_bytes = self.slice(pos + 1, byte_len)?;
        let count = read_be_usize(int_bytes)?;
        Ok((count, pos + 1 + byte_len))
    }

    fn decode_object(&mut self, index: usize, depth: usize) -> Result<PlistValue, String> {
        if depth >= MAX_PLIST_DEPTH {
            return Err(tr("binary plist exceeds maximum depth").into());
        }
        self.decoded_nodes += 1;
        if self.decoded_nodes > MAX_PLIST_NODES {
            return Err(tr("binary plist exceeds maximum decoded node budget").into());
        }
        if !self.visiting.insert(index) {
            return Err(tr("cycle detected in binary plist").into());
        }
        let res = self.decode_object_inner(index, depth);
        self.visiting.remove(&index);
        res
    }

    fn decode_object_inner(&mut self, index: usize, depth: usize) -> Result<PlistValue, String> {
        let pos = *self
            .offsets
            .get(index)
            .ok_or(tr("binary plist object ref out of range"))?;
        let marker = self.slice(pos, 1)?[0];
        let kind = marker & 0xF0;
        let info = marker & 0x0F;
        let body = pos + 1;

        match kind {
            0x00 => match info {
                0x00 | 0x0F => Ok(PlistValue::Null),
                0x08 => Ok(PlistValue::Bool(false)),
                0x09 => Ok(PlistValue::Bool(true)),
                _ => Err(trf!("unsupported binary plist singleton 0x{marker}", marker = format!("{:02x}", marker))),
            },
            0x10 => {
                let exp = info as u32;
                if exp > 4 {
                    return Err(tr("binary plist integer size out of range").into());
                }
                let byte_len = 1usize << exp;
                let data = self.slice(body, byte_len)?;
                let val = match byte_len {
                    1 => data[0] as i64,
                    2 => u16::from_be_bytes([data[0], data[1]]) as i64,
                    4 => u32::from_be_bytes(data.try_into().unwrap()) as i64,
                    8 => i64::from_be_bytes(data.try_into().unwrap()),
                    16 => i64::from_be_bytes(data[8..16].try_into().unwrap()),
                    _ => unreachable!(),
                };
                Ok(PlistValue::Integer(val))
            }
            0x20 => {
                let exp = info as u32;
                if exp > 3 {
                    return Err(tr("binary plist real size out of range").into());
                }
                let byte_len = 1usize << exp;
                let data = self.slice(body, byte_len)?;
                let val = match byte_len {
                    4 => f32::from_be_bytes(data.try_into().unwrap()) as f64,
                    8 => f64::from_be_bytes(data.try_into().unwrap()),
                    _ => return Err(tr("unsupported binary plist real width").into()),
                };
                Ok(PlistValue::Real(val))
            }
            0x30 => {
                let data = self.slice(body, 8)?;
                let secs = f64::from_be_bytes(data.try_into().unwrap());
                Ok(PlistValue::Real(secs))
            }
            0x40 => {
                let (len, start) = self.read_count(body, info)?;
                let data = self.slice(start, len)?;
                Ok(PlistValue::Data(data.to_vec()))
            }
            0x50 => {
                let (len, start) = self.read_count(body, info)?;
                let data = self.slice(start, len)?;
                Ok(PlistValue::String(
                    String::from_utf8_lossy(data).into_owned(),
                ))
            }
            0x60 => {
                // `0x6n` encodes UTF-16BE code-unit count (`count * 2` bytes).
                let (code_units, start) = self.read_count(body, info)?;
                let byte_len = code_units
                    .checked_mul(2)
                    .ok_or(tr("binary plist UTF-16BE byte length overflow"))?;
                let data = self.slice(start, byte_len)?;
                let units: Vec<u16> = data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                Ok(PlistValue::String(String::from_utf16_lossy(&units)))
            }
            0x80 => {
                let byte_len = (info as usize) + 1;
                if byte_len > 8 {
                    return Err(tr("binary plist UID width out of range").into());
                }
                let data = self.slice(body, byte_len)?;
                let uid = read_be_usize(data)? as i64;
                Ok(PlistValue::Integer(uid))
            }
            0xA0 | 0xC0 => {
                let (count, start) = self.read_count(body, info)?;
                let total_bytes = count
                    .checked_mul(self.object_ref_size)
                    .ok_or(tr("binary plist array ref length overflow"))?;
                let refs = self.slice(start, total_bytes)?;
                let mut items = Vec::with_capacity(count.min(1024));
                for i in 0..count {
                    let r = read_be_usize(
                        &refs[i * self.object_ref_size..(i + 1) * self.object_ref_size],
                    )?;
                    items.push(self.decode_object(r, depth + 1)?);
                }
                Ok(PlistValue::Array(items))
            }
            0xD0 => {
                let (count, start) = self.read_count(body, info)?;
                let key_bytes = count
                    .checked_mul(self.object_ref_size)
                    .ok_or(tr("binary plist dict ref length overflow"))?;
                let total_bytes = key_bytes
                    .checked_mul(2)
                    .ok_or(tr("binary plist dict total length overflow"))?;
                let refs = self.slice(start, total_bytes)?;
                let mut entries = Vec::with_capacity(count.min(1024));
                for i in 0..count {
                    let key_ref = read_be_usize(
                        &refs[i * self.object_ref_size..(i + 1) * self.object_ref_size],
                    )?;
                    let val_start = key_bytes + i * self.object_ref_size;
                    let val_ref =
                        read_be_usize(&refs[val_start..val_start + self.object_ref_size])?;
                    let key_val = self.decode_object(key_ref, depth + 1)?;
                    let key = key_val
                        .as_str_lossy()
                        .ok_or(tr("binary plist dict key is not a string"))?;
                    let val = self.decode_object(val_ref, depth + 1)?;
                    entries.push((key, val));
                }
                Ok(PlistValue::Dict(entries))
            }
            _ => Err(trf!("unsupported binary plist marker 0x{marker}", marker = format!("{:02x}", marker))),
        }
    }
}

fn read_be_usize(bytes: &[u8]) -> Result<usize, String> {
    let mut acc: u64 = 0;
    for &b in bytes {
        acc = (acc << 8) | (b as u64);
    }
    usize::try_from(acc).map_err(|_| tr("binary plist integer overflow").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xml_plist_with_empty_tags_and_base64_data() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
        <plist version="1.0">
        <dict>
            <key>Name</key><string>Prod</string>
            <key>Port</key><integer>5432</integer>
            <key>TLS</key><true/>
            <key>EmptyStr</key><string/>
            <key>EmptyArr</key><array/>
            <key>Raw</key><data>aGVsbG8=</data>
        </dict>
        </plist>"#;
        let v = parse_plist(xml.as_bytes()).unwrap();
        assert_eq!(v.get("Name").and_then(PlistValue::as_str_lossy).as_deref(), Some("Prod"));
        assert_eq!(v.get("Port").and_then(PlistValue::as_u16_lossy), Some(5432));
        assert_eq!(v.get("TLS").and_then(PlistValue::as_bool_lossy), Some(true));
        assert_eq!(v.get("EmptyStr").and_then(PlistValue::as_str_lossy).as_deref(), Some(""));
        assert_eq!(v.get("EmptyArr").and_then(PlistValue::as_array).unwrap().len(), 0);
        assert_eq!(v.get("Raw"), Some(&PlistValue::Data(b"hello".to_vec())));
    }

    /// Builds a valid minimal `bplist00` buffer from raw encoded object byte slices.
    fn build_bplist(objects: &[Vec<u8>], top: u64) -> Vec<u8> {
        let mut buf = b"bplist00".to_vec();
        let mut offsets = Vec::new();
        for obj in objects {
            offsets.push(buf.len() as u16);
            buf.extend_from_slice(obj);
        }
        let table_off = buf.len() as u64;
        for off in &offsets {
            buf.extend_from_slice(&off.to_be_bytes());
        }
        // 32-byte trailer: 6 unused, offset_int_size=2, object_ref_size=1
        buf.extend_from_slice(&[0u8; 6]);
        buf.push(2);
        buf.push(1);
        buf.extend_from_slice(&(objects.len() as u64).to_be_bytes());
        buf.extend_from_slice(&top.to_be_bytes());
        buf.extend_from_slice(&table_off.to_be_bytes());
        buf
    }

    #[test]
    fn parses_bplist00_dict_utf16be_and_extended_length() {
        // Object 0: Dict with 2 entries: (1 -> 2), (3 -> 4)
        let obj0 = vec![0xD2, 1, 3, 2, 4];
        // Object 1: ASCII string "Name"
        let mut obj1 = vec![0x54];
        obj1.extend_from_slice(b"Name");
        // Object 2: UTF-16BE string "Café" (4 code units = 8 bytes)
        let mut obj2 = vec![0x64];
        for u in "Café".encode_utf16() {
            obj2.extend_from_slice(&u.to_be_bytes());
        }
        // Object 3: ASCII string "Long"
        let mut obj3 = vec![0x54];
        obj3.extend_from_slice(b"Long");
        // Object 4: ASCII string of length 20 (uses 0x0F extended length + 0x10 1-byte int 20)
        let mut obj4 = vec![0x5F, 0x10, 20];
        obj4.extend_from_slice(b"01234567890123456789");

        let bytes = build_bplist(&[obj0, obj1, obj2, obj3, obj4], 0);
        let parsed = parse_plist(&bytes).unwrap();
        assert_eq!(
            parsed.get("Name").and_then(PlistValue::as_str_lossy).as_deref(),
            Some("Café")
        );
        assert_eq!(
            parsed.get("Long").and_then(PlistValue::as_str_lossy).as_deref(),
            Some("01234567890123456789")
        );
    }

    #[test]
    fn rejects_bplist00_cycle_and_dag_bomb() {
        // Cycle: object 0 is array [0]
        let cycle = build_bplist(&[vec![0xA1, 0]], 0);
        assert!(parse_plist(&cycle).unwrap_err().contains("cycle"));

        // Exponential DAG bomb: each level doubles references (2^20 > 65_536)
        let mut objs = Vec::new();
        for i in 0..20u8 {
            objs.push(vec![0xA2, i + 1, i + 1]);
        }
        objs.push(vec![0x09]); // leaf true
        let bomb = build_bplist(&objs, 0);
        assert!(parse_plist(&bomb).unwrap_err().contains("budget"));
    }
}
