//! Port of `net.sybyline.scarlet.util.Names`.
//!
//! Display-name analysis for moderation and TTS: does a name mix writing
//! systems (the classic impersonation trick — `Вlake` with a Cyrillic В
//! reads as `Blake` on a nameplate but is a different account), can it be
//! rendered readably in ASCII, and which scripts is it actually written in.
//!
//! ## Crate equivalents for the Java facilities
//!
//! | Java | Rust |
//! |---|---|
//! | `Character.UnicodeScript.of` | `unicode_script::Script::from` |
//! | `Character.getType` | `unicode_general_category::get_general_category` |
//! | `Normalizer.normalize(.., NFKD)` | `unicode_normalization::UnicodeNormalization::nfkd` |
//! | `Junidecode.unidecode` | `deunicode::deunicode` |
//!
//! `deunicode` emits `[?]` for codepoints it has no transliteration for,
//! exactly as junidecode does, so the same `\[\?\]`-stripping step applies.
//!
//! The two hand-written tables (stroke-Latin and visual confusables) are
//! transcribed verbatim from the Java source — they are the part a
//! "reasonable equivalent" would silently get wrong, so they are diffed
//! against it rather than rewritten from knowledge of Unicode.

use unicode_general_category::GeneralCategory;
use unicode_normalization::UnicodeNormalization;
use unicode_script::{Script, UnicodeScript};

/// Port of `Names.toAscii`: a readable ASCII rendering of `name`, or `None`
/// when nothing readable is left.
pub fn to_ascii(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let n = strip_control_or_format(name);
    let n = strip_decorative_noise(&n);
    let n = map_stroke_latin(&n);
    let n: String = n.nfkd().collect();
    let mut n = strip_combining_marks(&n);
    if !n.is_ascii() {
        n = deunicode::deunicode(&n);
        n = n.replace("[?]", "");
        n = strip_combining_marks(&n);
        n = n.chars().filter(|c| c.is_ascii()).collect();
    }
    let n = collapse_whitespace(&n);
    if n.is_empty() {
        None
    } else {
        Some(n)
    }
}

/// Port of `Names.toAscii(String, String)`.
pub fn to_ascii_or(name: &str, fallback: &str) -> String {
    to_ascii(name).unwrap_or_else(|| fallback.to_string())
}

/// Port of `Names.toVisualAscii`: like [`to_ascii`], but only for names that
/// already *look* Latin — confusable codepoints are replaced by the Latin
/// letter they impersonate, so `Аpple` (Cyrillic А) reads as `Apple`, which
/// is what the moderator sees on the nameplate. `None` when the name isn't
/// visually Latin.
pub fn to_visual_ascii(name: &str) -> Option<String> {
    if name.is_empty() || !has_latin_letter(name) {
        return None;
    }
    let n = strip_control_or_format(name);
    let n = strip_decorative_noise(&n);
    let n = map_stroke_latin(&n);
    let n = map_visual_latin_confusables(&n);
    let n: String = n.nfkd().collect();
    let n = strip_combining_marks(&n);
    if !n.is_ascii() {
        return None;
    }
    let n = collapse_whitespace(&n);
    if n.is_empty() {
        None
    } else {
        Some(n)
    }
}

/// A name reduced to how it looks, for spotting one account dressed up as
/// another.
///
/// The mixed-letter check catches a name that borrows letters from another
/// alphabet. It cannot catch a name built only from Latin lookalikes, such
/// as fullwidth `Ｃｈｕｒｃｈ` or `ɑ` for `a`, because those are all the
/// Latin alphabet. Two names with the same skeleton look the same on a
/// nameplate: lookalike letters become the letter they imitate, case and
/// separators are dropped, and the usual swaps (`1`, `I` and `l`; `0` and
/// `o`; `rn` and `m`; `vv` and `w`) are folded together. `None` for names
/// too short to compare without false alarms.
///
/// A name can also be built without one real Latin letter: `Аӏех` is all
/// Cyrillic, and `🅱🅻🅰🅺🅴` is all symbols. Both are read by their shape here.
/// That only matters next to another name, so a Cyrillic name is never
/// remarked on for being Cyrillic.
pub fn name_skeleton(name: &str) -> Option<String> {
    let name = open_enclosed_letters(name);
    let base = by_shape(&name).or_else(|| to_visual_ascii(&name)).or_else(|| to_ascii(&name))?;
    let mut folded = String::with_capacity(base.len());
    for c in base.to_lowercase().chars() {
        match c {
            '1' | 'i' | '|' | '!' => folded.push('l'),
            '0' => folded.push('o'),
            '5' => folded.push('s'),
            c if c.is_ascii_alphanumeric() => folded.push(c),
            _ => {}
        }
    }
    let folded = folded.replace("rn", "m").replace("vv", "w");
    (folded.chars().count() >= 3).then_some(folded)
}

/// The Latin letters a name looks like, when every letter in it looks like
/// one.
fn by_shape(name: &str) -> Option<String> {
    let shaped: String = map_visual_latin_confusables(&strip_control_or_format(name))
        .chars()
        .map(|c| match c {
            'һ' | 'н' | 'Һ' => 'h',
            'в' => 'b',
            'к' => 'k',
            'м' => 'm',
            'т' => 't',
            'ԁ' => 'd',
            'ѵ' => 'v',
            'Ꮯ' => 'c',
            other => other,
        })
        .collect();
    let visual = to_visual_ascii(&shaped)?;
    let letters = |text: &str| text.chars().filter(|c| is_letter_like(*c)).count();
    (letters(&visual) == letters(&shaped)).then_some(visual)
}

/// Letters drawn in a circle, a box or brackets as plain ones. Two of the
/// letters flags are made of are left alone, being a flag.
fn open_enclosed_letters(name: &str) -> String {
    let letter = |c: char, first: u32| char::from_u32(u32::from('A') + u32::from(c) - first);
    let is_flag_part = |c: &char| ('\u{1F1E6}'..='\u{1F1FF}').contains(c);
    let chars: Vec<char> = name.chars().collect();
    let mut opened = String::with_capacity(name.len());
    for run in chars.chunk_by(|a, b| is_flag_part(a) == is_flag_part(b)) {
        if is_flag_part(&run[0]) && run.len() == 2 {
            opened.extend(run);
            continue;
        }
        opened.extend(run.iter().map(|&c| {
            match c {
                '\u{249C}'..='\u{24B5}' => letter(c, 0x249C),
                '\u{24B6}'..='\u{24CF}' => letter(c, 0x24B6),
                '\u{24D0}'..='\u{24E9}' => letter(c, 0x24D0),
                '\u{1F110}'..='\u{1F129}' => letter(c, 0x1F110),
                '\u{1F130}'..='\u{1F149}' => letter(c, 0x1F130),
                '\u{1F150}'..='\u{1F169}' => letter(c, 0x1F150),
                '\u{1F170}'..='\u{1F189}' => letter(c, 0x1F170),
                '\u{1F1E6}'..='\u{1F1FF}' => letter(c, 0x1F1E6),
                _ => None,
            }
            .unwrap_or(c)
        }));
    }
    opened
}

/// Whether a name carries characters that draw nothing, or that reorder
/// the text around them: zero-width spaces, direction overrides, filler
/// characters and the like. They let a name look identical to someone
/// else's while being a different name, or look different from how it is
/// stored. A joiner between two symbols, which builds emoji, doesn't count.
pub fn has_hidden_characters(name: &str) -> bool {
    let chars: Vec<char> = name.chars().collect();
    chars.iter().enumerate().any(|(index, &c)| {
        if c == '\u{200D}' {
            let symbol = |i: Option<usize>| {
                i.and_then(|i| chars.get(i)).is_some_and(|c| {
                    matches!(
                        unicode_general_category::get_general_category(*c),
                        GeneralCategory::OtherSymbol | GeneralCategory::ModifierSymbol
                    ) || ('\u{1F000}'..='\u{1FAFF}').contains(c)
                })
            };
            return !(symbol(index.checked_sub(1)) && symbol(Some(index + 1)));
        }
        matches!(
            c,
            '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{180E}'
                | '\u{200B}' | '\u{200C}' | '\u{200E}' | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{2800}' | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}'
        )
    })
}

/// Port of `Names.hasLatinLetter`.
pub fn has_latin_letter(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let n = strip_control_or_format(name);
    let n = map_stroke_latin(&n);
    let n: String = n.nfkd().collect();
    n.chars().filter(|c| is_letter_like(*c)).any(|c| c.script() == Script::Latin)
}

/// Port of `Names.hasMixedLetterScripts`: true when the name's letters come
/// from more than one writing system. This is the impersonation signal.
pub fn has_mixed_letter_scripts(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    // `Script` is only `PartialEq`, so this is a small `Vec` rather than a
    // set — it never holds more than two entries before returning anyway.
    let mut seen: Vec<Script> = Vec::new();
    for c in name.chars() {
        if !is_letter_like(c) {
            continue;
        }
        let script = c.script();
        if matches!(script, Script::Common | Script::Inherited | Script::Unknown) {
            continue;
        }
        if !seen.contains(&script) {
            seen.push(script);
        }
        if seen.len() > 1 {
            return true;
        }
    }
    false
}

/// Port of `Names.isEntirelyInScripts`: every letter belongs to one of
/// `scripts` (ignoring neutral characters), and there is at least one
/// letter. Lets TTS leave a name already written in the user's own script
/// native instead of romanising it.
pub fn is_entirely_in_scripts(name: &str, scripts: &[Script]) -> bool {
    if name.is_empty() || scripts.is_empty() {
        return false;
    }
    let mut saw_letter = false;
    for c in name.chars() {
        if !c.is_alphabetic() {
            continue;
        }
        let script = c.script();
        if matches!(script, Script::Common | Script::Inherited | Script::Unknown) {
            continue;
        }
        if !scripts.contains(&script) {
            return false;
        }
        saw_letter = true;
    }
    saw_letter
}

/// Port of `TtsService.sanitizeName`: the form of a display name that a
/// speech engine can actually pronounce.
///
/// A name written entirely in the active UI language's own script is left
/// as-is, so a Russian voice reads Cyrillic natively. Latin-language voices
/// take the romanise-everything path so a foreign handle stays
/// intelligible, preferring the *visual* reading (what the moderator sees
/// on the nameplate) over a transliteration of the impersonating script.
pub fn sanitize_name_for_speech(display_name: &str) -> String {
    let native = native_scripts_for_language(&os_language());
    if !native.contains(&Script::Latin) && is_entirely_in_scripts(display_name, &native) {
        return display_name.trim().to_string();
    }
    if let Some(visual) = to_visual_ascii(display_name) {
        return visual;
    }
    let Some(ascii) = to_ascii(display_name) else {
        return "an unnamed user".to_string();
    };
    if has_mixed_letter_scripts(display_name) {
        return ascii;
    }
    let scripts = describe_scripts(display_name);
    if scripts.is_empty() {
        ascii
    } else {
        format!("{scripts} {ascii}")
    }
}

/// Text somebody else wrote, for reading out: without the characters that
/// draw nothing or turn text around, and not going on for ever.
pub fn sanitize_text_for_speech(text: &str) -> String {
    const LONGEST: usize = 80;
    collapse_whitespace(&strip_control_or_format(&crate::profile_text::as_typed(text))).chars().take(LONGEST).collect()
}

/// Port of `Names.describeScripts`: a spoken label for the non-Latin
/// scripts in a name ("Cyrillic", "Cyrillic and Greek", "mixed scripts"),
/// translated through the same message catalogue Java uses.
pub fn describe_scripts(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    let mut scripts: Vec<String> = Vec::new();
    for c in name.chars() {
        let category = unicode_general_category::get_general_category(c);
        if matches!(category, GeneralCategory::Format | GeneralCategory::Control | GeneralCategory::Surrogate) {
            continue;
        }
        let script = c.script();
        if matches!(script, Script::Latin | Script::Common | Script::Inherited | Script::Unknown) {
            continue;
        }
        let friendly = friendly_script_name(script);
        if !scripts.contains(&friendly) {
            scripts.push(friendly);
        }
    }
    match scripts.len() {
        0 => String::new(),
        1 => scripts.remove(0),
        2 => format!("{} and {}", scripts[0], scripts[1]),
        _ => "mixed scripts".to_string(),
    }
}

/// The advisory shown for a mixed-letter name: `Mixed-character name
/// (Greek)`, naming the alphabets mixed into it so a moderator knows what
/// to look for on the nameplate.
pub fn mixed_letter_advisory(display_name: &str) -> String {
    match spoken_alphabets(display_name) {
        Some(alphabets) => format!("Mixed-character name ({alphabets})"),
        None => "Mixed-character name".to_string(),
    }
}

/// The clause a mixed-letter name adds to the combined join call-out:
/// `Greek letters in name.`
///
/// The call-out already opens with the name as it looks on the nameplate
/// ([`sanitize_name_for_speech`]) -- the thing the listener will be
/// searching the instance for -- so this only has to say that it is not
/// really spelled that way, and with what. Any alphabet counts, not only
/// the ones with Latin lookalikes, so a name mixing Latin and Japanese is
/// read out as well.
pub fn mixed_letter_clause(display_name: &str) -> String {
    match spoken_alphabets(display_name) {
        Some(alphabets) if alphabets == "several alphabets" => {
            "Letters from several alphabets in name.".to_string()
        }
        Some(alphabets) => format!("{alphabets} letters in name."),
        None => "Mixed letters in name.".to_string(),
    }
}

/// [`describe_scripts`] worded for a sentence: `None` when it names
/// nothing, and "several alphabets" in place of its "mixed scripts", which
/// would read as "mixed-character name (mixed scripts)".
fn spoken_alphabets(display_name: &str) -> Option<String> {
    match describe_scripts(display_name).as_str() {
        "" => None,
        "mixed scripts" => Some("several alphabets".to_string()),
        alphabets => Some(alphabets.to_string()),
    }
}

fn friendly_script_name(script: Script) -> String {
    let english = match script {
        Script::Cyrillic => "Cyrillic",
        Script::Arabic => "Arabic",
        Script::Han => "CJK",
        Script::Hiragana | Script::Katakana => "Japanese",
        Script::Hangul => "Korean",
        Script::Thai => "Thai",
        Script::Hebrew => "Hebrew",
        Script::Devanagari => "Devanagari",
        Script::Greek => "Greek",
        Script::Georgian => "Georgian",
        Script::Armenian => "Armenian",
        Script::Myanmar => "Myanmar",
        Script::Khmer => "Khmer",
        Script::Tibetan => "Tibetan",
        Script::Ethiopic => "Ethiopic",
        Script::Sinhala => "Sinhala",
        Script::Tamil => "Tamil",
        Script::Telugu => "Telugu",
        Script::Kannada => "Kannada",
        Script::Malayalam => "Malayalam",
        Script::Bengali => "Bengali",
        Script::Gujarati => "Gujarati",
        Script::Gurmukhi => "Gurmukhi",
        Script::Lao => "Lao",
        Script::Mongolian => "Mongolian",
        Script::Cherokee => "Cherokee",
        _ => "non-Latin",
    };
    english.to_string()
}

/// The operating system's language, as a bare two-letter code.
///
/// Celeste's interface is English only. This exists for one decision that
/// is not about wording: whether a display name is written in a script the
/// listener reads natively, which decides whether TTS pronounces it as-is
/// or romanises it. A Russian speaker should hear a Cyrillic name read, not
/// transliterated, whatever language the buttons are in.
fn os_language() -> String {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(var) {
            let lang: String = value.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
            if !lang.is_empty() {
                return normalize_lang(&lang.to_ascii_lowercase());
            }
        }
    }
    windows_language().unwrap_or_else(|| "en".to_string())
}

/// Windows keeps it in the account's settings, not in a variable.
#[cfg(windows)]
fn windows_language() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    // LOCALE_NAME_MAX_LENGTH.
    let mut name = [0u16; 85];
    // SAFETY: Windows writes at most the length it is given, and returns how
    // much of it that was, the closing zero included.
    let written = unsafe { GetUserDefaultLocaleName(name.as_mut_ptr(), name.len() as i32) };
    let written = usize::try_from(written).ok()?.checked_sub(1)?;
    let name = String::from_utf16_lossy(name.get(..written)?);
    let language = name.split('-').next().filter(|language| !language.is_empty())?;
    Some(normalize_lang(&language.to_ascii_lowercase()))
}

#[cfg(not(windows))]
fn windows_language() -> Option<String> {
    None
}

/// A few deprecated ISO-639 codes are still what some systems report.
fn normalize_lang(lang: &str) -> String {
    match lang {
        "in" => "id".to_string(),
        "iw" => "he".to_string(),
        "ji" => "yi".to_string(),
        other => other.to_string(),
    }
}

/// The writing systems a locale's own speakers read natively — port of
/// `I18n.nativeScriptsForLocale`, kept here because it only exists to serve
/// [`crate::names`]-driven TTS decisions.
pub fn native_scripts_for_language(lang: &str) -> Vec<Script> {
    match normalize_lang(lang).as_str() {
        "ru" | "uk" | "be" | "bg" | "sr" | "mk" | "kk" | "ky" | "tg" | "mn" => vec![Script::Cyrillic],
        "el" => vec![Script::Greek],
        "he" | "yi" => vec![Script::Hebrew],
        "ar" | "fa" | "ur" => vec![Script::Arabic],
        "th" => vec![Script::Thai],
        "hi" | "mr" | "ne" => vec![Script::Devanagari],
        "zh" => vec![Script::Han],
        "ko" => vec![Script::Hangul, Script::Han],
        "ja" => vec![Script::Han, Script::Hiragana, Script::Katakana],
        _ => vec![Script::Latin],
    }
}

/// Java's `isLetterLike`: the letter categories plus `LETTER_NUMBER`.
fn is_letter_like(c: char) -> bool {
    matches!(
        unicode_general_category::get_general_category(c),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
            | GeneralCategory::LetterNumber
    )
}

/// `[\p{Cc}\p{Cf}]`
fn strip_control_or_format(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(unicode_general_category::get_general_category(*c), GeneralCategory::Control | GeneralCategory::Format))
        .collect()
}

/// `[\p{So}\p{Sk}\p{Cs}\p{Co}\p{Cn}]|[\p{Po}&&[^\x00-\x7F]]`
fn strip_decorative_noise(s: &str) -> String {
    s.chars()
        .filter(|c| {
            let category = unicode_general_category::get_general_category(*c);
            let decorative = matches!(
                category,
                GeneralCategory::OtherSymbol
                    | GeneralCategory::ModifierSymbol
                    | GeneralCategory::Surrogate
                    | GeneralCategory::PrivateUse
                    | GeneralCategory::Unassigned
            );
            let non_ascii_punctuation = matches!(category, GeneralCategory::OtherPunctuation) && !c.is_ascii();
            !(decorative || non_ascii_punctuation)
        })
        .collect()
}

/// `\p{M}+`
fn strip_combining_marks(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !matches!(
                unicode_general_category::get_general_category(*c),
                GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark | GeneralCategory::EnclosingMark
            )
        })
        .collect()
}

/// `\s+` → a single space, then trim.
fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Port of `Names.mapStrokeLatin`.
pub fn map_stroke_latin(s: &str) -> String {
    s.chars().map(|c| stroke_latin_for(c).unwrap_or(&*char_as_str(c)).to_string()).collect()
}

/// Port of `Names.mapVisualLatinConfusables`.
pub fn map_visual_latin_confusables(s: &str) -> String {
    s.chars().map(|c| visual_latin_for(c).unwrap_or(&*char_as_str(c)).to_string()).collect()
}

fn char_as_str(c: char) -> Box<str> {
    c.to_string().into_boxed_str()
}

/// Latin-Extended "letter with stroke/bar" glyphs that NFKD does not
/// decompose (the stroke is part of the character's identity, not a
/// combining mark) and that the transliterator has gaps for.
fn stroke_latin_for(c: char) -> Option<&'static str> {
    Some(match c {
        'Ø' => "O", 'ø' => "o",
        'Đ' => "D", 'đ' => "d",
        'Ħ' => "H", 'ħ' => "h",
        'Ł' => "L", 'ł' => "l",
        'Ŧ' => "T", 'ŧ' => "t",
        'ƀ' => "b",
        'Ƃ' => "B", 'ƃ' => "b",
        'Ⱥ' => "A",
        'Ȼ' => "C", 'ȼ' => "c",
        'Ƚ' => "L",
        'Ⱦ' => "T",
        'Ɇ' => "E", 'ɇ' => "e",
        'Ɉ' => "J", 'ɉ' => "j",
        'Ɋ' => "Q", 'ɋ' => "q",
        'Ɍ' => "R", 'ɍ' => "r",
        'Ɏ' => "Y", 'ɏ' => "y",
        'ɨ' => "i",
        'ʈ' => "t",
        'ᵻ' => "I", 'ᵾ' => "U",
        _ => return None,
    })
}

/// Non-Latin codepoints that visually impersonate ASCII Latin letters.
fn visual_latin_for(c: char) -> Option<&'static str> {
    Some(match c {
        // Cyrillic uppercase that visually impersonate Latin caps
        'А' => "A", 'В' => "B", 'Е' => "E",
        'З' => "3", 'І' => "I", 'Ј' => "J",
        'К' => "K", 'М' => "M",
        'Н' => "H", // looks like H, not N (famous gotcha)
        'О' => "O",
        'Р' => "P", // looks like P, not R (famous gotcha)
        'С' => "C", 'Т' => "T", 'У' => "Y",
        'Х' => "X", 'Ѕ' => "S", 'Ү' => "Y",
        'Ғ' => "F", 'Ԛ' => "Q", 'Ԝ' => "W",

        // Cyrillic lowercase
        'а' => "a", 'е' => "e", 'о' => "o",
        'р' => "p", 'с' => "c", 'у' => "y",
        'х' => "x", 'і' => "i", 'ј' => "j",
        'ѕ' => "s", 'ԛ' => "q", 'ԝ' => "w",
        'ӏ' => "l",

        // Greek uppercase
        'Α' => "A", 'Β' => "B", 'Ε' => "E",
        'Ζ' => "Z", 'Η' => "H", 'Ι' => "I",
        'Κ' => "K", 'Μ' => "M", 'Ν' => "N",
        'Ο' => "O", 'Ρ' => "P", 'Τ' => "T",
        'Υ' => "Y", 'Χ' => "X",

        // Greek lowercase that read clearly as Latin
        'ο' => "o", 'ν' => "v", 'α' => "a",
        'κ' => "k", 'ρ' => "p", 'ι' => "i",
        'τ' => "t",

        // Armenian
        'Օ' => "O", 'օ' => "o", 'հ' => "h",

        // Cherokee letters that look like Latin caps
        'Ꭰ' => "D", 'Ꭱ' => "R", 'Ꭲ' => "T",
        'Ꭺ' => "A", 'Ꭻ' => "J", 'Ꭼ' => "E",
        'Ꮃ' => "W", 'Ꮄ' => "L", 'Ꮋ' => "H",
        'Ꮍ' => "Y", 'Ꮤ' => "W",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookalike_names_share_a_skeleton() {
        let church = name_skeleton("Church").unwrap();
        for disguise in ["Ｃｈｕｒｃｈ", "ᴄʜᴜʀᴄʜ", "Chu\u{200B}rch", "Сhurch", "church", "Chur_ch", "CHURCH"] {
            assert_eq!(name_skeleton(disguise).as_deref(), Some(church.as_str()), "{disguise}");
        }
        assert_eq!(name_skeleton("BIake"), name_skeleton("Blake"), "capital I for l");
        assert_eq!(name_skeleton("B1ake"), name_skeleton("Blake"));
        assert_eq!(name_skeleton("harrn"), name_skeleton("harm"));
        assert_eq!(name_skeleton("hɑrm342"), name_skeleton("harm342"), "Latin alpha for a");
        assert_ne!(name_skeleton("Church"), name_skeleton("Chuck"));
        assert_eq!(name_skeleton("Al"), None, "too short to compare");
    }

    #[test]
    fn names_without_a_latin_letter_are_read_by_their_shape() {
        for (disguise, name) in [
            ("Аӏех", "Alex"), ("Расо", "Paco"), ("Ѕсоре", "Scope"), ("Сһurch", "Church"), ("Ⓑlake", "Blake"),
            ("🅱lake", "Blake"), ("🅱🅻🅰🅺🅴", "Blake"), ("🇧🇱🇦🇰🇪", "Blake"), ("⒝⒧⒜⒦⒠", "Blake"), ("Tокеr", "Toker"),
        ] {
            assert_eq!(name_skeleton(disguise), name_skeleton(name), "{disguise}");
        }
        assert_eq!(name_skeleton("Blake 🇺🇸"), name_skeleton("Blake"), "a flag is not letters");
        // Names that are simply Russian are read by sound, as before.
        assert_eq!(name_skeleton("Блэйк").as_deref(), Some("bleik".replace('i', "l").as_str()));
        assert_ne!(name_skeleton("Дмитрий"), name_skeleton("Dmitry Smith"));
        // How a name is spoken doesn't change.
        assert_eq!(sanitize_name_for_speech("Расо"), "Cyrillic Raso");
    }

    #[test]
    fn hidden_characters_are_found_but_emoji_are_not() {
        assert!(has_hidden_characters("Chu\u{200B}rch"));
        assert!(has_hidden_characters("\u{202E}kcalB"));
        assert!(has_hidden_characters("Blake\u{3164}"));
        assert!(has_hidden_characters("Bl\u{200D}ake"));
        assert!(!has_hidden_characters("Blake Belladonna"));
        assert!(!has_hidden_characters("hαrm342"));
        assert!(!has_hidden_characters("Family \u{1F468}\u{200D}\u{1F469}"));
    }

    /// The display name out of the repo owner's own VRChat log: Latin text
    /// with Cyrillic lookalikes substituted in. Exactly the case this module
    /// exists to catch, so it's pinned as a test rather than a synthetic
    /// example.
    const SPOOFED: &str = "ВlаkеВеllаdоnnа";

    #[test]
    fn detects_a_real_spoofed_name_from_a_live_log() {
        assert!(has_mixed_letter_scripts(SPOOFED), "Cyrillic-in-Latin name must be flagged");
        // ...and reads aloud as what the nameplate shows, not as a
        // transliteration of the Cyrillic.
        assert_eq!(to_visual_ascii(SPOOFED).as_deref(), Some("BlakeBelladonna"));
    }

    #[test]
    fn a_mixed_letter_clause_names_the_alphabet() {
        assert_eq!(mixed_letter_clause("hαrm342"), "Greek letters in name.");
        assert_eq!(mixed_letter_clause(SPOOFED), "Cyrillic letters in name.");
        // Alphabets without Latin lookalikes are announced too.
        assert_eq!(mixed_letter_clause("Blakeさくら"), "Japanese letters in name.");
        assert_eq!(mixed_letter_clause("Вlαke"), "Cyrillic and Greek letters in name.");
        assert_eq!(mixed_letter_clause("Bлαkeさ"), "Letters from several alphabets in name.");
        // ...and the call-out it joins says the name as the nameplate shows it.
        assert_eq!(sanitize_name_for_speech("hαrm342"), "harm342");
    }

    #[test]
    fn a_mixed_letter_advisory_names_the_alphabet() {
        assert_eq!(mixed_letter_advisory("hαrm342"), "Mixed-character name (Greek)");
        assert_eq!(mixed_letter_advisory("Bлαkeさ"), "Mixed-character name (several alphabets)");
        assert_eq!(mixed_letter_advisory("Blake"), "Mixed-character name");
    }

    #[test]
    fn a_single_script_name_is_not_mixed() {
        assert!(!has_mixed_letter_scripts("BlakeBelladonna"));
        assert!(!has_mixed_letter_scripts("Блэйк"));
        assert!(!has_mixed_letter_scripts("さくら"), "one script plus no Latin is not mixed");
        assert!(!has_mixed_letter_scripts(""));
        // Digits, spaces and punctuation are neutral.
        assert!(!has_mixed_letter_scripts("Player 123 !!"));
    }

    #[test]
    fn to_ascii_romanises_and_strips_decoration() {
        assert_eq!(to_ascii("Блэйк").as_deref(), Some("Bleik"));
        assert_eq!(to_ascii("Łukasz").as_deref(), Some("Lukasz"));
        assert_eq!(to_ascii("café").as_deref(), Some("cafe"));
        // Nothing readable left.
        assert_eq!(to_ascii(""), None);
        assert_eq!(to_ascii_or("", "an unnamed user"), "an unnamed user");
    }

    #[test]
    fn visual_ascii_only_applies_to_names_that_look_latin() {
        // Wholly non-Latin: no visual reading, caller falls back to to_ascii.
        assert_eq!(to_visual_ascii("Блэйк"), None);
        assert_eq!(to_visual_ascii("さくら"), None);
        // Plain Latin passes through unchanged.
        assert_eq!(to_visual_ascii("Blake").as_deref(), Some("Blake"));
    }

    #[test]
    fn describe_scripts_names_the_non_latin_systems() {
        assert_eq!(describe_scripts("Blake"), "");
        assert_eq!(describe_scripts("Блэйк"), "Cyrillic");
        assert!(describe_scripts("Блэйкさくら").contains("Cyrillic"));
        // Three or more collapses to the "mixed" label.
        assert_eq!(describe_scripts("Блэйкさくらالعربية"), "mixed scripts");
    }

    #[test]
    fn entirely_in_scripts_needs_at_least_one_letter() {
        assert!(is_entirely_in_scripts("Блэйк", &[Script::Cyrillic]));
        assert!(!is_entirely_in_scripts("Блэйк", &[Script::Greek]));
        assert!(!is_entirely_in_scripts("123 !!", &[Script::Cyrillic]), "no letters at all");
        assert!(is_entirely_in_scripts("Блэйк 123", &[Script::Cyrillic]), "digits are neutral");
    }

    #[test]
    fn native_scripts_follow_the_language() {
        assert_eq!(native_scripts_for_language("ru"), vec![Script::Cyrillic]);
        assert_eq!(native_scripts_for_language("ja"), vec![Script::Han, Script::Hiragana, Script::Katakana]);
        assert_eq!(native_scripts_for_language("en"), vec![Script::Latin]);
        // Java's deprecated-code mapping applies here too.
        assert_eq!(native_scripts_for_language("in"), vec![Script::Latin]);
    }

    #[test]
    fn speech_sanitisation_prefers_the_visual_reading() {
        // The spoofed name is spoken as the nameplate reads, not as a
        // transliteration of its Cyrillic letters.
        assert_eq!(sanitize_name_for_speech(SPOOFED), "BlakeBelladonna");
        // A wholly non-Latin name is romanised with its script named, so a
        // moderator hears "Cyrillic Bleik" rather than a mangled attempt.
        assert_eq!(sanitize_name_for_speech("Блэйк"), "Cyrillic Bleik");
        // Nothing pronounceable at all falls back to the catalogue string.
        assert_eq!(sanitize_name_for_speech("\u{1F600}"), "an unnamed user");
    }

    #[test]
    fn stroke_latin_maps_characters_nfkd_leaves_alone() {
        assert_eq!(map_stroke_latin("Øystein"), "Oystein");
        assert_eq!(map_stroke_latin("Đorđe"), "Dorde");
        assert_eq!(map_stroke_latin("plain"), "plain");
    }
}
