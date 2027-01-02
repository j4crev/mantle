use crate::ast::*;
use crate::diag::{Diagnostics, Span};
use crate::intern::{Interner, SymbolId};
use crate::lexer::{
    Token, TokenKind, decode_char_literal, decode_string_literal, parse_int_literal,
};

pub fn parse(src: &str, tokens: &[Token], interner: &mut Interner, diags: &mut Diagnostics) -> Ast {
    let mut ast = Ast::new();
    parse_into(src, 0, ModuleId(0), tokens, interner, &mut ast, diags);
    ast
}

pub fn parse_into(
    src: &str,
    base_offset: u32,
    module_id: ModuleId,
    tokens: &[Token],
    interner: &mut Interner,
    ast: &mut Ast,
    diags: &mut Diagnostics,
) {
    let mut parser = Parser {
        src,
        base_offset,
        module_id,
        tokens,
        pos: 0,
        interner,
        diags,
        ast,
        no_struct_lit: false,
        pending_gt: None,
    };
    parser.parse_file();
}

struct Parser<'a> {
    src: &'a str,
    base_offset: u32,
    module_id: ModuleId,
    tokens: &'a [Token],
    pos: usize,
    interner: &'a mut Interner,
    diags: &'a mut Diagnostics,
    ast: &'a mut Ast,
    no_struct_lit: bool,
    pending_gt: Option<Span>,
}

impl<'a> Parser<'a> {
    fn slice(&self, tok: Token) -> &'a str {
        tok.slice_with_base(self.src, self.base_offset)
    }

    fn cur(&self) -> Token {
        self.tokens[self.pos]
    }

    fn peek(&self, offset: usize) -> Token {
        let idx = (self.pos + offset).min(self.tokens.len() - 1);
        self.tokens[idx]
    }

    fn cur_text(&self) -> &'a str {
        self.slice(self.cur())
    }

    fn at(&self, kind: TokenKind) -> bool {
        self.cur().kind == kind
    }

    fn at_eof(&self) -> bool {
        self.cur().kind == TokenKind::Eof
    }

    fn bump(&mut self) -> Token {
        let tok = self.cur();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn eat(&mut self, kind: TokenKind) -> Option<Token> {
        if self.at(kind) {
            Some(self.bump())
        } else {
            None
        }
    }

    fn expect(&mut self, kind: TokenKind, expected: &str) -> Option<Token> {
        if self.at(kind) {
            Some(self.bump())
        } else {
            let tok = self.cur();
            self.diags.error(
                "E0010",
                tok.span,
                format!("expected {expected}, found '{}'", self.slice(tok)),
            );
            None
        }
    }

    fn expect_ident(&mut self, what: &str) -> Option<(SymbolId, Span)> {
        if self.at(TokenKind::Ident) {
            let tok = self.bump();
            let sym = self.interner.intern(self.slice(tok));
            Some((sym, tok.span))
        } else {
            let tok = self.cur();
            self.diags.error(
                "E0011",
                tok.span,
                format!("expected {what}, found '{}'", self.slice(tok)),
            );
            None
        }
    }

    fn expect_contextual(&mut self, kw: &str) -> bool {
        if self.at(TokenKind::Ident) && self.cur_text() == kw {
            self.bump();
            true
        } else {
            let tok = self.cur();
            self.diags.error(
                "E0012",
                tok.span,
                format!("expected '{kw}', found '{}'", self.slice(tok)),
            );
            false
        }
    }

    fn parse_u64_lit(&mut self, what: &str) -> Option<(u64, Span)> {
        let tok = self.expect(TokenKind::IntLit, what)?;
        match parse_int_literal(self.slice(tok)) {
            Ok(v) if v <= u64::MAX as u128 => Some((v as u64, tok.span)),
            Ok(_) => {
                self.diags
                    .error("E0013", tok.span, format!("{what} exceeds u64 range"));
                None
            }
            Err(e) => {
                self.diags.error("E0013", tok.span, e);
                None
            }
        }
    }

    fn parse_i128_lit(&mut self, what: &str) -> Option<(i128, Span)> {
        let neg_tok = self.eat(TokenKind::Minus);
        let tok = self.expect(TokenKind::IntLit, what)?;
        let span = match neg_tok {
            Some(m) => m.span.merge(tok.span),
            None => tok.span,
        };
        match parse_int_literal(self.slice(tok)) {
            Ok(v) => {
                if neg_tok.is_some() {
                    if v == i128::MIN.unsigned_abs() {
                        Some((i128::MIN, span))
                    } else if v <= i128::MAX as u128 {
                        Some((-(v as i128), span))
                    } else {
                        self.diags
                            .error("E0013", span, format!("{what} exceeds integer range"));
                        None
                    }
                } else if v <= i128::MAX as u128 {
                    Some((v as i128, span))
                } else {
                    self.diags
                        .error("E0013", span, format!("{what} exceeds integer range"));
                    None
                }
            }
            Err(e) => {
                self.diags.error("E0013", tok.span, e);
                None
            }
        }
    }

    fn parse_file(&mut self) {
        while !self.at_eof() {
            let mut attrs = Vec::new();
            while self.at(TokenKind::At) {
                if let Some(attr) = self.parse_attr() {
                    attrs.push(attr);
                }
            }
            let pub_tok = self.eat(TokenKind::KwPub);
            let exported = pub_tok.is_some();

            if self.at(TokenKind::KwMmio) {
                if !attrs.is_empty() {
                    self.diags.error(
                        "E0014",
                        attrs[0].span,
                        "attributes are not supported on 'mmio' declarations",
                    );
                }
                if let Some(decl) = self.parse_mmio(exported) {
                    self.ast.push_item(self.module_id, Item::Mmio(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwFn)
                || (self.at(TokenKind::KwConst) && self.peek(1).kind == TokenKind::KwFn)
            {
                if let Some(decl) = self.parse_fn(attrs, exported) {
                    self.ast.push_item(self.module_id, Item::Fn(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwConst) {
                if !attrs.is_empty() {
                    self.diags.error(
                        "E0014",
                        attrs[0].span,
                        "attributes are not supported on 'const' declarations",
                    );
                }
                if let Some(decl) = self.parse_const(exported) {
                    self.ast.push_item(self.module_id, Item::Const(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwStatic)
                || (self.at(TokenKind::KwExtern) && self.peek(1).kind == TokenKind::KwStatic)
            {
                if let Some(decl) = self.parse_static(attrs, exported) {
                    self.ast.push_item(self.module_id, Item::Static(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwExtern)
                && self.peek(1).kind == TokenKind::Ident
                && self.slice(self.peek(1)) == "symbol"
            {
                if !attrs.is_empty() {
                    self.diags.error(
                        "E0014",
                        attrs[0].span,
                        "attributes are not supported on 'extern symbol' declarations",
                    );
                }
                if let Some(decl) = self.parse_extern_symbol(exported) {
                    self.ast.push_item(self.module_id, Item::ExternSymbol(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwExtern) {
                if let Some(decl) = self.parse_extern_fn(attrs, exported) {
                    self.ast.push_item(self.module_id, Item::Fn(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwStruct) {
                if let Some(decl) = self.parse_struct(attrs, exported) {
                    self.ast.push_item(self.module_id, Item::Struct(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwEnum) {
                if let Some(decl) = self.parse_enum(attrs, exported) {
                    self.ast.push_item(self.module_id, Item::Enum(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwImpl) {
                if !attrs.is_empty() {
                    self.diags.error(
                        "E0014",
                        attrs[0].span,
                        "attributes are not supported on 'impl' blocks",
                    );
                }
                if let Some(et) = pub_tok {
                    self.diags.error(
                        "E0014",
                        et.span,
                        "'pub' is not supported on 'impl' blocks; place 'pub' on individual methods instead",
                    );
                }
                if let Some(decl) = self.parse_impl() {
                    self.ast.push_item(self.module_id, Item::Impl(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwType) {
                if !attrs.is_empty() {
                    self.diags.error(
                        "E0014",
                        attrs[0].span,
                        "attributes are not supported on 'type' declarations",
                    );
                }
                if let Some(decl) = self.parse_type_alias(exported) {
                    self.ast.push_item(self.module_id, Item::TypeAlias(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwStaticAssert) {
                if !attrs.is_empty() {
                    self.diags.error(
                        "E0014",
                        attrs[0].span,
                        "attributes are not supported on 'static_assert'",
                    );
                }
                if let Some(et) = pub_tok {
                    self.diags.error(
                        "E0014",
                        et.span,
                        "'pub' is not supported on 'static_assert'",
                    );
                }
                if let Some(decl) = self.parse_static_assert_item() {
                    self.ast.push_item(self.module_id, Item::StaticAssert(decl));
                } else {
                    self.recover_item();
                }
            } else if self.at(TokenKind::KwImport) {
                if !attrs.is_empty() {
                    self.diags.error(
                        "E0014",
                        attrs[0].span,
                        "attributes are not supported on 'import' declarations",
                    );
                }
                if let Some(et) = pub_tok {
                    self.diags.error(
                        "E0014",
                        et.span,
                        "'pub' is not supported on 'import' declarations",
                    );
                }
                if let Some(decl) = self.parse_import() {
                    self.ast.push_item(self.module_id, Item::Import(decl));
                } else {
                    self.recover_item();
                }
            } else {
                let tok = self.cur();
                self.diags.error(
                    "E0015",
                    tok.span,
                    format!(
                        "expected top-level item ('mmio', 'fn', 'const', 'static', 'struct', 'enum', or 'import'), found '{}'",
                        self.slice(tok)
                    ),
                );
                self.bump();
            }
        }
    }

    fn recover_item(&mut self) {
        self.pending_gt = None;
        while !self.at_eof()
            && !matches!(
                self.cur().kind,
                TokenKind::KwMmio
                    | TokenKind::KwFn
                    | TokenKind::KwConst
                    | TokenKind::KwStatic
                    | TokenKind::KwExtern
                    | TokenKind::KwStruct
                    | TokenKind::KwEnum
                    | TokenKind::KwImpl
                    | TokenKind::KwType
                    | TokenKind::KwStaticAssert
                    | TokenKind::KwImport
                    | TokenKind::KwPub
                    | TokenKind::At
            )
        {
            self.bump();
        }
    }

    fn parse_attr(&mut self) -> Option<Attr> {
        let at_tok = self.expect(TokenKind::At, "'@'")?;
        let name_tok = self.expect(TokenKind::Ident, "attribute name")?;
        let name = self.slice(name_tok);
        let mut span = at_tok.span.merge(name_tok.span);
        let kind = match name {
            "entry" => AttrKind::Entry,
            "naked" => AttrKind::Naked,
            "task" => {
                self.expect(TokenKind::LParen, "'('")?;
                let key_tok = self.expect(TokenKind::Ident, "'stack'")?;
                if self.slice(key_tok) != "stack" {
                    self.diags.error(
                        "E0026",
                        key_tok.span,
                        format!(
                            "unknown option '{}' for '@task' (expected 'stack = <bytes|\"8K\">')",
                            self.slice(key_tok)
                        ),
                    );
                    return None;
                }
                self.expect(TokenKind::Eq, "'='")?;
                let stack_bytes = self.parse_byte_size_arg("task stack budget")?;
                let rp = self.expect(TokenKind::RParen, "')'")?;
                span = span.merge(rp.span);
                if stack_bytes == 0 {
                    self.diags
                        .error("E0027", span, "'@task' stack budget must be greater than 0");
                    return None;
                }
                AttrKind::Task { stack_bytes }
            }
            "test" => {
                if self.eat(TokenKind::LParen).is_some() {
                    let opt_tok = self.expect(TokenKind::Ident, "'should_trap'")?;
                    let opt_name = self.slice(opt_tok);
                    let rp = self.expect(TokenKind::RParen, "')'")?;
                    span = span.merge(rp.span);
                    if opt_name == "should_trap" {
                        AttrKind::Test { should_trap: true }
                    } else {
                        self.diags.error(
                            "E0026",
                            opt_tok.span,
                            format!(
                                "unknown option '{opt_name}' for '@test' (supported: 'should_trap')"
                            ),
                        );
                        return None;
                    }
                } else {
                    AttrKind::Test { should_trap: false }
                }
            }
            "irq" => {
                if self.at(TokenKind::LParen) {
                    let (priority, vector, end_span) = self.parse_irq_args()?;
                    span = span.merge(end_span);
                    AttrKind::Irq { priority, vector }
                } else {
                    AttrKind::Irq {
                        priority: 0,
                        vector: None,
                    }
                }
            }
            "no_fp" => AttrKind::NoFp,
            "irq_safe" => AttrKind::IrqSafe,
            "no_alloc" => AttrKind::NoAlloc,
            "alloc" => AttrKind::Alloc,
            "effect" => {
                let (tags, end_span) = self.parse_effect_tag_list("effect")?;
                span = span.merge(end_span);
                AttrKind::Effect(tags)
            }
            "forbid" => {
                let (tags, end_span) = self.parse_effect_tag_list("forbid")?;
                span = span.merge(end_span);
                AttrKind::Forbid(tags)
            }
            "requires" => {
                let (tags, end_span) = self.parse_effect_tag_list("requires")?;
                span = span.merge(end_span);
                AttrKind::Requires(tags)
            }
            "provides" => {
                let (tags, end_span) = self.parse_effect_tag_list("provides")?;
                span = span.merge(end_span);
                AttrKind::Provides(tags)
            }
            "per_core" => AttrKind::PerCore,
            "no_mangle" => AttrKind::NoMangle,
            "packed" => AttrKind::Packed,
            "transparent" => AttrKind::Transparent,
            "linear" => AttrKind::Linear,
            "big_endian" => AttrKind::BigEndian,
            "little_endian" => AttrKind::LittleEndian,
            "allow" => {
                let (rule, end_span) = self.parse_allow_args()?;
                span = span.merge(end_span);
                AttrKind::Allow(rule)
            }
            "section" => {
                self.expect(TokenKind::LParen, "'('")?;
                let s_tok = self.expect(TokenKind::StrLit, "section name string")?;
                let rp = self.expect(TokenKind::RParen, "')'")?;
                span = span.merge(rp.span);
                let bytes = match decode_string_literal(self.slice(s_tok)) {
                    Ok(b) => b,
                    Err(e) => {
                        self.diags.error("E0016", s_tok.span, e);
                        return None;
                    }
                };
                let sec = String::from_utf8_lossy(&bytes).into_owned();
                AttrKind::Section(sec)
            }
            "align" => {
                self.expect(TokenKind::LParen, "'('")?;
                let (align_val, val_span) = self.parse_u64_lit("alignment value")?;
                let rp = self.expect(TokenKind::RParen, "')'")?;
                span = span.merge(rp.span);
                if align_val == 0 || !align_val.is_power_of_two() || align_val > (1 << 29) {
                    self.diags.error(
                        "E0027",
                        val_span,
                        "alignment must be a power of two between 1 and 536870912",
                    );
                    return None;
                }
                AttrKind::Align(align_val)
            }
            "bitfield" => {
                self.expect(TokenKind::LParen, "'('")?;
                let w_tok = self.expect(
                    TokenKind::Ident,
                    "backing register width ('u8', 'u16', 'u32', 'u64')",
                )?;
                let w = self.parse_reg_width_tok(w_tok)?;
                let rp = self.expect(TokenKind::RParen, "')'")?;
                span = span.merge(rp.span);
                AttrKind::Bitfield(w)
            }
            _ => {
                self.diags
                    .error("E0017", span, format!("unknown attribute '@{name}'"));
                return None;
            }
        };
        Some(Attr { kind, span })
    }

    fn parse_effect_tag_list(&mut self, attr_name: &str) -> Option<(Vec<(String, Span)>, Span)> {
        let lp = self.expect(TokenKind::LParen, "'('")?;
        let mut tags = Vec::new();
        let mut saw_any = false;
        while !self.at(TokenKind::RParen) && !self.at_eof() {
            saw_any = true;
            let tok = self.expect(TokenKind::Ident, "effect name identifier")?;
            let tag = self.slice(tok).to_owned();
            if is_reserved_builtin_effect(&tag) {
                self.diags.error(
                    "E0710",
                    tok.span,
                    format!(
                        "cannot use built-in effect name '{tag}' in '@{attr_name}(...)'; use '@{tag}' directly instead"
                    ),
                );
            } else {
                tags.push((tag, tok.span));
            }
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
        }
        let rp = self.expect(TokenKind::RParen, "')'")?;
        if !saw_any {
            self.diags.error(
                "E0710",
                lp.span.merge(rp.span),
                format!("'@{attr_name}(...)' requires at least one effect name"),
            );
            return None;
        }
        Some((tags, rp.span))
    }

    fn parse_irq_args(&mut self) -> Option<(u32, Option<u32>, Span)> {
        self.expect(TokenKind::LParen, "'('")?;
        let mut priority = 0u32;
        let mut vector: Option<u32> = None;
        while !self.at(TokenKind::RParen) && !self.at_eof() {
            let key_tok = self.expect(TokenKind::Ident, "option name ('priority' or 'vector')")?;
            let key = self.slice(key_tok);
            self.expect(TokenKind::Eq, "'='")?;
            match key {
                "priority" => {
                    let (val, val_span) = self.parse_u64_lit("IRQ priority level")?;
                    if val > u32::MAX as u64 {
                        self.diags
                            .error("E0027", val_span, "IRQ priority exceeds u32 range");
                        return None;
                    }
                    priority = val as u32;
                }
                "vector" => {
                    if self.at(TokenKind::StrLit) {
                        let s_tok = self.bump();
                        let bytes = match decode_string_literal(self.slice(s_tok)) {
                            Ok(b) => b,
                            Err(e) => {
                                self.diags.error("E0016", s_tok.span, e);
                                return None;
                            }
                        };
                        let name = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
                        let slot = match name.as_str() {
                            "nmi" => 2,
                            "hard_fault" | "hardfault" => 3,
                            "mem_manage" | "memmanage" => 4,
                            "bus_fault" | "busfault" => 5,
                            "usage_fault" | "usagefault" => 6,
                            "svcall" | "svc" => 11,
                            "debug_mon" | "debugmon" => 12,
                            "pendsv" => 14,
                            "systick" => 15,
                            "sync" | "el1_sync" => 1000,
                            "irq" | "el1_irq" => 1001,
                            "fiq" | "el1_fiq" => 1002,
                            "serror" | "el1_serror" => 1003,
                            other => {
                                if let Some(rest) = other.strip_prefix("irq")
                                    && let Ok(n) = rest.parse::<u32>()
                                {
                                    16u32.saturating_add(n)
                                } else {
                                    self.diags.error(
                                        "E0027",
                                        s_tok.span,
                                        format!(
                                            "unknown interrupt vector name '{other}' (supported: Cortex-M nmi/hard_fault/mem_manage/bus_fault/usage_fault/svcall/debug_mon/pendsv/systick/irqN, AArch64 sync/irq/fiq/serror, or a numeric slot >= 2)"
                                        ),
                                    );
                                    return None;
                                }
                            }
                        };
                        vector = Some(slot);
                    } else {
                        let (val, val_span) = self.parse_u64_lit("interrupt vector slot")?;
                        if val < 2 {
                            self.diags.error(
                                "E0306",
                                val_span,
                                "interrupt vector slots 0 (initial SP) and 1 (Reset) are reserved",
                            );
                            return None;
                        }
                        if val > 512 {
                            self.diags.error(
                                "E0027",
                                val_span,
                                "interrupt vector slot exceeds maximum (512)",
                            );
                            return None;
                        }
                        vector = Some(val as u32);
                    }
                }
                other => {
                    self.diags.error(
                        "E0026",
                        key_tok.span,
                        format!(
                            "unknown option '{other}' for '@irq' (supported: 'priority', 'vector')"
                        ),
                    );
                    return None;
                }
            }
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
        }
        let rp = self.expect(TokenKind::RParen, "')'")?;
        Some((priority, vector, rp.span))
    }

    fn parse_allow_args(&mut self) -> Option<(AllowRule, Span)> {
        self.expect(TokenKind::LParen, "'('")?;
        let rule_tok = self.expect(TokenKind::Ident, "allow rule name (e.g. 'recursion')")?;
        let rule_name = self.slice(rule_tok);

        // Optional `; key = value, ...` parameters
        let mut opts: Vec<(String, Span, u64, Span)> = Vec::new();
        if self.eat(TokenKind::Semi).is_some() {
            while !self.at(TokenKind::RParen) && !self.at_eof() {
                let key_tok = self.expect(TokenKind::Ident, "option name")?;
                let key = self.slice(key_tok).to_owned();
                self.expect(TokenKind::Eq, "'='")?;
                let (val, val_span) = self.parse_u64_lit("option integer value")?;
                opts.push((key, key_tok.span, val, val_span));
                if self.eat(TokenKind::Comma).is_none() {
                    break;
                }
            }
        }

        let rp = self.expect(TokenKind::RParen, "')'")?;
        match rule_name {
            "recursion" => {
                let mut max_depth = None;
                for (key, key_span, val, val_span) in opts {
                    match key.as_str() {
                        "max_depth" => {
                            if val == 0 {
                                self.diags.error(
                                    "E0027",
                                    val_span,
                                    "'max_depth' must be at least 1",
                                );
                                return None;
                            }
                            max_depth = Some(val);
                        }
                        other => {
                            self.diags.error(
                                "E0026",
                                key_span,
                                format!("unknown option '{other}' for '@allow(recursion)'"),
                            );
                            return None;
                        }
                    }
                }
                Some((AllowRule::Recursion { max_depth }, rp.span))
            }
            "irq_race" => {
                if !opts.is_empty() {
                    self.diags.error(
                        "E0026",
                        opts[0].1,
                        format!("unknown option '{}' for '@allow(irq_race)'", opts[0].0),
                    );
                    return None;
                }
                Some((AllowRule::IrqRace, rp.span))
            }
            other => {
                self.diags.error(
                    "E0028",
                    rule_tok.span,
                    format!("unknown '@allow' rule '{other}' (supported: 'recursion', 'irq_race')"),
                );
                None
            }
        }
    }

    fn parse_mmio(&mut self, exported: bool) -> Option<MmioDecl> {
        let kw = self.expect(TokenKind::KwMmio, "'mmio'")?;
        let (name, name_span) = self.expect_ident("MMIO block name")?;
        let base_addr = if self.eat(TokenKind::At).is_some() {
            Some(self.parse_expr_no_struct_lit()?)
        } else {
            None
        };
        self.expect(TokenKind::LBrace, "'{'")?;

        let mut regs = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            if let Some(reg) = self.parse_mmio_reg() {
                regs.push(reg);
            } else {
                while !self.at(TokenKind::Comma) && !self.at(TokenKind::RBrace) && !self.at_eof() {
                    self.bump();
                }
            }
            if self.eat(TokenKind::Comma).is_none() && !self.at(TokenKind::RBrace) {
                self.expect(TokenKind::Comma, "',' or '}'");
                break;
            }
        }
        let rb = self.expect(TokenKind::RBrace, "'}'")?;
        Some(MmioDecl {
            exported,
            name,
            name_span,
            base_addr,
            regs,
            span: kw.span.merge(rb.span),
        })
    }

    fn parse_mmio_reg(&mut self) -> Option<MmioReg> {
        let (name, name_span) = self.expect_ident("register name")?;
        self.expect(TokenKind::Colon, "':'")?;

        // Access mode: ro | wo | rw | w1c
        let acc_tok = self.expect(TokenKind::Ident, "access mode ('ro', 'wo', 'rw', 'w1c')")?;
        let access = match self.slice(acc_tok) {
            "ro" => MmioAccess::Ro,
            "wo" => MmioAccess::Wo,
            "rw" => MmioAccess::Rw,
            "w1c" => MmioAccess::W1c,
            other => {
                self.diags.error(
                    "E0018",
                    acc_tok.span,
                    format!(
                        "invalid MMIO access mode '{other}' (expected 'ro', 'wo', 'rw', or 'w1c')"
                    ),
                );
                return None;
            }
        };

        // Width: `u8 | u16 | u32 | u64` OR register array `[u8|u16|u32|u64; N]`
        let (width, array_len) = if self.eat(TokenKind::LBracket).is_some() {
            let width_tok = self.expect(
                TokenKind::Ident,
                "register width ('u8', 'u16', 'u32', 'u64')",
            )?;
            let w = self.parse_reg_width_tok(width_tok)?;
            self.expect(TokenKind::Semi, "';'")?;
            let len = self.parse_expr()?;
            self.expect(TokenKind::RBracket, "']'")?;
            (w, Some(len))
        } else {
            let width_tok = self.expect(
                TokenKind::Ident,
                "register width ('u8', 'u16', 'u32', 'u64')",
            )?;
            (self.parse_reg_width_tok(width_tok)?, None)
        };

        self.expect(TokenKind::At, "'@'")?;
        let offset = self.parse_expr_no_struct_lit()?;
        let mut end_span = self.ast.expr(offset).span;

        let array = if let Some(len) = array_len {
            let stride = if self.at(TokenKind::Ident) && self.cur_text() == "stride" {
                self.bump();
                let s = self.parse_expr_no_struct_lit()?;
                end_span = self.ast.expr(s).span;
                Some(s)
            } else {
                None
            };
            Some(MmioArrayExprSpec { len, stride })
        } else {
            None
        };

        let mut bitfields = Vec::new();
        if self.eat(TokenKind::LBrace).is_some() {
            while !self.at(TokenKind::RBrace) && !self.at_eof() {
                if let Some(bf) = self.parse_mmio_bitfield() {
                    bitfields.push(bf);
                } else {
                    while !self.at(TokenKind::Comma)
                        && !self.at(TokenKind::RBrace)
                        && !self.at_eof()
                    {
                        self.bump();
                    }
                }
                if self.eat(TokenKind::Comma).is_none() && !self.at(TokenKind::RBrace) {
                    self.expect(TokenKind::Comma, "',' or '}'");
                    break;
                }
            }
            let rb = self.expect(TokenKind::RBrace, "'}'")?;
            end_span = rb.span;
        }

        Some(MmioReg {
            name,
            name_span,
            access,
            width,
            array,
            offset,
            bitfields,
            span: name_span.merge(end_span),
        })
    }

    fn parse_reg_width_tok(&mut self, width_tok: Token) -> Option<RegWidth> {
        match self.slice(width_tok) {
            "u8" => Some(RegWidth::U8),
            "u16" => Some(RegWidth::U16),
            "u32" => Some(RegWidth::U32),
            "u64" => Some(RegWidth::U64),
            other => {
                self.diags.error(
                    "E0019",
                    width_tok.span,
                    format!(
                        "invalid MMIO register width '{other}' (expected 'u8', 'u16', 'u32', or 'u64')"
                    ),
                );
                None
            }
        }
    }

    fn parse_mmio_bitfield(&mut self) -> Option<MmioBitfield> {
        self.parse_bitfield_entry(true)
    }

    fn parse_bitfield_entry(&mut self, default_exported: bool) -> Option<MmioBitfield> {
        let exported = if default_exported {
            true
        } else {
            self.eat(TokenKind::KwPub).is_some()
        };
        let (name, name_span) = self.expect_ident("bitfield name")?;
        self.expect(TokenKind::Colon, "':'")?;
        let kind_tok = self.expect(TokenKind::Ident, "'bit' or 'bits'")?;
        match self.slice(kind_tok) {
            "bit" => {
                let (idx, idx_span) = self.parse_u64_lit("bit index")?;
                if idx > 255 {
                    self.diags
                        .error("E0020", idx_span, "bit index out of range");
                    return None;
                }
                Some(MmioBitfield {
                    exported,
                    name,
                    name_span,
                    lo: idx as u8,
                    hi: idx as u8,
                    is_single_bit: true,
                    span: name_span.merge(idx_span),
                })
            }
            "bits" => {
                let (lo, lo_span) = self.parse_u64_lit("low bit index")?;
                self.expect(TokenKind::DotDotEq, "'..='")?;
                let (hi, hi_span) = self.parse_u64_lit("high bit index")?;
                if lo > 255 || hi > 255 {
                    self.diags
                        .error("E0020", lo_span.merge(hi_span), "bit range out of bounds");
                    return None;
                }
                Some(MmioBitfield {
                    exported,
                    name,
                    name_span,
                    lo: lo as u8,
                    hi: hi as u8,
                    is_single_bit: false,
                    span: name_span.merge(hi_span),
                })
            }
            other => {
                self.diags.error(
                    "E0021",
                    kind_tok.span,
                    format!("expected 'bit' or 'bits', found '{other}'"),
                );
                None
            }
        }
    }

    fn parse_const(&mut self, exported: bool) -> Option<ConstDecl> {
        let kw = self.expect(TokenKind::KwConst, "'const'")?;
        let (name, name_span) = self.expect_ident("constant name")?;
        self.expect(TokenKind::Colon, "':'")?;
        let ty = self.parse_type()?;
        self.expect(TokenKind::Eq, "'='")?;
        let init = self.parse_expr()?;
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some(ConstDecl {
            exported,
            name,
            name_span,
            ty,
            init,
            span: kw.span.merge(semi.span),
        })
    }

    fn at_gt(&self) -> bool {
        self.pending_gt.is_some() || self.at(TokenKind::Gt) || self.at(TokenKind::Shr)
    }

    fn expect_gt(&mut self) -> Option<Span> {
        if let Some(sp) = self.pending_gt.take() {
            return Some(sp);
        }
        if self.at(TokenKind::Gt) {
            return Some(self.bump().span);
        }
        if self.at(TokenKind::Shr) {
            let tok = self.bump();
            let first = Span::new(tok.span.start, tok.span.start + 1);
            let second = Span::new(tok.span.start + 1, tok.span.end);
            self.pending_gt = Some(second);
            return Some(first);
        }
        let tok = self.cur();
        self.diags.error(
            "E0010",
            tok.span,
            format!("expected '>', found '{}'", self.slice(tok)),
        );
        None
    }

    fn parse_generic_params(&mut self) -> Vec<GenericParam> {
        if self.eat(TokenKind::Lt).is_none() {
            return Vec::new();
        }
        let mut params = Vec::new();
        while !self.at_gt() && !self.at_eof() {
            if let Some(ckw) = self.eat(TokenKind::KwConst) {
                let Some((name, name_span)) = self.expect_ident("const generic parameter name")
                else {
                    break;
                };
                if self.expect(TokenKind::Colon, "':'").is_none() {
                    break;
                }
                let ty_tok = self.expect(TokenKind::Ident, "'usize'");
                let end_span = if let Some(tt) = ty_tok {
                    if self.slice(tt) != "usize" {
                        self.diags.error(
                            "E0039",
                            tt.span,
                            format!(
                                "only 'usize' const generic parameters are supported, found '{}'",
                                self.slice(tt)
                            ),
                        );
                    }
                    tt.span
                } else {
                    name_span
                };
                params.push(GenericParam {
                    name,
                    name_span,
                    kind: GenericParamKind::ConstUsize,
                    span: ckw.span.merge(end_span),
                });
            } else {
                let Some((name, name_span)) = self.expect_ident("generic type parameter name")
                else {
                    break;
                };
                params.push(GenericParam {
                    name,
                    name_span,
                    kind: GenericParamKind::Type,
                    span: name_span,
                });
            }
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
        }
        let _ = self.expect_gt();
        params
    }

    fn is_generic_const_arg_start(&self) -> bool {
        let k = self.cur().kind;
        if matches!(
            k,
            TokenKind::IntLit
                | TokenKind::CharLit
                | TokenKind::Minus
                | TokenKind::KwTrue
                | TokenKind::KwFalse
        ) {
            return true;
        }
        if k == TokenKind::LParen && self.peek(1).kind != TokenKind::RParen {
            return true;
        }
        if k == TokenKind::Ident {
            let text = self.cur_text();
            if matches!(text, "size_of" | "align_of" | "offset_of")
                && self.peek(1).kind == TokenKind::LParen
            {
                return true;
            }
            let next_after =
                if self.peek(1).kind == TokenKind::Dot && self.peek(2).kind == TokenKind::Ident {
                    self.peek(3).kind
                } else {
                    self.peek(1).kind
                };
            if matches!(
                next_after,
                TokenKind::Plus
                    | TokenKind::Minus
                    | TokenKind::Star
                    | TokenKind::Slash
                    | TokenKind::Percent
                    | TokenKind::KwAs
            ) {
                return true;
            }
        }
        false
    }

    fn parse_generic_args(&mut self) -> Option<(Vec<GenericArg>, Span)> {
        let lt = self.expect(TokenKind::Lt, "'<'")?;
        let mut args = Vec::new();
        while !self.at_gt() && !self.at_eof() {
            if self.is_generic_const_arg_start() {
                let expr = self.parse_bp(17)?;
                args.push(GenericArg::Const(expr));
            } else {
                let ty = self.parse_type()?;
                args.push(GenericArg::Type(ty));
            }
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
        }
        let gt_span = self.expect_gt()?;
        Some((args, lt.span.merge(gt_span)))
    }

    fn parse_type_alias(&mut self, exported: bool) -> Option<TypeAliasDecl> {
        let kw = self.expect(TokenKind::KwType, "'type'")?;
        let (name, name_span) = self.expect_ident("type alias name")?;
        let generic_params = self.parse_generic_params();
        self.expect(TokenKind::Eq, "'='")?;
        let ty = self.parse_type()?;
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some(TypeAliasDecl {
            exported,
            name,
            name_span,
            generic_params,
            ty,
            span: kw.span.merge(semi.span),
        })
    }

    fn parse_static_assert_parts(&mut self) -> Option<(ExprId, Option<String>, Span)> {
        let kw = self.expect(TokenKind::KwStaticAssert, "'static_assert'")?;
        self.expect(TokenKind::LParen, "'('")?;
        let cond = self.parse_expr()?;
        let message = if self.eat(TokenKind::Comma).is_some() {
            let s_tok = self.expect(TokenKind::StrLit, "assertion message string")?;
            let bytes = match decode_string_literal(self.slice(s_tok)) {
                Ok(b) => b,
                Err(e) => {
                    self.diags.error("E0023", s_tok.span, e);
                    return None;
                }
            };
            Some(String::from_utf8_lossy(&bytes).into_owned())
        } else {
            None
        };
        self.expect(TokenKind::RParen, "')'")?;
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some((cond, message, kw.span.merge(semi.span)))
    }

    fn parse_static_assert_item(&mut self) -> Option<StaticAssertDecl> {
        let (cond, message, span) = self.parse_static_assert_parts()?;
        Some(StaticAssertDecl {
            cond,
            message,
            span,
        })
    }

    fn parse_static(&mut self, attrs: Vec<Attr>, exported: bool) -> Option<StaticDecl> {
        let extern_tok = self.eat(TokenKind::KwExtern);
        let is_extern = extern_tok.is_some();
        let kw = self.expect(TokenKind::KwStatic, "'static'")?;
        let start_span = extern_tok.map(|t| t.span).unwrap_or(kw.span);
        let mutable = self.eat(TokenKind::KwMut).is_some();
        let (name, name_span) = self.expect_ident("static variable name")?;
        self.expect(TokenKind::Colon, "':'")?;
        let ty = self.parse_type()?;
        let init = if is_extern {
            None
        } else {
            self.expect(TokenKind::Eq, "'='")?;
            Some(self.parse_expr()?)
        };
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some(StaticDecl {
            attrs,
            exported,
            is_extern,
            mutable,
            name,
            name_span,
            ty,
            init,
            span: start_span.merge(semi.span),
        })
    }

    fn parse_struct(&mut self, attrs: Vec<Attr>, exported: bool) -> Option<StructDecl> {
        let kw = self.expect(TokenKind::KwStruct, "'struct'")?;
        let (name, name_span) = self.expect_ident("struct name")?;
        let generic_params = self.parse_generic_params();
        let is_bitfield = attrs
            .iter()
            .any(|a| matches!(a.kind, AttrKind::Bitfield(_)));
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut fields = Vec::new();
        let mut bitfields = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            if is_bitfield {
                if let Some(bf) = self.parse_bitfield_entry(false) {
                    bitfields.push(bf);
                } else {
                    while !self.at(TokenKind::Comma)
                        && !self.at(TokenKind::RBrace)
                        && !self.at_eof()
                    {
                        self.bump();
                    }
                }
            } else {
                let f_exported = self.eat(TokenKind::KwPub).is_some();
                let (f_name, f_span) = self.expect_ident("field name")?;
                self.expect(TokenKind::Colon, "':'")?;
                let f_ty = self.parse_type()?;
                let span = f_span.merge(self.ast.ty(f_ty).span);
                fields.push(StructField {
                    exported: f_exported,
                    name: f_name,
                    name_span: f_span,
                    ty: f_ty,
                    span,
                });
            }
            if self.eat(TokenKind::Comma).is_none() && !self.at(TokenKind::RBrace) {
                self.expect(TokenKind::Comma, "',' or '}'");
                break;
            }
        }
        let rb = self.expect(TokenKind::RBrace, "'}'")?;
        Some(StructDecl {
            attrs,
            exported,
            name,
            name_span,
            generic_params,
            fields,
            bitfields,
            span: kw.span.merge(rb.span),
        })
    }

    fn parse_enum(&mut self, attrs: Vec<Attr>, exported: bool) -> Option<EnumDecl> {
        let kw = self.expect(TokenKind::KwEnum, "'enum'")?;
        let (name, name_span) = self.expect_ident("enum name")?;
        let generic_params = self.parse_generic_params();
        let backing_ty = if self.eat(TokenKind::Colon).is_some() {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut variants = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            let (v_name, v_span) = self.expect_ident("variant name")?;
            let mut end_span = v_span;
            let payload = if self.eat(TokenKind::LParen).is_some() {
                let p_ty = self.parse_type()?;
                let rp = self.expect(TokenKind::RParen, "')'")?;
                end_span = rp.span;
                Some(p_ty)
            } else {
                None
            };
            let value = if self.eat(TokenKind::Eq).is_some() {
                let (v, vs) = self.parse_i128_lit("variant discriminant")?;
                end_span = vs;
                Some(v)
            } else {
                None
            };
            variants.push(EnumVariant {
                name: v_name,
                name_span: v_span,
                payload,
                value,
                span: v_span.merge(end_span),
            });
            if self.eat(TokenKind::Comma).is_none() && !self.at(TokenKind::RBrace) {
                self.expect(TokenKind::Comma, "',' or '}'");
                break;
            }
        }
        let rb = self.expect(TokenKind::RBrace, "'}'")?;
        Some(EnumDecl {
            attrs,
            exported,
            name,
            name_span,
            generic_params,
            backing_ty,
            variants,
            span: kw.span.merge(rb.span),
        })
    }

    fn parse_impl(&mut self) -> Option<ImplDecl> {
        let kw = self.expect(TokenKind::KwImpl, "'impl'")?;
        let generic_params = self.parse_generic_params();
        let (target, target_span) = self.expect_ident("struct or enum name")?;
        let target_args = if self.at(TokenKind::Lt) {
            self.parse_generic_args()?.0
        } else {
            Vec::new()
        };
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut methods = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            let mut m_attrs = Vec::new();
            while self.at(TokenKind::At) {
                if let Some(a) = self.parse_attr() {
                    m_attrs.push(a);
                }
            }
            let m_exported = self.eat(TokenKind::KwPub).is_some();
            if let Some(m) = self.parse_fn(m_attrs, m_exported) {
                methods.push(m);
            } else {
                while !self.at(TokenKind::KwFn)
                    && !self.at(TokenKind::KwPub)
                    && !self.at(TokenKind::At)
                    && !self.at(TokenKind::RBrace)
                    && !self.at_eof()
                {
                    self.bump();
                }
            }
        }
        let rb = self.expect(TokenKind::RBrace, "'}'")?;
        Some(ImplDecl {
            generic_params,
            target,
            target_span,
            target_args,
            methods,
            span: kw.span.merge(rb.span),
        })
    }

    fn parse_import(&mut self) -> Option<ImportDecl> {
        let kw = self.expect(TokenKind::KwImport, "'import'")?;
        let alias = if self.at(TokenKind::Ident) {
            let (sym, sym_span) = self.expect_ident("import namespace alias")?;
            if !self.expect_contextual("from") {
                return None;
            }
            Some((sym, sym_span))
        } else {
            None
        };
        let p_tok = self.expect(
            TokenKind::StrLit,
            "relative file path string (e.g. \"drivers/uart.mantle\")",
        )?;
        let bytes = match decode_string_literal(self.slice(p_tok)) {
            Ok(b) => b,
            Err(e) => {
                self.diags.error("E0016", p_tok.span, e);
                return None;
            }
        };
        let path = String::from_utf8_lossy(&bytes).into_owned();
        if path.is_empty() {
            self.diags
                .error("E0080", p_tok.span, "import path cannot be empty");
            return None;
        }
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some(ImportDecl {
            alias,
            path,
            path_span: p_tok.span,
            span: kw.span.merge(semi.span),
        })
    }

    fn parse_fn(&mut self, attrs: Vec<Attr>, exported: bool) -> Option<FnDecl> {
        let const_tok = self.eat(TokenKind::KwConst);
        let is_const = const_tok.is_some();
        let kw = self.expect(TokenKind::KwFn, "'fn'")?;
        let start_span = const_tok.map_or(kw.span, |t| t.span);
        let (name, name_span) = self.expect_ident("function name")?;
        let generic_params = self.parse_generic_params();
        self.expect(TokenKind::LParen, "'('")?;

        let mut params = Vec::new();
        while !self.at(TokenKind::RParen) && !self.at_eof() {
            if params.is_empty() && self.at(TokenKind::Amp) {
                let amp = self.bump();
                let mutable = self.eat(TokenKind::KwMut).is_some();
                let (p_name, p_span) = self.expect_ident("'self'")?;
                let full_span = amp.span.merge(p_span);
                let p_ty = self
                    .ast
                    .alloc_type(TypeKind::SelfRef { mutable }, full_span);
                params.push(Param {
                    name: p_name,
                    name_span: p_span,
                    ty: p_ty,
                    span: full_span,
                });
            } else if params.is_empty()
                && self.at(TokenKind::Ident)
                && self.cur_text() == "self"
                && self.peek(1).kind != TokenKind::Colon
            {
                let tok = self.bump();
                let p_name = self.interner.intern("self");
                let p_ty = self.ast.alloc_type(TypeKind::SelfVal, tok.span);
                params.push(Param {
                    name: p_name,
                    name_span: tok.span,
                    ty: p_ty,
                    span: tok.span,
                });
            } else {
                let (p_name, p_span) = self.expect_ident("parameter name")?;
                self.expect(TokenKind::Colon, "':'")?;
                let p_ty = self.parse_type()?;
                let full_span = p_span.merge(self.ast.ty(p_ty).span);
                params.push(Param {
                    name: p_name,
                    name_span: p_span,
                    ty: p_ty,
                    span: full_span,
                });
            }
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
        }
        self.expect(TokenKind::RParen, "')'")?;

        let ret_ty = if self.eat(TokenKind::Arrow).is_some() {
            Some(self.parse_type()?)
        } else {
            None
        };

        let (body, body_span) = self.parse_block()?;
        Some(FnDecl {
            attrs,
            exported,
            is_const,
            is_extern: false,
            name,
            name_span,
            generic_params,
            params,
            ret_ty,
            body,
            span: start_span.merge(body_span),
        })
    }

    fn parse_extern_symbol(&mut self, exported: bool) -> Option<ExternSymbolDecl> {
        let ext_kw = self.expect(TokenKind::KwExtern, "'extern'")?;
        let sym_kw = self.bump(); // contextual 'symbol'
        debug_assert_eq!(self.slice(sym_kw), "symbol");
        let (name, name_span) = self.expect_ident("extern symbol name")?;
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some(ExternSymbolDecl {
            exported,
            name,
            name_span,
            span: ext_kw.span.merge(semi.span),
        })
    }

    fn parse_extern_fn(&mut self, attrs: Vec<Attr>, exported: bool) -> Option<FnDecl> {
        let ext_kw = self.expect(TokenKind::KwExtern, "'extern'")?;
        if self.at(TokenKind::StrLit) {
            let abi_tok = self.bump();
            let abi = decode_string_literal(self.slice(abi_tok))
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            if abi != "C" {
                self.diags.error(
                    "E0017",
                    abi_tok.span,
                    format!("unsupported extern ABI \"{abi}\" (only \"C\" is supported)"),
                );
            }
        }
        self.expect(TokenKind::KwFn, "'fn'")?;
        let (name, name_span) = self.expect_ident("extern function name")?;
        self.expect(TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !self.at(TokenKind::RParen) && !self.at_eof() {
            let (p_name, p_span) = self.expect_ident("parameter name")?;
            self.expect(TokenKind::Colon, "':'")?;
            let p_ty = self.parse_type()?;
            let full_span = p_span.merge(self.ast.ty(p_ty).span);
            params.push(Param {
                name: p_name,
                name_span: p_span,
                ty: p_ty,
                span: full_span,
            });
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
        }
        self.expect(TokenKind::RParen, "')'")?;
        let ret_ty = if self.eat(TokenKind::Arrow).is_some() {
            Some(self.parse_type()?)
        } else {
            None
        };
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some(FnDecl {
            attrs,
            exported,
            is_const: false,
            is_extern: true,
            name,
            name_span,
            generic_params: Vec::new(),
            params,
            ret_ty,
            body: Vec::new(),
            span: ext_kw.span.merge(semi.span),
        })
    }

    fn parse_byte_size_arg(&mut self, what: &str) -> Option<u64> {
        let tok = self.cur();
        if tok.kind == TokenKind::IntLit {
            return self.parse_u64_lit(what).map(|(v, _)| v);
        }
        if tok.kind == TokenKind::StrLit {
            self.bump();
            let bytes = match decode_string_literal(self.slice(tok)) {
                Ok(b) => b,
                Err(e) => {
                    self.diags.error("E0016", tok.span, e);
                    return None;
                }
            };
            let s = String::from_utf8_lossy(&bytes);
            let cleaned: String = s.chars().filter(|&c| c != '_').collect();
            let (num_str, mult) = if let Some(r) = cleaned
                .strip_suffix("KiB")
                .or_else(|| cleaned.strip_suffix('K'))
                .or_else(|| cleaned.strip_suffix('k'))
            {
                (r, 1024u64)
            } else if let Some(r) = cleaned
                .strip_suffix("MiB")
                .or_else(|| cleaned.strip_suffix('M'))
                .or_else(|| cleaned.strip_suffix('m'))
            {
                (r, 1024u64 * 1024)
            } else if let Some(r) = cleaned.strip_suffix('B') {
                (r, 1u64)
            } else {
                (cleaned.as_str(), 1u64)
            };
            match num_str
                .parse::<u64>()
                .ok()
                .and_then(|v| v.checked_mul(mult))
            {
                Some(v) => return Some(v),
                None => {
                    self.diags.error(
                        "E0013",
                        tok.span,
                        format!("invalid {what} '{s}' (expected integer bytes or e.g. \"8K\")"),
                    );
                    return None;
                }
            }
        }
        self.diags.error(
            "E0013",
            tok.span,
            format!("expected {what} (integer bytes or size string like \"8K\")"),
        );
        None
    }

    fn parse_type(&mut self) -> Option<TypeId> {
        let tok = self.cur();
        if matches!(
            tok.kind,
            TokenKind::At | TokenKind::KwExtern | TokenKind::KwFn
        ) {
            return self.parse_fn_ptr_type();
        }
        match tok.kind {
            TokenKind::Bang => {
                self.bump();
                Some(self.ast.alloc_type(TypeKind::Never, tok.span))
            }
            TokenKind::LParen => {
                let lp = self.bump();
                let rp = self.expect(TokenKind::RParen, "')'")?;
                Some(self.ast.alloc_type(TypeKind::Unit, lp.span.merge(rp.span)))
            }
            TokenKind::LBracket => {
                let lb = self.bump();
                if self.eat(TokenKind::RBracket).is_some() {
                    let mutable = if self.eat(TokenKind::KwConst).is_some() {
                        false
                    } else {
                        self.eat(TokenKind::KwMut);
                        true
                    };
                    let volatile = self.eat(TokenKind::KwVolatile).is_some();
                    let elem = self.parse_type()?;
                    let span = lb.span.merge(self.ast.ty(elem).span);
                    Some(self.ast.alloc_type(
                        TypeKind::Slice {
                            mutable,
                            volatile,
                            elem,
                        },
                        span,
                    ))
                } else {
                    let elem = self.parse_type()?;
                    self.expect(TokenKind::Semi, "';'")?;
                    let len = self.parse_expr()?;
                    let rb = self.expect(TokenKind::RBracket, "']'")?;
                    Some(
                        self.ast
                            .alloc_type(TypeKind::Array { elem, len }, lb.span.merge(rb.span)),
                    )
                }
            }
            TokenKind::Star => {
                let star = self.bump();
                let mutable = if self.eat(TokenKind::KwConst).is_some() {
                    false
                } else {
                    self.eat(TokenKind::KwMut);
                    true
                };
                let volatile = self.eat(TokenKind::KwVolatile).is_some();
                let elem = self.parse_type()?;
                let span = star.span.merge(self.ast.ty(elem).span);
                Some(self.ast.alloc_type(
                    TypeKind::Ptr {
                        mutable,
                        volatile,
                        elem,
                    },
                    span,
                ))
            }
            TokenKind::Ident => {
                self.bump();
                let sym = self.interner.intern(self.slice(tok));
                if self.eat(TokenKind::Dot).is_some() {
                    let (name, name_span) = self.expect_ident("type name")?;
                    if self.at(TokenKind::Lt) {
                        let (args, args_span) = self.parse_generic_args()?;
                        Some(self.ast.alloc_type(
                            TypeKind::Generic {
                                ns: Some((sym, tok.span)),
                                name,
                                name_span,
                                args,
                            },
                            tok.span.merge(args_span),
                        ))
                    } else {
                        Some(self.ast.alloc_type(
                            TypeKind::Qualified {
                                ns: sym,
                                ns_span: tok.span,
                                name,
                                name_span,
                            },
                            tok.span.merge(name_span),
                        ))
                    }
                } else if self.at(TokenKind::Lt) {
                    let (args, args_span) = self.parse_generic_args()?;
                    Some(self.ast.alloc_type(
                        TypeKind::Generic {
                            ns: None,
                            name: sym,
                            name_span: tok.span,
                            args,
                        },
                        tok.span.merge(args_span),
                    ))
                } else {
                    Some(self.ast.alloc_type(TypeKind::Named(sym), tok.span))
                }
            }
            _ => {
                self.diags.error(
                    "E0022",
                    tok.span,
                    format!("expected type, found '{}'", self.slice(tok)),
                );
                None
            }
        }
    }

    fn parse_fn_ptr_type(&mut self) -> Option<TypeId> {
        let start_span = self.cur().span;
        let mut effects = FnPtrEffects::default();
        let mut max_stack: Option<u64> = None;
        while self.eat(TokenKind::At).is_some() {
            let name_tok = self.expect(TokenKind::Ident, "function pointer attribute name")?;
            match self.slice(name_tok) {
                "no_fp" => effects.no_fp = true,
                "no_alloc" => effects.no_alloc = true,
                "irq_safe" => {
                    effects.irq_safe = true;
                    effects.no_fp = true;
                    effects.no_alloc = true;
                }
                "stack" => {
                    self.expect(TokenKind::LParen, "'('")?;
                    let cap = self.parse_byte_size_arg("stack cap")?;
                    self.expect(TokenKind::RParen, "')'")?;
                    max_stack = Some(cap);
                }
                "forbid" => {
                    let (tags, _) = self.parse_effect_tag_list("forbid")?;
                    for (t, _) in tags {
                        effects.forbids.insert(t);
                    }
                }
                "requires" => {
                    let (tags, _) = self.parse_effect_tag_list("requires")?;
                    for (t, _) in tags {
                        effects.requires.insert(t);
                    }
                }
                other => {
                    self.diags.error(
                        "E0017",
                        name_tok.span,
                        format!(
                            "unknown function pointer attribute '@{other}' (supported: '@irq_safe', '@no_fp', '@no_alloc', '@stack(N)', '@forbid(...)', '@requires(...)')"
                        ),
                    );
                    return None;
                }
            }
        }
        let mut is_extern_c = false;
        if self.eat(TokenKind::KwExtern).is_some() {
            is_extern_c = true;
            if self.at(TokenKind::StrLit) {
                let abi_tok = self.bump();
                if self.slice(abi_tok) != "\"C\"" {
                    self.diags.error(
                        "E0016",
                        abi_tok.span,
                        "only \"C\" ABI is supported on extern function pointer types",
                    );
                }
            }
        }
        self.expect(TokenKind::KwFn, "'fn'")?;
        self.expect(TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !self.at(TokenKind::RParen) && !self.at_eof() {
            params.push(self.parse_type()?);
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
        }
        let rp = self.expect(TokenKind::RParen, "')'")?;
        let mut end_span = rp.span;
        let ret_ty = if self.eat(TokenKind::Arrow).is_some() {
            let r = self.parse_type()?;
            end_span = self.ast.ty(r).span;
            Some(r)
        } else {
            None
        };
        Some(self.ast.alloc_type(
            TypeKind::FnPtr {
                effects,
                is_extern_c,
                max_stack,
                params,
                ret_ty,
            },
            start_span.merge(end_span),
        ))
    }

    fn parse_block(&mut self) -> Option<(Vec<StmtId>, Span)> {
        let lb = self.expect(TokenKind::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            if let Some(stmt) = self.parse_stmt() {
                stmts.push(stmt);
            } else {
                while !self.at(TokenKind::Semi) && !self.at(TokenKind::RBrace) && !self.at_eof() {
                    self.bump();
                }
                self.eat(TokenKind::Semi);
            }
        }
        let rb = self.expect(TokenKind::RBrace, "'}'")?;
        Some((stmts, lb.span.merge(rb.span)))
    }

    fn parse_stmt(&mut self) -> Option<StmtId> {
        match self.cur().kind {
            TokenKind::KwLet => self.parse_let_stmt(),
            TokenKind::KwReturn => self.parse_return_stmt(),
            TokenKind::KwWait => self.parse_wait_stmt(),
            TokenKind::KwCritical => self.parse_critical_stmt(),
            TokenKind::At => self.parse_effect_scope_stmt(),
            TokenKind::KwDefer => self.parse_defer_stmt(),
            TokenKind::KwIf => self.parse_if_stmt(),
            TokenKind::KwMatch => self.parse_match_stmt(),
            TokenKind::KwWhile => self.parse_while_stmt(),
            TokenKind::KwLoop => self.parse_loop_stmt(),
            TokenKind::KwFor => self.parse_for_stmt(),
            TokenKind::KwStaticAssert => {
                let (cond, message, span) = self.parse_static_assert_parts()?;
                Some(
                    self.ast
                        .alloc_stmt(StmtKind::StaticAssert { cond, message }, span),
                )
            }
            TokenKind::KwBreak => {
                let kw = self.bump();
                let semi = self.expect(TokenKind::Semi, "';'")?;
                Some(
                    self.ast
                        .alloc_stmt(StmtKind::Break, kw.span.merge(semi.span)),
                )
            }
            TokenKind::KwContinue => {
                let kw = self.bump();
                let semi = self.expect(TokenKind::Semi, "';'")?;
                Some(
                    self.ast
                        .alloc_stmt(StmtKind::Continue, kw.span.merge(semi.span)),
                )
            }
            TokenKind::KwAsm => self.parse_asm_stmt(),
            _ => {
                let lhs = self.parse_expr()?;
                let lhs_span = self.ast.expr(lhs).span;
                let assign_op = match self.cur().kind {
                    TokenKind::Eq => Some(AssignOp::Assign),
                    TokenKind::PlusEq => Some(AssignOp::AddAssign),
                    TokenKind::MinusEq => Some(AssignOp::SubAssign),
                    TokenKind::StarEq => Some(AssignOp::MulAssign),
                    TokenKind::PlusPercentEq => Some(AssignOp::WrapAddAssign),
                    TokenKind::MinusPercentEq => Some(AssignOp::WrapSubAssign),
                    TokenKind::StarPercentEq => Some(AssignOp::WrapMulAssign),
                    TokenKind::PlusPipeEq => Some(AssignOp::SatAddAssign),
                    TokenKind::MinusPipeEq => Some(AssignOp::SatSubAssign),
                    TokenKind::StarPipeEq => Some(AssignOp::SatMulAssign),
                    TokenKind::AmpEq => Some(AssignOp::BitAndAssign),
                    TokenKind::PipeEq => Some(AssignOp::BitOrAssign),
                    TokenKind::CaretEq => Some(AssignOp::BitXorAssign),
                    _ => None,
                };
                if let Some(op) = assign_op {
                    self.bump();
                    let rhs = self.parse_expr()?;
                    let semi = self.expect(TokenKind::Semi, "';'")?;
                    Some(self.ast.alloc_stmt(
                        StmtKind::Assign {
                            target: lhs,
                            op,
                            value: rhs,
                        },
                        lhs_span.merge(semi.span),
                    ))
                } else {
                    let semi = self.expect(TokenKind::Semi, "';'")?;
                    Some(
                        self.ast
                            .alloc_stmt(StmtKind::Expr(lhs), lhs_span.merge(semi.span)),
                    )
                }
            }
        }
    }

    fn parse_let_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwLet, "'let'")?;
        let mutable = self.eat(TokenKind::KwMut).is_some();
        let (name, name_span) = self.expect_ident("variable name")?;
        if !mutable && (self.at(TokenKind::LBrace) || self.at(TokenKind::Dot)) {
            let (ns, struct_name, struct_span) = if self.eat(TokenKind::Dot).is_some() {
                let (sn, ss) = self.expect_ident("struct name")?;
                (Some((name, name_span)), sn, ss)
            } else {
                (None, name, name_span)
            };
            self.expect(TokenKind::LBrace, "'{'")?;
            let mut fields = Vec::new();
            while !self.at(TokenKind::RBrace) && !self.at_eof() {
                let f_start = self.cur().span;
                let shorthand_mut = self.eat(TokenKind::KwMut).is_some();
                let (f_name, f_span) = self.expect_ident("field name")?;
                let (binding, f_end) = if !shorthand_mut && self.eat(TokenKind::Colon).is_some() {
                    let b_mut = self.eat(TokenKind::KwMut).is_some();
                    let (b_name, b_span) = self.expect_ident("binding name or '_'")?;
                    if !b_mut && self.interner.resolve(b_name) == "_" {
                        (None, b_span)
                    } else {
                        (Some((b_name, b_span, b_mut)), b_span)
                    }
                } else {
                    (Some((f_name, f_span, shorthand_mut)), f_span)
                };
                fields.push(StructDestructureField {
                    field: f_name,
                    field_span: f_span,
                    binding,
                    span: f_start.merge(f_end),
                });
                if self.eat(TokenKind::Comma).is_none() && !self.at(TokenKind::RBrace) {
                    self.expect(TokenKind::Comma, "',' or '}'");
                    break;
                }
            }
            self.expect(TokenKind::RBrace, "'}'")?;
            self.expect(TokenKind::Eq, "'='")?;
            let init = self.parse_expr()?;
            let semi = self.expect(TokenKind::Semi, "';'")?;
            return Some(self.ast.alloc_stmt(
                StmtKind::LetDestructure {
                    ns,
                    name: struct_name,
                    name_span: struct_span,
                    fields,
                    init,
                },
                kw.span.merge(semi.span),
            ));
        }
        let ty = if self.eat(TokenKind::Colon).is_some() {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(TokenKind::Eq, "'='")?;
        let init = self.parse_expr()?;
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some(self.ast.alloc_stmt(
            StmtKind::Let {
                name,
                name_span,
                mutable,
                ty,
                init,
            },
            kw.span.merge(semi.span),
        ))
    }

    fn parse_return_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwReturn, "'return'")?;
        if let Some(semi) = self.eat(TokenKind::Semi) {
            return Some(
                self.ast
                    .alloc_stmt(StmtKind::Return(None), kw.span.merge(semi.span)),
            );
        }
        let val = self.parse_expr()?;
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some(
            self.ast
                .alloc_stmt(StmtKind::Return(Some(val)), kw.span.merge(semi.span)),
        )
    }

    fn parse_wait_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwWait, "'wait'")?;
        let cond = self.parse_expr()?;
        if self.at(TokenKind::Ident) && self.cur_text() == "or" {
            self.bump();
            let limit = self.parse_expr()?;
            let (on_timeout, end_span) = self.parse_block()?;
            Some(self.ast.alloc_stmt(
                StmtKind::Wait {
                    cond,
                    timeout: Some((limit, on_timeout)),
                },
                kw.span.merge(end_span),
            ))
        } else {
            let semi = self.expect(TokenKind::Semi, "';' or 'or'")?;
            Some(self.ast.alloc_stmt(
                StmtKind::Wait {
                    cond,
                    timeout: None,
                },
                kw.span.merge(semi.span),
            ))
        }
    }

    fn parse_critical_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwCritical, "'critical'")?;
        let (body, end_span) = self.parse_block()?;
        Some(
            self.ast
                .alloc_stmt(StmtKind::Critical { body }, kw.span.merge(end_span)),
        )
    }

    fn parse_effect_scope_stmt(&mut self) -> Option<StmtId> {
        let start_span = self.cur().span;
        let mut provides = Vec::new();
        let mut forbids = Vec::new();
        while self.eat(TokenKind::At).is_some() {
            let name_tok = self.expect(
                TokenKind::Ident,
                "effect scope attribute ('provides' or 'forbid')",
            )?;
            match self.slice(name_tok) {
                "provides" => {
                    let (tags, _) = self.parse_effect_tag_list("provides")?;
                    provides.extend(tags);
                }
                "forbid" => {
                    let (tags, _) = self.parse_effect_tag_list("forbid")?;
                    forbids.extend(tags);
                }
                other => {
                    self.diags.error(
                        "E0017",
                        name_tok.span,
                        format!(
                            "unsupported statement attribute '@{other}' (only '@provides(...)' and '@forbid(...)' can guard a block)"
                        ),
                    );
                    return None;
                }
            }
        }
        let (body, end_span) = self.parse_block()?;
        Some(self.ast.alloc_stmt(
            StmtKind::EffectScope {
                provides,
                forbids,
                body,
            },
            start_span.merge(end_span),
        ))
    }

    fn parse_defer_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwDefer, "'defer'")?;
        if self.at(TokenKind::LBrace) {
            let (body, end_span) = self.parse_block()?;
            Some(
                self.ast
                    .alloc_stmt(StmtKind::Defer { body }, kw.span.merge(end_span)),
            )
        } else {
            let stmt = self.parse_stmt()?;
            let end_span = self.ast.stmt(stmt).span;
            Some(self.ast.alloc_stmt(
                StmtKind::Defer { body: vec![stmt] },
                kw.span.merge(end_span),
            ))
        }
    }

    fn parse_if_expr(&mut self) -> Option<ExprId> {
        let kw = self.expect(TokenKind::KwIf, "'if'")?;
        let cond = self.parse_expr_no_struct_lit()?;
        let (then_stmts, then_tail, mut end_span) = self.parse_match_block()?;
        let else_branch = if self.eat(TokenKind::KwElse).is_some() {
            if self.at(TokenKind::KwIf) {
                let nested = self.parse_if_expr()?;
                end_span = self.ast.expr(nested).span;
                Some(IfElseExpr::If(nested))
            } else {
                let (stmts, tail, es) = self.parse_match_block()?;
                end_span = es;
                Some(IfElseExpr::Block { stmts, tail })
            }
        } else {
            None
        };
        Some(self.ast.alloc_expr(
            ExprKind::If {
                cond,
                then_stmts,
                then_tail,
                else_branch,
            },
            kw.span.merge(end_span),
        ))
    }

    fn parse_if_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwIf, "'if'")?;
        let cond = self.parse_expr_no_struct_lit()?;
        let (then_body, mut end_span) = self.parse_block()?;
        let else_body = if self.eat(TokenKind::KwElse).is_some() {
            if self.at(TokenKind::KwIf) {
                let nested = self.parse_if_stmt()?;
                end_span = self.ast.stmt(nested).span;
                Some(vec![nested])
            } else {
                let (eb, es) = self.parse_block()?;
                end_span = es;
                Some(eb)
            }
        } else {
            None
        };
        Some(self.ast.alloc_stmt(
            StmtKind::If {
                cond,
                then_body,
                else_body,
            },
            kw.span.merge(end_span),
        ))
    }

    fn parse_while_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwWhile, "'while'")?;
        let cond = self.parse_expr_no_struct_lit()?;
        let (body, end_span) = self.parse_block()?;
        Some(
            self.ast
                .alloc_stmt(StmtKind::While { cond, body }, kw.span.merge(end_span)),
        )
    }

    fn parse_loop_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwLoop, "'loop'")?;
        let (body, end_span) = self.parse_block()?;
        Some(
            self.ast
                .alloc_stmt(StmtKind::Loop { body }, kw.span.merge(end_span)),
        )
    }

    fn parse_for_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwFor, "'for'")?;
        let (var, var_span) = self.expect_ident("loop variable name")?;
        self.expect(TokenKind::KwIn, "'in'")?;
        let first = self.parse_expr_no_struct_lit()?;
        let inclusive = if self.eat(TokenKind::DotDotEq).is_some() {
            Some(true)
        } else if self.eat(TokenKind::DotDot).is_some() {
            Some(false)
        } else {
            None
        };
        if let Some(inc) = inclusive {
            let end = self.parse_expr_no_struct_lit()?;
            let (body, end_span) = self.parse_block()?;
            Some(self.ast.alloc_stmt(
                StmtKind::ForRange {
                    var,
                    var_span,
                    start: first,
                    end,
                    inclusive: inc,
                    body,
                },
                kw.span.merge(end_span),
            ))
        } else {
            let (body, end_span) = self.parse_block()?;
            Some(self.ast.alloc_stmt(
                StmtKind::For {
                    var,
                    var_span,
                    iter: first,
                    body,
                },
                kw.span.merge(end_span),
            ))
        }
    }

    fn parse_expr_no_struct_lit(&mut self) -> Option<ExprId> {
        let prev = self.no_struct_lit;
        self.no_struct_lit = true;
        let res = self.parse_expr();
        self.no_struct_lit = prev;
        res
    }

    fn parse_match_stmt(&mut self) -> Option<StmtId> {
        let (scrutinee, arms, span) = self.parse_match_parts()?;
        Some(
            self.ast
                .alloc_stmt(StmtKind::Match { scrutinee, arms }, span),
        )
    }

    fn parse_match_expr(&mut self) -> Option<ExprId> {
        let (scrutinee, arms, span) = self.parse_match_parts()?;
        Some(
            self.ast
                .alloc_expr(ExprKind::Match { scrutinee, arms }, span),
        )
    }

    fn parse_match_parts(&mut self) -> Option<(ExprId, Vec<MatchArm>, Span)> {
        let kw = self.expect(TokenKind::KwMatch, "'match'")?;
        let scrutinee = self.parse_expr_no_struct_lit()?;
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut arms = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            if let Some(arm) = self.parse_match_arm() {
                let needs_comma = matches!(arm.body, MatchBody::Expr(_));
                arms.push(arm);
                if self.eat(TokenKind::Comma).is_none()
                    && needs_comma
                    && !self.at(TokenKind::RBrace)
                {
                    self.expect(TokenKind::Comma, "',' or '}'");
                    break;
                }
            } else {
                while !self.at(TokenKind::Comma) && !self.at(TokenKind::RBrace) && !self.at_eof() {
                    self.bump();
                }
                self.eat(TokenKind::Comma);
            }
        }
        let rb = self.expect(TokenKind::RBrace, "'}'")?;
        Some((scrutinee, arms, kw.span.merge(rb.span)))
    }

    fn parse_match_arm(&mut self) -> Option<MatchArm> {
        let first = self.parse_pattern()?;
        let start_span = pattern_span(&first);
        let mut patterns = vec![first];
        while self.eat(TokenKind::Pipe).is_some() {
            patterns.push(self.parse_pattern()?);
        }
        self.expect(TokenKind::FatArrow, "'=>'")?;
        let (body, end_span) = if self.at(TokenKind::LBrace) {
            let (stmts, tail, bspan) = self.parse_match_block()?;
            (MatchBody::Block { stmts, tail }, bspan)
        } else if self.at(TokenKind::KwReturn) {
            let kw = self.bump();
            let (val, end) = if self.at(TokenKind::Comma) || self.at(TokenKind::RBrace) {
                (None, kw.span)
            } else {
                let v = self.parse_expr()?;
                let vs = self.ast.expr(v).span;
                (Some(v), vs)
            };
            let st = self
                .ast
                .alloc_stmt(StmtKind::Return(val), kw.span.merge(end));
            (
                MatchBody::Block {
                    stmts: vec![st],
                    tail: None,
                },
                end,
            )
        } else if self.at(TokenKind::KwBreak) {
            let kw = self.bump();
            let st = self.ast.alloc_stmt(StmtKind::Break, kw.span);
            (
                MatchBody::Block {
                    stmts: vec![st],
                    tail: None,
                },
                kw.span,
            )
        } else if self.at(TokenKind::KwContinue) {
            let kw = self.bump();
            let st = self.ast.alloc_stmt(StmtKind::Continue, kw.span);
            (
                MatchBody::Block {
                    stmts: vec![st],
                    tail: None,
                },
                kw.span,
            )
        } else {
            let expr = self.parse_expr()?;
            let espan = self.ast.expr(expr).span;
            (MatchBody::Expr(expr), espan)
        };
        Some(MatchArm {
            patterns,
            body,
            span: start_span.merge(end_span),
        })
    }

    fn parse_match_block(&mut self) -> Option<(Vec<StmtId>, Option<ExprId>, Span)> {
        let lb = self.expect(TokenKind::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        let mut tail = None;
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            match self.cur().kind {
                TokenKind::KwLet
                | TokenKind::KwReturn
                | TokenKind::KwWait
                | TokenKind::KwCritical
                | TokenKind::At
                | TokenKind::KwDefer
                | TokenKind::KwStaticAssert
                | TokenKind::KwWhile
                | TokenKind::KwLoop
                | TokenKind::KwFor
                | TokenKind::KwBreak
                | TokenKind::KwContinue
                | TokenKind::KwAsm => {
                    if let Some(s) = self.parse_stmt() {
                        stmts.push(s);
                    } else {
                        while !self.at(TokenKind::Semi)
                            && !self.at(TokenKind::RBrace)
                            && !self.at_eof()
                        {
                            self.bump();
                        }
                        self.eat(TokenKind::Semi);
                    }
                }
                TokenKind::KwIf => {
                    let if_expr = self.parse_if_expr()?;
                    if self.at(TokenKind::RBrace) {
                        tail = Some(if_expr);
                        break;
                    } else {
                        self.eat(TokenKind::Semi);
                        let sp = self.ast.expr(if_expr).span;
                        stmts.push(self.ast.alloc_stmt(StmtKind::Expr(if_expr), sp));
                    }
                }
                TokenKind::KwMatch => {
                    let (scrutinee, arms, span) = self.parse_match_parts()?;
                    if self.at(TokenKind::RBrace) {
                        tail = Some(
                            self.ast
                                .alloc_expr(ExprKind::Match { scrutinee, arms }, span),
                        );
                        break;
                    } else {
                        self.eat(TokenKind::Semi);
                        stmts.push(
                            self.ast
                                .alloc_stmt(StmtKind::Match { scrutinee, arms }, span),
                        );
                    }
                }
                _ => {
                    let Some(lhs) = self.parse_expr() else {
                        while !self.at(TokenKind::Semi)
                            && !self.at(TokenKind::RBrace)
                            && !self.at_eof()
                        {
                            self.bump();
                        }
                        self.eat(TokenKind::Semi);
                        continue;
                    };
                    let lhs_span = self.ast.expr(lhs).span;
                    let assign_op = match self.cur().kind {
                        TokenKind::Eq => Some(AssignOp::Assign),
                        TokenKind::PlusEq => Some(AssignOp::AddAssign),
                        TokenKind::MinusEq => Some(AssignOp::SubAssign),
                        TokenKind::StarEq => Some(AssignOp::MulAssign),
                        TokenKind::PlusPercentEq => Some(AssignOp::WrapAddAssign),
                        TokenKind::MinusPercentEq => Some(AssignOp::WrapSubAssign),
                        TokenKind::StarPercentEq => Some(AssignOp::WrapMulAssign),
                        TokenKind::PlusPipeEq => Some(AssignOp::SatAddAssign),
                        TokenKind::MinusPipeEq => Some(AssignOp::SatSubAssign),
                        TokenKind::StarPipeEq => Some(AssignOp::SatMulAssign),
                        TokenKind::AmpEq => Some(AssignOp::BitAndAssign),
                        TokenKind::PipeEq => Some(AssignOp::BitOrAssign),
                        TokenKind::CaretEq => Some(AssignOp::BitXorAssign),
                        _ => None,
                    };
                    if let Some(op) = assign_op {
                        self.bump();
                        let rhs = self.parse_expr()?;
                        let semi = self.expect(TokenKind::Semi, "';'")?;
                        stmts.push(self.ast.alloc_stmt(
                            StmtKind::Assign {
                                target: lhs,
                                op,
                                value: rhs,
                            },
                            lhs_span.merge(semi.span),
                        ));
                    } else if let Some(semi) = self.eat(TokenKind::Semi) {
                        stmts.push(
                            self.ast
                                .alloc_stmt(StmtKind::Expr(lhs), lhs_span.merge(semi.span)),
                        );
                    } else if self.at(TokenKind::RBrace) {
                        tail = Some(lhs);
                        break;
                    } else {
                        self.expect(TokenKind::Semi, "';' or '}'");
                        break;
                    }
                }
            }
        }
        let rb = self.expect(TokenKind::RBrace, "'}'")?;
        Some((stmts, tail, lb.span.merge(rb.span)))
    }

    fn parse_pat_int(&mut self) -> Option<(PatInt, Span)> {
        let neg_tok = self.eat(TokenKind::Minus);
        let tok = self.cur();
        let (val, end_span) = match tok.kind {
            TokenKind::IntLit => {
                self.bump();
                match parse_int_literal(self.slice(tok)) {
                    Ok(v) => (v, tok.span),
                    Err(e) => {
                        self.diags.error("E0013", tok.span, e);
                        return None;
                    }
                }
            }
            TokenKind::CharLit => {
                self.bump();
                match decode_char_literal(self.slice(tok)) {
                    Ok(v) => (v as u128, tok.span),
                    Err(e) => {
                        self.diags.error("E0024", tok.span, e);
                        return None;
                    }
                }
            }
            _ => {
                self.diags.error(
                    "E0010",
                    tok.span,
                    format!(
                        "expected integer or char pattern, found '{}'",
                        self.slice(tok)
                    ),
                );
                return None;
            }
        };
        let span = match neg_tok {
            Some(m) => m.span.merge(end_span),
            None => end_span,
        };
        Some((
            PatInt {
                neg: neg_tok.is_some(),
                val,
            },
            span,
        ))
    }

    fn parse_range_bound(&mut self) -> Option<RangeBound> {
        let tok = self.cur();
        match tok.kind {
            TokenKind::IntLit | TokenKind::CharLit | TokenKind::Minus => {
                let (pi, span) = self.parse_pat_int()?;
                Some(RangeBound::Int(pi, span))
            }
            TokenKind::Ident if self.cur_text() != "_" => {
                self.bump();
                let first_sym = self.interner.intern(self.slice(tok));
                if self.eat(TokenKind::Dot).is_some() {
                    let (name, name_span) = self.expect_ident("constant name")?;
                    let span = tok.span.merge(name_span);
                    Some(RangeBound::Const {
                        ns: Some((first_sym, tok.span)),
                        name,
                        name_span,
                        span,
                    })
                } else {
                    Some(RangeBound::Const {
                        ns: None,
                        name: first_sym,
                        name_span: tok.span,
                        span: tok.span,
                    })
                }
            }
            _ => {
                self.diags.error(
                    "E0010",
                    tok.span,
                    format!(
                        "expected integer literal, char literal, or constant in range pattern, found '{}'",
                        self.slice(tok)
                    ),
                );
                None
            }
        }
    }

    fn parse_pattern(&mut self) -> Option<Pattern> {
        let tok = self.cur();
        match tok.kind {
            TokenKind::KwTrue => {
                self.bump();
                Some(Pattern::BoolLit(true, tok.span))
            }
            TokenKind::KwFalse => {
                self.bump();
                Some(Pattern::BoolLit(false, tok.span))
            }
            TokenKind::IntLit | TokenKind::CharLit | TokenKind::Minus => {
                let (lo, lo_span) = self.parse_pat_int()?;
                if self.eat(TokenKind::DotDotEq).is_some() {
                    let hi = self.parse_range_bound()?;
                    let hi_span = hi.span();
                    Some(Pattern::Range {
                        lo: RangeBound::Int(lo, lo_span),
                        hi,
                        span: lo_span.merge(hi_span),
                    })
                } else {
                    Some(Pattern::IntLit(lo, lo_span))
                }
            }
            TokenKind::Ident => {
                if self.cur_text() == "_" {
                    self.bump();
                    return Some(Pattern::Wildcard(tok.span));
                }
                self.bump();
                let first_sym = self.interner.intern(self.slice(tok));
                if self.eat(TokenKind::Dot).is_some() {
                    let (second, second_span) = self.expect_ident("constant or enum name")?;
                    if self.eat(TokenKind::ColonColon).is_some() {
                        let (member, member_span) = self.expect_ident("variant name")?;
                        let mut end_span = member_span;
                        let binding = if self.eat(TokenKind::LParen).is_some() {
                            let (bname, bspan) =
                                self.expect_ident("payload binding name or '_'")?;
                            let rp = self.expect(TokenKind::RParen, "')'")?;
                            end_span = rp.span;
                            Some((bname, bspan))
                        } else {
                            None
                        };
                        Some(Pattern::EnumVariant {
                            ns: Some((first_sym, tok.span)),
                            base: second,
                            base_span: second_span,
                            member,
                            member_span,
                            binding,
                            span: tok.span.merge(end_span),
                        })
                    } else {
                        let lo_span = tok.span.merge(second_span);
                        if self.eat(TokenKind::DotDotEq).is_some() {
                            let hi = self.parse_range_bound()?;
                            let hi_span = hi.span();
                            Some(Pattern::Range {
                                lo: RangeBound::Const {
                                    ns: Some((first_sym, tok.span)),
                                    name: second,
                                    name_span: second_span,
                                    span: lo_span,
                                },
                                hi,
                                span: lo_span.merge(hi_span),
                            })
                        } else {
                            Some(Pattern::Const {
                                ns: Some((first_sym, tok.span)),
                                name: second,
                                name_span: second_span,
                                span: lo_span,
                            })
                        }
                    }
                } else if self.eat(TokenKind::ColonColon).is_some() {
                    let (member, member_span) = self.expect_ident("variant name")?;
                    let mut end_span = member_span;
                    let binding = if self.eat(TokenKind::LParen).is_some() {
                        let (bname, bspan) = self.expect_ident("payload binding name or '_'")?;
                        let rp = self.expect(TokenKind::RParen, "')'")?;
                        end_span = rp.span;
                        Some((bname, bspan))
                    } else {
                        None
                    };
                    Some(Pattern::EnumVariant {
                        ns: None,
                        base: first_sym,
                        base_span: tok.span,
                        member,
                        member_span,
                        binding,
                        span: tok.span.merge(end_span),
                    })
                } else if self.eat(TokenKind::DotDotEq).is_some() {
                    let hi = self.parse_range_bound()?;
                    let hi_span = hi.span();
                    Some(Pattern::Range {
                        lo: RangeBound::Const {
                            ns: None,
                            name: first_sym,
                            name_span: tok.span,
                            span: tok.span,
                        },
                        hi,
                        span: tok.span.merge(hi_span),
                    })
                } else {
                    Some(Pattern::Const {
                        ns: None,
                        name: first_sym,
                        name_span: tok.span,
                        span: tok.span,
                    })
                }
            }
            _ => {
                self.diags.error(
                    "E0010",
                    tok.span,
                    format!("expected match pattern, found '{}'", self.slice(tok)),
                );
                None
            }
        }
    }

    fn parse_asm_stmt(&mut self) -> Option<StmtId> {
        let kw = self.expect(TokenKind::KwAsm, "'asm'")?;
        self.expect(TokenKind::LParen, "'('")?;
        let tmpl_tok = self.expect(TokenKind::StrLit, "assembly template string")?;
        let template_bytes = match decode_string_literal(self.slice(tmpl_tok)) {
            Ok(b) => b,
            Err(e) => {
                self.diags.error("E0023", tmpl_tok.span, e);
                return None;
            }
        };
        let template = String::from_utf8_lossy(&template_bytes).into_owned();

        let mut operands = Vec::new();
        let mut clobbers = Vec::new();
        let mut options = Vec::new();

        while self.eat(TokenKind::Comma).is_some() {
            if self.at(TokenKind::RParen) {
                break;
            }
            // Check for `options(...)` or `clobber(...)`
            if self.at(TokenKind::Ident)
                && self.cur_text() == "options"
                && self.peek(1).kind == TokenKind::LParen
            {
                self.bump(); // options
                self.bump(); // (
                while !self.at(TokenKind::RParen) && !self.at_eof() {
                    let opt_tok = self.cur();
                    if opt_tok.kind == TokenKind::StrLit {
                        self.bump();
                        match decode_string_literal(self.slice(opt_tok)) {
                            Ok(bytes) => {
                                options.push((
                                    String::from_utf8_lossy(&bytes).into_owned(),
                                    opt_tok.span,
                                ));
                            }
                            Err(e) => {
                                self.diags.error("E0023", opt_tok.span, e);
                                return None;
                            }
                        }
                    } else if opt_tok.kind == TokenKind::Ident {
                        self.bump();
                        options.push((self.slice(opt_tok).to_owned(), opt_tok.span));
                    } else {
                        self.diags.error(
                            "E0010",
                            opt_tok.span,
                            format!(
                                "expected asm option (e.g. 'noreturn', 'nomem'), found '{}'",
                                self.slice(opt_tok)
                            ),
                        );
                        return None;
                    }
                    if self.eat(TokenKind::Comma).is_none() {
                        break;
                    }
                }
                self.expect(TokenKind::RParen, "')'")?;
                continue;
            }

            if self.at(TokenKind::Ident)
                && self.cur_text() == "clobber"
                && self.peek(1).kind == TokenKind::LParen
            {
                self.bump(); // clobber
                self.bump(); // (
                while !self.at(TokenKind::RParen) && !self.at_eof() {
                    let c_tok = self.cur();
                    if c_tok.kind == TokenKind::StrLit {
                        self.bump();
                        match decode_string_literal(self.slice(c_tok)) {
                            Ok(bytes) => {
                                clobbers.push((
                                    String::from_utf8_lossy(&bytes).into_owned(),
                                    c_tok.span,
                                ));
                            }
                            Err(e) => {
                                self.diags.error("E0023", c_tok.span, e);
                                return None;
                            }
                        }
                    } else if c_tok.kind == TokenKind::Ident {
                        self.bump();
                        clobbers.push((self.slice(c_tok).to_owned(), c_tok.span));
                    } else {
                        self.diags.error(
                            "E0010",
                            c_tok.span,
                            format!(
                                "expected clobber name (e.g. \"memory\" or \"t0\"), found '{}'",
                                self.slice(c_tok)
                            ),
                        );
                        return None;
                    }
                    if self.eat(TokenKind::Comma).is_none() {
                        break;
                    }
                }
                self.expect(TokenKind::RParen, "')'")?;
                continue;
            }

            // Operand: `[name =] (in|out|lateout|inout)(reg|imm) expr`
            let op_start = self.cur().span;
            let name = if self.at(TokenKind::Ident) && self.peek(1).kind == TokenKind::Eq {
                let n = self.expect_ident("operand name")?;
                self.bump(); // '='
                Some(n)
            } else {
                None
            };

            let dir_tok = self.cur();
            let dir_text = match dir_tok.kind {
                TokenKind::KwIn => {
                    self.bump();
                    "in"
                }
                TokenKind::Ident => {
                    let t = self.slice(dir_tok);
                    self.bump();
                    t
                }
                _ => {
                    self.diags.error(
                        "E0010",
                        dir_tok.span,
                        format!(
                            "expected asm operand direction ('in', 'out', 'lateout', 'inout'), found '{}'",
                            self.slice(dir_tok)
                        ),
                    );
                    return None;
                }
            };

            self.expect(TokenKind::LParen, "'('")?;
            let (kind, reg) = if self.at(TokenKind::StrLit) {
                let reg_tok = self.bump();
                let reg_name = match decode_string_literal(self.slice(reg_tok)) {
                    Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                    Err(e) => {
                        self.diags.error("E0023", reg_tok.span, e);
                        return None;
                    }
                };
                self.expect(TokenKind::RParen, "')'")?;
                if reg_name.is_empty()
                    || !reg_name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    self.diags.error(
                        "E0310",
                        reg_tok.span,
                        format!(
                            "invalid pinned asm register name '{reg_name}' (expected non-empty ASCII register name like \"a0\", \"x0\", or \"rax\")"
                        ),
                    );
                    return None;
                }
                let k = match dir_text {
                    "in" => AsmOperandKind::InReg,
                    "out" => AsmOperandKind::OutReg,
                    "lateout" => AsmOperandKind::LateOutReg,
                    "inout" => AsmOperandKind::InOutReg,
                    _ => {
                        self.diags.error(
                            "E0010",
                            dir_tok.span.merge(reg_tok.span),
                            format!(
                                "unsupported asm operand '{dir_text}(\"{reg_name}\")' (expected 'in', 'out', 'lateout', or 'inout')"
                            ),
                        );
                        return None;
                    }
                };
                (k, Some(reg_name))
            } else {
                let class_tok = self.expect(
                    TokenKind::Ident,
                    "register class ('reg', 'imm', or \"<reg>\")",
                )?;
                let class_text = self.slice(class_tok);
                self.expect(TokenKind::RParen, "')'")?;
                let k = match (dir_text, class_text) {
                    ("in", "reg") => AsmOperandKind::InReg,
                    ("in", "imm") => AsmOperandKind::InImm,
                    ("out", "reg") => AsmOperandKind::OutReg,
                    ("lateout", "reg") => AsmOperandKind::LateOutReg,
                    ("inout", "reg") => AsmOperandKind::InOutReg,
                    _ => {
                        self.diags.error(
                            "E0010",
                            dir_tok.span.merge(class_tok.span),
                            format!(
                                "unsupported asm operand '{dir_text}({class_text})' (expected 'in(reg)', 'in(imm)', 'out(reg)', 'lateout(reg)', 'inout(reg)', or a pinned register like 'in(\"a0\")')"
                            ),
                        );
                        return None;
                    }
                };
                (k, None)
            };

            let expr = self.parse_expr()?;
            let op_span = op_start.merge(self.ast.expr(expr).span);
            operands.push(AsmOperand {
                name,
                kind,
                reg,
                expr,
                span: op_span,
            });
        }

        self.expect(TokenKind::RParen, "')'")?;
        let semi = self.expect(TokenKind::Semi, "';'")?;
        Some(self.ast.alloc_stmt(
            StmtKind::Asm {
                template,
                operands,
                clobbers,
                options,
            },
            kw.span.merge(semi.span),
        ))
    }

    fn parse_expr(&mut self) -> Option<ExprId> {
        self.parse_bp(0)
    }

    fn parse_bp(&mut self, min_bp: u8) -> Option<ExprId> {
        let mut lhs = self.parse_unary()?;

        loop {
            if self.at(TokenKind::KwAs) {
                let (l_bp, _) = (21, 22);
                if l_bp < min_bp {
                    break;
                }
                self.bump();
                let ty = self.parse_type()?;
                let span = self.ast.expr(lhs).span.merge(self.ast.ty(ty).span);
                lhs = self.ast.alloc_expr(ExprKind::Cast { expr: lhs, ty }, span);
                continue;
            }

            if self.at(TokenKind::At) {
                let (l_bp, r_bp) = (12, 13);
                if l_bp < min_bp {
                    break;
                }
                let at_tok = self.bump();
                let lhs_node = self.ast.expr(lhs).clone();
                let (ns, name, name_span) = match lhs_node.kind {
                    ExprKind::Ident(sym) => (None, sym, lhs_node.span),
                    ExprKind::Field {
                        base,
                        field,
                        field_span,
                    } => {
                        let base_node = self.ast.expr(base);
                        if let ExprKind::Ident(ns_sym) = base_node.kind {
                            (Some((ns_sym, base_node.span)), field, field_span)
                        } else {
                            self.diags.error(
                                "E0025",
                                at_tok.span,
                                "left-hand side of '@' must be an MMIO type name (e.g. 'Uart @ 0x1000_0000')",
                            );
                            return None;
                        }
                    }
                    _ => {
                        self.diags.error(
                            "E0025",
                            at_tok.span,
                            "left-hand side of '@' must be an MMIO type name (e.g. 'Uart @ 0x1000_0000')",
                        );
                        return None;
                    }
                };
                let addr = self.parse_bp(r_bp)?;
                let span = lhs_node.span.merge(self.ast.expr(addr).span);
                lhs = self.ast.alloc_expr(
                    ExprKind::MmioAt {
                        ns,
                        name,
                        name_span,
                        addr,
                    },
                    span,
                );
                continue;
            }

            let Some((op, l_bp, r_bp)) = infix_bp(self.cur().kind) else {
                break;
            };
            if l_bp < min_bp {
                break;
            }
            self.bump();
            let rhs = self.parse_bp(r_bp)?;
            let span = self.ast.expr(lhs).span.merge(self.ast.expr(rhs).span);
            lhs = self.ast.alloc_expr(ExprKind::Binary { op, lhs, rhs }, span);
        }

        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<ExprId> {
        let tok = self.cur();
        match tok.kind {
            TokenKind::Bang => {
                self.bump();
                let inner = self.parse_unary()?;
                let span = tok.span.merge(self.ast.expr(inner).span);
                return Some(self.ast.alloc_expr(
                    ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: inner,
                    },
                    span,
                ));
            }
            TokenKind::Minus => {
                self.bump();
                let inner = self.parse_unary()?;
                let span = tok.span.merge(self.ast.expr(inner).span);
                return Some(self.ast.alloc_expr(
                    ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: inner,
                    },
                    span,
                ));
            }
            TokenKind::Tilde => {
                self.bump();
                let inner = self.parse_unary()?;
                let span = tok.span.merge(self.ast.expr(inner).span);
                return Some(self.ast.alloc_expr(
                    ExprKind::Unary {
                        op: UnaryOp::BitNot,
                        expr: inner,
                    },
                    span,
                ));
            }
            TokenKind::Star => {
                self.bump();
                let inner = self.parse_unary()?;
                let span = tok.span.merge(self.ast.expr(inner).span);
                return Some(self.ast.alloc_expr(
                    ExprKind::Unary {
                        op: UnaryOp::Deref,
                        expr: inner,
                    },
                    span,
                ));
            }
            TokenKind::Amp => {
                self.bump();
                let op = if self.eat(TokenKind::KwMut).is_some() {
                    UnaryOp::AddrOfMut
                } else {
                    UnaryOp::AddrOf
                };
                let inner = self.parse_unary()?;
                let span = tok.span.merge(self.ast.expr(inner).span);
                return Some(
                    self.ast
                        .alloc_expr(ExprKind::Unary { op, expr: inner }, span),
                );
            }
            _ => {}
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Option<ExprId> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(TokenKind::Dot).is_some() {
                let (field, field_span) = self.expect_ident("field name")?;
                let base_node = self.ast.expr(expr).clone();
                // Check for optional turbofish `::<...>` after `.ident` (e.g. `ns.foo::<T>(...)`, `ns.Ring::<u8, 64>::new()`, `ns.Ring::<u8, 64> { ... }`, `r.map::<U>(...)`)
                let turbo_args =
                    if self.at(TokenKind::ColonColon) && self.peek(1).kind == TokenKind::Lt {
                        self.bump(); // '::'
                        Some(self.parse_generic_args()?)
                    } else {
                        None
                    };
                if let ExprKind::Ident(ns_sym) = base_node.kind {
                    if self.eat(TokenKind::LParen).is_some() {
                        let mut args = Vec::new();
                        while !self.at(TokenKind::RParen) && !self.at_eof() {
                            args.push(self.parse_expr()?);
                            if self.eat(TokenKind::Comma).is_none() {
                                break;
                            }
                        }
                        let rp = self.expect(TokenKind::RParen, "')'")?;
                        expr = self.ast.alloc_expr(
                            ExprKind::NsCall {
                                ns: ns_sym,
                                ns_span: base_node.span,
                                callee: field,
                                callee_span: field_span,
                                generic_args: turbo_args.map(|(a, _)| a).unwrap_or_default(),
                                args,
                            },
                            base_node.span.merge(rp.span),
                        );
                        continue;
                    }
                    if self.eat(TokenKind::ColonColon).is_some() {
                        let (member, member_span) = self.expect_ident("variant or method name")?;
                        let member_generic_args = if self.at(TokenKind::ColonColon)
                            && self.peek(1).kind == TokenKind::Lt
                        {
                            self.bump();
                            self.parse_generic_args()?.0
                        } else {
                            Vec::new()
                        };
                        if self.eat(TokenKind::LParen).is_some() {
                            let mut args = Vec::new();
                            while !self.at(TokenKind::RParen) && !self.at_eof() {
                                args.push(self.parse_expr()?);
                                if self.eat(TokenKind::Comma).is_none() {
                                    break;
                                }
                            }
                            let rp = self.expect(TokenKind::RParen, "')'")?;
                            expr = self.ast.alloc_expr(
                                ExprKind::PathCall {
                                    ns: Some((ns_sym, base_node.span)),
                                    base: field,
                                    base_span: field_span,
                                    base_generic_args: turbo_args
                                        .map(|(a, _)| a)
                                        .unwrap_or_default(),
                                    member,
                                    member_span,
                                    member_generic_args,
                                    args,
                                },
                                base_node.span.merge(rp.span),
                            );
                        } else {
                            expr = self.ast.alloc_expr(
                                ExprKind::Path {
                                    ns: Some((ns_sym, base_node.span)),
                                    base: field,
                                    base_span: field_span,
                                    base_generic_args: turbo_args
                                        .map(|(a, _)| a)
                                        .unwrap_or_default(),
                                    member,
                                    member_span,
                                },
                                base_node.span.merge(member_span),
                            );
                        }
                        continue;
                    }
                    if !self.no_struct_lit
                        && self.at(TokenKind::LBrace)
                        && (turbo_args.is_some()
                            || self.peek(1).kind == TokenKind::RBrace
                            || (self.peek(1).kind == TokenKind::Ident
                                && self.peek(2).kind == TokenKind::Colon))
                    {
                        self.bump();
                        let mut fields = Vec::new();
                        while !self.at(TokenKind::RBrace) && !self.at_eof() {
                            let (f_name, f_span) = self.expect_ident("field name")?;
                            self.expect(TokenKind::Colon, "':'")?;
                            let val = self.parse_expr()?;
                            fields.push((f_name, f_span, val));
                            if self.eat(TokenKind::Comma).is_none() && !self.at(TokenKind::RBrace) {
                                self.expect(TokenKind::Comma, "',' or '}'");
                                break;
                            }
                        }
                        let rb = self.expect(TokenKind::RBrace, "'}'")?;
                        expr = self.ast.alloc_expr(
                            ExprKind::StructLit {
                                ns: Some((ns_sym, base_node.span)),
                                name: field,
                                name_span: field_span,
                                generic_args: turbo_args.map(|(a, _)| a).unwrap_or_default(),
                                fields,
                            },
                            base_node.span.merge(rb.span),
                        );
                        continue;
                    }
                }
                if self.eat(TokenKind::LParen).is_some() {
                    let mut args = Vec::new();
                    while !self.at(TokenKind::RParen) && !self.at_eof() {
                        args.push(self.parse_expr()?);
                        if self.eat(TokenKind::Comma).is_none() {
                            break;
                        }
                    }
                    let rp = self.expect(TokenKind::RParen, "')'")?;
                    expr = self.ast.alloc_expr(
                        ExprKind::MethodCall {
                            receiver: expr,
                            method: field,
                            method_span: field_span,
                            generic_args: turbo_args.map(|(a, _)| a).unwrap_or_default(),
                            args,
                        },
                        base_node.span.merge(rp.span),
                    );
                    continue;
                }
                if let Some((_, tsp)) = turbo_args {
                    self.diags
                        .error("E0010", tsp, "unexpected generic arguments on field access");
                }
                let span = base_node.span.merge(field_span);
                expr = self.ast.alloc_expr(
                    ExprKind::Field {
                        base: expr,
                        field,
                        field_span,
                    },
                    span,
                );
            } else if self.eat(TokenKind::LBracket).is_some() {
                if self.eat(TokenKind::DotDot).is_some() {
                    let end = if self.at(TokenKind::RBracket) {
                        None
                    } else {
                        Some(self.parse_expr()?)
                    };
                    let rb = self.expect(TokenKind::RBracket, "']'")?;
                    let span = self.ast.expr(expr).span.merge(rb.span);
                    expr = self.ast.alloc_expr(
                        ExprKind::Slice {
                            base: expr,
                            start: None,
                            end,
                        },
                        span,
                    );
                } else {
                    let first = self.parse_expr()?;
                    if self.eat(TokenKind::DotDot).is_some() {
                        let end = if self.at(TokenKind::RBracket) {
                            None
                        } else {
                            Some(self.parse_expr()?)
                        };
                        let rb = self.expect(TokenKind::RBracket, "']'")?;
                        let span = self.ast.expr(expr).span.merge(rb.span);
                        expr = self.ast.alloc_expr(
                            ExprKind::Slice {
                                base: expr,
                                start: Some(first),
                                end,
                            },
                            span,
                        );
                    } else {
                        let rb = self.expect(TokenKind::RBracket, "']'")?;
                        let span = self.ast.expr(expr).span.merge(rb.span);
                        expr = self.ast.alloc_expr(
                            ExprKind::Index {
                                base: expr,
                                index: first,
                            },
                            span,
                        );
                    }
                }
            } else if let Some(q_tok) = self.eat(TokenKind::Question) {
                let span = self.ast.expr(expr).span.merge(q_tok.span);
                expr = self.ast.alloc_expr(ExprKind::Try(expr), span);
            } else if self.eat(TokenKind::LParen).is_some() {
                let mut args = Vec::new();
                while !self.at(TokenKind::RParen) && !self.at_eof() {
                    args.push(self.parse_expr()?);
                    if self.eat(TokenKind::Comma).is_none() {
                        break;
                    }
                }
                let rp = self.expect(TokenKind::RParen, "')'")?;
                let span = self.ast.expr(expr).span.merge(rp.span);
                expr = self
                    .ast
                    .alloc_expr(ExprKind::IndirectCall { callee: expr, args }, span);
            } else {
                break;
            }
        }
        Some(expr)
    }

    fn parse_primary(&mut self) -> Option<ExprId> {
        let tok = self.cur();
        match tok.kind {
            TokenKind::IntLit => {
                self.bump();
                match parse_int_literal(self.slice(tok)) {
                    Ok(v) => Some(self.ast.alloc_expr(ExprKind::IntLit(v), tok.span)),
                    Err(e) => {
                        self.diags.error("E0013", tok.span, e);
                        None
                    }
                }
            }
            TokenKind::FloatLit => {
                self.bump();
                let cleaned: String = self.slice(tok).chars().filter(|&c| c != '_').collect();
                match cleaned.parse::<f64>() {
                    Ok(v) => Some(self.ast.alloc_expr(ExprKind::FloatLit(v), tok.span)),
                    Err(_) => {
                        self.diags.error(
                            "E0013",
                            tok.span,
                            format!("invalid floating-point literal '{}'", self.slice(tok)),
                        );
                        None
                    }
                }
            }
            TokenKind::CharLit => {
                self.bump();
                match decode_char_literal(self.slice(tok)) {
                    Ok(v) => Some(self.ast.alloc_expr(ExprKind::IntLit(v as u128), tok.span)),
                    Err(e) => {
                        self.diags.error("E0024", tok.span, e);
                        None
                    }
                }
            }
            TokenKind::StrLit => {
                self.bump();
                match decode_string_literal(self.slice(tok)) {
                    Ok(bytes) => Some(self.ast.alloc_expr(ExprKind::StrLit(bytes), tok.span)),
                    Err(e) => {
                        self.diags.error("E0023", tok.span, e);
                        None
                    }
                }
            }
            TokenKind::KwMatch => self.parse_match_expr(),
            TokenKind::KwIf => self.parse_if_expr(),
            TokenKind::KwTrue => {
                self.bump();
                Some(self.ast.alloc_expr(ExprKind::BoolLit(true), tok.span))
            }
            TokenKind::KwFalse => {
                self.bump();
                Some(self.ast.alloc_expr(ExprKind::BoolLit(false), tok.span))
            }
            TokenKind::Ident => {
                let text = self.slice(tok);
                if matches!(text, "size_of" | "align_of" | "offset_of")
                    && self.peek(1).kind == TokenKind::LParen
                {
                    self.bump(); // ident
                    self.bump(); // '('
                    let ty = self.parse_type()?;
                    let kind = match text {
                        "size_of" => ExprKind::SizeOf(ty),
                        "align_of" => ExprKind::AlignOf(ty),
                        "offset_of" => {
                            self.expect(TokenKind::Comma, "','")?;
                            let (field, field_span) = self.expect_ident("field name")?;
                            ExprKind::OffsetOf {
                                ty,
                                field,
                                field_span,
                            }
                        }
                        _ => unreachable!(),
                    };
                    let rp = self.expect(TokenKind::RParen, "')'")?;
                    return Some(self.ast.alloc_expr(kind, tok.span.merge(rp.span)));
                }
                self.bump();
                let sym = self.interner.intern(text);
                // Optional turbofish `::<T, N>` (e.g. `foo::<u32>(x)`, `Option::<u8>::None`, `Ring::<u8, 64> { ... }`)
                let turbo_args =
                    if self.at(TokenKind::ColonColon) && self.peek(1).kind == TokenKind::Lt {
                        self.bump(); // '::'
                        Some(self.parse_generic_args()?)
                    } else {
                        None
                    };
                if self.eat(TokenKind::ColonColon).is_some() {
                    let (member, member_span) = self.expect_ident("variant or method name")?;
                    let member_generic_args =
                        if self.at(TokenKind::ColonColon) && self.peek(1).kind == TokenKind::Lt {
                            self.bump();
                            self.parse_generic_args()?.0
                        } else {
                            Vec::new()
                        };
                    if self.eat(TokenKind::LParen).is_some() {
                        let mut args = Vec::new();
                        while !self.at(TokenKind::RParen) && !self.at_eof() {
                            args.push(self.parse_expr()?);
                            if self.eat(TokenKind::Comma).is_none() {
                                break;
                            }
                        }
                        let rp = self.expect(TokenKind::RParen, "')'")?;
                        Some(self.ast.alloc_expr(
                            ExprKind::PathCall {
                                ns: None,
                                base: sym,
                                base_span: tok.span,
                                base_generic_args: turbo_args.map(|(a, _)| a).unwrap_or_default(),
                                member,
                                member_span,
                                member_generic_args,
                                args,
                            },
                            tok.span.merge(rp.span),
                        ))
                    } else {
                        Some(self.ast.alloc_expr(
                            ExprKind::Path {
                                ns: None,
                                base: sym,
                                base_span: tok.span,
                                base_generic_args: turbo_args.map(|(a, _)| a).unwrap_or_default(),
                                member,
                                member_span,
                            },
                            tok.span.merge(member_span),
                        ))
                    }
                } else if self.peek(0).kind == TokenKind::LParen {
                    self.bump();
                    let mut args = Vec::new();
                    while !self.at(TokenKind::RParen) && !self.at_eof() {
                        args.push(self.parse_expr()?);
                        if self.eat(TokenKind::Comma).is_none() {
                            break;
                        }
                    }
                    let rp = self.expect(TokenKind::RParen, "')'")?;
                    Some(self.ast.alloc_expr(
                        ExprKind::Call {
                            callee: sym,
                            callee_span: tok.span,
                            generic_args: turbo_args.map(|(a, _)| a).unwrap_or_default(),
                            args,
                        },
                        tok.span.merge(rp.span),
                    ))
                } else if !self.no_struct_lit
                    && self.at(TokenKind::LBrace)
                    && (turbo_args.is_some()
                        || self.peek(1).kind == TokenKind::RBrace
                        || (self.peek(1).kind == TokenKind::Ident
                            && self.peek(2).kind == TokenKind::Colon))
                {
                    self.bump(); // '{'
                    let mut fields = Vec::new();
                    while !self.at(TokenKind::RBrace) && !self.at_eof() {
                        let (f_name, f_span) = self.expect_ident("field name")?;
                        self.expect(TokenKind::Colon, "':'")?;
                        let val = self.parse_expr()?;
                        fields.push((f_name, f_span, val));
                        if self.eat(TokenKind::Comma).is_none() && !self.at(TokenKind::RBrace) {
                            self.expect(TokenKind::Comma, "',' or '}'");
                            break;
                        }
                    }
                    let rb = self.expect(TokenKind::RBrace, "'}'")?;
                    Some(self.ast.alloc_expr(
                        ExprKind::StructLit {
                            ns: None,
                            name: sym,
                            name_span: tok.span,
                            generic_args: turbo_args.map(|(a, _)| a).unwrap_or_default(),
                            fields,
                        },
                        tok.span.merge(rb.span),
                    ))
                } else {
                    if let Some((_, tsp)) = turbo_args {
                        self.diags.error(
                            "E0010",
                            tsp,
                            "unexpected generic arguments on identifier",
                        );
                    }
                    Some(self.ast.alloc_expr(ExprKind::Ident(sym), tok.span))
                }
            }
            TokenKind::LBracket => {
                let lb = self.bump();
                if self.at(TokenKind::RBracket) {
                    let rb = self.bump();
                    self.diags.error(
                        "E0029",
                        lb.span.merge(rb.span),
                        "empty array literals are not supported",
                    );
                    return None;
                }
                let first = self.parse_expr()?;
                if self.eat(TokenKind::Semi).is_some() {
                    let len = self.parse_expr()?;
                    let rb = self.expect(TokenKind::RBracket, "']'")?;
                    Some(self.ast.alloc_expr(
                        ExprKind::ArrayRepeat { value: first, len },
                        lb.span.merge(rb.span),
                    ))
                } else {
                    let mut elems = vec![first];
                    while self.eat(TokenKind::Comma).is_some() {
                        if self.at(TokenKind::RBracket) {
                            break;
                        }
                        elems.push(self.parse_expr()?);
                    }
                    let rb = self.expect(TokenKind::RBracket, "']'")?;
                    Some(
                        self.ast
                            .alloc_expr(ExprKind::ArrayLit(elems), lb.span.merge(rb.span)),
                    )
                }
            }
            TokenKind::LParen => {
                self.bump();
                let inner = self.parse_expr()?;
                self.expect(TokenKind::RParen, "')'")?;
                Some(inner)
            }
            _ => {
                self.diags.error(
                    "E0025",
                    tok.span,
                    format!("expected expression, found '{}'", self.slice(tok)),
                );
                None
            }
        }
    }
}

fn pattern_span(p: &Pattern) -> Span {
    match p {
        Pattern::Wildcard(s)
        | Pattern::IntLit(_, s)
        | Pattern::BoolLit(_, s)
        | Pattern::Const { span: s, .. }
        | Pattern::EnumVariant { span: s, .. }
        | Pattern::Range { span: s, .. } => *s,
    }
}

fn infix_bp(kind: TokenKind) -> Option<(BinaryOp, u8, u8)> {
    Some(match kind {
        TokenKind::PipePipe => (BinaryOp::Or, 1, 2),
        TokenKind::AmpAmp => (BinaryOp::And, 3, 4),
        TokenKind::Pipe => (BinaryOp::BitOr, 5, 6),
        TokenKind::Caret => (BinaryOp::BitXor, 7, 8),
        TokenKind::Amp => (BinaryOp::BitAnd, 9, 10),
        TokenKind::EqEq => (BinaryOp::Eq, 11, 12),
        TokenKind::BangEq => (BinaryOp::Ne, 11, 12),
        TokenKind::Lt => (BinaryOp::Lt, 13, 14),
        TokenKind::LtEq => (BinaryOp::Le, 13, 14),
        TokenKind::Gt => (BinaryOp::Gt, 13, 14),
        TokenKind::GtEq => (BinaryOp::Ge, 13, 14),
        TokenKind::Shl => (BinaryOp::Shl, 15, 16),
        TokenKind::Shr => (BinaryOp::Shr, 15, 16),
        TokenKind::Plus => (BinaryOp::Add, 17, 18),
        TokenKind::Minus => (BinaryOp::Sub, 17, 18),
        TokenKind::PlusPercent => (BinaryOp::WrapAdd, 17, 18),
        TokenKind::MinusPercent => (BinaryOp::WrapSub, 17, 18),
        TokenKind::PlusPipe => (BinaryOp::SatAdd, 17, 18),
        TokenKind::MinusPipe => (BinaryOp::SatSub, 17, 18),
        TokenKind::Star => (BinaryOp::Mul, 19, 20),
        TokenKind::StarPercent => (BinaryOp::WrapMul, 19, 20),
        TokenKind::StarPipe => (BinaryOp::SatMul, 19, 20),
        TokenKind::Slash => (BinaryOp::Div, 19, 20),
        TokenKind::Percent => (BinaryOp::Rem, 19, 20),
        _ => return None,
    })
}

fn is_reserved_builtin_effect(name: &str) -> bool {
    matches!(name, "irq_safe" | "no_fp" | "no_alloc" | "alloc")
}
