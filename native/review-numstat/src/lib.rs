//! Parse Git's optional raw headers followed by NUL-delimited numstat records.
//! Filename-based binary detection stays with the server's file preview policy.
use serde::Serialize;
use std::collections::HashMap;

pub const MAX_INPUT: usize = 16 * 1024 * 1024;
const MAX_RECORDS: usize = 100_000;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Raw<'a> {
    old_mode: &'a str,
    new_mode: &'a str,
    old_oid: &'a str,
    new_oid: &'a str,
    status: &'a str,
}

impl Raw<'_> {
    fn change_type(&self) -> &'static str {
        match self.status.as_bytes()[0] {
            b'A' => "new",
            b'D' => "deleted",
            b'R' if self.status == "R100" => "rename-pure",
            b'R' => "rename-changed",
            _ => "change",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stat<'a> {
    pub path: &'a str,
    pub previous_path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_type: Option<&'static str>,
    pub additions: u64,
    pub deletions: u64,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Parsed<'a> {
    pub files: Vec<Stat<'a>>,
    raw: Vec<(&'a str, Raw<'a>)>,
    pub binary_paths: Vec<&'a str>,
}

#[derive(Debug, PartialEq)]
pub enum ParseError {
    Malformed,
    TooLarge,
}

fn required<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Result<&'a str, ParseError> {
    fields
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(ParseError::Malformed)
}

pub fn parse(input: &str) -> Result<Parsed<'_>, ParseError> {
    use ParseError::{Malformed, TooLarge};
    if input.len() > MAX_INPUT {
        return Err(TooLarge);
    }
    if !input.is_empty() && !input.ends_with('\0') {
        return Err(Malformed);
    }
    let mut parsed = Parsed::default();
    let mut changes = HashMap::new();
    let mut fields = input.split_terminator('\0');
    while let Some(field) = fields.next() {
        if let Some(header) = field.strip_prefix(':') {
            if parsed.raw.len() >= MAX_RECORDS {
                return Err(TooLarge);
            }
            let mut parts = header.split(' ');
            let raw = Raw {
                old_mode: required(&mut parts)?,
                new_mode: required(&mut parts)?,
                old_oid: required(&mut parts)?,
                new_oid: required(&mut parts)?,
                status: required(&mut parts)?,
            };
            if parts.next().is_some() {
                return Err(Malformed);
            }
            if raw.status.starts_with(['R', 'C']) {
                required(&mut fields)?;
            }
            let path = required(&mut fields)?;
            changes.insert(path, raw.change_type());
            parsed.raw.push((path, raw));
            continue;
        }
        if parsed.files.len() >= MAX_RECORDS {
            return Err(TooLarge);
        }
        let (added, rest) = field.split_once('\t').ok_or(Malformed)?;
        let (removed, name) = rest.split_once('\t').ok_or(Malformed)?;
        let (previous_path, path) = if name.is_empty() {
            (Some(required(&mut fields)?), required(&mut fields)?)
        } else {
            (None, name)
        };
        let (additions, deletions) = if (added, removed) == ("-", "-") {
            parsed.binary_paths.push(path);
            (0, 0)
        } else {
            let count = |s: &str| s.parse::<u64>().map_err(|_| Malformed);
            (count(added)?, count(removed)?)
        };
        parsed.files.push(Stat {
            path,
            previous_path,
            change_type: changes.get(path).copied(),
            additions,
            deletions,
        });
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_raw_destinations_with_stats_in_numstat_order() {
        let parsed = parse(concat!(
            ":100644 100755 a b R086\0a\0한\t글\n\0",
            ":100644 100644 b c C100\0src\0dst\0",
            ":100644 000000 d 0 D\0gone\0",
            "-\t-\t\0src\0dst\0",
            "12\t3\t\0a\0한\t글\n\0",
            "0\t1\tgone\0",
        ))
        .unwrap();
        assert_eq!(parsed.binary_paths, ["dst"]);
        assert_eq!(parsed.files[0].change_type, Some("change"));
        assert_eq!(parsed.files[1].previous_path, Some("a"));
        assert_eq!(parsed.files[1].path, "한\t글\n");
        assert_eq!(parsed.files[1].change_type, Some("rename-changed"));
        assert_eq!(parsed.files[2].change_type, Some("deleted"));
        assert_eq!(parsed.raw[0].1.new_mode, "100755");
        assert_eq!(parsed.raw[0].1.old_oid, "a");
    }

    #[test]
    fn plain_numstat_keeps_tabs_and_no_invented_status() {
        let parsed = parse("42\t1\tfirst\tlast\0").unwrap();
        let file = &parsed.files[0];
        assert_eq!(
            (file.path, file.additions, file.deletions),
            ("first\tlast", 42, 1)
        );
        assert!(file.change_type.is_none());
        assert!(parse("").unwrap().files.is_empty());
    }

    #[test]
    fn rejects_incomplete_or_excessive_input_without_a_partial_result() {
        for input in [
            "1\t0\tpath",
            "1\t0\t\0old\0",
            ":1 2 a b R100\0old\0",
            "1\t-\ta\0",
        ] {
            assert_eq!(parse(input).unwrap_err(), ParseError::Malformed);
        }
        assert_eq!(
            parse(&"0\t0\ta\0".repeat(MAX_RECORDS + 1)).unwrap_err(),
            ParseError::TooLarge
        );
    }
}
