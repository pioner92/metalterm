//! The line model of `settings.toml`: comments, key order and unknown keys survive a
//! round trip because the file is edited line by line, never re-serialised from a tree.

use super::*;

/// A TOML file as the lines it is made of.
///
/// Everything that is not a `key = value` under a known table is a [`Line::Raw`] and is
/// written back byte for byte: comments, blank lines, table headers we do not know,
/// arrays, and any key this build has never heard of.
pub struct Document {
    lines: Vec<Line>,
}

pub(super) enum Line {
    Raw(String),
    Header {
        table: String,
        raw: String,
    },
    Pair {
        table: String,
        key: String,
        /// The text before the value — indentation, the key, the `=` and its spaces.
        prefix: String,
        value: String,
        /// Anything after the value on the same line, a trailing comment included.
        suffix: String,
    },
}

impl Document {
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut lines = Vec::new();
        let mut table = String::new();
        for raw in text.lines() {
            let trimmed = raw.trim();
            if let Some(name) = trimmed
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                && !name.starts_with('[')
            {
                table = name.trim().to_string();
                lines.push(Line::Header {
                    table: table.clone(),
                    raw: raw.to_string(),
                });
                continue;
            }
            match split_pair(raw) {
                Some((prefix, key, value, suffix)) if !trimmed.starts_with('#') => {
                    lines.push(Line::Pair {
                        table: table.clone(),
                        key,
                        prefix,
                        value,
                        suffix,
                    });
                }
                _ => lines.push(Line::Raw(raw.to_string())),
            }
        }
        Self { lines }
    }

    #[must_use]
    pub fn get(&self, table: &str, key: &str) -> Option<&str> {
        self.lines.iter().find_map(|line| match line {
            Line::Pair {
                table: t,
                key: k,
                value,
                ..
            } if t == table && k == key => Some(value.as_str()),
            _ => None,
        })
    }

    /// Rewrites a key in place, or appends it under its table — creating the table at
    /// the end of the file if there is not one.
    ///
    /// In place is the point: the surrounding comment, the indentation and the trailing
    /// note all survive, because only the value span is replaced.
    pub fn set(&mut self, table: &str, key: &str, value: &str) {
        for line in &mut self.lines {
            if let Line::Pair {
                table: t,
                key: k,
                value: v,
                ..
            } = line
                && t == table
                && k == key
            {
                *v = value.to_string();
                return;
            }
        }
        // Last line of the table, so a new key lands with its siblings rather than at the
        // bottom of the file under someone else's header.
        let insert_at = self
            .lines
            .iter()
            .rposition(|line| match line {
                Line::Header { table: t, .. } => t == table,
                Line::Pair { table: t, .. } => t == table,
                Line::Raw(_) => false,
            })
            .map(|index| index + 1);
        let pair = Line::Pair {
            table: table.to_string(),
            key: key.to_string(),
            prefix: format!("{key} = "),
            value: value.to_string(),
            suffix: String::new(),
        };
        match insert_at {
            Some(index) => self.lines.insert(index, pair),
            None => {
                if !self.lines.is_empty() {
                    self.lines.push(Line::Raw(String::new()));
                }
                self.lines.push(Line::Header {
                    table: table.to_string(),
                    raw: format!("[{table}]"),
                });
                self.lines.push(pair);
            }
        }
    }

    /// Drops a key, leaving its table, its comments and everything else in place.
    pub fn remove(&mut self, table: &str, key: &str) {
        self.lines.retain(
            |line| !matches!(line, Line::Pair { table: t, key: k, .. } if t == table && k == key),
        );
    }
}

impl std::fmt::Display for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for line in &self.lines {
            match line {
                Line::Raw(raw) | Line::Header { raw, .. } => writeln!(f, "{raw}")?,
                Line::Pair {
                    prefix,
                    value,
                    suffix,
                    ..
                } => {
                    f.write_str(prefix)?;
                    f.write_str(value)?;
                    f.write_str(suffix)?;
                    f.write_char('\n')?;
                }
            }
        }
        Ok(())
    }
}

/// Splits `key = value  # note` into its four spans, or `None` if the line is not a pair.
pub(super) fn split_pair(raw: &str) -> Option<(String, String, String, String)> {
    let equals = raw.find('=')?;
    let key = raw[..equals].trim();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return None;
    }
    let after = &raw[equals + 1..];
    let value_start = after.len() - after.trim_start().len();
    let body = &after[value_start..];
    // A `#` inside a quoted string is not a comment. One pass, one flag.
    let mut in_string = false;
    let mut escaped = false;
    let mut end = body.len();
    for (index, c) in body.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            '#' if !in_string => {
                end = index;
                break;
            }
            _ => {}
        }
    }
    let value = body[..end].trim_end();
    if value.is_empty() {
        return None;
    }
    let prefix = format!("{}{}", &raw[..equals + 1], &after[..value_start]);
    let suffix = body[value.len()..].to_string();
    Some((prefix, key.to_string(), value.to_string(), suffix))
}
