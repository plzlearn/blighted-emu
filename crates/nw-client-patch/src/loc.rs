// SPDX-License-Identifier: GPL-3.0-or-later
//! Localization edits: the text of one `<string key="...">` element of a `.loc.xml` file, changed
//! in place; every other byte stays as shipped.

use nw_formats::loc::parse_loc_xml;

const CLOSE_TAG: &str = "</string>";

/// Why a localization edit cannot be made.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LocEditError {
    /// The file is not a localization file the reader accepts.
    #[error("not a localization file: {0}")]
    NotLoc(String),
    /// The key is not in the file exactly once.
    #[error("key `{key}` appears {count} times")]
    KeyCount {
        /// The key.
        key: String,
        /// How often it appears.
        count: usize,
    },
    /// The key's text is not the text the edit expects.
    #[error("key `{key}` reads `{found}`, expected `{expected}`")]
    Original {
        /// The key.
        key: String,
        /// Text in the file.
        found: String,
        /// Text the edit names.
        expected: String,
    },
    /// The element has no plain text body.
    #[error("key `{0}` has no text body to replace")]
    Shape(String),
}

/// The text of `key`, if the file has it once.
pub fn text_of(bytes: &[u8], key: &str) -> Result<String, LocEditError> {
    let file = parse_loc_xml(bytes).map_err(|error| LocEditError::NotLoc(error.to_string()))?;
    let found: Vec<&String> = file
        .entries
        .iter()
        .filter(|(name, _)| name == key)
        .map(|(_, text)| text)
        .collect();
    match found.as_slice() {
        [text] => Ok((*text).clone()),
        _ => Err(LocEditError::KeyCount {
            key: key.to_owned(),
            count: found.len(),
        }),
    }
}

/// Sets the text of `key` from `original` to `text`.
pub fn set_text(
    bytes: &[u8],
    key: &str,
    original: &str,
    text: &str,
) -> Result<Vec<u8>, LocEditError> {
    let found = text_of(bytes, key)?;
    if found != original {
        return Err(LocEditError::Original {
            key: key.to_owned(),
            found,
            expected: original.to_owned(),
        });
    }
    let source =
        std::str::from_utf8(bytes).map_err(|error| LocEditError::NotLoc(error.to_string()))?;
    let open = format!("<string key=\"{key}\"");
    let starts: Vec<usize> = source.match_indices(&open).map(|(at, _)| at).collect();
    let [start] = starts.as_slice() else {
        return Err(LocEditError::KeyCount {
            key: key.to_owned(),
            count: starts.len(),
        });
    };
    let after_name = start + open.len();
    let shape = || LocEditError::Shape(key.to_owned());
    let tag_end = after_name + source[after_name..].find('>').ok_or_else(shape)?;
    if source[..tag_end].ends_with('/') {
        return Err(shape());
    }
    let body_start = tag_end + 1;
    let body_end = body_start + source[body_start..].find(CLOSE_TAG).ok_or_else(shape)?;
    if source[body_start..body_end].contains('<') {
        return Err(shape());
    }
    let mut out = String::with_capacity(source.len() + text.len());
    out.push_str(&source[..body_start]);
    out.push_str(&escape(text));
    out.push_str(&source[body_end..]);
    let written = text_of(out.as_bytes(), key)?;
    if written != text {
        return Err(LocEditError::Original {
            key: key.to_owned(),
            found: written,
            expected: text.to_owned(),
        });
    }
    Ok(out.into_bytes())
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "<resources xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n\t<string key=\"ui_a\">Submit Feedback</string>\n\t<string key=\"ui_a_b\" rel_version=\"7\">Other &amp; more</string>\n</resources>";

    #[test]
    fn one_key_changes_and_every_other_byte_stays() {
        let out = set_text(FILE.as_bytes(), "ui_a", "Submit Feedback", "Layers").expect("set");
        let expected = FILE.replace(">Submit Feedback<", ">Layers<");
        assert_eq!(String::from_utf8(out).expect("utf8"), expected);
    }

    #[test]
    fn text_is_escaped_and_attributes_after_the_key_are_kept() {
        let out = set_text(FILE.as_bytes(), "ui_a_b", "Other & more", "A < B & C").expect("set");
        assert_eq!(text_of(&out, "ui_a_b").expect("read"), "A < B & C");
        assert!(
            String::from_utf8(out)
                .expect("utf8")
                .contains("rel_version=\"7\">A &lt; B &amp; C<")
        );
    }

    #[test]
    fn a_missing_key_or_other_original_is_refused() {
        assert!(matches!(
            set_text(FILE.as_bytes(), "ui_missing", "x", "y"),
            Err(LocEditError::KeyCount { count: 0, .. })
        ));
        assert!(matches!(
            set_text(FILE.as_bytes(), "ui_a", "Something else", "y"),
            Err(LocEditError::Original { .. })
        ));
        let twice = FILE.replace(
            "</resources>",
            "\t<string key=\"ui_a\">x</string>\n</resources>",
        );
        assert!(set_text(twice.as_bytes(), "ui_a", "Submit Feedback", "y").is_err());
        assert!(set_text(b"\xff\xfe", "ui_a", "a", "b").is_err());
    }
}
