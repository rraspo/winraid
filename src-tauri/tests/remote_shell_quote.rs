//! Acceptance tests for `sh_quote`, mirroring `electron/shell-quote.test.js`,
//! plus the injection and edge cases a security boundary needs. Every quoted
//! result is also read back with a POSIX single-quote parser, which proves it
//! is exactly one shell word whose value is the input.

mod remote_common;

use remote_common::{outside_quotes, unquote_word};
use winraid_lib::remote::shell_quote::{sh_quote, ShellQuoteError};

fn quoted(text: &str) -> String {
    sh_quote(text).unwrap_or_else(|error| panic!("{text:?} should quote: {error}"))
}

// 'wraps a plain path in single quotes'
#[test]
fn wraps_a_plain_path_in_single_quotes() {
    assert_eq!(quoted("/mnt/user/a b.mp4"), "'/mnt/user/a b.mp4'");
}

// 'escapes embedded single quotes'
#[test]
fn escapes_embedded_single_quotes() {
    assert_eq!(quoted("/v/it's.mp4"), "'/v/it'\\''s.mp4'");
}

// 'treats shell metacharacters as literal text inside quotes'
#[test]
fn treats_shell_metacharacters_as_literal_text_inside_quotes() {
    assert_eq!(quoted("/v/$(reboot)`x`;rm.mp4"), "'/v/$(reboot)`x`;rm.mp4'");
}

// 'rejects control characters (newline, NUL, tab)'
#[test]
fn rejects_control_characters_newline_nul_tab() {
    assert!(sh_quote("/v/a\nb").is_err());
    assert!(sh_quote("/v/a\u{0}b").is_err());
    assert!(sh_quote("/v/a\tb").is_err());
}

// 'rejects non-strings' has no Rust counterpart: sh_quote only takes &str.

// ---------------------------------------------------------------------------
// Beyond the vitest suite
// ---------------------------------------------------------------------------

#[test]
fn rejects_every_c0_control_character_and_del() {
    for code in (0x00u32..=0x1f).chain(std::iter::once(0x7f)) {
        let character = char::from_u32(code).unwrap();
        let text = format!("/v/a{character}b");
        assert!(sh_quote(&text).is_err(), "U+{code:04X} should be refused");
    }
}

#[test]
fn reports_where_the_control_character_is() {
    assert_eq!(sh_quote("ab\ncd"), Err(ShellQuoteError::ControlCharacter { index: 2 }));
    assert_eq!(sh_quote("\u{7f}"), Err(ShellQuoteError::ControlCharacter { index: 0 }));
}

#[test]
fn rejects_a_carriage_return_and_a_trailing_newline() {
    assert!(sh_quote("/v/a\rb").is_err());
    assert!(sh_quote("/v/a.mp4\n").is_err());
    assert!(sh_quote("/v/a.mp4\r\n; reboot").is_err());
}

#[test]
fn quotes_the_empty_string_as_an_empty_word() {
    assert_eq!(quoted(""), "''");
    assert_eq!(unquote_word(&quoted("")), Some(String::new()));
}

#[test]
fn escapes_every_single_quote_including_runs_and_edges() {
    assert_eq!(quoted("'"), "''\\'''");
    assert_eq!(quoted("'''"), "''\\'''\\'''\\'''");
    assert_eq!(quoted("'a'"), "''\\''a'\\'''");
}

#[test]
fn leaves_double_quotes_backslashes_and_globs_untouched() {
    assert_eq!(quoted("/v/\"a\"\\b*?[c]~!#&|<>{}"), "'/v/\"a\"\\b*?[c]~!#&|<>{}'");
}

#[test]
fn copies_non_ascii_text_through_unchanged() {
    assert_eq!(quoted("/mnt/user/media/фото/日本語 ✓.jpg"), "'/mnt/user/media/фото/日本語 ✓.jpg'");
    // C1 controls and the Unicode line separator are not C0 controls: the JS
    // regex lets them through, and inside single quotes they are literal.
    assert_eq!(quoted("a\u{85}b\u{2028}c"), "'a\u{85}b\u{2028}c'");
}

#[test]
fn quotes_a_very_long_argument_without_truncating_it() {
    let long = "a".repeat(100_000);
    let result = quoted(&long);
    assert_eq!(result.len(), 100_002);
    assert!(result.starts_with('\'') && result.ends_with('\''));
    let many_quotes = "'".repeat(10_000);
    assert_eq!(unquote_word(&quoted(&many_quotes)), Some(many_quotes));
}

#[test]
fn nothing_outside_the_quoted_spans_survives_for_the_shell() {
    for evil in [
        "$(reboot)",
        "`reboot`",
        "a;reboot",
        "a|reboot",
        "a&reboot",
        "$IFS/reboot",
        "${HOME}reboot",
        "a' ; reboot ; echo '",
        "'$(reboot)'",
        "\\'reboot",
        "a'\\''reboot",
    ] {
        let leftover = outside_quotes(&quoted(evil));
        assert!(!leftover.contains("reboot"), "{evil:?} left {leftover:?} for the shell");
    }
}

#[test]
fn every_quoted_result_reads_back_as_one_word_equal_to_the_input() {
    let long = "x'y".repeat(5_000);
    for text in [
        "/mnt/user/media/a b.mp4",
        "it's",
        "'",
        "''",
        "\\",
        "\\'",
        "'\\''",
        "$(reboot)",
        "`id`",
        "a;b|c&d>e<f",
        "\"quoted\"",
        "*?[]",
        "~root",
        "-rf",
        "--",
        "日本語 ✓",
        long.as_str(),
    ] {
        assert_eq!(unquote_word(&quoted(text)).as_deref(), Some(text), "round trip of {text:?}");
    }
}
