use crate::diag::Diagnostics;
use crate::lexer::{TokenKind, lex};

#[derive(Debug, Clone)]
enum Piece {
    Tok { kind: TokenKind, text: String },
    LineComment(String),
    BlockComment(String),
}

/// Formats a Mantle source file using canonical 4-space indentation, clean operator/punctuation
/// spacing, comment preservation, and single trailing newline.
/// Returns `Err` if the file has unrecoverable lexical errors (e.g. unterminated string/comment).
pub fn format_source(src: &str) -> Result<String, String> {
    let mut diags = Diagnostics::new();
    let _ = lex(src, &mut diags);
    if diags.has_errors() {
        return Err(diags.render_all("<fmt>", src));
    }

    let lines_of_pieces = scan_lines(src);
    let mut out = String::with_capacity(src.len() + 64);
    let mut indent: usize = 0;
    let mut prev_blank = false;

    for raw_line in lines_of_pieces {
        if raw_line.is_empty() {
            if !out.is_empty() && !prev_blank {
                out.push('\n');
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;

        // Compute leading dedent if the line starts with closing delimiters `}`, `)`, `]`
        let mut leading_closes = 0usize;
        for p in &raw_line {
            if matches!(
                p,
                Piece::Tok {
                    kind: TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket,
                    ..
                }
            ) {
                leading_closes += 1;
            } else {
                break;
            }
        }
        let line_indent = indent.saturating_sub(leading_closes);

        for _ in 0..line_indent {
            out.push_str("    ");
        }
        out.push_str(&format_line(&raw_line));
        out.push('\n');

        // Update delimiter nesting depth (`{...}`, `(...)`, `[...]`) for subsequent lines
        let mut opens = 0usize;
        let mut closes = 0usize;
        for p in &raw_line {
            if let Piece::Tok { kind, .. } = p {
                match kind {
                    TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket => opens += 1,
                    TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => closes += 1,
                    _ => {}
                }
            }
        }
        indent = indent.saturating_add(opens).saturating_sub(closes);
    }

    // Trim any trailing blank lines while guaranteeing a single trailing newline for non-empty files.
    while out.ends_with("\n\n") {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// Scans source into per-line token + comment lists (losslessly preserving comments and blank lines).
fn scan_lines(src: &str) -> Vec<Vec<Piece>> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut lines: Vec<Vec<Piece>> = vec![Vec::new()];

    while pos < len {
        let b = bytes[pos];
        if b == b'\n' {
            lines.push(Vec::new());
            pos += 1;
            continue;
        }
        if b == b' ' || b == b'\t' || b == b'\r' {
            pos += 1;
            continue;
        }
        // Line comment
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'/' {
            let start = pos;
            while pos < len && bytes[pos] != b'\n' {
                pos += 1;
            }
            let text = src[start..pos].trim_end().to_owned();
            lines.last_mut().unwrap().push(Piece::LineComment(text));
            continue;
        }
        // Block comment (may span lines)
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
            let text = src[start..pos].to_owned();
            lines.last_mut().unwrap().push(Piece::BlockComment(text));
            continue;
        }

        // Single-pass token classification (zero per-token lexer/Vec/Diagnostics allocations).
        let tok_start = pos;
        let tok_end = next_token_end(src, tok_start);
        let tok_text = &src[tok_start..tok_end];
        if let Some(kind) = classify_token(tok_text) {
            lines.last_mut().unwrap().push(Piece::Tok {
                kind,
                text: tok_text.to_owned(),
            });
        }
        pos = tok_end;
    }

    lines
}

fn classify_token(text: &str) -> Option<TokenKind> {
    let b = *text.as_bytes().first()?;
    if b == b'"' {
        return Some(TokenKind::StrLit);
    }
    if b == b'\'' {
        return Some(TokenKind::CharLit);
    }
    if b.is_ascii_digit() {
        let is_radix = text.starts_with("0x")
            || text.starts_with("0X")
            || text.starts_with("0b")
            || text.starts_with("0B")
            || text.starts_with("0o")
            || text.starts_with("0O");
        if !is_radix && (text.contains('.') || text.contains('e') || text.contains('E')) {
            return Some(TokenKind::FloatLit);
        }
        return Some(TokenKind::IntLit);
    }
    if b.is_ascii_alphabetic() || b == b'_' {
        return Some(match text {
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
            "break" => TokenKind::KwBreak,
            "continue" => TokenKind::KwContinue,
            "return" => TokenKind::KwReturn,
            "as" => TokenKind::KwAs,
            "true" => TokenKind::KwTrue,
            "false" => TokenKind::KwFalse,
            "asm" => TokenKind::KwAsm,
            "struct" => TokenKind::KwStruct,
            "enum" => TokenKind::KwEnum,
            "type" => TokenKind::KwType,
            "static_assert" => TokenKind::KwStaticAssert,
            "defer" => TokenKind::KwDefer,
            "impl" => TokenKind::KwImpl,
            "import" => TokenKind::KwImport,
            _ => TokenKind::Ident,
        });
    }
    Some(match text {
        "(" => TokenKind::LParen,
        ")" => TokenKind::RParen,
        "{" => TokenKind::LBrace,
        "}" => TokenKind::RBrace,
        "[" => TokenKind::LBracket,
        "]" => TokenKind::RBracket,
        "@" => TokenKind::At,
        ":" => TokenKind::Colon,
        "::" => TokenKind::ColonColon,
        ";" => TokenKind::Semi,
        "," => TokenKind::Comma,
        "." => TokenKind::Dot,
        ".." => TokenKind::DotDot,
        "..=" => TokenKind::DotDotEq,
        "->" => TokenKind::Arrow,
        "=>" => TokenKind::FatArrow,
        "=" => TokenKind::Eq,
        "==" => TokenKind::EqEq,
        "!" => TokenKind::Bang,
        "!=" => TokenKind::BangEq,
        "<" => TokenKind::Lt,
        "<=" => TokenKind::LtEq,
        ">" => TokenKind::Gt,
        ">=" => TokenKind::GtEq,
        "+" => TokenKind::Plus,
        "+=" => TokenKind::PlusEq,
        "+%" => TokenKind::PlusPercent,
        "+%=" => TokenKind::PlusPercentEq,
        "+|" => TokenKind::PlusPipe,
        "+|=" => TokenKind::PlusPipeEq,
        "-" => TokenKind::Minus,
        "-=" => TokenKind::MinusEq,
        "-%" => TokenKind::MinusPercent,
        "-%=" => TokenKind::MinusPercentEq,
        "-|" => TokenKind::MinusPipe,
        "-|=" => TokenKind::MinusPipeEq,
        "*" => TokenKind::Star,
        "*=" => TokenKind::StarEq,
        "*%" => TokenKind::StarPercent,
        "*%=" => TokenKind::StarPercentEq,
        "*|" => TokenKind::StarPipe,
        "*|=" => TokenKind::StarPipeEq,
        "/" => TokenKind::Slash,
        "%" => TokenKind::Percent,
        "&" => TokenKind::Amp,
        "&=" => TokenKind::AmpEq,
        "&&" => TokenKind::AmpAmp,
        "|" => TokenKind::Pipe,
        "|=" => TokenKind::PipeEq,
        "||" => TokenKind::PipePipe,
        "^" => TokenKind::Caret,
        "^=" => TokenKind::CaretEq,
        "~" => TokenKind::Tilde,
        "<<" => TokenKind::Shl,
        ">>" => TokenKind::Shr,
        _ => return None,
    })
}

fn next_token_end(src: &str, start: usize) -> usize {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let b = bytes[start];

    // Ident or keyword
    if b.is_ascii_alphabetic() || b == b'_' {
        let mut p = start + 1;
        while p < len && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'_') {
            p += 1;
        }
        return p;
    }
    // Int or float literal
    if b.is_ascii_digit() {
        let mut p = start + 1;
        if b == b'0' && p < len && matches!(bytes[p], b'x' | b'X' | b'b' | b'B' | b'o' | b'O') {
            p += 1;
            while p < len && (bytes[p].is_ascii_hexdigit() || bytes[p] == b'_') {
                p += 1;
            }
        } else {
            while p < len && (bytes[p].is_ascii_digit() || bytes[p] == b'_') {
                p += 1;
            }
            if p + 1 < len && bytes[p] == b'.' && bytes[p + 1].is_ascii_digit() {
                p += 1;
                while p < len && (bytes[p].is_ascii_digit() || bytes[p] == b'_') {
                    p += 1;
                }
            }
            if p < len && matches!(bytes[p], b'e' | b'E') {
                let mut ep = p + 1;
                if ep < len && matches!(bytes[ep], b'+' | b'-') {
                    ep += 1;
                }
                if ep < len && bytes[ep].is_ascii_digit() {
                    p = ep;
                    while p < len && (bytes[p].is_ascii_digit() || bytes[p] == b'_') {
                        p += 1;
                    }
                }
            }
        }
        return p;
    }
    // String or char literal
    if b == b'"' || b == b'\'' {
        let quote = b;
        let mut p = start + 1;
        while p < len {
            if bytes[p] == b'\\' && p + 1 < len {
                p += 2;
                continue;
            }
            if bytes[p] == quote {
                return p + 1;
            }
            p += 1;
        }
        return len;
    }
    // 3-char operators
    if start + 3 <= len {
        match &src[start..start + 3] {
            "+%=" | "-%=" | "*%=" | "+|=" | "-|=" | "*|=" | "..=" => return start + 3,
            _ => {}
        }
    }
    // 2-char operators
    if start + 2 <= len {
        match &src[start..start + 2] {
            "::" | ".." | "->" | "=>" | "==" | "!=" | "<=" | ">=" | "<<" | ">>" | "&&" | "||"
            | "+=" | "-=" | "*=" | "&=" | "|=" | "^=" | "+%" | "-%" | "*%" | "+|" | "-|" | "*|" => {
                return start + 2;
            }
            _ => {}
        }
    }
    start + 1
}

fn format_line(pieces: &[Piece]) -> String {
    let mut out = String::new();
    let mut prev_tok: Option<(TokenKind, &str)> = None;
    let mut prev_prev_tok: Option<TokenKind> = None;

    for (idx, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::LineComment(c) => {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(c);
            }
            Piece::BlockComment(c) => {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(c);
            }
            Piece::Tok { kind, text } => {
                let next_tok = pieces.get(idx + 1).and_then(|p| match p {
                    Piece::Tok { kind, text } => Some((*kind, text.as_str())),
                    _ => None,
                });
                if let Some((pk, pt)) = prev_tok
                    && needs_space(prev_prev_tok, pk, pt, *kind, text, next_tok)
                {
                    out.push(' ');
                }
                out.push_str(text);
                prev_prev_tok = prev_tok.map(|(k, _)| k);
                prev_tok = Some((*kind, text.as_str()));
            }
        }
    }
    out
}

fn is_unary_context(prev_prev: Option<TokenKind>) -> bool {
    matches!(
        prev_prev,
        None | Some(
            TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::LBrace
                | TokenKind::Comma
                | TokenKind::Semi
                | TokenKind::Colon
                | TokenKind::Eq
                | TokenKind::EqEq
                | TokenKind::BangEq
                | TokenKind::Lt
                | TokenKind::LtEq
                | TokenKind::Gt
                | TokenKind::GtEq
                | TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
                | TokenKind::Amp
                | TokenKind::AmpAmp
                | TokenKind::Pipe
                | TokenKind::PipePipe
                | TokenKind::Caret
                | TokenKind::Shl
                | TokenKind::Shr
                | TokenKind::Arrow
                | TokenKind::FatArrow
                | TokenKind::DotDot
                | TokenKind::DotDotEq
                | TokenKind::KwReturn
                | TokenKind::KwIf
                | TokenKind::KwWhile
                | TokenKind::KwWait
                | TokenKind::KwMatch
                | TokenKind::KwIn
                | TokenKind::KwAs
                | TokenKind::Bang
                | TokenKind::Tilde
        )
    )
}

fn is_binary_op(k: TokenKind) -> bool {
    matches!(
        k,
        TokenKind::Eq
            | TokenKind::EqEq
            | TokenKind::BangEq
            | TokenKind::Lt
            | TokenKind::LtEq
            | TokenKind::Gt
            | TokenKind::GtEq
            | TokenKind::Plus
            | TokenKind::PlusEq
            | TokenKind::PlusPercent
            | TokenKind::PlusPercentEq
            | TokenKind::PlusPipe
            | TokenKind::PlusPipeEq
            | TokenKind::Minus
            | TokenKind::MinusEq
            | TokenKind::MinusPercent
            | TokenKind::MinusPercentEq
            | TokenKind::MinusPipe
            | TokenKind::MinusPipeEq
            | TokenKind::Star
            | TokenKind::StarEq
            | TokenKind::StarPercent
            | TokenKind::StarPercentEq
            | TokenKind::StarPipe
            | TokenKind::StarPipeEq
            | TokenKind::Slash
            | TokenKind::Percent
            | TokenKind::Amp
            | TokenKind::AmpEq
            | TokenKind::AmpAmp
            | TokenKind::Pipe
            | TokenKind::PipeEq
            | TokenKind::PipePipe
            | TokenKind::Caret
            | TokenKind::CaretEq
            | TokenKind::Shl
            | TokenKind::Shr
            | TokenKind::Arrow
            | TokenKind::FatArrow
    )
}

fn is_word_like(k: TokenKind) -> bool {
    matches!(
        k,
        TokenKind::Ident
            | TokenKind::IntLit
            | TokenKind::FloatLit
            | TokenKind::StrLit
            | TokenKind::CharLit
            | TokenKind::KwMmio
            | TokenKind::KwFn
            | TokenKind::KwLet
            | TokenKind::KwMut
            | TokenKind::KwConst
            | TokenKind::KwStatic
            | TokenKind::KwExtern
            | TokenKind::KwVolatile
            | TokenKind::KwIf
            | TokenKind::KwElse
            | TokenKind::KwMatch
            | TokenKind::KwWhile
            | TokenKind::KwFor
            | TokenKind::KwIn
            | TokenKind::KwLoop
            | TokenKind::KwWait
            | TokenKind::KwCritical
            | TokenKind::KwBreak
            | TokenKind::KwContinue
            | TokenKind::KwReturn
            | TokenKind::KwAs
            | TokenKind::KwTrue
            | TokenKind::KwFalse
            | TokenKind::KwAsm
            | TokenKind::KwStruct
            | TokenKind::KwEnum
            | TokenKind::KwType
            | TokenKind::KwStaticAssert
            | TokenKind::KwDefer
            | TokenKind::KwImpl
            | TokenKind::KwImport
    )
}

fn needs_space(
    prev_prev: Option<TokenKind>,
    prev: TokenKind,
    prev_text: &str,
    cur: TokenKind,
    _cur_text: &str,
    _next: Option<(TokenKind, &str)>,
) -> bool {
    // Tightly glued tokens: never insert a space
    if matches!(
        cur,
        TokenKind::Comma
            | TokenKind::Semi
            | TokenKind::Colon
            | TokenKind::ColonColon
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::Dot
            | TokenKind::DotDot
            | TokenKind::DotDotEq
    ) {
        return false;
    }
    // Braces before unary-glue so `-> ! {` keeps a space before `{`
    if cur == TokenKind::LBrace {
        return true;
    }

    if matches!(
        prev,
        TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::ColonColon
            | TokenKind::Dot
            | TokenKind::DotDot
            | TokenKind::DotDotEq
            | TokenKind::Bang
            | TokenKind::Tilde
    ) {
        return false;
    }

    // Attributes `@entry`, `@irq(...)` vs MMIO binding `@ 0x1000_0000`
    if prev == TokenKind::At {
        return !matches!(prev_prev, None | Some(TokenKind::LBrace | TokenKind::Semi))
            || !matches!(cur, TokenKind::Ident);
    }
    if cur == TokenKind::At {
        return true;
    }

    // Slice prefix `[]T`, `[]const T`, `[]volatile T`: no space after `]` when followed by type/qual
    if prev == TokenKind::RBracket && prev_prev == Some(TokenKind::LBracket) {
        return matches!(cur, TokenKind::LBrace) || is_binary_op(cur);
    }

    // Braces
    if prev == TokenKind::LBrace {
        return cur != TokenKind::RBrace;
    }
    if cur == TokenKind::RBrace {
        return prev != TokenKind::LBrace;
    }
    if prev == TokenKind::RBrace {
        return true;
    }

    // Commas, colons, semicolons always get a following space
    if matches!(prev, TokenKind::Comma | TokenKind::Colon | TokenKind::Semi) {
        return true;
    }

    // Unary operators (`-x`, `*p`, `&x`, `&mut x`, `*const T`, `*volatile T`, `*T`)
    if matches!(prev, TokenKind::Minus | TokenKind::Star | TokenKind::Amp)
        && is_unary_context(prev_prev)
    {
        return false;
    }

    // Function calls `foo(x)`, `asm(...)`, `@irq(...)` vs keywords `if (x)` / `return (x)`
    if cur == TokenKind::LParen {
        return matches!(
            prev,
            TokenKind::KwIf
                | TokenKind::KwWhile
                | TokenKind::KwWait
                | TokenKind::KwMatch
                | TokenKind::KwReturn
                | TokenKind::KwIn
                | TokenKind::KwAs
                | TokenKind::Arrow
                | TokenKind::FatArrow
                | TokenKind::Eq
                | TokenKind::Comma
                | TokenKind::Colon
        ) || is_binary_op(prev);
    }

    // Indexing `a[i]` vs slice/array types `x: [u8; 4]` or `-> [u8; 4]`
    if cur == TokenKind::LBracket {
        return matches!(
            prev,
            TokenKind::KwReturn
                | TokenKind::KwIn
                | TokenKind::KwAs
                | TokenKind::KwLet
                | TokenKind::Arrow
                | TokenKind::FatArrow
                | TokenKind::Eq
                | TokenKind::Comma
                | TokenKind::Colon
        ) || is_binary_op(prev);
    }

    // Binary operators
    if is_binary_op(prev) || is_binary_op(cur) {
        // Exception: `-> !`
        if prev == TokenKind::Arrow && cur == TokenKind::Bang {
            return true;
        }
        return true;
    }

    // `-> !` handled above; `!` after word (e.g. `wait !cond`, `if !x`, `return !x`)
    if cur == TokenKind::Bang || cur == TokenKind::Tilde {
        return is_word_like(prev) || prev == TokenKind::RParen;
    }

    // Adjacent word-like tokens (keywords, idents, literals)
    if is_word_like(prev) && is_word_like(cur) {
        return true;
    }
    if prev == TokenKind::RParen && (is_word_like(cur) || cur == TokenKind::Arrow) {
        return true;
    }
    if prev == TokenKind::RBracket && is_word_like(cur) {
        // Already returned false for `[]T` above; here handles `[u8; 4] @ ...` or `arr[i] as u32`
        return true;
    }
    let _ = prev_text;
    false
}
