/// Maximum delimiter length permitted in a C++11 raw string literal.
const MAX_RAW_STRING_DELIM: usize = 16;

/// Lexical state tracked across source lines so preprocessor-like text inside comments or raw
/// strings is never interpreted as conditional directives.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LexState {
    /// Normal C++ source text outside block comments, strings, and line comments.
    Normal,
    /// Inside a `/* ... */` block comment spanning until the closing `*/`.
    BlockComment,
    /// Inside a C++11 raw string literal storing its closing `)<delim>"` marker.
    RawString(String),
    /// Inside a line-continued single- or double-quoted literal.
    Quoted(char),
    /// Inside a line-continued `//` single-line comment.
    LineComment,
}

/// Active conditional compilation frame tracked while stripping `LOCAL` guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuardFrame {
    /// A `LOCAL`-specific guard whose directive lines are omitted from output.
    Local {
        /// Whether the enclosing scope was emitting when this guard opened.
        parent_emitting: bool,
        /// Whether the currently active branch emits lines when `parent_emitting` is `true`.
        branch_emitting: bool,
        /// Whether the guard opened as `#ifndef LOCAL` / `#if !defined(LOCAL)`.
        initially_negated: bool,
        /// Whether an `#else` branch has already been entered for this guard.
        in_else: bool,
    },
    /// A non-`LOCAL` `#if`/`#ifdef`/`#ifndef` block emitted verbatim when active.
    Other {
        /// Whether the enclosing scope was emitting when this block opened.
        parent_emitting: bool,
    },
}

impl GuardFrame {
    /// Returns whether source lines directly inside this frame should be emitted.
    fn is_emitting(self) -> bool {
        match self {
            Self::Local {
                parent_emitting,
                branch_emitting,
                ..
            } => parent_emitting && branch_emitting,
            Self::Other { parent_emitting } => parent_emitting,
        }
    }
}

/// Parsed preprocessor conditional directive recognized on a line in `LexState::Normal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Directive<'a> {
    /// `#ifdef LOCAL`, `#if defined(LOCAL)`, or `#if defined LOCAL`.
    IfLocal,
    /// `#ifndef LOCAL`, `#if !defined(LOCAL)`, or `#if !defined LOCAL`.
    IfNotLocal,
    /// Any other `#if`, `#ifdef`, or `#ifndef` conditional directive.
    OtherIf,
    /// `#elif` conditional branch with the condition tail after `elif`.
    Elif(&'a str),
    /// `#else` branch directive.
    Else,
    /// `#endif` directive closing the innermost conditional block.
    Endif,
}

/// Strips `LOCAL` conditional debug blocks (`#ifdef LOCAL`, `#ifndef LOCAL`, and `defined(LOCAL)`
/// forms) from bundled C++ sources while preserving comments, raw strings, and nested guards.
pub struct LocalStripper;

impl LocalStripper {
    /// Removes `LOCAL`-guarded debug blocks from `input` and returns the stripped C++ source.
    pub fn strip_local(input: &str) -> String {
        let mut output = String::with_capacity(input.len());
        let mut stack: Vec<GuardFrame> = Vec::new();
        let mut lex_state = LexState::Normal;

        for raw_line in input.split_inclusive('\n') {
            let line_body = strip_line_ending(raw_line);
            let directive = if lex_state == LexState::Normal {
                parse_directive(line_body)
            } else {
                None
            };

            let emit_line = match directive {
                Some(dir) => apply_directive(dir, raw_line, &mut stack, &mut output),
                None => stack_emitting(&stack),
            };

            if emit_line {
                output.push_str(raw_line);
            }

            advance_lex_state(line_body, &mut lex_state);
        }

        output
    }
}

/// Returns `true` when the active conditional stack allows emitting lines.
fn stack_emitting(stack: &[GuardFrame]) -> bool {
    stack.last().is_none_or(|frame| frame.is_emitting())
}

/// Updates `stack` for `directive`, writing synthetic `#if` lines when needed and returning
/// whether `raw_line` itself should be emitted verbatim.
fn apply_directive<'a>(
    directive: Directive<'a>,
    raw_line: &str,
    stack: &mut Vec<GuardFrame>,
    output: &mut String,
) -> bool {
    let parent_emitting = stack_emitting(stack);
    match directive {
        Directive::IfLocal => {
            stack.push(GuardFrame::Local {
                parent_emitting,
                branch_emitting: false,
                initially_negated: false,
                in_else: false,
            });
            false
        }
        Directive::IfNotLocal => {
            stack.push(GuardFrame::Local {
                parent_emitting,
                branch_emitting: true,
                initially_negated: true,
                in_else: false,
            });
            false
        }
        Directive::OtherIf => {
            stack.push(GuardFrame::Other { parent_emitting });
            parent_emitting
        }
        Directive::Elif(cond_tail) => match stack.last_mut() {
            Some(frame @ GuardFrame::Local { .. }) => {
                let (p_emit, negated) = match *frame {
                    GuardFrame::Local {
                        parent_emitting,
                        initially_negated,
                        ..
                    } => (parent_emitting, initially_negated),
                    GuardFrame::Other { .. } => unreachable!(),
                };
                if negated {
                    *frame = GuardFrame::Local {
                        parent_emitting: p_emit,
                        branch_emitting: false,
                        initially_negated: true,
                        in_else: false,
                    };
                } else {
                    if p_emit {
                        let indent = leading_whitespace(raw_line);
                        let ending = line_ending_of(raw_line);
                        output.push_str(indent);
                        output.push_str("#if");
                        output.push_str(cond_tail);
                        output.push_str(ending);
                    }
                    *frame = GuardFrame::Other {
                        parent_emitting: p_emit,
                    };
                }
                false
            }
            Some(GuardFrame::Other { parent_emitting }) => *parent_emitting,
            None => true,
        },
        Directive::Else => match stack.last_mut() {
            Some(GuardFrame::Local {
                branch_emitting,
                initially_negated,
                in_else,
                ..
            }) => {
                if !*in_else {
                    *branch_emitting = !*initially_negated;
                    *in_else = true;
                }
                false
            }
            Some(GuardFrame::Other { parent_emitting }) => *parent_emitting,
            None => true,
        },
        Directive::Endif => match stack.pop() {
            Some(GuardFrame::Local { .. }) => false,
            Some(GuardFrame::Other { parent_emitting }) => parent_emitting,
            None => true,
        },
    }
}

/// Strips a trailing `\r\n` or `\n` from `raw_line`.
fn strip_line_ending(raw_line: &str) -> &str {
    let without_lf = raw_line.strip_suffix('\n').unwrap_or(raw_line);
    without_lf.strip_suffix('\r').unwrap_or(without_lf)
}

/// Returns the trailing `\r\n`, `\n`, or empty slice at the end of `raw_line`.
fn line_ending_of(raw_line: &str) -> &str {
    if raw_line.ends_with("\r\n") {
        "\r\n"
    } else if raw_line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

/// Returns the leading horizontal whitespace prefix of `line`.
fn leading_whitespace(line: &str) -> &str {
    let end = line
        .find(|ch: char| !matches!(ch, ' ' | '\t'))
        .unwrap_or(line.len());
    &line[..end]
}

/// Skips leading horizontal whitespace and single-line `/* ... */` comments on a slice.
fn strip_leading_ws_and_comments(mut slice: &str) -> &str {
    loop {
        slice = slice.trim_start_matches([' ', '\t']);
        if let Some(rest) = slice.strip_prefix("/*") {
            match rest.find("*/") {
                Some(end_idx) => {
                    slice = &rest[end_idx + 2..];
                    continue;
                }
                None => return "",
            }
        }
        return slice;
    }
}

/// Parses a single preprocessor directive from `line_body`, if present.
fn parse_directive(line_body: &str) -> Option<Directive<'_>> {
    let after_ws = strip_leading_ws_and_comments(line_body);
    let after_hash = after_ws.strip_prefix('#')?;
    let after_hash_ws = strip_leading_ws_and_comments(after_hash);

    let kw_len = after_hash_ws
        .find(|ch: char| !is_ident_char(ch))
        .unwrap_or(after_hash_ws.len());
    if kw_len == 0 {
        return None;
    }

    let keyword = &after_hash_ws[..kw_len];
    let rest = &after_hash_ws[kw_len..];

    match keyword {
        "ifdef" => {
            let tokens = tokenize_condition(rest);
            if tokens.as_slice() == ["LOCAL"] {
                Some(Directive::IfLocal)
            } else {
                Some(Directive::OtherIf)
            }
        }
        "ifndef" => {
            let tokens = tokenize_condition(rest);
            if tokens.as_slice() == ["LOCAL"] {
                Some(Directive::IfNotLocal)
            } else {
                Some(Directive::OtherIf)
            }
        }
        "if" => {
            let tokens = tokenize_condition(rest);
            match tokens.as_slice() {
                ["defined", "(", "LOCAL", ")"] | ["defined", "LOCAL"] => Some(Directive::IfLocal),
                ["!", "defined", "(", "LOCAL", ")"] | ["!", "defined", "LOCAL"] => {
                    Some(Directive::IfNotLocal)
                }
                _ => Some(Directive::OtherIf),
            }
        }
        "elif" => Some(Directive::Elif(rest)),
        "else" => Some(Directive::Else),
        "endif" => Some(Directive::Endif),
        _ => None,
    }
}

/// Tokenizes a single-line `#if` / `#ifdef` / `#ifndef` expression while ignoring comments.
fn tokenize_condition(expr: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut pos = 0;

    while pos < expr.len() {
        let rest = &expr[pos..];
        let ch = match rest.chars().next() {
            Some(ch) => ch,
            None => break,
        };

        if ch.is_ascii_whitespace() {
            pos += ch.len_utf8();
            continue;
        }
        if rest.starts_with("//") {
            break;
        }
        if let Some(comment_body) = rest.strip_prefix("/*") {
            match comment_body.find("*/") {
                Some(end_idx) => {
                    pos += 2 + end_idx + 2;
                    continue;
                }
                None => break,
            }
        }
        if matches!(ch, '(' | ')' | '!') {
            let end = pos + ch.len_utf8();
            tokens.push(&expr[pos..end]);
            pos = end;
            continue;
        }
        if is_ident_char(ch) {
            let len = rest
                .find(|next: char| !is_ident_char(next))
                .unwrap_or(rest.len());
            tokens.push(&expr[pos..pos + len]);
            pos += len;
            continue;
        }

        tokens.push("?");
        pos += ch.len_utf8();
    }

    tokens
}

/// Advances `state` across every character of `line_body` (without line ending).
fn advance_lex_state(line_body: &str, state: &mut LexState) {
    if *state == LexState::LineComment {
        if !line_body.ends_with('\\') {
            *state = LexState::Normal;
        }
        return;
    }

    let mut pos = 0;
    let mut raw_content_start = 0;
    let mut in_number = false;
    let mut is_hex = false;
    let mut in_ident = false;
    let mut prev_char: Option<char> = None;

    while pos < line_body.len() {
        let ch = match line_body[pos..].chars().next() {
            Some(ch) => ch,
            None => break,
        };
        let next_pos = pos + ch.len_utf8();

        match state {
            LexState::LineComment => return,
            LexState::BlockComment => {
                if ch == '*' && line_body[next_pos..].starts_with('/') {
                    pos = next_pos + 1;
                    *state = LexState::Normal;
                    reset_literal_context(
                        &mut in_number,
                        &mut is_hex,
                        &mut in_ident,
                        &mut prev_char,
                    );
                } else {
                    pos = next_pos;
                }
            }
            LexState::RawString(closing) => {
                let matches_closing = next_pos >= raw_content_start + closing.len()
                    && line_body[raw_content_start..next_pos].ends_with(closing.as_str());
                pos = next_pos;
                if matches_closing {
                    *state = LexState::Normal;
                    reset_literal_context(
                        &mut in_number,
                        &mut is_hex,
                        &mut in_ident,
                        &mut prev_char,
                    );
                }
            }
            LexState::Quoted(quote) => {
                if ch == '\\' {
                    match line_body[next_pos..].chars().next() {
                        Some(escaped) => pos = next_pos + escaped.len_utf8(),
                        None => return,
                    }
                } else if ch == *quote {
                    pos = next_pos;
                    *state = LexState::Normal;
                    reset_literal_context(
                        &mut in_number,
                        &mut is_hex,
                        &mut in_ident,
                        &mut prev_char,
                    );
                } else {
                    pos = next_pos;
                }
            }
            LexState::Normal => {
                let raw_closing = if ch == 'R' && is_raw_string_prefix(&line_body[..pos]) {
                    try_parse_raw_string_open(line_body, pos)
                } else {
                    None
                };
                if let Some((closing, open_end)) = raw_closing {
                    raw_content_start = open_end;
                    pos = open_end;
                    *state = LexState::RawString(closing);
                    reset_literal_context(
                        &mut in_number,
                        &mut is_hex,
                        &mut in_ident,
                        &mut prev_char,
                    );
                    continue;
                }

                if ch == '"' {
                    pos = next_pos;
                    *state = LexState::Quoted('"');
                    reset_literal_context(
                        &mut in_number,
                        &mut is_hex,
                        &mut in_ident,
                        &mut prev_char,
                    );
                } else if ch == '\'' {
                    pos = next_pos;
                    if in_number {
                        prev_char = Some('\'');
                    } else {
                        *state = LexState::Quoted('\'');
                        reset_literal_context(
                            &mut in_number,
                            &mut is_hex,
                            &mut in_ident,
                            &mut prev_char,
                        );
                    }
                } else if ch == '/' && line_body[next_pos..].starts_with('/') {
                    *state = if line_body.ends_with('\\') {
                        LexState::LineComment
                    } else {
                        LexState::Normal
                    };
                    return;
                } else if ch == '/' && line_body[next_pos..].starts_with('*') {
                    pos = next_pos + 1;
                    *state = LexState::BlockComment;
                    reset_literal_context(
                        &mut in_number,
                        &mut is_hex,
                        &mut in_ident,
                        &mut prev_char,
                    );
                } else {
                    pos = next_pos;
                    advance_literal_context(
                        ch,
                        &mut in_number,
                        &mut is_hex,
                        &mut in_ident,
                        &mut prev_char,
                    );
                }
            }
        }
    }

    if matches!(*state, LexState::Quoted(_)) {
        *state = LexState::Normal;
    }
}

/// Resets identifier and numeric literal tracking state after leaving `LexState::Normal`.
fn reset_literal_context(
    in_number: &mut bool,
    is_hex: &mut bool,
    in_ident: &mut bool,
    prev_char: &mut Option<char>,
) {
    *in_number = false;
    *is_hex = false;
    *in_ident = false;
    *prev_char = None;
}

/// Updates identifier and numeric literal tracking for an ordinary character in `LexState::Normal`.
fn advance_literal_context(
    ch: char,
    in_number: &mut bool,
    is_hex: &mut bool,
    in_ident: &mut bool,
    prev_char: &mut Option<char>,
) {
    if *in_number {
        if *prev_char == Some('0') && matches!(ch, 'x' | 'X') {
            *is_hex = true;
        }
        let is_exponent_sign = (ch == '+' || ch == '-')
            && if *is_hex {
                matches!(*prev_char, Some('p' | 'P'))
            } else {
                matches!(*prev_char, Some('e' | 'E'))
            };
        let continues_number =
            ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || is_exponent_sign;
        if !continues_number {
            *in_number = false;
            *is_hex = false;
        }
    } else if *in_ident {
        if !is_ident_char(ch) {
            *in_ident = false;
        }
    } else if ch.is_ascii_digit() {
        *in_number = true;
        *is_hex = false;
    } else if ch.is_ascii_alphabetic() || ch == '_' {
        *in_ident = true;
    }
    *prev_char = Some(ch);
}

/// Returns `true` if `ch` is valid inside a C++ identifier or numeric literal body.
fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// Returns `true` when the text preceding `'R'` forms a valid raw string literal prefix.
fn is_raw_string_prefix(before_r: &str) -> bool {
    let last = match before_r.chars().last() {
        Some(ch) => ch,
        None => return true,
    };
    if !is_ident_char(last) {
        return true;
    }

    for prefix in ["u8", "u", "U", "L"] {
        if let Some(before) = before_r.strip_suffix(prefix) {
            return match before.chars().last() {
                Some(ch) => !is_ident_char(ch),
                None => true,
            };
        }
    }
    false
}

/// Attempts to parse `R"<delim>(` starting at byte offset `r_idx` in `line_body`, returning
/// `(closing_sequence, byte_offset_after_open_paren)` on success.
fn try_parse_raw_string_open(line_body: &str, r_idx: usize) -> Option<(String, usize)> {
    let after_r = &line_body[r_idx + 1..];
    let after_quote = after_r.strip_prefix('"')?;

    let mut delimiter = String::new();
    let mut offset = 0;

    for ch in after_quote.chars() {
        if ch == '(' {
            let open_end = r_idx + 2 + offset + 1;
            return Some((format!("){delimiter}\""), open_end));
        }
        let invalid_delim = ch.is_whitespace() || matches!(ch, ')' | '\\');
        if invalid_delim || delimiter.chars().count() >= MAX_RAW_STRING_DELIM {
            return None;
        }
        delimiter.push(ch);
        offset += ch.len_utf8();
    }

    None
}
