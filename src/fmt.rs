use crate::diag::Diagnostics;
use crate::lexer::{TokenKind, lex};

#[derive(Debug, Clone, Copy)]
enum Piece<'a> {
    Tok { kind: TokenKind, text: &'a str },
    LineComment(&'a str),
    BlockComment(&'a str),
}

/// Formats a Mantle source file using canonical 4-space indentation, clean operator/punctuation
/// spacing, comment preservation, and single trailing newline.
/// Returns `Err` if the file has unrecoverable lexical errors (e.g. unterminated string/comment).
pub fn format_source(src: &str) -> Result<String, String> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut out = String::with_capacity(len + 64);
    let mut line_pieces: Vec<Piece<'_>> = Vec::with_capacity(32);
    let mut delim_stack: Vec<bool> = Vec::new();
    let mut indent: usize = 0;
    let mut prev_blank = false;
    let mut had_lex_error = false;

    loop {
        line_pieces.clear();
        while pos < len {
            let b = bytes[pos];
            if b == b'\n' {
                pos += 1;
                break;
            }
            if b == b' ' || b == b'\t' || b == b'\r' {
                pos += 1;
                continue;
            }
            // Line comment
            if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'/' {
                let start = pos;
                pos += 2;
                while pos < len && bytes[pos] != b'\n' {
                    pos += 1;
                }
                line_pieces.push(Piece::LineComment(src[start..pos].trim_end()));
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
                if depth > 0 {
                    had_lex_error = true;
                    break;
                }
                line_pieces.push(Piece::BlockComment(&src[start..pos]));
                continue;
            }

            // Single-pass zero-copy token scan & validation
            let tok_start = pos;
            let (tok_end, tok_err) = next_token_end(src, tok_start);
            if tok_err {
                had_lex_error = true;
                break;
            }
            let tok_text = &src[tok_start..tok_end];
            if let Some(kind) = classify_token(tok_text) {
                line_pieces.push(Piece::Tok {
                    kind,
                    text: tok_text,
                });
            } else {
                had_lex_error = true;
                break;
            }
            pos = tok_end;
        }

        if had_lex_error {
            let mut diags = Diagnostics::new();
            let _ = lex(src, &mut diags);
            if diags.has_errors() {
                return Err(diags.render_all("<fmt>", src));
            }
            // Defensive fallback if `lex` accepted a sequence our fast scanner flagged.
            had_lex_error = false;
        }

        if line_pieces.is_empty() {
            if !out.is_empty() && !prev_blank {
                out.push('\n');
                prev_blank = true;
            }
        } else {
            prev_blank = false;

            // Compute leading dedent if the line starts with closing delimiters `}`, `)`, `]`
            let mut leading_close_count = 0usize;
            for p in &line_pieces {
                if matches!(
                    p,
                    Piece::Tok {
                        kind: TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket,
                        ..
                    }
                ) {
                    leading_close_count += 1;
                } else {
                    break;
                }
            }
            let mut leading_dedent = 0usize;
            let stack_len = delim_stack.len();
            for i in 0..leading_close_count.min(stack_len) {
                if delim_stack[stack_len - 1 - i] {
                    leading_dedent += 1;
                }
            }
            let line_indent = indent.saturating_sub(leading_dedent);
            for _ in 0..line_indent {
                out.push_str("    ");
            }
            format_line_into(&line_pieces, &mut out);
            out.push('\n');

            // Update delimiter stack: any unmatched openers remaining at end-of-line
            // contribute at most +1 indent level total (so `foo(Bar {` indents once, not twice).
            let mut opened_on_line: usize = 0;
            for p in &line_pieces {
                if let Piece::Tok { kind, .. } = p {
                    match kind {
                        TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket => {
                            opened_on_line += 1;
                        }
                        TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => {
                            if opened_on_line > 0 {
                                opened_on_line -= 1;
                            } else if let Some(indented) = delim_stack.pop()
                                && indented
                            {
                                indent = indent.saturating_sub(1);
                            }
                        }
                        _ => {}
                    }
                }
            }
            for i in 0..opened_on_line {
                let add_indent = i == 0;
                delim_stack.push(add_indent);
                if add_indent {
                    indent += 1;
                }
            }
        }

        if pos >= len {
            break;
        }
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
            "pub" => TokenKind::KwPub,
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
        "?" => TokenKind::Question,
        "<<" => TokenKind::Shl,
        ">>" => TokenKind::Shr,
        _ => return None,
    })
}

fn next_token_end(src: &str, start: usize) -> (usize, bool) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let b = bytes[start];

    // Ident or keyword
    if b.is_ascii_alphabetic() || b == b'_' {
        let mut p = start + 1;
        while p < len && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'_') {
            p += 1;
        }
        return (p, false);
    }
    // Int or float literal
    if b.is_ascii_digit() {
        let mut p = start + 1;
        if b == b'0' && p < len && matches!(bytes[p], b'x' | b'X' | b'b' | b'B' | b'o' | b'O') {
            p += 1;
            while p < len && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'_') {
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
        return (p, false);
    }
    // String or char literal (must terminate before newline or EOF)
    if b == b'"' || b == b'\'' {
        let quote = b;
        let mut p = start + 1;
        while p < len {
            if bytes[p] == b'\\' && p + 1 < len {
                p += 2;
                continue;
            }
            if bytes[p] == quote {
                return (p + 1, false);
            }
            if bytes[p] == b'\n' {
                return (p, true);
            }
            p += 1;
        }
        return (len, true);
    }
    // 3-char operators
    if start + 3 <= len {
        match &src[start..start + 3] {
            "+%=" | "-%=" | "*%=" | "+|=" | "-|=" | "*|=" | "..=" => return (start + 3, false),
            _ => {}
        }
    }
    // 2-char operators
    if start + 2 <= len {
        match &src[start..start + 2] {
            "::" | ".." | "->" | "=>" | "==" | "!=" | "<=" | ">=" | "<<" | ">>" | "&&" | "||"
            | "+=" | "-=" | "*=" | "&=" | "|=" | "^=" | "+%" | "-%" | "*%" | "+|" | "-|" | "*|" => {
                return (start + 2, false);
            }
            _ => {}
        }
    }
    (start + 1, false)
}

fn format_line_into(pieces: &[Piece<'_>], out: &mut String) {
    let line_start = out.len();
    let mut prev_tok: Option<(TokenKind, &str)> = None;
    let mut prev_prev_tok: Option<TokenKind> = None;
    let mut angle_depth: usize = 0;
    let mut prev_was_generic_close = false;
    let mut prev_was_generic_open = false;

    for (idx, piece) in pieces.iter().enumerate() {
        match *piece {
            Piece::LineComment(c) => {
                if out.len() > line_start {
                    out.push(' ');
                }
                out.push_str(c);
            }
            Piece::BlockComment(c) => {
                if out.len() > line_start {
                    out.push(' ');
                }
                out.push_str(c);
            }
            Piece::Tok { kind, text } => {
                let next_tok = pieces.get(idx + 1).and_then(|p| match *p {
                    Piece::Tok { kind, text } => Some((kind, text)),
                    _ => None,
                });
                let is_generic_open = kind == TokenKind::Lt
                    && match prev_tok {
                        Some((TokenKind::KwImpl | TokenKind::ColonColon, _)) => true,
                        Some((TokenKind::Ident, pt)) => {
                            matches!(
                                prev_prev_tok,
                                Some(
                                    TokenKind::KwStruct
                                        | TokenKind::KwEnum
                                        | TokenKind::KwType
                                        | TokenKind::KwFn
                                )
                            ) || pt.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                        }
                        _ => false,
                    };
                let is_generic_close =
                    angle_depth > 0 && matches!(kind, TokenKind::Gt | TokenKind::Shr);

                let space = if let Some((pk, pt)) = prev_tok {
                    if is_generic_open || prev_was_generic_open || is_generic_close {
                        false
                    } else if prev_was_generic_close {
                        !matches!(
                            kind,
                            TokenKind::LParen
                                | TokenKind::Comma
                                | TokenKind::Semi
                                | TokenKind::Colon
                                | TokenKind::ColonColon
                                | TokenKind::RParen
                                | TokenKind::RBracket
                                | TokenKind::Dot
                                | TokenKind::Gt
                                | TokenKind::Shr
                        )
                    } else {
                        needs_space(prev_prev_tok, pk, pt, kind, text, next_tok)
                    }
                } else {
                    false
                };
                if space {
                    out.push(' ');
                }
                out.push_str(text);
                if is_generic_open {
                    angle_depth += 1;
                } else if is_generic_close {
                    let dec = if kind == TokenKind::Shr { 2 } else { 1 };
                    angle_depth = angle_depth.saturating_sub(dec);
                }
                prev_was_generic_open = is_generic_open;
                prev_was_generic_close = is_generic_close;
                prev_prev_tok = prev_tok.map(|(k, _)| k);
                prev_tok = Some((kind, text));
            }
        }
    }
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
            | TokenKind::KwPub
    )
}

fn needs_space(
    prev_prev: Option<TokenKind>,
    prev: TokenKind,
    prev_text: &str,
    cur: TokenKind,
    cur_text: &str,
    next: Option<(TokenKind, &str)>,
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
            | TokenKind::Question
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
            | TokenKind::Question
            | TokenKind::Bang
            | TokenKind::Tilde
    ) {
        return false;
    }

    // Attributes `@entry`, `@irq(...)`, `@no_alloc fn(...)`, `@forbid(...) fn(...)`,
    // `@provides(...) { ... }` vs MMIO binding `@ 0x1000_0000`
    if prev == TokenKind::At {
        if matches!(cur_text, "irq_safe" | "no_fp" | "no_alloc")
            || (matches!(
                cur_text,
                "stack" | "effect" | "forbid" | "requires" | "provides"
            ) && matches!(next, Some((TokenKind::LParen, _))))
        {
            return false;
        }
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
