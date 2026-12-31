//! Cleaning text peers typed (names, chat, shared titles' names) before anyone sees it: the C++ app's
//! `PeerName::clean` (`src/room/PeerName.h:32-70`) rule for rule.

use unicode_general_category::{GeneralCategory as Cat, get_general_category};

use crate::codec::{DecodeError, Reader, Writer};

/// Zero-width non-joiner and joiner: emoji sequences and Persian or Indic text need them.
const JOINERS: [char; 2] = ['\u{200c}', '\u{200d}'];
/// Characters that render blank but aren't spaces or format characters, so they could fake an empty name.
const BLANK_FILLERS: [char; 5] = ['\u{115f}', '\u{1160}', '\u{3164}', '\u{ffa0}', '\u{2800}'];
/// Combining marks in a row kept; more ("zalgo") smear over other lines.
const MAX_MARKS: usize = 3;

/// `raw` fit to show: controls and invisible format characters (newlines, direction overrides, zero-width spaces, tag
/// characters) dropped, the zero-width (non-)joiner kept, private-use, unassigned and blank-filler characters dropped,
/// at most three combining marks in a row, whitespace collapsed to single spaces and trimmed, then cut to `max` UTF-16
/// units (as the C++ app counted, so an emoji costs two) without splitting a character. Empty when nothing visible (a
/// letter, digit, punctuation or symbol) is left: an invisible-only name is no name.
#[must_use]
pub fn clean(raw: &str, max: usize) -> String {
    let mut kept = String::with_capacity(raw.len().min(max * 4));
    let mut marks = 0;
    for c in raw.chars() {
        // Tabs and newlines separate words: kept as a space (the mark count runs on, as in C++).
        if c.is_whitespace() {
            kept.push(' ');
            continue;
        }
        let cat = get_general_category(c);
        let dropped = matches!(cat, Cat::Surrogate | Cat::PrivateUse | Cat::Unassigned)
            || BLANK_FILLERS.contains(&c)
            || (matches!(cat, Cat::Control | Cat::Format) && !JOINERS.contains(&c));
        if dropped {
            continue;
        }
        marks = if matches!(cat, Cat::NonspacingMark | Cat::EnclosingMark) {
            marks + 1
        } else {
            0
        };
        if marks > MAX_MARKS {
            continue;
        }
        kept.push(c);
    }
    let mut out = String::with_capacity(kept.len());
    let mut units = 0;
    for word in kept.split(' ').filter(|w| !w.is_empty()) {
        for c in (!out.is_empty()).then_some(' ').into_iter().chain(word.chars()) {
            units += c.len_utf16();
            if units > max {
                return visible_or_empty(out.trim_end());
            }
            out.push(c);
        }
    }
    visible_or_empty(&out)
}

fn visible_or_empty(s: &str) -> String {
    let visible = s.chars().any(|c| {
        use Cat::{
            ClosePunctuation, ConnectorPunctuation, CurrencySymbol, DashPunctuation, DecimalNumber, FinalPunctuation,
            InitialPunctuation, LetterNumber, LowercaseLetter, MathSymbol, ModifierLetter, ModifierSymbol,
            OpenPunctuation, OtherLetter, OtherNumber, OtherPunctuation, OtherSymbol, TitlecaseLetter, UppercaseLetter,
        };
        matches!(
            get_general_category(c),
            DecimalNumber
                | LetterNumber
                | OtherNumber
                | UppercaseLetter
                | LowercaseLetter
                | TitlecaseLetter
                | ModifierLetter
                | OtherLetter
                | ConnectorPunctuation
                | DashPunctuation
                | OpenPunctuation
                | ClosePunctuation
                | InitialPunctuation
                | FinalPunctuation
                | OtherPunctuation
                | MathSymbol
                | CurrencySymbol
                | ModifierSymbol
                | OtherSymbol
        )
    });
    if visible { s.to_owned() } else { String::new() }
}

/// `s`'s length in UTF-16 units, the unit every text cap counts.
#[must_use]
pub fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Bytes a text of at most `units` UTF-16 units may take on the wire (up to 4 per unit).
fn byte_cap(units: usize) -> u16 {
    u16::try_from(units * 4).unwrap_or(u16::MAX)
}

/// Writes a text field of at most `units` UTF-16 units.
pub(crate) fn write(w: &mut Writer, s: &str, units: usize) {
    w.str(s, byte_cap(units));
}

/// Reads a text field of at most `units` UTF-16 units (and 4 bytes per unit).
pub(crate) fn read(r: &mut Reader<'_>, units: usize) -> Result<String, DecodeError> {
    let s = r.str(byte_cap(units))?;
    if self::units(&s) > units {
        return Err(DecodeError::TooLong);
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::limits::{MAX_CHAT, MAX_NAME_SHOWN};

    fn name(s: &str) -> String {
        clean(s, MAX_NAME_SHOWN)
    }

    /// `peername_test.cpp:20-54`, each case. The C++ `label` cases (a name shown with its short key) are checked here
    /// as what they rest on: the cleaned name is empty, so the label is the key alone.
    #[test]
    fn the_cpp_cases() {
        let x = |n: usize| "x".repeat(n);
        assert_eq!(name(""), "", "no name");
        assert_eq!(name("Alice"), "Alice");
        assert_eq!(name("  Al\n\tice  "), "Al ice", "newlines and tabs collapse");
        assert_eq!(name("Al\u{202e}ecila"), "Alecila", "RTL override removed");
        assert_eq!(name("Bo\u{200b}b"), "Bob", "zero-width space removed");
        assert_eq!(name(&x(30)), x(24), "capped at 24");
        assert_eq!(name(&format!("{}😀", x(23))), x(23), "no half emoji");
        assert_eq!(name("ദീപ"), "ദീപ", "non-Latin kept");
        assert_eq!(name("\u{200b}"), "", "invisible-only name counts as none");
        assert_eq!(name("\u{e0041}\u{e0042}"), "", "tag-character-only name counts as none");
        assert_eq!(name("Al\u{e0041}"), "Al", "tag characters removed");
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        assert_eq!(name(family), family, "ZWJ emoji sequence kept whole");
        let persian = "می\u{200c}خواهم";
        assert_eq!(name(persian), persian, "ZWNJ in Persian kept");
        assert_eq!(
            name(&format!("{} yyy", x(23))),
            x(23),
            "no trailing space after the cut"
        );
        assert_eq!(
            name("\u{3164}\u{3164}\u{3164}"),
            "",
            "Hangul filler name counts as none"
        );
        assert_eq!(name("\u{200d}"), "", "joiner-only name counts as none");
        assert_eq!(name("\u{034f}"), "", "combining-mark-only name counts as none");
        assert_eq!(
            name("Al\u{e000}ice\u{e0080}"),
            "Alice",
            "private-use and unassigned removed"
        );
        assert_eq!(
            name("a\u{301}\u{302}\u{303}\u{304}\u{305}"),
            "a\u{301}\u{302}\u{303}",
            "stacked marks capped"
        );
        assert_eq!(
            clean("hi \u{202e}there", MAX_CHAT),
            "hi there",
            "RTL override removed from chat"
        );
        assert_eq!(clean(&x(5000), MAX_CHAT), x(4000), "chat capped at 4000, not 24");
        assert_eq!(clean("\u{200b}\u{200b}", MAX_CHAT), "", "invisible-only chat is empty");
    }

    #[test]
    fn chat_text_comes_through_intact() {
        assert_eq!(clean("héllo ദ", MAX_CHAT), "héllo ദ");
    }

    #[test]
    fn blank_fillers_and_controls_go() {
        for c in BLANK_FILLERS {
            assert_eq!(name(&format!("a{c}b")), "ab", "{c:?}");
        }
        assert_eq!(name("a\u{0}\u{7}\u{7f}\u{9f}b"), "ab");
        assert_eq!(
            name("a\u{2028}\u{2029}\u{a0}b"),
            "a b",
            "line and paragraph separators are spaces"
        );
    }

    proptest! {
        #[test]
        fn output_is_clean_and_within_the_cap(raw in "(?s).{0,64}", max in 0usize..40) {
            let out = clean(&raw, max);
            prop_assert!(units(&out) <= max);
            prop_assert_eq!(out.trim(), out.as_str());
            prop_assert!(!out.contains("  "));
            for c in out.chars() {
                let cat = get_general_category(c);
                prop_assert!(!matches!(cat, Cat::Control | Cat::PrivateUse | Cat::Unassigned | Cat::Surrogate), "{:?}", c);
                prop_assert!(cat != Cat::Format || JOINERS.contains(&c), "{:?}", c);
                prop_assert!(c == ' ' || !c.is_whitespace(), "{:?}", c);
            }
            prop_assert_eq!(clean(&out, max), out.clone(), "cleaning twice changes nothing");
        }
    }
}
