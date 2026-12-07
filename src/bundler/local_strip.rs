use super::lexer::{LexUtil, LiteralState};
use super::{BACKSLASH, HASH, LINE_BREAK, QUOTE, SINGLE_QUOTE, SLASH, STAR};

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
        /// Whether the guard opened as `#ifndef LOCAL` or `#if !defined(LOCAL)`.
        initially_negated: bool,
        /// Whether an `#else` branch has already been entered for this guard.
        in_else: bool,
    },
    /// A non-`LOCAL` conditional block emitted verbatim when active.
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

        for raw_line in input.split_inclusive(LINE_BREAK) {
            let line_body = strip_ending(raw_line);
            let directive = if lex_state == LexState::Normal {
                parse_dir(line_body)
            } else {
                None
            };

            let emit_line = match directive {
                Some(dir) => apply_dir(dir, raw_line, &mut stack, &mut output),
                None => stack_emitting(&stack),
            };

            if emit_line {
                output.push_str(raw_line);
            }

            advance_lex(line_body, &mut lex_state);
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
fn apply_dir<'a>(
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
                let (parent_emit, negated) = match *frame {
                    GuardFrame::Local {
                        parent_emitting,
                        initially_negated,
                        ..
                    } => (parent_emitting, initially_negated),
                    GuardFrame::Other { .. } => unreachable!(),
                };
                if negated {
                    *frame = GuardFrame::Local {
                        parent_emitting: parent_emit,
                        branch_emitting: false,
                        initially_negated: true,
                        in_else: false,
                    };
                } else {
                    if parent_emit {
                        let indent = leading_ws(raw_line);
                        let ending = line_ending(raw_line);
                        output.push_str(indent);
                        output.push_str("#if");
                        output.push_str(cond_tail);
                        output.push_str(ending);
                    }
                    *frame = GuardFrame::Other {
                        parent_emitting: parent_emit,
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
fn strip_ending(raw_line: &str) -> &str {
    let without_lf = raw_line.strip_suffix(LINE_BREAK).unwrap_or(raw_line);
    without_lf.strip_suffix('\r').unwrap_or(without_lf)
}

/// Returns the trailing `\r\n`, `\n`, or empty slice at the end of `raw_line`.
fn line_ending(raw_line: &str) -> &str {
    if raw_line.ends_with("\r\n") {
        "\r\n"
    } else if raw_line.ends_with(LINE_BREAK) {
        "\n"
    } else {
        ""
    }
}

/// Returns the leading horizontal whitespace prefix of `line`.
fn leading_ws(line: &str) -> &str {
    let end = line
        .find(|ch: char| !matches!(ch, ' ' | '\t'))
        .unwrap_or(line.len());
    &line[..end]
}

/// Skips leading horizontal whitespace and single-line `/* ... */` comments on a slice.
fn strip_ws(mut slice: &str) -> &str {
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
fn parse_dir(line_body: &str) -> Option<Directive<'_>> {
    let after_ws = strip_ws(line_body);
    let after_hash = after_ws.strip_prefix(HASH)?;
    let hash_rest = strip_ws(after_hash);

    let word_len = hash_rest
        .find(|ch: char| !LexUtil::is_ident(ch))
        .unwrap_or(hash_rest.len());
    if word_len == 0 {
        return None;
    }

    let keyword = &hash_rest[..word_len];
    let rest = &hash_rest[word_len..];

    match keyword {
        "ifdef" => {
            let tokens = tokenize_cond(rest);
            if tokens.as_slice() == ["LOCAL"] {
                Some(Directive::IfLocal)
            } else {
                Some(Directive::OtherIf)
            }
        }
        "ifndef" => {
            let tokens = tokenize_cond(rest);
            if tokens.as_slice() == ["LOCAL"] {
                Some(Directive::IfNotLocal)
            } else {
                Some(Directive::OtherIf)
            }
        }
        "if" => {
            let tokens = tokenize_cond(rest);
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

/// Tokenizes a single-line `#if`, `#ifdef`, or `#ifndef` expression while ignoring comments.
fn tokenize_cond(expr: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut pos = 0usize;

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
        if LexUtil::is_ident(ch) {
            let len = rest
                .find(|next: char| !LexUtil::is_ident(next))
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
fn advance_lex(line_body: &str, state: &mut LexState) {
    if *state == LexState::LineComment {
        if !line_body.ends_with(BACKSLASH) {
            *state = LexState::Normal;
        }
        return;
    }

    let mut pos = 0usize;
    let mut raw_start = 0usize;
    let mut literal = LiteralState::default();

    while pos < line_body.len() {
        let ch = match line_body[pos..].chars().next() {
            Some(ch) => ch,
            None => break,
        };
        let next_pos = pos + ch.len_utf8();

        match state {
            LexState::LineComment => return,
            LexState::BlockComment => {
                if ch == STAR && line_body[next_pos..].starts_with(SLASH) {
                    pos = next_pos + 1;
                    *state = LexState::Normal;
                    literal.reset();
                } else {
                    pos = next_pos;
                }
            }
            LexState::RawString(closing) => {
                let matched = next_pos >= raw_start + closing.len()
                    && line_body[raw_start..next_pos].ends_with(closing.as_str());
                pos = next_pos;
                if matched {
                    *state = LexState::Normal;
                    literal.reset();
                }
            }
            LexState::Quoted(quote) => {
                if ch == BACKSLASH {
                    match line_body[next_pos..].chars().next() {
                        Some(escaped) => pos = next_pos + escaped.len_utf8(),
                        None => return,
                    }
                } else if ch == *quote {
                    pos = next_pos;
                    *state = LexState::Normal;
                    literal.reset();
                } else {
                    pos = next_pos;
                }
            }
            LexState::Normal => {
                let raw_open = if ch == 'R' && LexUtil::raw_prefix(&line_body[..pos]) {
                    LexUtil::parse_delim(&line_body[next_pos..])
                } else {
                    None
                };
                if let Some((closing, used)) = raw_open {
                    raw_start = next_pos + used;
                    pos = raw_start;
                    *state = LexState::RawString(closing);
                    literal.reset();
                    continue;
                }

                if ch == QUOTE {
                    pos = next_pos;
                    *state = LexState::Quoted(QUOTE);
                    literal.reset();
                } else if ch == SINGLE_QUOTE {
                    pos = next_pos;
                    if literal.in_number() {
                        literal.advance(SINGLE_QUOTE);
                    } else {
                        *state = LexState::Quoted(SINGLE_QUOTE);
                        literal.reset();
                    }
                } else if ch == SLASH && line_body[next_pos..].starts_with(SLASH) {
                    *state = if line_body.ends_with(BACKSLASH) {
                        LexState::LineComment
                    } else {
                        LexState::Normal
                    };
                    return;
                } else if ch == SLASH && line_body[next_pos..].starts_with(STAR) {
                    pos = next_pos + 1;
                    *state = LexState::BlockComment;
                    literal.reset();
                } else {
                    pos = next_pos;
                    literal.advance(ch);
                }
            }
        }
    }

    if matches!(*state, LexState::Quoted(_)) {
        *state = LexState::Normal;
    }
}
