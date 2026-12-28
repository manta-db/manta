//! File kind detection, UTF-8 BOM handling, CSV delimiter auto-detection, and SQL preview reading.

use crate::i18n::tr;
use crate::trf;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use flate2::read::GzDecoder;

use crate::export::Delimiter;

use super::{DataFormat, FileProbe, ImportFileKind};

const PROBE_BYTES: usize = 64 * 1024;

/// Strips a leading UTF-8 BOM (`\u{FEFF}`) if present.
pub fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

/// Inspects `path` by extension and a 64 KB prefix to classify it as a supported data or SQL file.
pub fn probe_file(path: &Path, allow_sql: bool) -> Result<FileProbe, String> {
    let meta = std::fs::metadata(path).map_err(|e| trf!("Cannot read file: {err}", err = e))?;
    if !meta.is_file() {
        return Err(tr("Selected path is not a file").into());
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let lower = file_name.to_ascii_lowercase();

    let (kind, detected_delimiter) = if lower.ends_with(".sql.gz") {
        if !allow_sql {
            return Err(tr("SQL files can only be imported at the database level").into());
        }
        (ImportFileKind::Sql { gzip: true }, Delimiter::Comma)
    } else if lower.ends_with(".sql") {
        if !allow_sql {
            return Err(tr("SQL files can only be imported at the database level").into());
        }
        (ImportFileKind::Sql { gzip: false }, Delimiter::Comma)
    } else if lower.ends_with(".tsv") {
        (ImportFileKind::Data(DataFormat::Tsv), Delimiter::Tab)
    } else if lower.ends_with(".csv") {
        let prefix = read_prefix_text(path)?;
        let delim = detect_delimiter(strip_bom(&prefix));
        (ImportFileKind::Data(DataFormat::Csv), delim)
    } else if lower.ends_with(".xlsx") {
        (ImportFileKind::Data(DataFormat::Xlsx), Delimiter::Comma)
    } else if lower.ends_with(".jsonl") || lower.ends_with(".ndjson") {
        (ImportFileKind::Data(DataFormat::JsonLines), Delimiter::Comma)
    } else if lower.ends_with(".json") {
        let prefix = read_prefix_text(path)?;
        let first = strip_bom(&prefix).trim_start().chars().next();
        match first {
            Some('[') => (ImportFileKind::Data(DataFormat::JsonArray), Delimiter::Comma),
            Some('{') => (ImportFileKind::Data(DataFormat::JsonLines), Delimiter::Comma),
            None => return Err(tr("JSON file is empty").into()),
            Some(_) => {
                return Err(
                    tr("Unsupported JSON root: expected an array of objects or JSON Lines").into(),
                );
            }
        }
    } else {
        return Err(if allow_sql {
            trf!(
                "Unsupported file type for \"{file}\". Supported: CSV, TSV, JSON, JSONL, XLSX, SQL, or SQL.GZ.",
                file = file_name,
            )
        } else {
            trf!(
                "Unsupported file type for \"{file}\". Supported: CSV, TSV, JSON, JSONL, or XLSX.",
                file = file_name,
            )
        });
    };

    Ok(FileProbe {
        path: path.to_path_buf(),
        file_name,
        file_size: meta.len(),
        kind,
        detected_delimiter,
    })
}

fn read_prefix_text(path: &Path) -> Result<String, String> {
    let f = File::open(path).map_err(|e| trf!("Cannot open file: {err}", err = e))?;
    let mut buf = Vec::with_capacity(PROBE_BYTES.min(8192));
    f.take(PROBE_BYTES as u64)
        .read_to_end(&mut buf)
        .map_err(|e| trf!("Cannot read file: {err}", err = e))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Reads up to `max_lines` lines from a `.sql` or `.sql.gz` file for the Import SQL preview.
pub fn read_sql_preview(path: &Path, gzip: bool, max_lines: usize) -> Result<String, String> {
    let f = File::open(path).map_err(|e| trf!("Cannot open SQL file: {err}", err = e))?;
    let reader: Box<dyn Read> = if gzip {
        Box::new(GzDecoder::new(f))
    } else {
        Box::new(f)
    };
    let mut buf_reader = BufReader::new(reader);
    let mut lines = Vec::new();
    let mut line = String::new();
    while lines.len() < max_lines {
        line.clear();
        let n = buf_reader
            .read_line(&mut line)
            .map_err(|e| trf!("Cannot read SQL preview: {err}", err = e))?;
        if n == 0 {
            break;
        }
        let cleaned = line.trim_end_matches(['\r', '\n']);
        let cleaned = if lines.is_empty() {
            strip_bom(cleaned)
        } else {
            cleaned
        };
        lines.push(cleaned.to_string());
    }
    Ok(lines.join("\n"))
}

/// Scores `,`, `;`, `\t` across the first 20 non-empty lines of `sample` to guess the delimiter.
pub fn detect_delimiter(sample: &str) -> Delimiter {
    let candidates = [Delimiter::Comma, Delimiter::Semicolon, Delimiter::Tab];
    let lines: Vec<&str> = sample
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(20)
        .collect();
    if lines.is_empty() {
        return Delimiter::Comma;
    }

    let mut best = Delimiter::Comma;
    let mut best_score: i64 = i64::MIN;

    for delim in candidates {
        let mut counts = Vec::with_capacity(lines.len());
        let ch = delim.byte() as char;
        for line in &lines {
            let mut in_quotes = false;
            let mut count = 1usize;
            for c in line.chars() {
                if c == '"' {
                    in_quotes = !in_quotes;
                } else if c == ch && !in_quotes {
                    count += 1;
                }
            }
            counts.push(count);
        }
        let min_c = *counts.iter().min().unwrap_or(&1);
        let max_c = *counts.iter().max().unwrap_or(&1);
        if max_c <= 1 {
            continue;
        }
        let consistent = counts.iter().filter(|&&c| c == counts[0]).count() as i64;
        let spread = (max_c - min_c) as i64;
        let score = consistent * 100 - spread * 25 + (counts[0] as i64).min(20);
        if score > best_score {
            best_score = score;
            best = delim;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use tempfile::TempDir;

    use super::*;
    use crate::import::{DataFormat, ImportFileKind};

    #[test]
    fn probe_routes_supported_extensions_and_rejects_unknown() {
        let dir = TempDir::new().unwrap();
        let csv_p = dir.path().join("a.csv");
        std::fs::write(&csv_p, "\u{feff}id;name\n1;alice\n2;bob\n").unwrap();
        let p = probe_file(&csv_p, false).unwrap();
        assert_eq!(p.kind, ImportFileKind::Data(DataFormat::Csv));
        assert_eq!(p.detected_delimiter, Delimiter::Semicolon);

        let tsv_p = dir.path().join("a.tsv");
        std::fs::write(&tsv_p, "id\tname\n1\talice\n").unwrap();
        let p = probe_file(&tsv_p, false).unwrap();
        assert_eq!(p.kind, ImportFileKind::Data(DataFormat::Tsv));
        assert_eq!(p.detected_delimiter, Delimiter::Tab);

        let json_p = dir.path().join("a.json");
        std::fs::write(&json_p, "\u{feff} [{\"id\":1}]").unwrap();
        assert_eq!(
            probe_file(&json_p, false).unwrap().kind,
            ImportFileKind::Data(DataFormat::JsonArray)
        );

        let jsonl_p = dir.path().join("a.ndjson");
        std::fs::write(&jsonl_p, "{\"id\":1}\n{\"id\":2}\n").unwrap();
        assert_eq!(
            probe_file(&jsonl_p, false).unwrap().kind,
            ImportFileKind::Data(DataFormat::JsonLines)
        );

        let sql_p = dir.path().join("dump.sql");
        std::fs::write(&sql_p, "SELECT 1;\n").unwrap();
        assert!(probe_file(&sql_p, false).is_err());
        assert_eq!(
            probe_file(&sql_p, true).unwrap().kind,
            ImportFileKind::Sql { gzip: false }
        );

        let gz_p = dir.path().join("dump.sql.gz");
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(b"-- line 1\nSELECT 1;\nSELECT 2;\n").unwrap();
        std::fs::write(&gz_p, gz.finish().unwrap()).unwrap();
        assert_eq!(
            probe_file(&gz_p, true).unwrap().kind,
            ImportFileKind::Sql { gzip: true }
        );
        let preview = read_sql_preview(&gz_p, true, 2).unwrap();
        assert_eq!(preview, "-- line 1\nSELECT 1;");

        let xlsx_p = dir.path().join("sheet.xlsx");
        std::fs::write(&xlsx_p, b"PK").unwrap();
        assert_eq!(
            probe_file(&xlsx_p, true).unwrap().kind,
            ImportFileKind::Data(DataFormat::Xlsx)
        );

        let bad_p = dir.path().join("sheet.xls");
        std::fs::write(&bad_p, b"x").unwrap();
        assert!(probe_file(&bad_p, true).is_err());
    }
}
