//! Port of `net.sybyline.scarlet.ScarletPronounLists`.
//!
//! Two user-editable JSON files in the data directory alongside
//! `settings.json`:
//!
//! - `good_pronoun.json` — strings always accepted as legitimate pronouns
//!   (a manual false-positive suppression list).
//! - `bad_pronoun.json` — strings always flagged (a deny-list).
//!
//! Both are created with Java's exact default content on first run so a user
//! has an example to build on, and both round-trip with a Java install's
//! files unchanged (same names, same JSON array shape, same defaults).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// Default content written on first run (verbatim from Java's `DEFAULT_GOOD`).
pub const DEFAULT_GOOD: &[&str] = &[
    "she/her", "she/her/hers",
    "he/him", "he/him/his",
    "they/them", "they/them/theirs", "they/them/themself",
    "it/its", "one/one's",
    "she/they", "he/they", "they/she", "they/he", "she/he", "he/she",
    "he/him or she/her", "she/her or they/them", "he/him or they/them",
    "any", "any/all", "all/any", "any pronouns", "any normative",
    "ask", "ask/me", "ask me", "no pronouns", "none", "use my name",
    "ae/aer", "ae/aer/aers",
    "ey/em", "ey/em/eir", "ey/em/eirs",
    "e/em/eir", "e/em/es",
    "fae/faer", "fae/faer/faers",
    "xe/xem", "xe/xem/xyr", "xe/xem/xyrs", "xe/xir", "xe/xyr",
    "ze/hir", "ze/hir/hirs", "ze/zir", "ze/zir/zirs", "zie/zir",
    "co/cos", "hu/hum", "ne/nem", "ne/nir",
    "per/per", "per/pers", "thon/thons",
    "ve/ver", "ve/ver/vers", "vi/vir", "vi/vim",
    "zhe/zher", "ki/kin",
];

/// Default content written on first run (verbatim from Java's `DEFAULT_BAD`).
///
/// Slurs are in this user-editable file, not in code, exactly as Java has
/// it — the point is that the list can be curated without a rebuild.
/// Self-harm and violence directives are detected in
/// [`crate::pronoun_validator`] instead and need no entry here.
pub const DEFAULT_BAD: &[&str] = &[
    "nick/her",
    "nick/him",
    "call/me/daddy",
    "not/specified",
    "i/dont/care",
    "who/cares",
    "tranny",
    "faggot",
    "nigger",
    "retard",
    "kike",
    "chink",
    "spic",
];

#[derive(Debug)]
pub struct PronounLists {
    pub good_file: PathBuf,
    pub bad_file: PathBuf,
    good: RwLock<BTreeSet<String>>,
    bad: RwLock<BTreeSet<String>>,
}

impl PronounLists {
    /// Opens (and creates, with defaults) both files in `dir`, matching
    /// Java's `new ScarletPronounLists(new File(dir, "good_pronoun.json"),
    /// new File(dir, "bad_pronoun.json"))` followed by `load()`.
    pub fn open(dir: &Path) -> Self {
        let lists = PronounLists {
            good_file: dir.join("good_pronoun.json"),
            bad_file: dir.join("bad_pronoun.json"),
            good: RwLock::new(BTreeSet::new()),
            bad: RwLock::new(BTreeSet::new()),
        };
        lists.load();
        lists
    }

    /// Reloads both files, creating them with defaults when missing. Safe to
    /// call at any time; the in-memory sets are swapped in atomically.
    pub fn load(&self) {
        let good = crate::profile_text::word_list(&self.good_file, DEFAULT_GOOD);
        let bad = crate::profile_text::word_list(&self.bad_file, DEFAULT_BAD);
        *self.good.write().unwrap_or_else(|e| e.into_inner()) = good;
        *self.bad.write().unwrap_or_else(|e| e.into_inner()) = bad;
    }

    /// Exact lowercase match against the allow-list.
    pub fn is_known_good(&self, normalised: &str) -> bool {
        self.good.read().unwrap_or_else(|e| e.into_inner()).contains(normalised)
    }

    /// Whether anything on the deny-list appears in the field, which is
    /// expected in lower case and [as it was typed](crate::profile_text::as_typed).
    ///
    /// An entry that is a single word is looked for as a word, with `1` for
    /// `i` and the like seen through: `spic` is not in `spicy`. One of six
    /// letters or more is also found inside a longer word. Any other entry
    /// (`call/me/daddy`) is found anywhere, whatever the spacing.
    pub fn contains_known_bad(&self, field: &str) -> bool {
        let words = crate::pronoun_validator::Words::of(field);
        let spaceless = despace(field);
        self.bad.read().unwrap_or_else(|e| e.into_inner()).iter().any(|bad| {
            if bad.chars().all(char::is_alphabetic) {
                words.say(bad) || (bad.chars().count() >= 6 && words.hide(bad))
            } else {
                spaceless.contains(&despace(bad))
            }
        })
    }

    /// Number of active allow-list and deny-list entries.
    pub fn counts(&self) -> (usize, usize) {
        (self.good.read().unwrap_or_else(|e| e.into_inner()).len(), self.bad.read().unwrap_or_else(|e| e.into_inner()).len())
    }
}

fn despace(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_both_files_with_defaults_on_first_run() {
        let dir = tempfile::tempdir().unwrap();
        let lists = PronounLists::open(dir.path());
        assert!(lists.good_file.is_file());
        assert!(lists.bad_file.is_file());
        assert!(lists.is_known_good("she/her"));
        assert!(lists.contains_known_bad("who/cares"));
        // A second open reads the written files rather than the defaults.
        let reopened = PronounLists::open(dir.path());
        assert!(reopened.is_known_good("they/them"));
    }

    #[test]
    fn deny_list_matches_ignoring_whitespace_anywhere_in_the_field() {
        let dir = tempfile::tempdir().unwrap();
        let lists = PronounLists::open(dir.path());
        assert!(lists.contains_known_bad("she/her call/me/daddy"));
        // Whitespace inside the field is ignored on both sides...
        assert!(lists.contains_known_bad("she/her call / me / daddy"));
        // ...but the entry's own non-space characters still have to match.
        assert!(!lists.contains_known_bad("she/her call me daddy"));
        assert!(!lists.contains_known_bad("she/her"));
        assert!(!lists.contains_known_bad(""));
    }

    #[test]
    fn a_word_is_not_found_inside_an_innocent_one() {
        let dir = tempfile::tempdir().unwrap();
        let lists = PronounLists::open(dir.path());
        for fine in ["she/her spicy", "spicy", "conspicuous", "suspicious"] {
            assert!(!lists.contains_known_bad(fine), "{fine}");
        }
        for bad in ["she/her spic", "spics", "s.p.i.c", "xxfaggotxx", "n1gger", "r3tard/them"] {
            assert!(lists.contains_known_bad(bad), "{bad}");
        }
    }

    #[test]
    fn a_corrupt_file_falls_back_to_defaults_instead_of_emptying_the_list() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bad_pronoun.json"), "{ not an array").unwrap();
        let lists = PronounLists::open(dir.path());
        assert!(lists.contains_known_bad("who/cares"));
    }

    #[test]
    fn load_replaces_the_live_sets_and_reports_the_new_counts() {
        let dir = tempfile::tempdir().unwrap();
        let lists = PronounLists::open(dir.path());
        std::fs::write(&lists.good_file, r#"["custom/good"]"#).unwrap();
        std::fs::write(&lists.bad_file, r#"["custom/bad", "another/bad"]"#).unwrap();
        lists.load();
        assert_eq!(lists.counts(), (1, 2));
        assert!(lists.is_known_good("custom/good"));
        assert!(lists.contains_known_bad("custom/bad"));
    }
}
