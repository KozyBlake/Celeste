//! What somebody typed into their VRChat profile, from what VRChat gives
//! back.

use unicode_general_category::{get_general_category, GeneralCategory};
use unicode_normalization::UnicodeNormalization;

/// The ASCII character VRChat replaced with each lookalike in profile text.
fn vrchat_original(c: char) -> char {
    match c {
        '\u{2024}' => '.',  // ONE DOT LEADER
        '\u{2044}' => '/',  // FRACTION SLASH
        '\u{02F8}' => ':',  // MODIFIER LETTER RAISED COLON
        '\u{037E}' => ';',  // GREEK QUESTION MARK
        '\u{201A}' => ',',  // SINGLE LOW-9 QUOTATION MARK
        '\u{01C3}' => '!',  // LATIN LETTER RETROFLEX CLICK
        '\u{2217}' => '*',  // ASTERISK OPERATOR
        '\u{227A}' => '<',  // PRECEDES
        '\u{227B}' => '>',  // SUCCEEDS
        other => other,
    }
}

/// Text as it was typed, for comparison: VRChat's substitutions reversed,
/// compatibility forms folded (which turns the full-width `＠＃％＆＋（）［］｛｝｜`
/// VRChat also uses back into ASCII) and characters that draw nothing
/// removed.
pub fn as_typed(text: &str) -> String {
    text.chars()
        .map(vrchat_original)
        .nfkc()
        .filter(|c| get_general_category(*c) != GeneralCategory::Format)
        .collect()
}

/// The JSON list of strings in `file`, trimmed and in lower case. Written
/// with `defaults` when there is none yet, so there is an example to edit. A
/// damaged one comes back from its newest good backup.
pub(crate) fn word_list(file: &std::path::Path, defaults: &[&str]) -> std::collections::BTreeSet<String> {
    let clean = |words: Vec<String>| {
        words.into_iter().map(|word| word.trim().to_lowercase()).filter(|word| !word.is_empty()).collect()
    };
    if !file.exists() {
        let written = serde_json::to_string_pretty(defaults)
            .map_err(std::io::Error::from)
            .and_then(|json| crate::file_backups::write(file, &json));
        if let Err(error) = written {
            tracing::error!("Could not write {}: {error}", file.display());
        }
    } else if let Some(words) = crate::file_backups::read_or_recover(file, |text| serde_json::from_str(text).ok()) {
        return clean(words);
    }
    clean(defaults.iter().map(|word| word.to_string()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vrchats_lookalike_punctuation_is_put_back() {
        assert_eq!(as_typed("discord\u{2024}gg\u{2044}abc"), "discord.gg/abc");
        assert_eq!(as_typed("https\u{02F8}\u{2044}\u{2044}evil\u{2024}com"), "https://evil.com");
        assert_eq!(as_typed("k\u{200b}ys \u{FF20}me"), "kys @me");
        assert_eq!(as_typed("она/ее"), "она/ее");
    }

    #[test]
    fn a_damaged_list_comes_back_from_its_backup_and_not_the_built_in_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("words.json");
        crate::file_backups::write(&file, r#"["Mine"]"#).unwrap();
        crate::file_backups::write(&file, r#"["mine", "too"]"#).unwrap();
        std::fs::write(&file, "[\"mi").unwrap();
        assert_eq!(word_list(&file, &["built in"]).into_iter().collect::<Vec<_>>(), ["mine"]);
        // Nothing to go back to: the built-in list, never an empty one.
        std::fs::remove_dir_all(dir.path().join("backups")).unwrap();
        std::fs::write(&file, "[\"mi").unwrap();
        assert_eq!(word_list(&file, &["built in"]).into_iter().collect::<Vec<_>>(), ["built in"]);
        std::fs::write(&file, "[]").unwrap();
        assert!(word_list(&file, &["built in"]).is_empty(), "emptied on purpose");
    }
}
