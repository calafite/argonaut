// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! shared character and lexical constants for bundling.

/// Unix newline character.
pub const LINE_BREAK: char = '\n';

/// carriage return character.
pub const CARRIAGE_RETURN: char = '\r';

/// backslash escape character.
pub const BACKSLASH: char = '\\';

/// underscore identifier character.
pub const UNDERSCORE: char = '_';

/// reserved double-underscore prefix in C++ identifiers.
pub const DOUBLE_UNDERSCORE: &str = "__";

/// forward slash character.
pub const SLASH: char = '/';

/// asterisk character.
pub const STAR: char = '*';

/// hash character starting preprocessor directives.
pub const HASH: char = '#';

/// double-quote string delimiter character.
pub const QUOTE: char = '"';

/// single-quote character literal and C++14 digit separator character.
pub const SINGLE_QUOTE: char = '\'';
