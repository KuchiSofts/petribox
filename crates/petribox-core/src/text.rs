//! Text from a guest is shown on this PC. A terminal reads some characters
//! as commands (set the window title, write the clipboard, move the
//! cursor), so they are removed first.

/// `text` with every control character removed except tab and line end,
/// a carriage return kept only right before a line end, and the
/// characters that flip text direction removed.
pub fn for_terminal(text: &str) -> String {
    let direction = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let keep = match c {
            '\t' | '\n' => true,
            '\r' => chars.peek() == Some(&'\n'),
            c => !c.is_control() && !direction(c),
        };
        if keep {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_passes_unchanged() {
        let text = "ok\ttab\nשלום 日本 ✓\r\n";
        assert_eq!(for_terminal(text), text);
    }

    #[test]
    fn terminal_commands_are_removed() {
        // Set the title, write the clipboard (OSC 52), colour, bell.
        let evil = "a\u{1b}]0;pwned\u{7}b\u{1b}]52;c;ZXZpbA==\u{7}c\u{1b}[31md\u{7}";
        assert_eq!(for_terminal(evil), "a]0;pwnedb]52;c;ZXZpbA==c[31md");
        // C1 controls, including the 8-bit escape introducer.
        assert_eq!(for_terminal("x\u{9b}2Jy\u{85}z"), "x2Jyz");
    }

    #[test]
    fn a_carriage_return_cannot_overwrite_a_line() {
        assert_eq!(for_terminal("safe\rEVIL\n"), "safeEVIL\n");
        assert_eq!(for_terminal("line\r\n"), "line\r\n");
    }

    #[test]
    fn text_direction_tricks_are_removed() {
        assert_eq!(for_terminal("abc\u{202e}fed\u{2066}x"), "abcfedx");
    }
}
