use crate::diag::{Diagnostics, Span};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    // Identifiers & literals
    Ident,
    IntLit,
    FloatLit,
    StrLit,
    CharLit,

    // Keywords
    KwMmio,
    KwFn,
    KwLet,
    KwMut,
    KwConst,
    KwStatic,
    KwExtern,
    KwVolatile,
    KwIf,
    KwElse,
    KwMatch,
    KwWhile,
    KwFor,
    KwIn,
    KwLoop,
    KwWait,
    KwCritical,
    KwDefer,
    KwBreak,
    KwContinue,
    KwReturn,
    KwAs,
    KwTrue,
    KwFalse,
    KwAsm,
    KwStruct,
    KwEnum,
    KwImpl,
    KwType,
    KwStaticAssert,
    KwImport,
    KwExport,

    // Delimiters
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,

    // Punctuation & operators
    At,
    Colon,
    ColonColon,
    Semi,
    Comma,
    Dot,
    DotDot,
    DotDotEq,
    Arrow,
    FatArrow,
    Eq,
    EqEq,
    Bang,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Plus,
    PlusEq,
    PlusPercent,
    PlusPercentEq,
    PlusPipe,
    PlusPipeEq,
    Minus,
    MinusEq,
    MinusPercent,
    MinusPercentEq,
    MinusPipe,
    MinusPipeEq,
    Star,
    StarEq,
    StarPercent,
    StarPercentEq,
    StarPipe,
    StarPipeEq,
    Slash,
    Percent,
    Amp,
    AmpEq,
    AmpAmp,
    Pipe,
    PipeEq,
    PipePipe,
    Caret,
    CaretEq,
    Tilde,
    Question,
    Shl,
    Shr,

    Eof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub fn slice<'a>(&self, src: &'a str) -> &'a str {
        self.slice_with_base(src, 0)
    }

    pub fn slice_with_base<'a>(&self, src: &'a str, base_offset: u32) -> &'a str {
        let s = (self.span.start - base_offset) as usize;
        let e = (self.span.end - base_offset) as usize;
        &src[s..e]
    }
}

pub fn lex(src: &str, diags: &mut Diagnostics) -> Vec<Token> {
    lex_with_offset(src, 0, diags)
}

pub fn lex_with_offset(src: &str, base_offset: u32, diags: &mut Diagnostics) -> Vec<Token> {
    let mut tokens = lex_inner(src, base_offset, diags);
    if base_offset != 0 {
        for t in &mut tokens {
            t.span.start += base_offset;
            t.span.end += base_offset;
        }
    }
    tokens
}

fn lex_inner(src: &str, base_offset: u32, diags: &mut Diagnostics) -> Vec<Token> {
    let mk_err_span =
        |s: usize, e: usize| Span::new(s as u32 + base_offset, e as u32 + base_offset);
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut tokens = Vec::with_capacity(len / 4 + 8);

    while pos < len {
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
            pos += 1;
            continue;
        }

        // Line comment
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'/' {
            pos += 2;
            while pos < len && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }

        // Nested block comment
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'*' {
            let start = pos;
            pos += 2;
            let mut depth = 1usize;
            while pos < len && depth > 0 {
                if pos + 1 < len && bytes[pos] == b'/' && bytes[pos + 1] == b'*' {
                    depth += 1;
                    pos += 2;
                } else if pos + 1 < len && bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
                    depth -= 1;
                    pos += 2;
                } else {
                    pos += 1;
                }
            }
            if depth > 0 {
                diags.error(
                    "E0001",
                    mk_err_span(start, pos),
                    "unterminated block comment",
                );
            }
            continue;
        }

        let start = pos;

        // Identifier or keyword
        if b.is_ascii_alphabetic() || b == b'_' {
            pos += 1;
            while pos < len && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                pos += 1;
            }
            let text = &src[start..pos];
            let kind = match text {
                "mmio" => TokenKind::KwMmio,
                "fn" => TokenKind::KwFn,
                "let" => TokenKind::KwLet,
                "mut" => TokenKind::KwMut,
                "const" => TokenKind::KwConst,
                "static" => TokenKind::KwStatic,
                "extern" => TokenKind::KwExtern,
                "volatile" => TokenKind::KwVolatile,
                "if" => TokenKind::KwIf,
                "else" => TokenKind::KwElse,
                "match" => TokenKind::KwMatch,
                "while" => TokenKind::KwWhile,
                "for" => TokenKind::KwFor,
                "in" => TokenKind::KwIn,
                "loop" => TokenKind::KwLoop,
                "wait" => TokenKind::KwWait,
                "critical" => TokenKind::KwCritical,
                "defer" => TokenKind::KwDefer,
                "break" => TokenKind::KwBreak,
                "continue" => TokenKind::KwContinue,
                "return" => TokenKind::KwReturn,
                "as" => TokenKind::KwAs,
                "true" => TokenKind::KwTrue,
                "false" => TokenKind::KwFalse,
                "asm" => TokenKind::KwAsm,
                "struct" => TokenKind::KwStruct,
                "enum" => TokenKind::KwEnum,
                "impl" => TokenKind::KwImpl,
                "type" => TokenKind::KwType,
                "static_assert" => TokenKind::KwStaticAssert,
                "import" => TokenKind::KwImport,
                "export" => TokenKind::KwExport,
                _ => TokenKind::Ident,
            };
            tokens.push(Token {
                kind,
                span: Span::new(start as u32, pos as u32),
            });
            continue;
        }

        // Integer or float literal
        if b.is_ascii_digit() {
            pos += 1;
            let mut is_radix = false;
            if b == b'0'
                && pos < len
                && matches!(bytes[pos], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
            {
                is_radix = true;
                pos += 1;
            }
            if is_radix {
                while pos < len && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                    pos += 1;
                }
                tokens.push(Token {
                    kind: TokenKind::IntLit,
                    span: Span::new(start as u32, pos as u32),
                });
                continue;
            }
            while pos < len && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
                pos += 1;
            }
            let mut is_float = false;
            if pos + 1 < len && bytes[pos] == b'.' && bytes[pos + 1].is_ascii_digit() {
                is_float = true;
                pos += 1;
                while pos < len && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
                    pos += 1;
                }
            }
            if pos < len && matches!(bytes[pos], b'e' | b'E') {
                is_float = true;
                pos += 1;
                if pos < len && matches!(bytes[pos], b'+' | b'-') {
                    pos += 1;
                }
                while pos < len && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
                    pos += 1;
                }
            }
            if !is_float {
                while pos < len && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                    pos += 1;
                }
            }
            tokens.push(Token {
                kind: if is_float {
                    TokenKind::FloatLit
                } else {
                    TokenKind::IntLit
                },
                span: Span::new(start as u32, pos as u32),
            });
            continue;
        }

        // String literal
        if b == b'"' {
            pos += 1;
            let mut terminated = false;
            while pos < len {
                match bytes[pos] {
                    b'\\' => {
                        pos += 1;
                        if pos < len {
                            pos += 1;
                        }
                    }
                    b'"' => {
                        pos += 1;
                        terminated = true;
                        break;
                    }
                    b'\n' => break,
                    _ => pos += 1,
                }
            }
            if !terminated {
                diags.error(
                    "E0002",
                    mk_err_span(start, pos),
                    "unterminated string literal",
                );
            }
            tokens.push(Token {
                kind: TokenKind::StrLit,
                span: Span::new(start as u32, pos as u32),
            });
            continue;
        }

        // Char / byte literal
        if b == b'\'' {
            pos += 1;
            let mut terminated = false;
            while pos < len {
                match bytes[pos] {
                    b'\\' => {
                        pos += 1;
                        if pos < len {
                            pos += 1;
                        }
                    }
                    b'\'' => {
                        pos += 1;
                        terminated = true;
                        break;
                    }
                    b'\n' => break,
                    _ => pos += 1,
                }
            }
            if !terminated {
                diags.error(
                    "E0003",
                    mk_err_span(start, pos),
                    "unterminated byte literal",
                );
            }
            tokens.push(Token {
                kind: TokenKind::CharLit,
                span: Span::new(start as u32, pos as u32),
            });
            continue;
        }

        // Operators and punctuation
        let next = if pos + 1 < len { bytes[pos + 1] } else { 0 };
        let next2 = if pos + 2 < len { bytes[pos + 2] } else { 0 };

        let (kind, advance) = match (b, next, next2) {
            (b'.', b'.', b'=') => (TokenKind::DotDotEq, 3),
            (b'.', b'.', _) => (TokenKind::DotDot, 2),
            (b':', b':', _) => (TokenKind::ColonColon, 2),
            (b'-', b'>', _) => (TokenKind::Arrow, 2),
            (b'=', b'>', _) => (TokenKind::FatArrow, 2),
            (b'=', b'=', _) => (TokenKind::EqEq, 2),
            (b'!', b'=', _) => (TokenKind::BangEq, 2),
            (b'<', b'=', _) => (TokenKind::LtEq, 2),
            (b'>', b'=', _) => (TokenKind::GtEq, 2),
            (b'<', b'<', _) => (TokenKind::Shl, 2),
            (b'>', b'>', _) => (TokenKind::Shr, 2),
            (b'&', b'&', _) => (TokenKind::AmpAmp, 2),
            (b'|', b'|', _) => (TokenKind::PipePipe, 2),
            (b'+', b'%', b'=') => (TokenKind::PlusPercentEq, 3),
            (b'+', b'%', _) => (TokenKind::PlusPercent, 2),
            (b'+', b'|', b'=') => (TokenKind::PlusPipeEq, 3),
            (b'+', b'|', _) => (TokenKind::PlusPipe, 2),
            (b'-', b'%', b'=') => (TokenKind::MinusPercentEq, 3),
            (b'-', b'%', _) => (TokenKind::MinusPercent, 2),
            (b'-', b'|', b'=') => (TokenKind::MinusPipeEq, 3),
            (b'-', b'|', _) => (TokenKind::MinusPipe, 2),
            (b'*', b'%', b'=') => (TokenKind::StarPercentEq, 3),
            (b'*', b'%', _) => (TokenKind::StarPercent, 2),
            (b'*', b'|', b'=') => (TokenKind::StarPipeEq, 3),
            (b'*', b'|', _) => (TokenKind::StarPipe, 2),
            (b'+', b'=', _) => (TokenKind::PlusEq, 2),
            (b'-', b'=', _) => (TokenKind::MinusEq, 2),
            (b'*', b'=', _) => (TokenKind::StarEq, 2),
            (b'&', b'=', _) => (TokenKind::AmpEq, 2),
            (b'|', b'=', _) => (TokenKind::PipeEq, 2),
            (b'^', b'=', _) => (TokenKind::CaretEq, 2),
            (b'(', _, _) => (TokenKind::LParen, 1),
            (b')', _, _) => (TokenKind::RParen, 1),
            (b'{', _, _) => (TokenKind::LBrace, 1),
            (b'}', _, _) => (TokenKind::RBrace, 1),
            (b'[', _, _) => (TokenKind::LBracket, 1),
            (b']', _, _) => (TokenKind::RBracket, 1),
            (b'@', _, _) => (TokenKind::At, 1),
            (b':', _, _) => (TokenKind::Colon, 1),
            (b';', _, _) => (TokenKind::Semi, 1),
            (b',', _, _) => (TokenKind::Comma, 1),
            (b'.', _, _) => (TokenKind::Dot, 1),
            (b'=', _, _) => (TokenKind::Eq, 1),
            (b'!', _, _) => (TokenKind::Bang, 1),
            (b'?', _, _) => (TokenKind::Question, 1),
            (b'<', _, _) => (TokenKind::Lt, 1),
            (b'>', _, _) => (TokenKind::Gt, 1),
            (b'+', _, _) => (TokenKind::Plus, 1),
            (b'-', _, _) => (TokenKind::Minus, 1),
            (b'*', _, _) => (TokenKind::Star, 1),
            (b'/', _, _) => (TokenKind::Slash, 1),
            (b'%', _, _) => (TokenKind::Percent, 1),
            (b'&', _, _) => (TokenKind::Amp, 1),
            (b'|', _, _) => (TokenKind::Pipe, 1),
            (b'^', _, _) => (TokenKind::Caret, 1),
            (b'~', _, _) => (TokenKind::Tilde, 1),
            _ => {
                diags.error(
                    "E0004",
                    mk_err_span(start, start + 1),
                    format!("unexpected character '{}'", b as char),
                );
                pos += 1;
                continue;
            }
        };

        pos += advance;
        tokens.push(Token {
            kind,
            span: Span::new(start as u32, pos as u32),
        });
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        span: Span::new(len as u32, len as u32),
    });
    tokens
}

pub fn parse_int_literal(raw: &str) -> Result<u128, String> {
    let cleaned: String = raw.chars().filter(|&c| c != '_').collect();
    let (radix, digits) = if let Some(rest) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        (16, rest)
    } else if let Some(rest) = cleaned
        .strip_prefix("0b")
        .or_else(|| cleaned.strip_prefix("0B"))
    {
        (2, rest)
    } else if let Some(rest) = cleaned
        .strip_prefix("0o")
        .or_else(|| cleaned.strip_prefix("0O"))
    {
        (8, rest)
    } else {
        (10, cleaned.as_str())
    };
    if digits.is_empty() {
        return Err(format!("invalid integer literal '{raw}'"));
    }
    u128::from_str_radix(digits, radix).map_err(|_| format!("invalid integer literal '{raw}'"))
}

pub fn decode_string_literal(raw: &str) -> Result<Vec<u8>, String> {
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| "malformed string literal".to_string())?;
    decode_escapes(inner)
}

pub fn decode_char_literal(raw: &str) -> Result<u8, String> {
    let inner = raw
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .ok_or_else(|| "malformed byte literal".to_string())?;
    let bytes = decode_escapes(inner)?;
    if bytes.len() != 1 {
        return Err("byte literal must represent a single byte".to_string());
    }
    Ok(bytes[0])
}

fn decode_escapes(inner: &str) -> Result<Vec<u8>, String> {
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return Err("trailing backslash in literal".to_string());
            }
            match bytes[i] {
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'0' => out.push(0),
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                b'\'' => out.push(b'\''),
                b'x' => {
                    if i + 2 >= bytes.len() {
                        return Err("incomplete \\x escape".to_string());
                    }
                    let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                        .map_err(|_| "invalid \\x escape".to_string())?;
                    let val = u8::from_str_radix(hex, 16)
                        .map_err(|_| format!("invalid hex escape '\\x{hex}'"))?;
                    out.push(val);
                    i += 2;
                }
                other => {
                    return Err(format!("unknown escape sequence '\\{}'", other as char));
                }
            }
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}
