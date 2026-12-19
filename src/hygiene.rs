//! Opt-in bidirectional control (Trojan Source), line-spoofing, and terminal
//! display-control inspection.
//!
//! Strfence's core clamping functions ([`crate::truncate_utf8`] and
//! [`crate::truncate_str`]) intentionally preserve every valid Unicode scalar
//! verbatim, including control and bidirectional formatting characters. Callers
//! rendering untrusted diagnostics in terminals, editors, or review logs can use
//! this `#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation module to detect
//! Trojan Source bidirectional controls (`CVE-2021-42574`), unsafe terminal
//! control characters, Unicode line/paragraph separators (`U+2028`/`U+2029`),
//! and bare carriage-return (`\r`) line-overwrite spoofing before display.
//!
//! Inspect untrusted text before displaying it in a single-line log.
//!
//! ```
//! use strfence::hygiene::{contains_bare_cr, contains_bidi_control};
//! assert!(contains_bare_cr("ok\rrewritten"));
//! assert!(contains_bidi_control("abc\u{202e}def"));
//! ```

/// The 12 Unicode bidirectional formatting, override, isolate, and mark controls
/// covered by Trojan Source (`CVE-2021-42574`).
pub const BIDI_CONTROLS: [char; 12] = [
    '\u{061C}', // Arabic Letter Mark (ALM)
    '\u{200E}', // Left-to-Right Mark (LRM)
    '\u{200F}', // Right-to-Left Mark (RLM)
    '\u{202A}', // Left-to-Right Embedding (LRE)
    '\u{202B}', // Right-to-Left Embedding (RLE)
    '\u{202C}', // Pop Directional Formatting (PDF)
    '\u{202D}', // Left-to-Right Override (LRO)
    '\u{202E}', // Right-to-Left Override (RLO)
    '\u{2066}', // Left-to-Right Isolate (LRI)
    '\u{2067}', // Right-to-Left Isolate (RLI)
    '\u{2068}', // First Strong Isolate (FSI)
    '\u{2069}', // Pop Directional Isolate (PDI)
];

/// Returns `true` if `ch` is one of the 12 Unicode bidirectional control
/// characters listed in [`BIDI_CONTROLS`].
#[must_use]
#[inline]
pub const fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Returns the byte offset and scalar of the first bidirectional control
/// character in `input`, or `None` if none is present.
///
/// # Examples
///
/// ```
/// use strfence::hygiene::first_bidi_control;
///
/// assert_eq!(first_bidi_control("clean diagnostic\n"), None);
/// assert_eq!(first_bidi_control("bad \u{202e}text"), Some((4, '\u{202e}')));
/// ```
#[must_use]
pub fn first_bidi_control(input: &str) -> Option<(usize, char)> {
    // Fast path: pure ASCII cannot contain any bidi control character.
    if input.is_ascii() {
        return None;
    }
    input.char_indices().find(|&(_, ch)| is_bidi_control(ch))
}

/// Returns `true` if `input` contains any Unicode bidirectional control character.
#[must_use]
#[inline]
pub fn contains_bidi_control(input: &str) -> bool {
    first_bidi_control(input).is_some()
}

/// Returns `true` if `ch` is a potentially deceptive or terminal-affecting
/// control character: C0 controls other than `\t`, `\n`, and `\r` (including
/// NUL `\0` and ANSI ESC `\x1b`), ASCII DEL (`\x7f`), C1 controls
/// (`U+0080..=U+009F`), or any bidirectional control in [`BIDI_CONTROLS`].
///
/// This predicate permits `\r` for CRLF compatibility and does not flag
/// `U+2028`/`U+2029`. Callers that also want to reject bare-CR terminal
/// line-overwrite spoofing (`"ok\rFAKE"`) or Unicode line/paragraph separators
/// can combine this check with [`contains_bare_cr`] and
/// [`is_line_separator_control`].
#[must_use]
#[inline]
pub const fn is_unsafe_display_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{0000}'..='\u{0008}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000E}'..='\u{001F}'
            | '\u{007F}'..='\u{009F}'
    ) || is_bidi_control(ch)
}

/// Returns the byte offset and scalar of the first unsafe display control
/// character in `input`, or `None` if all characters are safe for plain display.
///
/// # Examples
///
/// ```
/// use strfence::hygiene::first_unsafe_display_control;
///
/// assert_eq!(first_unsafe_display_control("line 1\n\tline 2\r\n"), None);
/// assert_eq!(first_unsafe_display_control("red \x1b[31m"), Some((4, '\x1b')));
/// ```
#[must_use]
pub fn first_unsafe_display_control(input: &str) -> Option<(usize, char)> {
    input
        .char_indices()
        .find(|&(_, ch)| is_unsafe_display_control(ch))
}

/// Returns `true` if `input` contains any unsafe display control character.
#[must_use]
#[inline]
pub fn contains_unsafe_display_control(input: &str) -> bool {
    first_unsafe_display_control(input).is_some()
}

/// Unicode line and paragraph separator controls (`U+2028` and `U+2029`) that
/// can split lines differently across editors, terminals, and line-oriented
/// parsers.
pub const LINE_SEPARATOR_CONTROLS: [char; 2] = [
    '\u{2028}', // Line Separator (LS)
    '\u{2029}', // Paragraph Separator (PS)
];

/// Returns `true` if `ch` is a Unicode line or paragraph separator control
/// (`U+2028` or `U+2029`).
///
/// # Examples
///
/// ```
/// use strfence::hygiene::is_line_separator_control;
///
/// assert!(is_line_separator_control('\u{2028}'));
/// assert!(is_line_separator_control('\u{2029}'));
/// assert!(!is_line_separator_control('\n'));
/// assert!(!is_line_separator_control('\r'));
/// ```
#[must_use]
#[inline]
pub const fn is_line_separator_control(ch: char) -> bool {
    matches!(ch, '\u{2028}' | '\u{2029}')
}

/// Returns the byte offset and scalar of the first Unicode line or paragraph
/// separator (`U+2028` or `U+2029`) in `input`, or `None` if none is present.
///
/// # Examples
///
/// ```
/// use strfence::hygiene::first_line_separator_control;
///
/// assert_eq!(first_line_separator_control("line 1\nline 2\r\n"), None);
/// assert_eq!(
///     first_line_separator_control("ok\u{2028}spoof"),
///     Some((2, '\u{2028}'))
/// );
/// ```
#[must_use]
pub fn first_line_separator_control(input: &str) -> Option<(usize, char)> {
    if input.is_ascii() {
        return None;
    }
    input
        .char_indices()
        .find(|&(_, ch)| is_line_separator_control(ch))
}

/// Returns `true` if `input` contains a Unicode line or paragraph separator
/// (`U+2028` or `U+2029`).
#[must_use]
#[inline]
pub fn contains_line_separator_control(input: &str) -> bool {
    first_line_separator_control(input).is_some()
}

/// Returns the byte offset of the first bare carriage return (`\r` not
/// immediately followed by `\n`) in `input`, or `None` if every `\r` is part
/// of a `\r\n` (CRLF) pair.
///
/// Bare `\r` bytes can overwrite earlier text on the same terminal line
/// (for example, `"trusted\rfake"` or `"line\r\r\n"`).
///
/// # Examples
///
/// ```
/// use strfence::hygiene::first_bare_cr;
///
/// assert_eq!(first_bare_cr("line 1\r\nline 2\n"), None);
/// assert_eq!(first_bare_cr("ok\rFAKE"), Some(2));
/// assert_eq!(first_bare_cr("double\r\r\n"), Some(6));
/// assert_eq!(first_bare_cr("trailing\r"), Some(8));
/// ```
#[must_use]
pub fn first_bare_cr(input: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    for (idx, &byte) in bytes.iter().enumerate() {
        if byte == b'\r' && bytes.get(idx + 1) != Some(&b'\n') {
            return Some(idx);
        }
    }
    None
}

/// Returns `true` if `input` contains any bare carriage return (`\r` not
/// immediately followed by `\n`).
///
/// # Examples
///
/// ```
/// use strfence::hygiene::contains_bare_cr;
///
/// assert!(!contains_bare_cr("clean\r\nmultiline\n"));
/// assert!(contains_bare_cr("ok\rFAKE"));
/// assert!(contains_bare_cr("line\r\r\n"));
/// assert!(contains_bare_cr("eof\r"));
/// ```
#[must_use]
#[inline]
pub fn contains_bare_cr(input: &str) -> bool {
    first_bare_cr(input).is_some()
}
