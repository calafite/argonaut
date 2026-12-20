// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

use super::lexer::{LexUtil, LiteralState};
use super::{BACKSLASH, HASH, LINE_BREAK, QUOTE, SINGLE_QUOTE, SLASH, STAR};

/// lexical state tracked across source lines so preprocessor-like text inside comments or raw
/// strings is never interpreted as conditional directives.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LexState {
    /// normal C++ source text outside block comments, strings, and line comments.
    Normal,

    /// inside a multi-line block comment.
    BlockComment,

    /// tracks a C++ raw string literal by its closing delimiter.
    RawString(String),

    /// inside a line-continued single- or double-quoted literal.
    Quoted(char),

    /// inside a line-continued single-line comment.
    LineComment,
}

/// active conditional compilation frame tracked while stripping local guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuardFrame {
    /// a local-specific guard whose directive lines are omitted from output.
    Local {
        /// whether the enclosing scope was emitting when this guard opened.
        parent_emitting: bool,

        /// whether the active branch emits within an enabled enclosing scope.
        branch_emitting: bool,

        /// whether the first branch represents a non-local build.
        initially_negated: bool,

        /// whether processing has switched to the alternate branch.
        in_else: bool,
    },

    /// a non-local conditional block emitted verbatim when active.
    Other {
        /// whether the enclosing scope was emitting when this block opened.
        parent_emitting: bool,
    },
}

impl GuardFrame {
    /// returns whether source lines directly inside this frame should be emitted.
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

/// parsed conditional directive recognized outside comments and literals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Directive<'a> {
    /// a condition that selects the local-only branch.
    IfLocal,

    /// a condition that selects the non-local branch.
    IfNotLocal,

    /// another conditional directive whose contents remain unchanged.
    OtherIf,

    /// an alternate condition and its expression.
    Elif(&'a str),

    /// a directive that selects the alternate branch.
    Else,

    /// a directive that closes the innermost conditional block.
    Endif,
}

/// removes local-only debug sections while preserving other source text, comments, literals,
/// and nested conditional structure.
pub struct LocalStripper;
impl LocalStripper {
    /// removes local-guarded debug blocks from input and returns the stripped C++ source.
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

/// returns true when the active conditional stack allows emitting lines.
fn stack_emitting(stack: &[GuardFrame]) -> bool {
    stack.last().is_none_or(|frame| frame.is_emitting())
}

/// updates conditional state, writing a synthetic opening directive when required and returning
/// whether the input line should be emitted verbatim.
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

/// removes a trailing line ending from a source line.
fn strip_ending(raw_line: &str) -> &str {
    let without_lf = raw_line.strip_suffix(LINE_BREAK).unwrap_or(raw_line);
    without_lf.strip_suffix('\r').unwrap_or(without_lf)
}

/// returns a source line without its ending and the ending separately.
fn line_ending(raw_line: &str) -> &str {
    if raw_line.ends_with("\r\n") {
        "\r\n"
    } else if raw_line.ends_with(LINE_BREAK) {
        "\n"
    } else {
        ""
    }
}

/// returns the leading horizontal whitespace prefix of line.
fn leading_ws(line: &str) -> &str {
    let end = line
        .find(|character: char| !matches!(character, ' ' | '\t'))
        .unwrap_or(line.len());
    &line[..end]
}

/// skips leading horizontal whitespace and single-line block comments.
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

/// parses a conditional directive from one source line when present.
fn parse_dir(line_body: &str) -> Option<Directive<'_>> {
    let after_ws = strip_ws(line_body);

    let after_hash = after_ws.strip_prefix(HASH)?;

    let hash_rest = strip_ws(after_hash);

    let word_len = hash_rest
        .find(|character: char| !LexUtil::is_ident(character))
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

/// scans one conditional expression while ignoring comment text.
fn tokenize_cond(expr: &str) -> Vec<&str> {
    let mut tokens = Vec::new();

    let mut pos = 0usize;
    while pos < expr.len() {
        let rest = &expr[pos..];

        let character = match rest.chars().next() {
            Some(character) => character,
            None => break,
        };
        if character.is_ascii_whitespace() {
            pos += character.len_utf8();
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

        if matches!(character, '(' | ')' | '!') {
            let end = pos + character.len_utf8();
            tokens.push(&expr[pos..end]);
            pos = end;
            continue;
        }

        if LexUtil::is_ident(character) {
            let len = rest
                .find(|next: char| !LexUtil::is_ident(next))
                .unwrap_or(rest.len());
            tokens.push(&expr[pos..pos + len]);
            pos += len;
            continue;
        }
        tokens.push("?");
        pos += character.len_utf8();
    }
    tokens
}

/// advances lexical state across a line body without its line ending.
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
        let character = match line_body[pos..].chars().next() {
            Some(character) => character,
            None => break,
        };

        let next_pos = pos + character.len_utf8();
        match state {
            LexState::LineComment => return,
            LexState::BlockComment => {
                if character == STAR && line_body[next_pos..].starts_with(SLASH) {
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
                if character == BACKSLASH {
                    match line_body[next_pos..].chars().next() {
                        Some(escaped) => pos = next_pos + escaped.len_utf8(),
                        None => return,
                    }
                } else if character == *quote {
                    pos = next_pos;
                    *state = LexState::Normal;
                    literal.reset();
                } else {
                    pos = next_pos;
                }
            }
            LexState::Normal => {
                let raw_open = if character == 'R' && LexUtil::raw_prefix(&line_body[..pos]) {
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

                if character == QUOTE {
                    pos = next_pos;
                    *state = LexState::Quoted(QUOTE);
                    literal.reset();
                } else if character == SINGLE_QUOTE {
                    pos = next_pos;
                    if literal.in_number() {
                        literal.advance(SINGLE_QUOTE);
                    } else {
                        *state = LexState::Quoted(SINGLE_QUOTE);
                        literal.reset();
                    }
                } else if character == SLASH && line_body[next_pos..].starts_with(SLASH) {
                    *state = if line_body.ends_with(BACKSLASH) {
                        LexState::LineComment
                    } else {
                        LexState::Normal
                    };
                    return;
                } else if character == SLASH && line_body[next_pos..].starts_with(STAR) {
                    pos = next_pos + 1;
                    *state = LexState::BlockComment;
                    literal.reset();
                } else {
                    pos = next_pos;
                    literal.advance(character);
                }
            }
        }
    }

    if matches!(*state, LexState::Quoted(_)) {
        *state = LexState::Normal;
    }
}
