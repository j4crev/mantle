use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    pub const fn merge(self, other: Span) -> Span {
        let start = if self.start < other.start {
            self.start
        } else {
            other.start
        };
        let end = if self.end > other.end {
            self.end
        } else {
            other.end
        };
        Span { start, end }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
    pub span: Span,
    pub note: Option<String>,
}

impl Diagnostic {
    pub fn error(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            code,
            message: message.into(),
            span,
            note: None,
        }
    }

    pub fn warning(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            code,
            message: message.into(),
            span,
            note: None,
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn render(&self, filename: &str, src: &str) -> String {
        let (line, col, line_start, line_end) = line_col(src, self.span.start as usize);
        self.render_with_loc(filename, src, line, col, line_start, line_end)
    }

    fn render_with_loc(
        &self,
        filename: &str,
        src: &str,
        line: usize,
        col: usize,
        line_start: usize,
        line_end: usize,
    ) -> String {
        let mut out = String::new();
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        out.push_str(&format!(
            "{sev}[{}]: {}\n  --> {}:{}:{}\n",
            self.code, self.message, filename, line, col
        ));

        let line_text = &src[line_start..line_end];
        let gutter = format!("{line}");
        let pad = " ".repeat(gutter.len());
        out.push_str(&format!("{pad} |\n"));
        out.push_str(&format!("{gutter} | {line_text}\n"));

        let start_in_line = (self.span.start as usize)
            .saturating_sub(line_start)
            .min(line_text.len());
        let end_in_line = (self.span.end as usize)
            .saturating_sub(line_start)
            .clamp(start_in_line, line_text.len());
        let caret_len = (end_in_line - start_in_line).max(1);
        out.push_str(&format!(
            "{pad} | {}{}\n",
            " ".repeat(start_in_line),
            "^".repeat(caret_len)
        ));

        if let Some(note) = &self.note {
            out.push_str(&format!("{pad} = note: {note}\n"));
        }
        out
    }
}

#[derive(Debug, Default, Clone)]
pub struct Diagnostics {
    items: Vec<Diagnostic>,
}

impl Diagnostics {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn push(&mut self, diag: Diagnostic) {
        self.items.push(diag);
    }

    pub fn error(&mut self, code: &'static str, span: Span, message: impl Into<String>) {
        self.items.push(Diagnostic::error(code, span, message));
    }

    pub fn warning(&mut self, code: &'static str, span: Span, message: impl Into<String>) {
        self.items.push(Diagnostic::warning(code, span, message));
    }

    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Error)
    }

    pub fn has_warnings(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Warning)
    }

    pub fn items(&self) -> &[Diagnostic] {
        &self.items
    }

    pub fn extend(&mut self, other: Diagnostics) {
        self.items.extend(other.items);
    }

    pub fn render_all(&self, filename: &str, src: &str) -> String {
        let mut out = String::new();
        for diag in &self.items {
            out.push_str(&diag.render(filename, src));
        }
        out
    }

    pub fn render_all_with_files(&self, files: &FileMap) -> String {
        let mut out = String::new();
        for diag in &self.items {
            if let Some((entry, local_span)) = files.resolve_entry(diag.span) {
                let mut local = diag.clone();
                local.span = local_span;
                let (line, col, line_start, line_end) =
                    entry.line_col_one_based(local_span.start as usize);
                out.push_str(&local.render_with_loc(
                    &entry.name,
                    &entry.src,
                    line,
                    col,
                    line_start,
                    line_end,
                ));
            } else {
                out.push_str(&format!("error[{}]: {}\n", diag.code, diag.message));
            }
        }
        out
    }
}

/// 0-based `(file_name, (start_line, start_col), (end_line, end_col))` range.
pub type ZeroBasedFileRange<'a> = (&'a str, (usize, usize), (usize, usize));

/// Maps concatenated global `Span` byte offsets back to per-file names and local spans.
#[derive(Debug, Default)]
pub struct FileMap {
    files: Vec<FileEntry>,
    next_offset: u32,
}

#[derive(Debug)]
struct FileEntry {
    name: String,
    src: String,
    base: u32,
    line_starts: Vec<u32>,
}

impl FileEntry {
    fn offset_to_line_col_zero(&self, offset: usize) -> (usize, usize) {
        offset_to_line_col_indexed(&self.line_starts, self.src.len(), offset)
    }

    fn line_col_one_based(&self, offset: usize) -> (usize, usize, usize, usize) {
        let clamped = offset.min(self.src.len());
        let line_idx = self
            .line_starts
            .partition_point(|&s| (s as usize) <= clamped)
            .saturating_sub(1);
        let line_start = self.line_starts[line_idx] as usize;
        let raw_end = if line_idx + 1 < self.line_starts.len() {
            (self.line_starts[line_idx + 1] as usize).saturating_sub(1)
        } else {
            self.src.len()
        };
        let line_end = if raw_end > line_start && self.src.as_bytes()[raw_end - 1] == b'\r' {
            raw_end - 1
        } else {
            raw_end
        };
        (line_idx + 1, clamped - line_start + 1, line_start, line_end)
    }
}

/// Converts a byte offset into a 0-based `(line, col)` using a precomputed `line_starts` index (`O(log L)`).
pub fn offset_to_line_col_indexed(
    line_starts: &[u32],
    src_len: usize,
    offset: usize,
) -> (usize, usize) {
    let clamped = offset.min(src_len);
    let line_idx = line_starts
        .partition_point(|&s| (s as usize) <= clamped)
        .saturating_sub(1);
    let line_start = line_starts.get(line_idx).copied().unwrap_or(0) as usize;
    (line_idx, clamped - line_start)
}

impl FileMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_file(&mut self, name: impl Into<String>, src: String) -> u32 {
        let base = self.next_offset;
        self.next_offset = self
            .next_offset
            .saturating_add(src.len() as u32)
            .saturating_add(1);
        let mut line_starts = vec![0u32];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push((i + 1) as u32);
            }
        }
        self.files.push(FileEntry {
            name: name.into(),
            src,
            base,
            line_starts,
        });
        base
    }

    fn resolve_entry(&self, span: Span) -> Option<(&FileEntry, Span)> {
        if self.files.is_empty() {
            return None;
        }
        let idx = self
            .files
            .partition_point(|f| f.base <= span.start)
            .checked_sub(1)?;
        let f = &self.files[idx];
        let local_start = span.start - f.base;
        let local_end = span.end.saturating_sub(f.base);
        Some((f, Span::new(local_start, local_end)))
    }

    pub fn resolve(&self, span: Span) -> Option<(&str, &str, Span)> {
        let (f, local) = self.resolve_entry(span)?;
        Some((&f.name, &f.src, local))
    }

    pub fn resolve_line_col(&self, span: Span) -> Option<(&str, usize, usize)> {
        let (f, local) = self.resolve_entry(span)?;
        let (line0, col0) = f.offset_to_line_col_zero(local.start as usize);
        Some((&f.name, line0 + 1, col0 + 1))
    }

    /// Resolves `span` to `(file_name, (start_line0, start_col0), (end_line0, end_col0))` in `O(log L)`.
    pub fn resolve_zero_based_range(&self, span: Span) -> Option<ZeroBasedFileRange<'_>> {
        let (f, local) = self.resolve_entry(span)?;
        let start = f.offset_to_line_col_zero(local.start as usize);
        let end = f.offset_to_line_col_zero(local.end as usize);
        Some((&f.name, start, end))
    }

    pub fn primary_filename(&self) -> Option<&str> {
        self.files.first().map(|f| f.name.as_str())
    }

    pub fn iter_files(&self) -> impl Iterator<Item = (&str, &str, u32)> {
        self.files
            .iter()
            .map(|f| (f.name.as_str(), f.src.as_str(), f.base))
    }

    pub fn iter_files_with_lines(&self) -> impl Iterator<Item = (&str, &str, &[u32], u32)> {
        self.files.iter().map(|f| {
            (
                f.name.as_str(),
                f.src.as_str(),
                f.line_starts.as_slice(),
                f.base,
            )
        })
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

fn line_col(src: &str, offset: usize) -> (usize, usize, usize, usize) {
    let clamped = offset.min(src.len());
    let mut line = 1usize;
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
    let col = clamped - line_start + 1;
    let line_end = src[line_start..]
        .find('\n')
        .map(|rel| line_start + rel)
        .unwrap_or(src.len());
    let line_end = if line_end > line_start && src.as_bytes()[line_end - 1] == b'\r' {
        line_end - 1
    } else {
        line_end
    };
    (line, col, line_start, line_end)
}
