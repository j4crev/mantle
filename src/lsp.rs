use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use crate::ast::{Ast, Item, MmioAccess, ModuleId, ModuleImport, StmtId, StmtKind};
use crate::diag::{Diagnostics, FileMap, Severity, Span, offset_to_line_col_indexed};
use crate::fmt::format_source;
use crate::intern::Interner;
use crate::layout::BoardProfile;
use crate::lexer::{TokenKind, lex_with_offset};
use crate::parser::parse_into;
use crate::project::{load_manifest, resolve_import_path};
use crate::sema::{CheckedProgram, Ty, check_with_full_options};
use crate::stack_audit::read_elf_frame_sizes;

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
            JsonVal::Str(s) => write_json_str(out, s),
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
                    write_json_str(out, k);
                    out.push(':');
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_json_str(out: &mut String, s: &str) {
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

pub fn parse_json(input: &str) -> Result<JsonVal, String> {
    let mut p = JsonParser {
        src: input,
        bytes: input.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    let v = p.parse_val()?;
    Ok(v)
}

struct JsonParser<'a> {
    src: &'a str,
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
            // Fast O(N) bulk scan over contiguous unescaped UTF-8 bytes (`"` and `\` are ASCII
            // and can never occur inside a multi-byte UTF-8 continuation byte).
            let run_start = self.pos;
            while self.pos < self.bytes.len()
                && self.bytes[self.pos] != b'"'
                && self.bytes[self.pos] != b'\\'
            {
                self.pos += 1;
            }
            if self.pos > run_start {
                out.push_str(&self.src[run_start..self.pos]);
            }
            if self.pos >= self.bytes.len() {
                break;
            }
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            // `b == b'\\'`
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
                    let hex = &self.src[self.pos..self.pos + 4];
                    self.pos += 4;
                    if let Ok(cp) = u32::from_str_radix(hex, 16)
                        && let Some(ch) = char::from_u32(cp)
                    {
                        out.push(ch);
                    }
                }
                other => out.push(other as char),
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
    project_root: Option<PathBuf>,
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
                            (
                                "completionProvider".into(),
                                JsonVal::Obj(vec![(
                                    "triggerCharacters".into(),
                                    JsonVal::Arr(vec![
                                        JsonVal::Str(".".into()),
                                        JsonVal::Str(":".into()),
                                    ]),
                                )]),
                            ),
                            ("documentSymbolProvider".into(), JsonVal::Bool(true)),
                            ("referencesProvider".into(), JsonVal::Bool(true)),
                            ("inlayHintProvider".into(), JsonVal::Bool(true)),
                            (
                                "semanticTokensProvider".into(),
                                JsonVal::Obj(vec![
                                    (
                                        "legend".into(),
                                        JsonVal::Obj(vec![
                                            (
                                                "tokenTypes".into(),
                                                JsonVal::Arr(
                                                    SEMANTIC_TOKEN_TYPES
                                                        .iter()
                                                        .map(|&s| JsonVal::Str(s.into()))
                                                        .collect(),
                                                ),
                                            ),
                                            (
                                                "tokenModifiers".into(),
                                                JsonVal::Arr(
                                                    SEMANTIC_TOKEN_MODIFIERS
                                                        .iter()
                                                        .map(|&s| JsonVal::Str(s.into()))
                                                        .collect(),
                                                ),
                                            ),
                                        ]),
                                    ),
                                    ("full".into(), JsonVal::Bool(true)),
                                ]),
                            ),
                        ]),
                    ),
                    (
                        "serverInfo".into(),
                        JsonVal::Obj(vec![
                            ("name".into(), JsonVal::Str("mantle-lsp".into())),
                            (
                                "version".into(),
                                JsonVal::Str(env!("CARGO_PKG_VERSION").into()),
                            ),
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
                    self.cache.clear();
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
                    self.cache.clear();
                    return (self.publish_all_open_diagnostics(Some(uri)), false);
                }
                (Vec::new(), false)
            }
            "textDocument/didSave" => {
                if let Some(uri) = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|t| t.get("uri"))
                    .and_then(|v| v.as_str())
                {
                    self.cache.clear();
                    return (self.publish_all_open_diagnostics(Some(uri)), false);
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
                    self.cache.clear();
                    let mut msgs = vec![JsonVal::Obj(vec![
                        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
                        (
                            "method".into(),
                            JsonVal::Str("textDocument/publishDiagnostics".into()),
                        ),
                        (
                            "params".into(),
                            JsonVal::Obj(vec![
                                ("uri".into(), JsonVal::Str(uri.to_owned())),
                                ("diagnostics".into(), JsonVal::Arr(Vec::new())),
                            ]),
                        ),
                    ])];
                    msgs.extend(self.publish_all_open_diagnostics(None));
                    return (msgs, false);
                }
                (Vec::new(), false)
            }
            "workspace/didChangeWatchedFiles" => {
                self.cache.clear();
                (self.publish_all_open_diagnostics(None), false)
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
            "textDocument/completion" => {
                let res = self
                    .handle_completion(params)
                    .unwrap_or_else(|| JsonVal::Arr(Vec::new()));
                (vec![rpc_response(id, res)], false)
            }
            "textDocument/documentSymbol" => {
                let res = self
                    .handle_document_symbol(params)
                    .unwrap_or_else(|| JsonVal::Arr(Vec::new()));
                (vec![rpc_response(id, res)], false)
            }
            "textDocument/references" => {
                let res = self
                    .handle_references(params)
                    .unwrap_or_else(|| JsonVal::Arr(Vec::new()));
                (vec![rpc_response(id, res)], false)
            }
            "textDocument/inlayHint" => {
                let res = self
                    .handle_inlay_hint(params)
                    .unwrap_or_else(|| JsonVal::Arr(Vec::new()));
                (vec![rpc_response(id, res)], false)
            }
            "textDocument/semanticTokens/full" => {
                let res = self.handle_semantic_tokens(params).unwrap_or_else(|| {
                    JsonVal::Obj(vec![("data".into(), JsonVal::Arr(Vec::new()))])
                });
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

    /// Looks up a file's contents in open unsaved LSP buffers first, then falls back to disk.
    fn read_doc_or_disk(&self, path: &Path) -> Option<(String, String)> {
        let direct_uri = path_to_uri(path);
        if let Some(txt) = self.docs.get(&direct_uri) {
            return Some((direct_uri, txt.clone()));
        }
        if let Ok(canon) = std::fs::canonicalize(path) {
            let canon_uri = path_to_uri(&canon);
            if let Some(txt) = self.docs.get(&canon_uri) {
                return Some((canon_uri, txt.clone()));
            }
        }
        // Check any open buffer whose canonical path matches
        let canon_target = std::fs::canonicalize(path).ok();
        if let Some(ref ct) = canon_target {
            for (u, txt) in &self.docs {
                if let Some(up) = uri_to_path(u)
                    && std::fs::canonicalize(&up).ok().as_ref() == Some(ct)
                {
                    return Some((u.clone(), txt.clone()));
                }
            }
        }
        if path.is_file()
            && let Ok(txt) = std::fs::read_to_string(path)
        {
            return Some((direct_uri, txt));
        }
        None
    }

    /// Walks up ancestor directories from `path` looking for `mantle.toml` to auto-detect board, project root, & package roots.
    fn detect_project_board(
        &self,
        path: &Path,
    ) -> (
        BoardProfile,
        Option<PathBuf>,
        bool,
        HashMap<String, PathBuf>,
    ) {
        let canon_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut cur = path.parent();
        while let Some(dir) = cur {
            let candidate = dir.join("mantle.toml");
            if candidate.is_file()
                && let Ok(m) = load_manifest(&candidate)
            {
                if let Some(ref test) = m.test {
                    let canon_test =
                        std::fs::canonicalize(&test.entry).unwrap_or_else(|_| test.entry.clone());
                    let canon_main =
                        std::fs::canonicalize(&m.entry).unwrap_or_else(|_| m.entry.clone());
                    if canon_test != canon_main {
                        let in_test_dir = test
                            .entry
                            .parent()
                            .and_then(|tp| {
                                let ctp =
                                    std::fs::canonicalize(tp).unwrap_or_else(|_| tp.to_path_buf());
                                let croot = std::fs::canonicalize(&m.root_dir)
                                    .unwrap_or_else(|_| m.root_dir.clone());
                                (ctp != croot && canon_main.parent() != Some(ctp.as_path()))
                                    .then_some(ctp)
                            })
                            .is_some_and(|ctp| canon_path.starts_with(ctp));
                        if canon_path == canon_test || in_test_dir {
                            let custom_ld =
                                test.linker_script.is_some() || !test.extra_objects.is_empty();
                            return (
                                test.board.clone(),
                                Some(m.root_dir),
                                custom_ld,
                                test.package_roots.clone(),
                            );
                        }
                    }
                }
                let custom_ld = m.linker_script.is_some() || !m.extra_objects.is_empty();
                return (m.board, Some(m.root_dir), custom_ld, m.package_roots);
            }
            cur = dir.parent();
        }
        (self.board.clone(), None, false, HashMap::new())
    }

    #[allow(clippy::too_many_arguments)]
    fn load_imports_recursive(
        &self,
        cur_path: &Path,
        cur_mod: ModuleId,
        prev_items: usize,
        package_roots: &HashMap<String, PathBuf>,
        files: &mut FileMap,
        interner: &mut Interner,
        ast: &mut Ast,
        diags: &mut Diagnostics,
        loaded: &mut HashMap<PathBuf, ModuleId>,
    ) {
        let dir = cur_path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let imports: Vec<_> = ast.items[prev_items..]
            .iter()
            .filter_map(|item| match item {
                Item::Import(imp) => Some((imp.alias, imp.path.clone())),
                _ => None,
            })
            .collect();
        for (alias, rel_path) in imports {
            let target = resolve_import_path(dir, &rel_path, package_roots);
            let Some((target_uri, mod_src)) = self.read_doc_or_disk(&target) else {
                continue;
            };
            let canon = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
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
                let mtoks = lex_with_offset(&mod_src, base, diags);
                let child_prev = ast.items.len();
                parse_into(&mod_src, base, mid, &mtoks, interner, ast, diags);
                self.load_imports_recursive(
                    &target,
                    mid,
                    child_prev,
                    package_roots,
                    files,
                    interner,
                    ast,
                    diags,
                    loaded,
                );
                mid
            };
            ast.module_imports[cur_mod.0 as usize].push(ModuleImport {
                alias: alias.map(|(s, _)| s),
                alias_span: alias.map(|(_, sp)| sp),
                target: mod_id,
            });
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
        let (active_board, project_root, uses_custom_ld, package_roots) = match &path {
            Some(p) => self.detect_project_board(p),
            None => (self.board.clone(), None, false, HashMap::new()),
        };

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

        // Transitive cross-file import loading honoring unsaved in-memory buffers (`self.docs`)
        if let Some(p) = &path {
            let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            loaded.insert(canon, ModuleId(0));
            self.load_imports_recursive(
                p,
                ModuleId(0),
                0,
                &package_roots,
                &mut files,
                &mut interner,
                &mut ast,
                &mut diags,
                &mut loaded,
            );
        }

        let builtin_syms = (!uses_custom_ld).then(|| active_board.builtin_linker_symbols());
        let checked = check_with_full_options(
            &mut ast,
            &interner,
            active_board.ptr_bits,
            active_board.has_fpu,
            active_board.smp,
            builtin_syms.as_deref(),
            &mut diags,
        );
        Some(AnalyzedDoc {
            files,
            interner,
            ast,
            checked,
            diags,
            root_base,
            project_root,
        })
    }

    fn get_or_analyze(&mut self, uri: &str) -> Option<&AnalyzedDoc> {
        if !self.cache.contains_key(uri) {
            let doc = self.analyze(uri)?;
            self.cache.insert(uri.to_owned(), doc);
        }
        self.cache.get(uri)
    }

    fn publish_all_open_diagnostics(&mut self, primary_uri: Option<&str>) -> Vec<JsonVal> {
        let mut uris: Vec<String> = Vec::with_capacity(self.docs.len());
        if let Some(p) = primary_uri
            && self.docs.contains_key(p)
        {
            uris.push(p.to_owned());
        }
        let mut others: Vec<String> = self
            .docs
            .keys()
            .filter(|u| primary_uri != Some(u.as_str()))
            .cloned()
            .collect();
        others.sort();
        uris.extend(others);
        uris.iter().map(|u| self.publish_diagnostics(u)).collect()
    }

    fn publish_diagnostics(&mut self, uri: &str) -> JsonVal {
        let mut diag_arr = Vec::new();
        if let Some(doc) = self.get_or_analyze(uri) {
            for d in doc.diags.items() {
                if let Some((fname, (sl, sc), (el, ec))) =
                    doc.files.resolve_zero_based_range(d.span)
                    && fname == uri
                {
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
        let (def_uri, (sl, sc), (el, ec)) = doc.files.resolve_zero_based_range(target_span)?;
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

    fn handle_completion(&mut self, params: Option<&JsonVal>) -> Option<JsonVal> {
        let (uri, line, character) = extract_doc_pos(params?)?;
        let (src, byte_off) = {
            let src = self.docs.get(uri)?.clone();
            let off = lsp_pos_to_offset(&src, line, character)?;
            (src, off)
        };
        let doc = self.get_or_analyze(uri)?;
        let items = compute_completions(doc, &src, byte_off);
        Some(JsonVal::Arr(items))
    }

    fn handle_document_symbol(&mut self, params: Option<&JsonVal>) -> Option<JsonVal> {
        let uri = params?.get("textDocument")?.get("uri")?.as_str()?;
        let doc = self.get_or_analyze(uri)?;
        let syms = compute_document_symbols(doc, uri);
        Some(JsonVal::Arr(syms))
    }

    fn handle_references(&mut self, params: Option<&JsonVal>) -> Option<JsonVal> {
        let (uri, line, character) = extract_doc_pos(params?)?;
        let (ident, _) = {
            let src = self.docs.get(uri)?;
            let byte_off = lsp_pos_to_offset(src, line, character)?;
            ident_and_qualifier_at(src, byte_off)?
        };
        let doc = self.get_or_analyze(uri)?;
        let locs = compute_references(doc, &ident);
        Some(JsonVal::Arr(locs))
    }

    fn handle_inlay_hint(&mut self, params: Option<&JsonVal>) -> Option<JsonVal> {
        let uri = params?.get("textDocument")?.get("uri")?.as_str()?;
        let doc = self.get_or_analyze(uri)?;
        let hints = compute_inlay_hints(doc, uri);
        Some(JsonVal::Arr(hints))
    }

    fn handle_semantic_tokens(&mut self, params: Option<&JsonVal>) -> Option<JsonVal> {
        let uri = params?.get("textDocument")?.get("uri")?.as_str()?;
        let src = self.docs.get(uri)?.clone();
        let doc = self.get_or_analyze(uri)?;
        let data = compute_semantic_tokens(doc, &src);
        Some(JsonVal::Obj(vec![(
            "data".into(),
            JsonVal::Arr(data.into_iter().map(|n| JsonVal::Num(n as i64)).collect()),
        )]))
    }
}

pub const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "keyword",    // 0
    "type",       // 1
    "struct",     // 2
    "enum",       // 3
    "enumMember", // 4
    "interface",  // 5 (mmio blocks / reusable MMIO types)
    "function",   // 6
    "method",     // 7
    "property",   // 8 (mmio registers, bitfields, struct fields)
    "variable",   // 9
    "macro",      // 10 (@attributes)
    "namespace",  // 11 (import aliases)
    "number",     // 12
    "string",     // 13
    "comment",    // 14
    "operator",   // 15
];

pub const SEMANTIC_TOKEN_MODIFIERS: &[&str] = &[
    "declaration",    // bit 0 (1)
    "readonly",       // bit 1 (2)
    "static",         // bit 2 (4)
    "modification",   // bit 3 (8)
    "defaultLibrary", // bit 4 (16)
];

const ST_KEYWORD: u32 = 0;
const ST_TYPE: u32 = 1;
const ST_STRUCT: u32 = 2;
const ST_ENUM: u32 = 3;
const ST_ENUM_MEMBER: u32 = 4;
const ST_INTERFACE: u32 = 5;
const ST_FUNCTION: u32 = 6;
const ST_METHOD: u32 = 7;
const ST_PROPERTY: u32 = 8;
const ST_VARIABLE: u32 = 9;
const ST_MACRO: u32 = 10;
const ST_NAMESPACE: u32 = 11;
const ST_NUMBER: u32 = 12;
const ST_STRING: u32 = 13;
const ST_COMMENT: u32 = 14;
const ST_OPERATOR: u32 = 15;

const MOD_READONLY: u32 = 1 << 1;
const MOD_STATIC: u32 = 1 << 2;
const MOD_DEFAULT_LIBRARY: u32 = 1 << 4;

fn compute_semantic_tokens(doc: &AnalyzedDoc, src: &str) -> Vec<u32> {
    use std::collections::HashSet;

    // Collect symbol sets from the analyzed program for accurate semantic classification
    let mmio_names: HashSet<&str> = doc
        .checked
        .mmio_blocks
        .iter()
        .map(|b| doc.interner.resolve(b.name))
        .collect();
    let struct_names: HashSet<&str> = doc
        .checked
        .structs
        .iter()
        .map(|s| doc.interner.resolve(s.name))
        .collect();
    let enum_names: HashSet<&str> = doc
        .checked
        .enums
        .iter()
        .map(|e| doc.interner.resolve(e.name))
        .collect();
    let fn_names: HashSet<&str> = doc
        .checked
        .fn_sigs
        .iter()
        .map(|f| doc.interner.resolve(f.name))
        .collect();
    let extern_sym_names: HashSet<&str> = doc
        .checked
        .extern_symbols
        .iter()
        .map(|es| doc.interner.resolve(es.name))
        .collect();
    let mut static_names: HashMap<&str, bool> = HashMap::new();
    for st in &doc.checked.statics {
        static_names.insert(doc.interner.resolve(st.name), st.mutable);
    }
    let mut const_names: HashSet<&str> = HashSet::new();
    let mut alias_names: HashSet<&str> = HashSet::new();
    let mut ns_names: HashSet<&str> = HashSet::new();
    for item in &doc.ast.items[..doc.checked.orig_item_count] {
        match item {
            Item::Const(c) => {
                const_names.insert(doc.interner.resolve(c.name));
            }
            Item::TypeAlias(ta) => {
                alias_names.insert(doc.interner.resolve(ta.name));
            }
            Item::Import(imp) => {
                if let Some((sym, _)) = imp.alias {
                    ns_names.insert(doc.interner.resolve(sym));
                }
            }
            _ => {}
        }
    }

    // Build raw (start_byte, end_byte, token_type, modifiers) entries
    let mut raw: Vec<(usize, usize, u32, u32)> = Vec::with_capacity(src.len() / 5 + 16);

    // 1. Scan comments (`//...` and nested `/* ... */`) directly from source
    collect_comment_spans(src, &mut raw);

    // 2. Lex tokens and classify semantically
    let mut dummy = Diagnostics::new();
    let toks = lex_with_offset(src, 0, &mut dummy);
    let mut i = 0usize;
    while i < toks.len() {
        let tok = toks[i];
        if tok.kind == TokenKind::Eof {
            break;
        }
        let s = tok.span.start as usize;
        let e = tok.span.end as usize;
        let text = src.get(s..e).unwrap_or("");
        let prev = if i > 0 { Some(toks[i - 1]) } else { None };
        let next = toks.get(i + 1).copied();

        match tok.kind {
            // Attributes `@entry`, `@irq`, `@align`, `@bitfield`, etc. vs MMIO address `@ 0x1000`
            TokenKind::At => {
                if let Some(nt) = next
                    && nt.kind == TokenKind::Ident
                    && nt.span.start == tok.span.end
                {
                    raw.push((s, nt.span.end as usize, ST_MACRO, 0));
                    i += 2;
                    continue;
                }
                raw.push((s, e, ST_OPERATOR, 0));
            }
            TokenKind::KwMmio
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
            | TokenKind::KwPub => {
                raw.push((s, e, ST_KEYWORD, 0));
            }
            TokenKind::IntLit | TokenKind::FloatLit => {
                raw.push((s, e, ST_NUMBER, 0));
            }
            TokenKind::StrLit | TokenKind::CharLit => {
                raw.push((s, e, ST_STRING, 0));
            }
            TokenKind::Ident => {
                let prev_kind = prev.map(|p| p.kind);
                let next_kind = next.map(|n| n.kind);
                let (tt, mods) = if (prev_kind == Some(TokenKind::KwExtern) && text == "symbol")
                    || (matches!(text, "ro" | "wo" | "rw" | "w1c" | "bit" | "bits" | "stride")
                        && matches!(
                            prev_kind,
                            Some(
                                TokenKind::Colon
                                    | TokenKind::IntLit
                                    | TokenKind::RBracket
                                    | TokenKind::Ident
                            )
                        ))
                    || (text == "from" && i >= 2 && toks[i - 2].kind == TokenKind::KwImport)
                {
                    (ST_KEYWORD, 0)
                } else if matches!(
                    text,
                    "u8" | "u16"
                        | "u32"
                        | "u64"
                        | "usize"
                        | "i8"
                        | "i16"
                        | "i32"
                        | "i64"
                        | "isize"
                        | "f32"
                        | "f64"
                        | "bool"
                        | "Self"
                        | "AtomicBool"
                        | "AtomicU8"
                        | "AtomicU16"
                        | "AtomicU32"
                        | "AtomicU64"
                        | "AtomicUsize"
                        | "MaybeUninit"
                ) {
                    (ST_TYPE, MOD_DEFAULT_LIBRARY)
                } else if matches!(
                    text,
                    "size_of"
                        | "align_of"
                        | "offset_of"
                        | "clz"
                        | "ctz"
                        | "popcnt"
                        | "bswap"
                        | "bitrev"
                        | "rotl"
                        | "rotr"
                        | "fence"
                        | "dmb"
                        | "dsb"
                        | "isb"
                        | "cpu_relax"
                        | "cpu_wait"
                        | "tlb_invalidate"
                        | "tlb_invalidate_addr"
                        | "dcache_clean"
                        | "dcache_invalidate"
                        | "dcache_clean_invalidate"
                        | "icache_invalidate"
                        | "assert"
                        | "assert_eq"
                ) {
                    (ST_FUNCTION, MOD_DEFAULT_LIBRARY)
                } else if prev_kind == Some(TokenKind::ColonColon) {
                    if next_kind == Some(TokenKind::LParen)
                        && !is_enum_before_colon(src, &toks, i, &enum_names)
                    {
                        (ST_FUNCTION, 0)
                    } else {
                        (ST_ENUM_MEMBER, 0)
                    }
                } else if prev_kind == Some(TokenKind::Dot) {
                    if next_kind == Some(TokenKind::LParen) {
                        (ST_METHOD, 0)
                    } else {
                        (ST_PROPERTY, 0)
                    }
                } else if mmio_names.contains(text) {
                    (ST_INTERFACE, 0)
                } else if struct_names.contains(text) {
                    (ST_STRUCT, 0)
                } else if enum_names.contains(text) {
                    (ST_ENUM, 0)
                } else if alias_names.contains(text) {
                    (ST_TYPE, 0)
                } else if ns_names.contains(text) {
                    (ST_NAMESPACE, 0)
                } else if extern_sym_names.contains(text) {
                    (ST_VARIABLE, MOD_READONLY | MOD_STATIC)
                } else if const_names.contains(text) {
                    (ST_VARIABLE, MOD_READONLY)
                } else if let Some(&is_mut) = static_names.get(text) {
                    let m = if is_mut {
                        MOD_STATIC
                    } else {
                        MOD_STATIC | MOD_READONLY
                    };
                    (ST_VARIABLE, m)
                } else if fn_names.contains(text) || next_kind == Some(TokenKind::LParen) {
                    (ST_FUNCTION, 0)
                } else {
                    (ST_VARIABLE, 0)
                };
                raw.push((s, e, tt, mods));
            }
            TokenKind::Arrow
            | TokenKind::FatArrow
            | TokenKind::Question
            | TokenKind::DotDot
            | TokenKind::DotDotEq
            | TokenKind::Eq
            | TokenKind::EqEq
            | TokenKind::Bang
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
            | TokenKind::Tilde
            | TokenKind::Shl
            | TokenKind::Shr => {
                raw.push((s, e, ST_OPERATOR, 0));
            }
            _ => {}
        }
        i += 1;
    }

    // Sort by start offset and emit LSP delta-encoded tokens in a single O(N) monotonic cursor
    // pass (avoids O(T²) per-line UTF-16 rescans and redundant `line_starts` binary searches).
    raw.sort_by_key(|t| (t.0, t.1));

    let mut data: Vec<u32> = Vec::with_capacity(raw.len() * 5);
    let bytes = src.as_bytes();
    let mut cur_byte = 0usize;
    let mut cur_line = 0u32;
    let mut cur_col = 0u32;
    let mut prev_line = 0u32;
    let mut prev_col = 0u32;

    let advance_cursor =
        |target: usize, cur_byte: &mut usize, cur_line: &mut u32, cur_col: &mut u32| {
            if target < *cur_byte {
                // Rare overlap fallback: rewind to start of current file
                *cur_byte = 0;
                *cur_line = 0;
                *cur_col = 0;
            }
            if target == *cur_byte {
                return;
            }
            let gap = &src[*cur_byte..target];
            if gap.is_ascii() {
                if let Some(last_nl) = gap.as_bytes().iter().rposition(|&b| b == b'\n') {
                    let nls = gap.as_bytes().iter().filter(|&&b| b == b'\n').count() as u32;
                    *cur_line += nls;
                    *cur_col = (gap.len() - last_nl - 1) as u32;
                } else {
                    *cur_col += gap.len() as u32;
                }
            } else {
                for ch in gap.chars() {
                    if ch == '\n' {
                        *cur_line += 1;
                        *cur_col = 0;
                    } else {
                        *cur_col += ch.len_utf16() as u32;
                    }
                }
            }
            *cur_byte = target;
        };

    for (start, end, tt, mods) in raw {
        if start >= end || end > src.len() {
            continue;
        }
        let mut seg_start = start;
        while seg_start < end {
            let next_line_nl = bytes[seg_start..end]
                .iter()
                .position(|&b| b == b'\n')
                .map(|rel| seg_start + rel)
                .unwrap_or(end);
            let seg_end = if next_line_nl > seg_start && bytes[next_line_nl - 1] == b'\r' {
                next_line_nl - 1
            } else {
                next_line_nl
            };

            if seg_end > seg_start {
                advance_cursor(seg_start, &mut cur_byte, &mut cur_line, &mut cur_col);
                let line = cur_line;
                let col = cur_col;
                let seg_str = &src[seg_start..seg_end];
                let len = if seg_str.is_ascii() {
                    seg_str.len() as u32
                } else {
                    seg_str.encode_utf16().count() as u32
                };
                let delta_line = line.saturating_sub(prev_line);
                let delta_col = if delta_line == 0 {
                    col.saturating_sub(prev_col)
                } else {
                    col
                };
                data.push(delta_line);
                data.push(delta_col);
                data.push(len);
                data.push(tt);
                data.push(mods);
                prev_line = line;
                prev_col = col;
                cur_byte = seg_end;
                cur_col += len;
            }
            seg_start = next_line_nl.saturating_add(1);
        }
    }

    data
}

fn is_enum_before_colon(
    src: &str,
    toks: &[crate::lexer::Token],
    idx: usize,
    enum_names: &std::collections::HashSet<&str>,
) -> bool {
    if idx >= 2 && toks[idx - 2].kind == TokenKind::Ident {
        let s = toks[idx - 2].span.start as usize;
        let e = toks[idx - 2].span.end as usize;
        if let Some(name) = src.get(s..e) {
            return enum_names.contains(name);
        }
    }
    false
}

fn collect_comment_spans(src: &str, out: &mut Vec<(usize, usize, u32, u32)>) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        match bytes[i] {
            b'"' | b'\'' => {
                let q = bytes[i];
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'/' => {
                let start = i;
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                out.push((start, i, ST_COMMENT, 0));
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                let start = i;
                i += 2;
                let mut depth = 1usize;
                while i < len && depth > 0 {
                    if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                out.push((start, i, ST_COMMENT, 0));
            }
            _ => i += 1,
        }
    }
}

fn completion_item(label: &str, kind: i64, detail: Option<String>) -> JsonVal {
    let mut fields = vec![
        ("label".into(), JsonVal::Str(label.to_owned())),
        ("kind".into(), JsonVal::Num(kind)),
    ];
    if let Some(d) = detail {
        fields.push(("detail".into(), JsonVal::Str(d)));
    }
    JsonVal::Obj(fields)
}

fn compute_completions(doc: &AnalyzedDoc, src: &str, byte_off: usize) -> Vec<JsonVal> {
    let before = &src[..byte_off.min(src.len())];
    // Extract partial identifier prefix right before cursor
    let mut prefix_start = before.len();
    let bytes = before.as_bytes();
    while prefix_start > 0 && is_ident_byte(bytes[prefix_start - 1]) {
        prefix_start -= 1;
    }
    let prefix = &before[prefix_start..];
    let pre_ws = before[..prefix_start].trim_end();

    let mut out = Vec::new();

    // 1. `::` completion -> Enum variants or Struct associated functions
    if let Some(lhs_raw) = pre_ws.strip_suffix("::") {
        let lhs = lhs_raw.trim_end();
        let mut s = lhs.len();
        let lb = lhs.as_bytes();
        while s > 0 && is_ident_byte(lb[s - 1]) {
            s -= 1;
        }
        let type_name = &lhs[s..];
        if !type_name.is_empty() {
            for en in &doc.checked.enums {
                if doc.interner.resolve(en.name) == type_name {
                    let mut vars: Vec<_> = en.variants.iter().collect();
                    vars.sort_by_key(|(_, v)| **v);
                    for (&vsym, &val) in vars {
                        let vname = doc.interner.resolve(vsym);
                        if vname.starts_with(prefix) {
                            let detail = if let Some(pty) = en.variant_payloads.get(&vsym) {
                                format!("({}): tag {val}", pty.display())
                            } else {
                                format!("= {val}")
                            };
                            out.push(completion_item(vname, 20, Some(detail)));
                        }
                    }
                    return out;
                }
            }
            for (sidx, st) in doc.checked.structs.iter().enumerate() {
                if st.module != ModuleId(0) && !st.exported {
                    continue;
                }
                if doc.interner.resolve(st.name) == type_name {
                    for (&(si, msym), &fid) in &doc.checked.impl_methods {
                        if si == sidx {
                            let sig = &doc.checked.fn_sigs[fid];
                            if sig.module != ModuleId(0) && !sig.exported {
                                continue;
                            }
                            let mname = doc.interner.resolve(msym);
                            if mname.starts_with(prefix) {
                                out.push(completion_item(
                                    mname,
                                    3,
                                    Some(format!("-> {}", sig.ret_ty.display())),
                                ));
                            }
                        }
                    }
                    return out;
                }
            }
        }
        return out;
    }

    // 2. `.` completion -> MMIO registers/bitfields, Struct fields/methods, Atomics, Namespaces
    if let Some(lhs_raw) = pre_ws.strip_suffix('.') {
        let lhs = lhs_raw.trim_end();
        // Parse dotted identifier chain (e.g. `Uart0` or `Uart0.lsr`)
        let chain = extract_dot_chain(lhs);
        if chain.len() == 2 {
            // `Block.reg.` -> bitfields
            let (blk_name, reg_name) = (chain[0], chain[1]);
            let blk_opt = resolve_mmio_block_for_ident(doc, blk_name);
            if let Some(blk) = blk_opt {
                for reg in &blk.regs {
                    if doc.interner.resolve(reg.name) == reg_name {
                        let mut bfs: Vec<_> = reg.bitfields.iter().collect();
                        bfs.sort_by_key(|(_, bf)| bf.lo);
                        for (&bsym, bf) in bfs {
                            let bname = doc.interner.resolve(bsym);
                            if bname.starts_with(prefix) {
                                let detail = if bf.is_single_bit {
                                    format!("bit {} ({})", bf.lo, access_str(reg.access))
                                } else {
                                    format!(
                                        "bits {}..={} ({})",
                                        bf.lo,
                                        bf.hi,
                                        access_str(reg.access)
                                    )
                                };
                                out.push(completion_item(bname, 5, Some(detail)));
                            }
                        }
                        return out;
                    }
                }
            }
        }
        if let Some(&last_ident) = chain.last() {
            // 2a. MMIO block or handle (`Uart0.` or `u.`) -> registers
            if let Some(blk) = resolve_mmio_block_for_ident(doc, last_ident) {
                for reg in &blk.regs {
                    let rname = doc.interner.resolve(reg.name);
                    if rname.starts_with(prefix) {
                        let detail = format!(
                            "{} {} @ 0x{:02x}",
                            access_str(reg.access),
                            width_str(reg.width),
                            reg.offset
                        );
                        out.push(completion_item(rname, 5, Some(detail)));
                    }
                }
                return out;
            }
            // 2b. Variable / param / static of Struct, @bitfield, or Atomic type
            if let Some(vty) = infer_ident_ty(doc, last_ident) {
                match &vty {
                    Ty::Struct(sidx) => {
                        push_struct_completions(doc, *sidx, prefix, &mut out);
                        return out;
                    }
                    Ty::Ptr { elem, .. } => {
                        if let Ty::Struct(sidx) = elem.as_ref() {
                            push_struct_completions(doc, *sidx, prefix, &mut out);
                            return out;
                        }
                    }
                    Ty::Atomic(ak) => {
                        let mut methods = vec!["load", "store", "swap", "cas"];
                        if ak.is_int() {
                            methods.extend(["add", "sub", "or", "and"]);
                        }
                        for m in methods {
                            if m.starts_with(prefix) {
                                out.push(completion_item(m, 2, Some(ak.display().to_owned())));
                            }
                        }
                        return out;
                    }
                    Ty::Slice { .. } | Ty::Array { .. } => {
                        if "len".starts_with(prefix) {
                            out.push(completion_item("len", 5, Some("usize".into())));
                        }
                        return out;
                    }
                    _ => {}
                }
            }
            // 2c. Direct `reg.` fallback across MMIO blocks
            for blk in &doc.checked.mmio_blocks {
                for reg in &blk.regs {
                    if doc.interner.resolve(reg.name) == last_ident {
                        let mut bfs: Vec<_> = reg.bitfields.iter().collect();
                        bfs.sort_by_key(|(_, bf)| bf.lo);
                        for (&bsym, bf) in bfs {
                            let bname = doc.interner.resolve(bsym);
                            if bname.starts_with(prefix) {
                                let detail = if bf.is_single_bit {
                                    format!("bit {}", bf.lo)
                                } else {
                                    format!("bits {}..={}", bf.lo, bf.hi)
                                };
                                out.push(completion_item(bname, 5, Some(detail)));
                            }
                        }
                        if !out.is_empty() {
                            return out;
                        }
                    }
                }
            }
        }
        return out;
    }

    // 3. Unqualified completion: top-level items + intrinsics + keywords
    for blk in &doc.checked.mmio_blocks {
        if blk.module != ModuleId(0) && !blk.exported {
            continue;
        }
        let name = doc.interner.resolve(blk.name);
        if name.starts_with(prefix) {
            out.push(completion_item(name, 9, Some("mmio".into())));
        }
    }
    for sig in &doc.checked.fn_sigs {
        if sig.module != ModuleId(0) && !sig.exported {
            continue;
        }
        let name = doc.interner.resolve(sig.name);
        if name.starts_with(prefix) {
            out.push(completion_item(
                name,
                3,
                Some(format!("fn -> {}", sig.ret_ty.display())),
            ));
        }
    }
    for st in &doc.checked.structs {
        if st.module != ModuleId(0) && !st.exported {
            continue;
        }
        let name = doc.interner.resolve(st.name);
        if name.starts_with(prefix) {
            out.push(completion_item(name, 22, Some("struct".into())));
        }
    }
    for en in &doc.checked.enums {
        if en.module != ModuleId(0) && !en.exported {
            continue;
        }
        let name = doc.interner.resolve(en.name);
        if name.starts_with(prefix) {
            out.push(completion_item(name, 13, Some("enum".into())));
        }
    }
    for st in &doc.checked.statics {
        if st.module != ModuleId(0) && !st.exported {
            continue;
        }
        let name = doc.interner.resolve(st.name);
        if name.starts_with(prefix) {
            out.push(completion_item(name, 6, Some(st.ty.display())));
        }
    }
    for es in &doc.checked.extern_symbols {
        if es.module != ModuleId(0) && !es.exported {
            continue;
        }
        let name = doc.interner.resolve(es.name);
        if name.starts_with(prefix) {
            out.push(completion_item(
                name,
                21,
                Some("extern symbol: usize".into()),
            ));
        }
    }
    for intrinsic in [
        "size_of",
        "align_of",
        "offset_of",
        "static_assert",
        "clz",
        "ctz",
        "popcnt",
        "bswap",
        "bitrev",
        "rotl",
        "rotr",
        "fence",
        "dmb",
        "dsb",
        "isb",
        "cpu_relax",
        "cpu_wait",
        "tlb_invalidate",
        "tlb_invalidate_addr",
        "dcache_clean",
        "dcache_invalidate",
        "dcache_clean_invalidate",
        "icache_invalidate",
        "assert",
        "assert_eq",
    ] {
        if intrinsic.starts_with(prefix) {
            out.push(completion_item(intrinsic, 3, Some("intrinsic".into())));
        }
    }
    out
}

fn push_struct_completions(doc: &AnalyzedDoc, sidx: usize, prefix: &str, out: &mut Vec<JsonVal>) {
    let st = &doc.checked.structs[sidx];
    let in_own_mod = st.module == ModuleId(0);
    if let Some(bw) = st.bitfield_width {
        let raw_ok = in_own_mod || st.bitfield_exported.values().all(|&exp| exp);
        if raw_ok && "raw".starts_with(prefix) {
            out.push(completion_item("raw", 5, Some(width_str(bw).to_owned())));
        }
        let mut bfs: Vec<_> = st.bitfields.iter().collect();
        bfs.sort_by_key(|(_, bf)| bf.lo);
        for (&bsym, bf) in bfs {
            if !in_own_mod && !st.bitfield_exported.get(&bsym).copied().unwrap_or(false) {
                continue;
            }
            let bname = doc.interner.resolve(bsym);
            if bname.starts_with(prefix) {
                let detail = if bf.is_single_bit {
                    format!("bit {} (bool)", bf.lo)
                } else {
                    format!("bits {}..={} ({})", bf.lo, bf.hi, width_str(bw))
                };
                out.push(completion_item(bname, 5, Some(detail)));
            }
        }
    } else {
        for (i, (fsym, fty)) in st.fields.iter().enumerate() {
            if !in_own_mod && !st.field_exported.get(i).copied().unwrap_or(false) {
                continue;
            }
            let fname = doc.interner.resolve(*fsym);
            if fname.starts_with(prefix) {
                out.push(completion_item(fname, 5, Some(fty.display())));
            }
        }
    }
    for (&(si, msym), &fid) in &doc.checked.impl_methods {
        if si == sidx {
            let sig = &doc.checked.fn_sigs[fid];
            if sig.module != ModuleId(0) && !sig.exported {
                continue;
            }
            let mname = doc.interner.resolve(msym);
            if mname.starts_with(prefix) {
                out.push(completion_item(
                    mname,
                    2,
                    Some(format!("fn -> {}", sig.ret_ty.display())),
                ));
            }
        }
    }
}

fn extract_dot_chain(lhs: &str) -> Vec<&str> {
    let bytes = lhs.as_bytes();
    let mut end = bytes.len();
    let mut parts = Vec::new();
    while end > 0 {
        let mut start = end;
        while start > 0 && is_ident_byte(bytes[start - 1]) {
            start -= 1;
        }
        if start == end {
            break;
        }
        parts.push(&lhs[start..end]);
        let rest = lhs[..start].trim_end();
        if let Some(before_dot) = rest.strip_suffix('.') {
            end = before_dot.trim_end().len();
        } else {
            break;
        }
    }
    parts.reverse();
    parts
}

fn resolve_mmio_block_for_ident<'a>(
    doc: &'a AnalyzedDoc,
    ident: &str,
) -> Option<&'a crate::sema::ResolvedMmio> {
    for blk in &doc.checked.mmio_blocks {
        if doc.interner.resolve(blk.name) == ident {
            return Some(blk);
        }
    }
    if let Some(Ty::MmioHandle(idx)) = infer_ident_ty(doc, ident) {
        return doc.checked.mmio_blocks.get(idx);
    }
    // Check `const Uart0: Uart = Uart @ ...;`
    for item in &doc.ast.items[..doc.checked.orig_item_count] {
        if let Item::Const(c) = item
            && doc.interner.resolve(c.name) == ident
            && let crate::ast::TypeKind::Named(tsym) = doc.ast.ty(c.ty).kind
        {
            let tname = doc.interner.resolve(tsym);
            for blk in &doc.checked.mmio_blocks {
                if doc.interner.resolve(blk.name) == tname {
                    return Some(blk);
                }
            }
        }
    }
    None
}

fn infer_ident_ty(doc: &AnalyzedDoc, ident: &str) -> Option<Ty> {
    for st in &doc.checked.statics {
        if doc.interner.resolve(st.name) == ident {
            return Some(st.ty.clone());
        }
    }
    for sig in &doc.checked.fn_sigs {
        for (psym, pty) in &sig.params {
            if doc.interner.resolve(*psym) == ident {
                return Some(pty.clone());
            }
        }
    }
    // Scan local `let` and destructuring statements
    for (idx, stmt) in doc.ast.stmts.iter().enumerate() {
        match &stmt.kind {
            StmtKind::Let { name, init, .. } if doc.interner.resolve(*name) == ident => {
                let t = &doc.checked.expr_types[init.0 as usize];
                if *t != Ty::Error {
                    return Some(t.clone());
                }
            }
            StmtKind::LetDestructure { .. } => {
                if let Some(destr) = doc
                    .checked
                    .struct_destructures
                    .get(&crate::ast::StmtId(idx as u32))
                {
                    for f in &destr.fields {
                        if let Some((bname, _)) = f.binding
                            && doc.interner.resolve(bname) == ident
                            && f.field_ty != Ty::Error
                        {
                            return Some(f.field_ty.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn span_to_lsp_range(doc: &AnalyzedDoc, span: Span) -> Option<JsonVal> {
    let (_, (sl, sc), (el, ec)) = doc.files.resolve_zero_based_range(span)?;
    Some(lsp_range(sl, sc, el, ec))
}

fn doc_symbol(
    name: &str,
    kind: i64,
    detail: Option<String>,
    range: JsonVal,
    selection_range: JsonVal,
    children: Vec<JsonVal>,
) -> JsonVal {
    let mut fields = vec![
        ("name".into(), JsonVal::Str(name.to_owned())),
        ("kind".into(), JsonVal::Num(kind)),
        ("range".into(), range),
        ("selectionRange".into(), selection_range),
    ];
    if let Some(d) = detail {
        fields.push(("detail".into(), JsonVal::Str(d)));
    }
    if !children.is_empty() {
        fields.push(("children".into(), JsonVal::Arr(children)));
    }
    JsonVal::Obj(fields)
}

fn compute_document_symbols(doc: &AnalyzedDoc, uri: &str) -> Vec<JsonVal> {
    let mut out = Vec::new();
    for (idx, item) in doc.ast.items[..doc.checked.orig_item_count]
        .iter()
        .enumerate()
    {
        if doc.ast.item_modules[idx] != ModuleId(0) {
            continue;
        }
        match item {
            Item::Mmio(m) => {
                let Some(range) = span_to_lsp_range(doc, m.span) else {
                    continue;
                };
                let sel = span_to_lsp_range(doc, m.name_span).unwrap_or_else(|| range.clone());
                let mut children = Vec::new();
                for r in &m.regs {
                    if let Some(rr) = span_to_lsp_range(doc, r.span) {
                        let rsel =
                            span_to_lsp_range(doc, r.name_span).unwrap_or_else(|| rr.clone());
                        children.push(doc_symbol(
                            doc.interner.resolve(r.name),
                            8,
                            Some(format!("{} {}", access_str(r.access), width_str(r.width))),
                            rr,
                            rsel,
                            Vec::new(),
                        ));
                    }
                }
                out.push(doc_symbol(
                    doc.interner.resolve(m.name),
                    11,
                    Some("mmio".into()),
                    range,
                    sel,
                    children,
                ));
            }
            Item::Fn(f) => {
                if let Some(range) = span_to_lsp_range(doc, f.span) {
                    let sel = span_to_lsp_range(doc, f.name_span).unwrap_or_else(|| range.clone());
                    let detail = if f.is_extern {
                        Some("extern fn".into())
                    } else {
                        Some("fn".into())
                    };
                    out.push(doc_symbol(
                        doc.interner.resolve(f.name),
                        12,
                        detail,
                        range,
                        sel,
                        Vec::new(),
                    ));
                }
            }
            Item::Struct(s) => {
                if let Some(range) = span_to_lsp_range(doc, s.span) {
                    let sel = span_to_lsp_range(doc, s.name_span).unwrap_or_else(|| range.clone());
                    let mut children = Vec::new();
                    for fld in &s.fields {
                        if let Some(fr) = span_to_lsp_range(doc, fld.span) {
                            let fsel =
                                span_to_lsp_range(doc, fld.name_span).unwrap_or_else(|| fr.clone());
                            children.push(doc_symbol(
                                doc.interner.resolve(fld.name),
                                8,
                                None,
                                fr,
                                fsel,
                                Vec::new(),
                            ));
                        }
                    }
                    for bf in &s.bitfields {
                        if let Some(br) = span_to_lsp_range(doc, bf.span) {
                            let bsel =
                                span_to_lsp_range(doc, bf.name_span).unwrap_or_else(|| br.clone());
                            children.push(doc_symbol(
                                doc.interner.resolve(bf.name),
                                8,
                                Some(format!("bits {}..={}", bf.lo, bf.hi)),
                                br,
                                bsel,
                                Vec::new(),
                            ));
                        }
                    }
                    out.push(doc_symbol(
                        doc.interner.resolve(s.name),
                        23,
                        Some("struct".into()),
                        range,
                        sel,
                        children,
                    ));
                }
            }
            Item::Enum(e) => {
                if let Some(range) = span_to_lsp_range(doc, e.span) {
                    let sel = span_to_lsp_range(doc, e.name_span).unwrap_or_else(|| range.clone());
                    let mut children = Vec::new();
                    for v in &e.variants {
                        if let Some(vr) = span_to_lsp_range(doc, v.span) {
                            let vsel =
                                span_to_lsp_range(doc, v.name_span).unwrap_or_else(|| vr.clone());
                            children.push(doc_symbol(
                                doc.interner.resolve(v.name),
                                22,
                                None,
                                vr,
                                vsel,
                                Vec::new(),
                            ));
                        }
                    }
                    out.push(doc_symbol(
                        doc.interner.resolve(e.name),
                        10,
                        Some("enum".into()),
                        range,
                        sel,
                        children,
                    ));
                }
            }
            Item::Impl(imp) => {
                if let Some(range) = span_to_lsp_range(doc, imp.span) {
                    let sel =
                        span_to_lsp_range(doc, imp.target_span).unwrap_or_else(|| range.clone());
                    let mut children = Vec::new();
                    for m in &imp.methods {
                        if let Some(mr) = span_to_lsp_range(doc, m.span) {
                            let msel =
                                span_to_lsp_range(doc, m.name_span).unwrap_or_else(|| mr.clone());
                            children.push(doc_symbol(
                                doc.interner.resolve(m.name),
                                6,
                                None,
                                mr,
                                msel,
                                Vec::new(),
                            ));
                        }
                    }
                    out.push(doc_symbol(
                        &format!("impl {}", doc.interner.resolve(imp.target)),
                        3,
                        None,
                        range,
                        sel,
                        children,
                    ));
                }
            }
            Item::Static(st) => {
                if let Some(range) = span_to_lsp_range(doc, st.span) {
                    let sel = span_to_lsp_range(doc, st.name_span).unwrap_or_else(|| range.clone());
                    out.push(doc_symbol(
                        doc.interner.resolve(st.name),
                        13,
                        Some(if st.mutable { "static mut" } else { "static" }.into()),
                        range,
                        sel,
                        Vec::new(),
                    ));
                }
            }
            Item::ExternSymbol(es) => {
                if let Some(range) = span_to_lsp_range(doc, es.span) {
                    let sel = span_to_lsp_range(doc, es.name_span).unwrap_or_else(|| range.clone());
                    out.push(doc_symbol(
                        doc.interner.resolve(es.name),
                        14,
                        Some("extern symbol: usize".into()),
                        range,
                        sel,
                        Vec::new(),
                    ));
                }
            }
            Item::Const(c) => {
                if let Some(range) = span_to_lsp_range(doc, c.span) {
                    let sel = span_to_lsp_range(doc, c.name_span).unwrap_or_else(|| range.clone());
                    out.push(doc_symbol(
                        doc.interner.resolve(c.name),
                        14,
                        Some("const".into()),
                        range,
                        sel,
                        Vec::new(),
                    ));
                }
            }
            Item::TypeAlias(ta) => {
                if let Some(range) = span_to_lsp_range(doc, ta.span) {
                    let sel = span_to_lsp_range(doc, ta.name_span).unwrap_or_else(|| range.clone());
                    out.push(doc_symbol(
                        doc.interner.resolve(ta.name),
                        26,
                        Some("type".into()),
                        range,
                        sel,
                        Vec::new(),
                    ));
                }
            }
            Item::StaticAssert(_) | Item::Import(_) => {}
        }
    }
    let _ = uri;
    out
}

fn compute_references(doc: &AnalyzedDoc, ident: &str) -> Vec<JsonVal> {
    let mut locs = Vec::new();
    for (file_uri, fsrc, line_starts, _) in doc.files.iter_files_with_lines() {
        let mut dummy_diags = Diagnostics::new();
        let toks = lex_with_offset(fsrc, 0, &mut dummy_diags);
        for tok in toks {
            if tok.kind == TokenKind::Ident
                && let Some(slice) = fsrc.get(tok.span.start as usize..tok.span.end as usize)
                && slice == ident
            {
                let (sl, sc) =
                    offset_to_line_col_indexed(line_starts, fsrc.len(), tok.span.start as usize);
                let (el, ec) =
                    offset_to_line_col_indexed(line_starts, fsrc.len(), tok.span.end as usize);
                locs.push(JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(file_uri.to_owned())),
                    ("range".into(), lsp_range(sl, sc, el, ec)),
                ]));
            }
        }
    }
    locs
}

fn compute_inlay_hints(doc: &AnalyzedDoc, uri: &str) -> Vec<JsonVal> {
    let mut hints = Vec::new();

    // Load `.stack_sizes` frame bytes from a built ELF if available in `.mantle/build/`
    let frame_sizes: HashMap<String, u64> = load_project_frame_sizes(doc, uri).unwrap_or_default();

    // 1. MMIO register absolute address hints + function .stack_sizes + untyped `let` hints
    for (idx, item) in doc.ast.items[..doc.checked.orig_item_count]
        .iter()
        .enumerate()
    {
        if doc.ast.item_modules[idx] != ModuleId(0) {
            continue;
        }
        match item {
            Item::Mmio(m) => {
                if let Some(blk) = doc.checked.mmio_blocks.iter().find(|b| b.name == m.name)
                    && let Some(base) = blk.base_addr
                {
                    for (r_ast, r_res) in m.regs.iter().zip(blk.regs.iter()) {
                        if let Some((fname, _, (el, ec))) =
                            doc.files.resolve_zero_based_range(r_ast.name_span)
                            && fname == uri
                        {
                            hints.push(inlay_hint(
                                el,
                                ec,
                                &format!(" /* 0x{:08x} */", base.wrapping_add(r_res.offset)),
                                1,
                            ));
                        }
                    }
                }
            }
            Item::Fn(f) => {
                if let Some(&fid) = doc.checked.item_fn_ids.get(&idx) {
                    let sig = &doc.checked.fn_sigs[fid];
                    let link_name = &sig.link_name;
                    if let Some(&sz) = frame_sizes.get(link_name)
                        && let Some((fname, _, (el, ec))) =
                            doc.files.resolve_zero_based_range(f.name_span)
                        && fname == uri
                    {
                        let label = if let Some(budget) = sig.meta.task_stack_budget {
                            format!(" /* stack: {sz} / {budget} B */")
                        } else {
                            format!(" /* stack: {sz} B */")
                        };
                        hints.push(inlay_hint(el, ec, &label, 2));
                    }
                }
                collect_let_inlay_hints(doc, uri, &f.body, &mut hints);
            }
            Item::Impl(imp) => {
                for (m_idx, m) in imp.methods.iter().enumerate() {
                    if let Some(&fid) = doc.checked.item_impl_fn_ids.get(&(idx, m_idx)) {
                        let link_name = &doc.checked.fn_sigs[fid].link_name;
                        if let Some(&sz) = frame_sizes.get(link_name)
                            && let Some((fname, _, (el, ec))) =
                                doc.files.resolve_zero_based_range(m.name_span)
                            && fname == uri
                        {
                            hints.push(inlay_hint(el, ec, &format!(" /* stack: {sz} B */"), 2));
                        }
                    }
                    collect_let_inlay_hints(doc, uri, &m.body, &mut hints);
                }
            }
            _ => {}
        }
    }
    hints
}

fn collect_let_inlay_hints(
    doc: &AnalyzedDoc,
    uri: &str,
    stmts: &[StmtId],
    hints: &mut Vec<JsonVal>,
) {
    for &sid in stmts {
        match &doc.ast.stmt(sid).kind {
            StmtKind::Let {
                name_span,
                ty: None,
                init,
                ..
            } => {
                let inferred = &doc.checked.expr_types[init.0 as usize];
                if *inferred != Ty::Error
                    && let Some((fname, _, (el, ec))) =
                        doc.files.resolve_zero_based_range(*name_span)
                    && fname == uri
                {
                    let ty_label = format_ty_for_hint(doc, inferred);
                    hints.push(inlay_hint(el, ec, &format!(": {ty_label}"), 1));
                }
            }
            StmtKind::If {
                then_body,
                else_body,
                ..
            } => {
                collect_let_inlay_hints(doc, uri, then_body, hints);
                if let Some(eb) = else_body {
                    collect_let_inlay_hints(doc, uri, eb, hints);
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::For { body, .. }
            | StmtKind::ForRange { body, .. }
            | StmtKind::Loop { body }
            | StmtKind::Critical { body }
            | StmtKind::EffectScope { body, .. }
            | StmtKind::Defer { body } => {
                collect_let_inlay_hints(doc, uri, body, hints);
            }
            StmtKind::Match { arms, .. } => {
                for arm in arms {
                    if let crate::ast::MatchBody::Block { stmts, .. } = &arm.body {
                        collect_let_inlay_hints(doc, uri, stmts, hints);
                    }
                }
            }
            _ => {}
        }
    }
}

fn format_ty_for_hint(doc: &AnalyzedDoc, ty: &Ty) -> String {
    match ty {
        Ty::Struct(id) => doc
            .interner
            .resolve(doc.checked.structs[*id].name)
            .to_owned(),
        Ty::Enum(id) => doc.interner.resolve(doc.checked.enums[*id].name).to_owned(),
        Ty::MmioHandle(id) => doc
            .interner
            .resolve(doc.checked.mmio_blocks[*id].name)
            .to_owned(),
        Ty::IntLit => "u64".into(),
        Ty::FloatLit => "f64".into(),
        other => other.display(),
    }
}

fn load_project_frame_sizes(doc: &AnalyzedDoc, uri: &str) -> Option<HashMap<String, u64>> {
    let build_dir = if let Some(ref root) = doc.project_root {
        root.join(".mantle/build")
    } else {
        let p = uri_to_path(uri)?;
        p.parent()?.join(".mantle/build")
    };
    let entries = std::fs::read_dir(build_dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) == Some("elf")
            && let Ok(bytes) = std::fs::read(&p)
            && let Some(frames) = read_elf_frame_sizes(&bytes)
        {
            return Some(frames);
        }
    }
    None
}

fn inlay_hint(line: usize, character: usize, label: &str, kind: i64) -> JsonVal {
    JsonVal::Obj(vec![
        (
            "position".into(),
            JsonVal::Obj(vec![
                ("line".into(), JsonVal::Num(line as i64)),
                ("character".into(), JsonVal::Num(character as i64)),
            ]),
        ),
        ("label".into(), JsonVal::Str(label.to_owned())),
        ("kind".into(), JsonVal::Num(kind)),
    ])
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
            if let Some(budget) = sig.meta.task_stack_budget {
                attrs.push(format!("@task(stack = {budget})"));
            }
            if sig.meta.is_alloc {
                attrs.push("@alloc".to_owned());
            } else if sig.meta.explicit_no_alloc && !sig.meta.is_irq && !sig.meta.effects.irq_safe {
                attrs.push("@no_alloc".to_owned());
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
            if !sig.meta.custom_effects.is_empty() {
                let tags: Vec<&str> = sig.meta.custom_effects.iter().map(String::as_str).collect();
                attrs.push(format!("@effect({})", tags.join(", ")));
            }
            if !sig.meta.custom_forbids.is_empty() {
                let tags: Vec<&str> = sig.meta.custom_forbids.iter().map(String::as_str).collect();
                attrs.push(format!("@forbid({})", tags.join(", ")));
            }
            if !sig.meta.custom_requires.is_empty() {
                let tags: Vec<&str> = sig
                    .meta
                    .custom_requires
                    .iter()
                    .map(String::as_str)
                    .collect();
                attrs.push(format!("@requires({})", tags.join(", ")));
            }
            if !sig.meta.custom_provides.is_empty() {
                let tags: Vec<&str> = sig
                    .meta
                    .custom_provides
                    .iter()
                    .map(String::as_str)
                    .collect();
                attrs.push(format!("@provides({})", tags.join(", ")));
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
    for item in &doc.ast.items[..doc.checked.orig_item_count] {
        match item {
            Item::Struct(s) if doc.interner.resolve(s.name) == ident => {
                let ast_linear = s
                    .attrs
                    .iter()
                    .any(|a| matches!(a.kind, crate::ast::AttrKind::Linear));
                if let Some(st) = doc
                    .checked
                    .structs
                    .iter()
                    .find(|st| doc.interner.resolve(st.name) == ident)
                {
                    let mut attrs_prefix = String::new();
                    if st.linear || ast_linear {
                        attrs_prefix.push_str("@linear\n");
                    }
                    if st.packed {
                        attrs_prefix.push_str("@packed\n");
                    }
                    if st.transparent {
                        attrs_prefix.push_str("@transparent\n");
                    }
                    if let Some(e) = st.endian {
                        attrs_prefix.push_str(e.attr_name());
                        attrs_prefix.push('\n');
                    }
                    if let Some(al) = st.align {
                        attrs_prefix.push_str(&format!("@align({al})\n"));
                    }
                    if let Some(bw) = st.bitfield_width {
                        let mut body = format!(
                            "```mantle\n{attrs_prefix}@bitfield({})\nstruct {ident} {{ /* {} bitfields */ }}\n```",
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
                            body.push_str(&format!(
                                "\n- `{}`: `{range}`",
                                doc.interner.resolve(sym)
                            ));
                        }
                        return Some(body);
                    }
                    let note = if st.linear || ast_linear {
                        "\nLinear move-only handle: must be consumed exactly once on every exit path."
                    } else {
                        ""
                    };
                    return Some(format!(
                        "```mantle\n{attrs_prefix}struct {ident} {{ /* {} fields */ }}\n```{note}",
                        s.fields.len()
                    ));
                }
                let lin_prefix = if ast_linear { "@linear\n" } else { "" };
                let note = if ast_linear {
                    "\nLinear move-only handle: must be consumed exactly once on every exit path."
                } else {
                    ""
                };
                return Some(format!(
                    "```mantle\n{lin_prefix}struct {ident} {{ /* {} fields */ }}\n```{note}",
                    s.fields.len()
                ));
            }
            Item::Enum(e) if doc.interner.resolve(e.name) == ident => {
                let is_linear = e
                    .attrs
                    .iter()
                    .any(|a| matches!(a.kind, crate::ast::AttrKind::Linear))
                    || doc
                        .checked
                        .enums
                        .iter()
                        .any(|en| doc.interner.resolve(en.name) == ident && en.linear);
                let lin_prefix = if is_linear { "@linear\n" } else { "" };
                let note = if is_linear {
                    "\nLinear move-only enum: must be consumed exactly once on every exit path."
                } else {
                    ""
                };
                return Some(format!(
                    "```mantle\n{lin_prefix}enum {ident} {{ /* {} variants */ }}\n```{note}",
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
        for item in &doc.ast.items[..doc.checked.orig_item_count] {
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
    for item in &doc.ast.items[..doc.checked.orig_item_count] {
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
    let raw = uri.strip_prefix("file://")?;
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            decoded.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    let s = String::from_utf8(decoded).ok()?;
    // Handle Windows file URIs like `file:///c%3A/Users/...` -> `c:/Users/...`
    let normalized = if s.len() >= 3
        && s.as_bytes()[0] == b'/'
        && s.as_bytes()[1].is_ascii_alphabetic()
        && s.as_bytes()[2] == b':'
    {
        &s[1..]
    } else {
        &s
    };
    Some(PathBuf::from(normalized))
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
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

#[cfg(test)]
mod tests {
    use super::uri_to_path;
    use std::path::PathBuf;

    #[test]
    fn uri_to_path_decodes_unix_percent_escapes() {
        assert_eq!(
            uri_to_path("file:///tmp/my%20project/src/main.mantle"),
            Some(PathBuf::from("/tmp/my project/src/main.mantle"))
        );
        assert_eq!(
            uri_to_path("file:///home/dev/proj%231/a%2bb%25c/caf%C3%A9.mantle"),
            Some(PathBuf::from("/home/dev/proj#1/a+b%c/café.mantle"))
        );
        assert_eq!(
            uri_to_path("file:///tmp/100%25_%ZZ.mantle"),
            Some(PathBuf::from("/tmp/100%_%ZZ.mantle"))
        );
    }

    #[test]
    fn uri_to_path_normalizes_windows_drive_uris() {
        assert_eq!(
            uri_to_path("file:///c%3A/Users/dev/my%20repo/src/main.mantle"),
            Some(PathBuf::from("c:/Users/dev/my repo/src/main.mantle"))
        );
        assert_eq!(
            uri_to_path("file:///D%3a/work/hello.mantle"),
            Some(PathBuf::from("D:/work/hello.mantle"))
        );
        assert_eq!(
            uri_to_path("file:///C:/work/main.mantle"),
            Some(PathBuf::from("C:/work/main.mantle"))
        );
    }

    #[test]
    fn uri_to_path_rejects_non_file_and_invalid_utf8_uris() {
        assert_eq!(uri_to_path("untitled:Untitled-1"), None);
        assert_eq!(uri_to_path("file:///tmp/%FF.mantle"), None);
    }
}
