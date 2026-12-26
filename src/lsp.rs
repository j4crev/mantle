use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use crate::ast::{Ast, Item, MmioAccess, ModuleId, ModuleImport};
use crate::diag::{Diagnostics, FileMap, Severity, Span};
use crate::fmt::format_source;
use crate::intern::Interner;
use crate::layout::BoardProfile;
use crate::lexer::lex_with_offset;
use crate::parser::parse_into;
use crate::sema::{CheckedProgram, check_with_options};

/// Minimal zero-dependency JSON value for JSON-RPC 2.0 / LSP messages.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Num(i64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    pub fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            JsonVal::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            JsonVal::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut String) {
        match self {
            JsonVal::Null => out.push_str("null"),
            JsonVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            JsonVal::Num(n) => out.push_str(&n.to_string()),
            JsonVal::Str(s) => {
                out.push('"');
                for ch in s.chars() {
                    match ch {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        c if (c as u32) < 0x20 => {
                            out.push_str(&format!("\\u{:04x}", c as u32));
                        }
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            JsonVal::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            JsonVal::Obj(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    JsonVal::Str(k.clone()).write_to(out);
                    out.push(':');
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

pub fn parse_json(input: &str) -> Result<JsonVal, String> {
    let mut p = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    let v = p.parse_val()?;
    Ok(v)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_val(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_obj(),
            Some(b'[') => self.parse_arr(),
            Some(b'"') => Ok(JsonVal::Str(self.parse_str()?)),
            Some(b't') => {
                self.expect_lit(b"true")?;
                Ok(JsonVal::Bool(true))
            }
            Some(b'f') => {
                self.expect_lit(b"false")?;
                Ok(JsonVal::Bool(false))
            }
            Some(b'n') => {
                self.expect_lit(b"null")?;
                Ok(JsonVal::Null)
            }
            Some(b'-') | Some(b'0'..=b'9') => self.parse_num(),
            other => Err(format!("unexpected byte in JSON: {other:?}")),
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err("invalid JSON literal".into())
        }
    }

    fn parse_num(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        let n = s
            .parse::<i64>()
            .or_else(|_| s.parse::<f64>().map(|f| f as i64))
            .map_err(|_| format!("invalid JSON number '{s}'"))?;
        Ok(JsonVal::Num(n))
    }

    fn parse_str(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected '\"'".into());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                if self.pos >= self.bytes.len() {
                    return Err("unterminated escape".into());
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'u' if self.pos + 4 <= self.bytes.len() => {
                        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                            .unwrap_or("0000");
                        self.pos += 4;
                        if let Ok(cp) = u32::from_str_radix(hex, 16)
                            && let Some(ch) = char::from_u32(cp)
                        {
                            out.push(ch);
                        }
                    }
                    other => out.push(other as char),
                }
            } else {
                // Copy UTF-8 character safely
                let start = self.pos - 1;
                let s = std::str::from_utf8(&self.bytes[start..]).map_err(|e| e.to_string())?;
                if let Some(ch) = s.chars().next() {
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_arr(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(JsonVal::Arr(items));
            }
            items.push(self.parse_val()?);
            self.skip_ws();
            if self.peek() == Some(b',') {
                self.pos += 1;
            } else if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(JsonVal::Arr(items));
            } else {
                return Err("expected ',' or ']' in JSON array".into());
            }
        }
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut pairs = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(JsonVal::Obj(pairs));
            }
            let key = self.parse_str()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("expected ':' in JSON object".into());
            }
            self.pos += 1;
            let val = self.parse_val()?;
            pairs.push((key, val));
            self.skip_ws();
            if self.peek() == Some(b',') {
                self.pos += 1;
            } else if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(JsonVal::Obj(pairs));
            } else {
                return Err("expected ',' or '}' in JSON object".into());
            }
        }
    }
}

struct AnalyzedDoc {
    files: FileMap,
    interner: Interner,
    ast: Ast,
    checked: CheckedProgram,
    diags: Diagnostics,
    root_base: u32,
}

/// Zero-dependency Language Server for Mantle (diagnostics, hardware-aware hover, go-to-def, formatting).
pub struct LspServer {
    docs: HashMap<String, String>,
    cache: HashMap<String, AnalyzedDoc>,
    board: BoardProfile,
    shutdown_requested: bool,
}

impl Default for LspServer {
    fn default() -> Self {
        Self::new(BoardProfile::riscv64_qemu_virt())
    }
}

impl LspServer {
    pub fn new(board: BoardProfile) -> Self {
        Self {
            docs: HashMap::new(),
            cache: HashMap::new(),
            board,
            shutdown_requested: false,
        }
    }

    /// Processes a single incoming JSON-RPC message and returns zero or more outgoing messages.
    pub fn handle_message(&mut self, msg: &JsonVal) -> (Vec<JsonVal>, bool) {
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params");

        match method {
            "initialize" => {
                let result = JsonVal::Obj(vec![
                    (
                        "capabilities".into(),
                        JsonVal::Obj(vec![
                            ("textDocumentSync".into(), JsonVal::Num(1)),
                            ("hoverProvider".into(), JsonVal::Bool(true)),
                            ("definitionProvider".into(), JsonVal::Bool(true)),
                            ("documentFormattingProvider".into(), JsonVal::Bool(true)),
                        ]),
                    ),
                    (
                        "serverInfo".into(),
                        JsonVal::Obj(vec![
                            ("name".into(), JsonVal::Str("mantle-lsp".into())),
                            ("version".into(), JsonVal::Str("0.1.0".into())),
                        ]),
                    ),
                ]);
                (vec![rpc_response(id, result)], false)
            }
            "initialized" => (Vec::new(), false),
            "shutdown" => {
                self.shutdown_requested = true;
                (vec![rpc_response(id, JsonVal::Null)], false)
            }
            "exit" => (Vec::new(), true),
            "textDocument/didOpen" => {
                if let Some(td) = params.and_then(|p| p.get("textDocument"))
                    && let (Some(uri), Some(text)) = (
                        td.get("uri").and_then(|v| v.as_str()),
                        td.get("text").and_then(|v| v.as_str()),
                    )
                {
                    self.docs.insert(uri.to_owned(), text.to_owned());
                    self.cache.remove(uri);
                    return (vec![self.publish_diagnostics(uri)], false);
                }
                (Vec::new(), false)
            }
            "textDocument/didChange" => {
                if let Some(p) = params
                    && let Some(uri) = p
                        .get("textDocument")
                        .and_then(|t| t.get("uri"))
                        .and_then(|v| v.as_str())
                    && let Some(JsonVal::Arr(changes)) = p.get("contentChanges")
                    && let Some(last) = changes.last()
                    && let Some(text) = last.get("text").and_then(|v| v.as_str())
                {
                    self.docs.insert(uri.to_owned(), text.to_owned());
                    self.cache.remove(uri);
                    return (vec![self.publish_diagnostics(uri)], false);
                }
                (Vec::new(), false)
            }
            "textDocument/didSave" => {
                if let Some(uri) = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|t| t.get("uri"))
                    .and_then(|v| v.as_str())
                {
                    self.cache.remove(uri);
                    return (vec![self.publish_diagnostics(uri)], false);
                }
                (Vec::new(), false)
            }
            "textDocument/didClose" => {
                if let Some(uri) = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|t| t.get("uri"))
                    .and_then(|v| v.as_str())
                {
                    self.docs.remove(uri);
                    self.cache.remove(uri);
                }
                (Vec::new(), false)
            }
            "textDocument/hover" => {
                let res = self.handle_hover(params).unwrap_or(JsonVal::Null);
                (vec![rpc_response(id, res)], false)
            }
            "textDocument/definition" => {
                let res = self.handle_definition(params).unwrap_or(JsonVal::Null);
                (vec![rpc_response(id, res)], false)
            }
            "textDocument/formatting" => {
                let res = self.handle_formatting(params).unwrap_or(JsonVal::Null);
                (vec![rpc_response(id, res)], false)
            }
            _ => {
                if id.is_some() {
                    (vec![rpc_response(id, JsonVal::Null)], false)
                } else {
                    (Vec::new(), false)
                }
            }
        }
    }

    fn analyze(&self, uri: &str) -> Option<AnalyzedDoc> {
        let src = self.docs.get(uri)?.clone();
        let mut files = FileMap::new();
        let mut diags = Diagnostics::new();
        let mut interner = Interner::new();
        let mut ast = Ast::new();
        let mut loaded: HashMap<PathBuf, ModuleId> = HashMap::new();

        let path = uri_to_path(uri);
        let root_base = files.add_file(uri.to_owned(), src.clone());
        let tokens = lex_with_offset(&src, root_base, &mut diags);
        parse_into(
            &src,
            root_base,
            ModuleId(0),
            &tokens,
            &mut interner,
            &mut ast,
            &mut diags,
        );

        // Best-effort resolve relative imports from disk if URI is a local file
        if let Some(p) = &path {
            if let Ok(canon) = std::fs::canonicalize(p) {
                loaded.insert(canon, ModuleId(0));
            }
            let dir = p
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let imports: Vec<_> = ast
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Import(imp) => Some((imp.alias, imp.path.clone())),
                    _ => None,
                })
                .collect();
            for (alias, rel_path) in imports {
                let target = dir.join(&rel_path);
                if target.is_file()
                    && let Ok(mod_src) = std::fs::read_to_string(&target)
                {
                    let target_uri = path_to_uri(&target);
                    let canon = std::fs::canonicalize(&target).unwrap_or(target.clone());
                    let mod_id = if let Some(&existing) = loaded.get(&canon) {
                        existing
                    } else {
                        let mname = target
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("mod")
                            .to_owned();
                        let mid = ast.add_module(mname);
                        loaded.insert(canon, mid);
                        let base = files.add_file(target_uri, mod_src.clone());
                        let mtoks = lex_with_offset(&mod_src, base, &mut diags);
                        parse_into(
                            &mod_src,
                            base,
                            mid,
                            &mtoks,
                            &mut interner,
                            &mut ast,
                            &mut diags,
                        );
                        mid
                    };
                    ast.module_imports[0].push(ModuleImport {
                        alias: alias.map(|(s, _)| s),
                        alias_span: alias.map(|(_, sp)| sp),
                        target: mod_id,
                    });
                }
            }
        }

        let checked = check_with_options(
            &ast,
            &interner,
            self.board.ptr_bits,
            self.board.has_fpu,
            Some(self.board.builtin_linker_symbols()),
            &mut diags,
        );
        Some(AnalyzedDoc {
            files,
            interner,
            ast,
            checked,
            diags,
            root_base,
        })
    }

    fn get_or_analyze(&mut self, uri: &str) -> Option<&AnalyzedDoc> {
        if !self.cache.contains_key(uri) {
            let doc = self.analyze(uri)?;
            self.cache.insert(uri.to_owned(), doc);
        }
        self.cache.get(uri)
    }

    fn publish_diagnostics(&mut self, uri: &str) -> JsonVal {
        let mut diag_arr = Vec::new();
        if let Some(doc) = self.get_or_analyze(uri) {
            for d in doc.diags.items() {
                if let Some((fname, fsrc, local_span)) = doc.files.resolve(d.span)
                    && fname == uri
                {
                    let (sl, sc) = offset_to_lsp_pos(fsrc, local_span.start as usize);
                    let (el, ec) = offset_to_lsp_pos(fsrc, local_span.end as usize);
                    let mut message = d.message.clone();
                    if let Some(note) = &d.note {
                        message.push_str("\nnote: ");
                        message.push_str(note);
                    }
                    let sev = match d.severity {
                        Severity::Error => 1,
                        Severity::Warning => 2,
                    };
                    diag_arr.push(JsonVal::Obj(vec![
                        ("range".into(), lsp_range(sl, sc, el, ec)),
                        ("severity".into(), JsonVal::Num(sev)),
                        ("code".into(), JsonVal::Str(d.code.into())),
                        ("source".into(), JsonVal::Str("mantle".into())),
                        ("message".into(), JsonVal::Str(message)),
                    ]));
                }
            }
        }
        JsonVal::Obj(vec![
            ("jsonrpc".into(), JsonVal::Str("2.0".into())),
            (
                "method".into(),
                JsonVal::Str("textDocument/publishDiagnostics".into()),
            ),
            (
                "params".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(uri.to_owned())),
                    ("diagnostics".into(), JsonVal::Arr(diag_arr)),
                ]),
            ),
        ])
    }

    fn handle_hover(&mut self, params: Option<&JsonVal>) -> Option<JsonVal> {
        let (uri, line, character) = extract_doc_pos(params?)?;
        let (ident, prev_ident) = {
            let src = self.docs.get(uri)?;
            let byte_off = lsp_pos_to_offset(src, line, character)?;
            ident_and_qualifier_at(src, byte_off)?
        };
        let doc = self.get_or_analyze(uri)?;

        let markdown = lookup_hover_markdown(doc, &ident, prev_ident.as_deref())?;
        Some(JsonVal::Obj(vec![(
            "contents".into(),
            JsonVal::Obj(vec![
                ("kind".into(), JsonVal::Str("markdown".into())),
                ("value".into(), JsonVal::Str(markdown)),
            ]),
        )]))
    }

    fn handle_definition(&mut self, params: Option<&JsonVal>) -> Option<JsonVal> {
        let (uri, line, character) = extract_doc_pos(params?)?;
        let (ident, prev_ident) = {
            let src = self.docs.get(uri)?;
            let byte_off = lsp_pos_to_offset(src, line, character)?;
            ident_and_qualifier_at(src, byte_off)?
        };
        let doc = self.get_or_analyze(uri)?;

        let target_span = lookup_definition_span(doc, &ident, prev_ident.as_deref())?;
        let (def_uri, def_src, local_span) = doc.files.resolve(target_span)?;
        let (sl, sc) = offset_to_lsp_pos(def_src, local_span.start as usize);
        let (el, ec) = offset_to_lsp_pos(def_src, local_span.end as usize);
        Some(JsonVal::Obj(vec![
            ("uri".into(), JsonVal::Str(def_uri.to_owned())),
            ("range".into(), lsp_range(sl, sc, el, ec)),
        ]))
    }

    fn handle_formatting(&self, params: Option<&JsonVal>) -> Option<JsonVal> {
        let uri = params?.get("textDocument")?.get("uri")?.as_str()?;
        let src = self.docs.get(uri)?;
        let formatted = format_source(src).ok()?;
        let (end_line, end_col) = offset_to_lsp_pos(src, src.len());
        Some(JsonVal::Arr(vec![JsonVal::Obj(vec![
            ("range".into(), lsp_range(0, 0, end_line, end_col)),
            ("newText".into(), JsonVal::Str(formatted)),
        ])]))
    }
}

fn lookup_hover_markdown(
    doc: &AnalyzedDoc,
    ident: &str,
    qualifier: Option<&str>,
) -> Option<String> {
    // 1. Qualified MMIO register or bitfield (e.g. `Uart0.lsr` or `lsr.tx_empty`)
    if let Some(qual) = qualifier {
        // Check `Block.reg`
        for blk in &doc.checked.mmio_blocks {
            let bname = doc.interner.resolve(blk.name);
            if bname == qual {
                for reg in &blk.regs {
                    if doc.interner.resolve(reg.name) == ident {
                        return Some(format_mmio_reg_hover(doc, blk, reg));
                    }
                }
            }
            // Check `reg.bitfield`
            for reg in &blk.regs {
                if doc.interner.resolve(reg.name) == qual {
                    for (&bf_sym, bf) in &reg.bitfields {
                        if doc.interner.resolve(bf_sym) == ident {
                            let addr_str = match blk.base_addr {
                                Some(base) => format!("0x{:08x}", base.wrapping_add(reg.offset)),
                                None => format!("base + 0x{:x}", reg.offset),
                            };
                            let range = if bf.is_single_bit {
                                format!("bit {}", bf.lo)
                            } else {
                                format!("bits {}..={}", bf.lo, bf.hi)
                            };
                            let width = (bf.hi - bf.lo) as u32 + 1;
                            let mask = if width >= 64 {
                                u64::MAX
                            } else {
                                ((1u64 << width) - 1) << bf.lo
                            };
                            return Some(format!(
                                "```mantle\n{}.{}.{}: {} ({} {}, @ {}, mask 0x{:x})\n```",
                                bname,
                                doc.interner.resolve(reg.name),
                                ident,
                                range,
                                access_str(reg.access),
                                width_str(reg.width),
                                addr_str,
                                mask
                            ));
                        }
                    }
                }
            }
        }
    }

    // 2. MMIO block name
    for blk in &doc.checked.mmio_blocks {
        if doc.interner.resolve(blk.name) == ident {
            let hdr = match blk.base_addr {
                Some(base) => format!("mmio {ident} @ 0x{base:08x}"),
                None => format!("mmio {ident} /* reusable MMIO type */"),
            };
            let mut body = format!(
                "```mantle\n{hdr}\n```\n{} registers, align {} B",
                blk.regs.len(),
                blk.max_align
            );
            for reg in blk.regs.iter().take(8) {
                let rname = doc.interner.resolve(reg.name);
                let loc = match blk.base_addr {
                    Some(b) => format!("0x{:08x}", b.wrapping_add(reg.offset)),
                    None => format!("+0x{:02x}", reg.offset),
                };
                body.push_str(&format!(
                    "\n- `{rname}`: `{} {}` @ `{loc}`",
                    access_str(reg.access),
                    width_str(reg.width)
                ));
            }
            return Some(body);
        }
    }

    // 3. Function
    for sig in &doc.checked.fn_sigs {
        if doc.interner.resolve(sig.name) == ident {
            let params: Vec<String> = sig
                .params
                .iter()
                .map(|(ps, pt)| format!("{}: {}", doc.interner.resolve(*ps), pt.display()))
                .collect();
            let mut attrs = Vec::new();
            if sig.meta.is_entry {
                attrs.push("@entry".to_owned());
            }
            if sig.meta.is_naked {
                attrs.push("@naked".to_owned());
            }
            if sig.meta.is_test {
                if sig.meta.test_should_trap {
                    attrs.push("@test(should_trap)".to_owned());
                } else {
                    attrs.push("@test".to_owned());
                }
            }
            if sig.meta.is_irq {
                let mut parts = Vec::new();
                if let Some(v) = sig.meta.irq_vector {
                    parts.push(format!("vector = {v}"));
                }
                if sig.meta.irq_priority > 0 {
                    parts.push(format!("priority = {}", sig.meta.irq_priority));
                }
                if parts.is_empty() {
                    attrs.push("@irq".to_owned());
                } else {
                    attrs.push(format!("@irq({})", parts.join(", ")));
                }
            }
            if sig.meta.effects.irq_safe && !sig.meta.is_irq {
                attrs.push("@irq_safe".to_owned());
            } else if sig.meta.effects.no_fp && !sig.meta.is_irq {
                attrs.push("@no_fp".to_owned());
            }
            let attr_prefix = if attrs.is_empty() {
                String::new()
            } else {
                format!("{}\n", attrs.join("\n"))
            };
            let ext_prefix = if sig.meta.is_extern { "extern " } else { "" };
            let ret = if sig.ret_ty == crate::sema::Ty::Unit {
                String::new()
            } else {
                format!(" -> {}", sig.ret_ty.display())
            };
            return Some(format!(
                "```mantle\n{attr_prefix}{ext_prefix}fn {}({}){ret}\n```",
                ident,
                params.join(", ")
            ));
        }
    }

    // 4. Static
    for st in &doc.checked.statics {
        if doc.interner.resolve(st.name) == ident {
            let ext = if st.is_extern { "extern " } else { "" };
            let m = if st.mutable { "mut " } else { "" };
            return Some(format!(
                "```mantle\n{ext}static {m}{ident}: {}\n```",
                st.ty.display()
            ));
        }
    }

    // 4b. Extern linker symbol (`extern symbol __bss_start;`)
    for es in &doc.checked.extern_symbols {
        if doc.interner.resolve(es.name) == ident {
            return Some(format!(
                "```mantle\nextern symbol {ident}: usize /* link-time address */\n```"
            ));
        }
    }

    // 5. Struct / Enum / TypeAlias / Const from AST
    for item in &doc.ast.items {
        match item {
            Item::Struct(s) if doc.interner.resolve(s.name) == ident => {
                if let Some(st) = doc
                    .checked
                    .structs
                    .iter()
                    .find(|st| doc.interner.resolve(st.name) == ident)
                    && let Some(bw) = st.bitfield_width
                {
                    let mut body = format!(
                        "```mantle\n@bitfield({})\nstruct {ident} {{ /* {} bitfields */ }}\n```",
                        width_str(bw),
                        st.bitfields.len()
                    );
                    let mut bfs: Vec<_> = st.bitfields.iter().collect();
                    bfs.sort_by_key(|(_, bf)| bf.lo);
                    for (&sym, bf) in bfs {
                        let range = if bf.is_single_bit {
                            format!("bit {}", bf.lo)
                        } else {
                            format!("bits {}..={}", bf.lo, bf.hi)
                        };
                        body.push_str(&format!("\n- `{}`: `{range}`", doc.interner.resolve(sym)));
                    }
                    return Some(body);
                }
                return Some(format!(
                    "```mantle\nstruct {ident} {{ /* {} fields */ }}\n```",
                    s.fields.len()
                ));
            }
            Item::Enum(e) if doc.interner.resolve(e.name) == ident => {
                return Some(format!(
                    "```mantle\nenum {ident} {{ /* {} variants */ }}\n```",
                    e.variants.len()
                ));
            }
            Item::TypeAlias(ta) if doc.interner.resolve(ta.name) == ident => {
                return Some(format!("```mantle\ntype {ident} = ...;\n```"));
            }
            Item::Const(c) if doc.interner.resolve(c.name) == ident => {
                return Some(format!("```mantle\nconst {ident}\n```"));
            }
            _ => {}
        }
    }

    let _ = doc.root_base;
    None
}

fn format_mmio_reg_hover(
    doc: &AnalyzedDoc,
    blk: &crate::sema::ResolvedMmio,
    reg: &crate::sema::ResolvedMmioReg,
) -> String {
    let bname = doc.interner.resolve(blk.name);
    let rname = doc.interner.resolve(reg.name);
    let addr = match blk.base_addr {
        Some(base) => format!(
            "0x{:08x} (base 0x{:08x} + 0x{:x})",
            base.wrapping_add(reg.offset),
            base,
            reg.offset
        ),
        None => format!("base + 0x{:x}", reg.offset),
    };
    let ty_str = if let Some(arr) = reg.array {
        format!(
            "[{}; {}] stride {}",
            width_str(reg.width),
            arr.len,
            arr.stride
        )
    } else {
        width_str(reg.width).to_owned()
    };
    let mut s = format!(
        "```mantle\n{bname}.{rname}: {} {ty_str}\n```\nAddress: `{addr}`",
        access_str(reg.access)
    );
    if !reg.bitfields.is_empty() {
        s.push_str("\nBitfields:");
        let mut bfs: Vec<_> = reg.bitfields.iter().collect();
        bfs.sort_by_key(|(_, bf)| bf.lo);
        for (&sym, bf) in bfs {
            let range = if bf.is_single_bit {
                format!("bit {}", bf.lo)
            } else {
                format!("bits {}..={}", bf.lo, bf.hi)
            };
            s.push_str(&format!("\n- `{}`: `{range}`", doc.interner.resolve(sym)));
        }
    }
    s
}

fn lookup_definition_span(doc: &AnalyzedDoc, ident: &str, qualifier: Option<&str>) -> Option<Span> {
    // 1. Qualified MMIO register
    if let Some(qual) = qualifier {
        for item in &doc.ast.items {
            if let Item::Mmio(m) = item
                && doc.interner.resolve(m.name) == qual
            {
                for reg in &m.regs {
                    if doc.interner.resolve(reg.name) == ident {
                        return Some(reg.name_span);
                    }
                }
            }
        }
    }
    // 2. Top-level items
    for item in &doc.ast.items {
        match item {
            Item::Fn(f) if doc.interner.resolve(f.name) == ident => return Some(f.name_span),
            Item::Mmio(m) if doc.interner.resolve(m.name) == ident => return Some(m.name_span),
            Item::Struct(s) if doc.interner.resolve(s.name) == ident => return Some(s.name_span),
            Item::Enum(e) if doc.interner.resolve(e.name) == ident => return Some(e.name_span),
            Item::TypeAlias(ta) if doc.interner.resolve(ta.name) == ident => {
                return Some(ta.name_span);
            }
            Item::Impl(imp) => {
                for m in &imp.methods {
                    if doc.interner.resolve(m.name) == ident {
                        return Some(m.name_span);
                    }
                }
            }
            Item::Static(st) if doc.interner.resolve(st.name) == ident => {
                return Some(st.name_span);
            }
            Item::ExternSymbol(es) if doc.interner.resolve(es.name) == ident => {
                return Some(es.name_span);
            }
            Item::Const(c) if doc.interner.resolve(c.name) == ident => return Some(c.name_span),
            _ => {}
        }
    }
    None
}

fn ident_and_qualifier_at(src: &str, byte_off: usize) -> Option<(String, Option<String>)> {
    let bytes = src.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut pos = byte_off.min(bytes.len().saturating_sub(1));
    if !is_ident_byte(bytes[pos]) && pos > 0 && is_ident_byte(bytes[pos - 1]) {
        pos -= 1;
    }
    if !is_ident_byte(bytes[pos]) {
        return None;
    }
    let mut start = pos;
    while start > 0 && is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = pos + 1;
    while end < bytes.len() && is_ident_byte(bytes[end]) {
        end += 1;
    }
    let ident = src[start..end].to_owned();

    // Check if preceded by `<qual>.`
    let mut qualifier = None;
    let mut p = start;
    while p > 0 && bytes[p - 1].is_ascii_whitespace() {
        p -= 1;
    }
    if p > 0 && bytes[p - 1] == b'.' {
        p -= 1;
        while p > 0 && bytes[p - 1].is_ascii_whitespace() {
            p -= 1;
        }
        let qend = p;
        while p > 0 && is_ident_byte(bytes[p - 1]) {
            p -= 1;
        }
        if p < qend {
            qualifier = Some(src[p..qend].to_owned());
        }
    }

    Some((ident, qualifier))
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn access_str(a: MmioAccess) -> &'static str {
    match a {
        MmioAccess::Ro => "ro",
        MmioAccess::Wo => "wo",
        MmioAccess::Rw => "rw",
        MmioAccess::W1c => "w1c",
    }
}

fn width_str(w: crate::ast::RegWidth) -> &'static str {
    match w {
        crate::ast::RegWidth::U8 => "u8",
        crate::ast::RegWidth::U16 => "u16",
        crate::ast::RegWidth::U32 => "u32",
        crate::ast::RegWidth::U64 => "u64",
    }
}

fn extract_doc_pos(params: &JsonVal) -> Option<(&str, usize, usize)> {
    let uri = params.get("textDocument")?.get("uri")?.as_str()?;
    let pos = params.get("position")?;
    let line = pos.get("line")?.as_i64()? as usize;
    let character = pos.get("character")?.as_i64()? as usize;
    Some((uri, line, character))
}

fn offset_to_lsp_pos(src: &str, byte_off: usize) -> (usize, usize) {
    let clamped = byte_off.min(src.len());
    let mut line = 0usize;
    let mut line_start = 0usize;
    for (i, b) in src.bytes().enumerate() {
        if i >= clamped {
            break;
        }
        if b == b'\n' {
            line += 1;
            line_start = i + 1;
        }
    }
    (line, clamped - line_start)
}

fn lsp_pos_to_offset(src: &str, target_line: usize, target_col: usize) -> Option<usize> {
    let mut line = 0usize;
    let mut line_start = 0usize;
    for (i, b) in src.bytes().enumerate() {
        if line == target_line {
            return Some((line_start + target_col).min(src.len()));
        }
        if b == b'\n' {
            line += 1;
            line_start = i + 1;
        }
    }
    if line == target_line {
        Some((line_start + target_col).min(src.len()))
    } else {
        None
    }
}

fn lsp_range(sl: usize, sc: usize, el: usize, ec: usize) -> JsonVal {
    JsonVal::Obj(vec![
        (
            "start".into(),
            JsonVal::Obj(vec![
                ("line".into(), JsonVal::Num(sl as i64)),
                ("character".into(), JsonVal::Num(sc as i64)),
            ]),
        ),
        (
            "end".into(),
            JsonVal::Obj(vec![
                ("line".into(), JsonVal::Num(el as i64)),
                ("character".into(), JsonVal::Num(ec as i64)),
            ]),
        ),
    ])
}

fn rpc_response(id: Option<JsonVal>, result: JsonVal) -> JsonVal {
    JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), id.unwrap_or(JsonVal::Null)),
        ("result".into(), result),
    ])
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    uri.strip_prefix("file://").map(PathBuf::from)
}

fn path_to_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// Runs the Mantle Language Server over stdin/stdout using Content-Length JSON-RPC framing.
pub fn run_stdio(board: BoardProfile) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut server = LspServer::new(board);

    loop {
        let mut content_length: Option<usize> = None;
        let mut header_line = String::new();
        loop {
            header_line.clear();
            let n = reader.read_line(&mut header_line)?;
            if n == 0 {
                return Ok(());
            }
            let trimmed = header_line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed
                .strip_prefix("Content-Length:")
                .or_else(|| trimmed.strip_prefix("content-length:"))
            {
                content_length = rest.trim().parse::<usize>().ok();
            }
        }
        let Some(len) = content_length else {
            continue;
        };
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body)?;
        let Ok(text) = String::from_utf8(body) else {
            continue;
        };
        let Ok(msg) = parse_json(&text) else {
            continue;
        };
        let (responses, should_exit) = server.handle_message(&msg);
        for resp in responses {
            let payload = resp.serialize();
            write!(
                writer,
                "Content-Length: {}\r\n\r\n{}",
                payload.len(),
                payload
            )?;
            writer.flush()?;
        }
        if should_exit {
            return Ok(());
        }
    }
}
