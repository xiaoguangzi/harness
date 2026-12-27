//! Makes a script's top-level declarations ones a later script can repeat.

/// `code` with its top-level `let` and `const` declarations made `var`, so
/// that a later script can declare the same name again (a lexical one
/// would be a redeclaration error) and assign what was a constant. Only
/// declarations outside any bracket, string, template, comment or regular
/// expression change; the rest is kept byte for byte, lines included.
pub(super) fn lexical_to_var(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    // Brackets open, and for each template `${` the depth it started at.
    let mut depth = 0usize;
    let mut templates: Vec<usize> = Vec::new();
    // Whether a `/` here starts a regular expression rather than divides.
    let mut regex_ok = true;
    // Whether the last token was a `.`, so that a word is a property's name.
    // Comments are no tokens: one may well end in a full stop.
    let mut after_dot = false;
    let mut i = 0;
    let mut copied = 0;
    // Scans a template's text from `i` (after "`" or "}") to its end or to
    // a `${`, whose depth is pushed.
    let template = |i: &mut usize, depth: usize, templates: &mut Vec<usize>| {
        while *i < bytes.len() {
            match bytes[*i] {
                b'\\' => *i += 2,
                b'`' => {
                    *i += 1;
                    return;
                }
                b'$' if bytes.get(*i + 1) == Some(&b'{') => {
                    *i += 2;
                    templates.push(depth);
                    return;
                }
                _ => *i += 1,
            }
        }
    };
    while i < bytes.len() {
        let c = bytes[i];
        let comment = c == b'/' && matches!(bytes.get(i + 1), Some(b'/' | b'*'));
        let property = after_dot;
        if !c.is_ascii_whitespace() && !comment {
            after_dot = c == b'.';
        }
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = code[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |end| i + 2 + end + 2);
            }
            b'/' if regex_ok => {
                i += 1;
                let mut class = false;
                while i < bytes.len() && bytes[i] != b'\n' {
                    match bytes[i] {
                        b'\\' => i += 1,
                        b'[' => class = true,
                        b']' => class = false,
                        b'/' if !class => break,
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                regex_ok = false;
            }
            b'\'' | b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != c && bytes[i] != b'\n' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
                regex_ok = false;
            }
            b'`' => {
                i += 1;
                template(&mut i, depth, &mut templates);
                regex_ok = false;
            }
            b'}' if templates.last() == Some(&depth) => {
                templates.pop();
                i += 1;
                template(&mut i, depth, &mut templates);
                regex_ok = false;
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
                regex_ok = true;
            }
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
                // After `}` a regular expression is likelier than a division.
                regex_ok = c == b'}';
            }
            c if c == b'_' || c == b'$' || c.is_ascii_alphabetic() || c >= 0x80 => {
                let start = i;
                let word_byte =
                    |b: u8| b == b'_' || b == b'$' || b.is_ascii_alphanumeric() || b >= 0x80;
                while i < bytes.len() && word_byte(bytes[i]) {
                    i += 1;
                }
                let word = &code[start..i];
                let after = code[i..].trim_start_matches([' ', '\t']);
                let declares = after
                    .starts_with(|c: char| matches!(c, '{' | '[' | '_' | '$') || c.is_alphabetic());
                if depth == 0 && (word == "let" || word == "const") && declares && !property {
                    out.push_str(&code[copied..start]);
                    out.push_str("var");
                    copied = i;
                }
                const BEFORE_EXPRESSION: [&str; 14] = [
                    "return",
                    "typeof",
                    "instanceof",
                    "in",
                    "of",
                    "new",
                    "delete",
                    "void",
                    "throw",
                    "case",
                    "do",
                    "else",
                    "await",
                    "yield",
                ];
                regex_ok = BEFORE_EXPRESSION.contains(&word);
            }
            _ => {
                i += 1;
                regex_ok = !c.is_ascii_digit() && c != b'.';
            }
        }
    }
    out.push_str(&code[copied.min(code.len())..]);
    out
}

#[cfg(test)]
mod tests {
    use super::lexical_to_var;

    #[test]
    fn only_top_level_declarations_become_var() {
        for (code, expected) in [
            ("const a = 1; let b = 2", "var a = 1; var b = 2"),
            ("const [a, {b}] = x", "var [a, {b}] = x"),
            ("if (x) { const a = 1 }", "if (x) { const a = 1 }"),
            ("for (const a of b) c(a)", "for (const a of b) c(a)"),
            ("x.let; x.\n  const", "x.let; x.\n  const"),
            (
                "`const a = ${(() => { const b = 1 })()} let c`\nlet d",
                "`const a = ${(() => { const b = 1 })()} let c`\nvar d",
            ),
            (
                "a.replace(/`'/g, '')\nconst b = 1",
                "a.replace(/`'/g, '')\nvar b = 1",
            ),
        ] {
            assert_eq!(lexical_to_var(code), expected);
        }
    }

    // A comment is not what a declaration follows: this full stop used to
    // leave `const` as it was, and the next `out` was a redeclaration.
    #[test]
    fn a_comment_ending_in_a_full_stop_does_not_hide_a_declaration() {
        for code in [
            "// Let's check file end.\nconst out = 1",
            "/* Done. */ const out = 1",
            "f() // x.\nlet out = 1",
        ] {
            assert!(lexical_to_var(code).contains("var out"), "{code}");
        }
    }
}
