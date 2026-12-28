//! Embedding an arbitrary string as one argument of a command run over SSH
//! exec. Mirrors `electron/shell-quote.js`.

/// Why a string cannot be put on a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellQuoteError {
    /// The string holds a control character (U+0000 to U+001F, or U+007F).
    /// Carries the character's index in chars.
    ControlCharacter { index: usize },
}

impl std::fmt::Display for ShellQuoteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ShellQuoteError::ControlCharacter { .. } => {
                formatter.write_str("control characters are not allowed in a shell argument")
            }
        }
    }
}

impl std::error::Error for ShellQuoteError {}

/// POSIX single-quote escaping, exactly as `shQuote(str)` produces it: the
/// whole string wrapped in `'...'`, each embedded `'` written as `'\''`
/// (close, escaped quote, reopen). Everything else, `$()`, backticks, `;`,
/// `\`, `"`, globs and non-ASCII text included, is copied through unchanged
/// and is literal to the shell. The empty string quotes as `''`.
///
/// Refuses any control character (U+0000 to U+001F and U+007F: NUL,
/// newline, carriage return, tab, escape, DEL) rather than emitting a command
/// line containing it. Characters above U+007F, U+0080 to U+009F and U+2028
/// included, are allowed, as in the JS.
///
/// Non-string input (`shQuote(42)` throwing) has no Rust counterpart: the
/// signature only takes text.
pub fn sh_quote(text: &str) -> Result<String, ShellQuoteError> {
    if let Some(index) = text.chars().position(|character| character.is_ascii_control()) {
        return Err(ShellQuoteError::ControlCharacter { index });
    }
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    quoted.push_str(&text.replace('\'', "'\\''"));
    quoted.push('\'');
    Ok(quoted)
}
