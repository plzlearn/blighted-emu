// SPDX-License-Identifier: AGPL-3.0-or-later
//! The field names of datasheet columns: the rule `content-tool codegen` names the fields of the
//! generated row structs by (M1 spec section 4.2), shared with the tools that go back from a
//! field name to its column (the client mod bundle's design rows).

const WORD_SEPARATOR: char = '_';
const PERCENT_WORD: &str = "_pct_";
const PLUS_WORD: &str = "_plus_";
const TRAILING_MINUS_WORD: &str = "_minus";
const DIGIT_PREFIX: &str = "n_";
const EMPTY_NAME: &str = "field";
/// Keywords that cannot be raw identifiers; they get [`KEYWORD_SUFFIX`] instead.
const NON_RAW_KEYWORDS: [&str; 3] = ["crate", "self", "super"];
const KEYWORD_SUFFIX: char = '_';

/// Converts `CamelCase`, `snake_case` and mixed names to `snake_case`.
pub fn snake_case(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (index, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() && index > 0 {
            let previous = chars[index - 1];
            let next_is_lower = chars.get(index + 1).is_some_and(char::is_ascii_lowercase);
            if previous.is_ascii_lowercase()
                || previous.is_ascii_digit()
                || (previous.is_ascii_uppercase() && next_is_lower)
            {
                out.push(WORD_SEPARATOR);
            }
        }
        out.push(ch.to_ascii_lowercase());
    }
    out.split(WORD_SEPARATOR)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(&WORD_SEPARATOR.to_string())
}

/// The field name for one column, before collision handling.
pub fn field_base_name(column: &str) -> String {
    let trimmed = column.trim();
    let last = trimmed.chars().count().saturating_sub(1);
    let mut text = String::with_capacity(trimmed.len());
    for (index, ch) in trimmed.chars().enumerate() {
        match ch {
            '%' => text.push_str(PERCENT_WORD),
            '+' => text.push_str(PLUS_WORD),
            '-' if index == last => text.push_str(TRAILING_MINUS_WORD),
            ch if ch.is_ascii_alphanumeric() => text.push(ch),
            _ => text.push(WORD_SEPARATOR),
        }
    }
    let mut name = snake_case(&text);
    if name.is_empty() {
        name = EMPTY_NAME.to_owned();
    }
    if name.starts_with(|ch: char| ch.is_ascii_digit()) {
        name.insert_str(0, DIGIT_PREFIX);
    }
    if NON_RAW_KEYWORDS.contains(&name.as_str()) {
        name.push(KEYWORD_SUFFIX);
    }
    name
}
