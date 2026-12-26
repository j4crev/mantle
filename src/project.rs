use std::fs;
use std::path::{Path, PathBuf};

use crate::driver::{CompileOptions, OptLevel};
use crate::layout::BoardProfile;
use crate::objfmt::OutputFormat;

#[derive(Debug, Clone)]
pub struct ProjectManifest {
    pub root_dir: PathBuf,
    pub name: String,
    pub entry: PathBuf,
    pub board: BoardProfile,
    pub opt: OptLevel,
    pub format: OutputFormat,
    pub linker_script: Option<PathBuf>,
    pub extra_objects: Vec<PathBuf>,
}

/// Loads and parses a `mantle.toml` manifest file (zero external dependencies).
pub fn load_manifest(manifest_path: &Path) -> Result<ProjectManifest, String> {
    let raw = fs::read_to_string(manifest_path)
        .map_err(|e| format!("failed to read '{}': {e}", manifest_path.display()))?;
    let root_dir = manifest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let mut name = String::from("mantle_app");
    let mut entry_rel = String::from("src/main.mantle");
    let mut board = BoardProfile::riscv64_qemu_virt();
    let mut opt = OptLevel::O2;
    let mut format = OutputFormat::Elf;
    let mut flash_origin_override: Option<u64> = None;
    let mut flash_length_override: Option<u64> = None;
    let mut ram_origin_override: Option<u64> = None;
    let mut ram_length_override: Option<u64> = None;
    let mut stack_override: Option<u64> = None;
    let mut linker_script: Option<PathBuf> = None;
    let mut extra_objects: Vec<PathBuf> = Vec::new();

    let mut section = String::new();
    for (idx, raw_line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_owned();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(format!(
                "{}:{}: expected 'key = value'",
                manifest_path.display(),
                line_no
            ));
        };
        let key = k.trim();
        let val = v.trim();

        match (section.as_str(), key) {
            ("package", "name") => name = parse_toml_string(val, manifest_path, line_no)?,
            ("package", "entry") => entry_rel = parse_toml_string(val, manifest_path, line_no)?,
            ("target", "board") => {
                let bname = parse_toml_string(val, manifest_path, line_no)?;
                board = BoardProfile::from_name(&bname).ok_or_else(|| {
                    format!(
                        "{}:{}: unknown board '{bname}'",
                        manifest_path.display(),
                        line_no
                    )
                })?;
            }
            ("target", "opt") => {
                let o = parse_toml_string(val, manifest_path, line_no)?;
                opt = OptLevel::parse(&o).ok_or_else(|| {
                    format!(
                        "{}:{}: invalid opt level '{o}' (expected '0', '2', or 'z')",
                        manifest_path.display(),
                        line_no
                    )
                })?;
            }
            ("target", "format") => {
                let f = parse_toml_string(val, manifest_path, line_no)?;
                format = OutputFormat::parse(&f).ok_or_else(|| {
                    format!(
                        "{}:{}: invalid format '{f}' (expected 'elf', 'bin', or 'hex')",
                        manifest_path.display(),
                        line_no
                    )
                })?;
            }
            ("memory", "flash") => {
                let (orig, len) = parse_region_table(val, "flash", manifest_path, line_no)?;
                if let Some(o) = orig {
                    flash_origin_override = Some(o);
                }
                if let Some(l) = len {
                    flash_length_override = Some(l);
                }
            }
            ("memory", "ram") => {
                let (orig, len) = parse_region_table(val, "ram", manifest_path, line_no)?;
                if let Some(o) = orig {
                    ram_origin_override = Some(o);
                }
                if let Some(l) = len {
                    ram_length_override = Some(l);
                }
            }
            ("memory", "stack") => {
                stack_override = Some(parse_size_or_int(val, manifest_path, line_no)?);
            }
            ("memory", "linker_script") => {
                let rel = parse_toml_string(val, manifest_path, line_no)?;
                linker_script = Some(root_dir.join(rel));
            }
            ("build" | "target", "extra_objects" | "libs") => {
                let items = parse_toml_string_array(val, manifest_path, line_no)?;
                for rel in items {
                    extra_objects.push(root_dir.join(rel));
                }
            }
            _ => {
                return Err(format!(
                    "{}:{}: unknown config key '[{section}].{key}'",
                    manifest_path.display(),
                    line_no
                ));
            }
        }
    }

    if let Some(orig) = flash_origin_override {
        board.flash_origin = Some(orig);
    }
    if let Some(len) = flash_length_override {
        board.flash_length = Some(len);
    }
    if board.flash_origin.is_some() != board.flash_length.is_some() {
        return Err(format!(
            "{}: memory.flash requires both 'origin' and 'length'",
            manifest_path.display()
        ));
    }
    if let Some(orig) = ram_origin_override {
        board.ram_origin = orig;
    }
    if let Some(len) = ram_length_override {
        board.ram_length = len;
    }
    if let Some(stk) = stack_override {
        if stk == 0 {
            return Err(format!(
                "{}: memory.stack must be greater than 0",
                manifest_path.display()
            ));
        }
        board.stack_size = stk;
    }

    Ok(ProjectManifest {
        entry: root_dir.join(entry_rel),
        root_dir,
        name,
        board,
        opt,
        format,
        linker_script,
        extra_objects,
    })
}

impl ProjectManifest {
    pub fn to_compile_options(&self) -> CompileOptions {
        CompileOptions {
            board: self.board.clone(),
            opt: self.opt,
            format: self.format,
            emit_ll: false,
            emit_ld: false,
            debug_info: false,
            output: None,
            build_dir: self.root_dir.join(".mantle/build"),
            linker_script: self.linker_script.clone(),
            extra_objects: self.extra_objects.clone(),
        }
    }
}

fn parse_region_table(
    val: &str,
    field: &str,
    manifest_path: &Path,
    line_no: usize,
) -> Result<(Option<u64>, Option<u64>), String> {
    let inner = val
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or_else(|| {
            format!(
                "{}:{}: expected inline table for '{field} = {{ origin = ..., length = ... }}'",
                manifest_path.display(),
                line_no
            )
        })?;
    let mut origin = None;
    let mut length = None;
    for part in inner.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((ik, iv)) = part.split_once('=') else {
            return Err(format!(
                "{}:{}: malformed inline table entry '{part}'",
                manifest_path.display(),
                line_no
            ));
        };
        match ik.trim() {
            "origin" => {
                origin = Some(parse_size_or_int(iv.trim(), manifest_path, line_no)?);
            }
            "length" => {
                length = Some(parse_size_or_int(iv.trim(), manifest_path, line_no)?);
            }
            other => {
                return Err(format!(
                    "{}:{}: unknown key '{other}' in memory.{field}",
                    manifest_path.display(),
                    line_no
                ));
            }
        }
    }
    Ok((origin, length))
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_quotes = !in_quotes,
            b'#' if !in_quotes => return &line[..i],
            _ => {}
        }
        i += 1;
    }
    line
}

fn parse_toml_string(val: &str, path: &Path, line_no: usize) -> Result<String, String> {
    let inner = val
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| format!("{}:{}: expected quoted string", path.display(), line_no))?;
    Ok(inner.to_owned())
}

fn parse_toml_string_array(val: &str, path: &Path, line_no: usize) -> Result<Vec<String>, String> {
    let inner = val
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| {
            format!(
                "{}:{}: expected string array '[...]'",
                path.display(),
                line_no
            )
        })?;
    let mut out = Vec::new();
    for part in inner.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        out.push(parse_toml_string(p, path, line_no)?);
    }
    Ok(out)
}

pub fn parse_size_or_int(val: &str, path: &Path, line_no: usize) -> Result<u64, String> {
    let unquoted = val
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(val);
    let cleaned: String = unquoted.chars().filter(|&c| c != '_').collect();
    if let Some(hex) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        return u64::from_str_radix(hex, 16).map_err(|_| {
            format!(
                "{}:{}: invalid hex integer '{val}'",
                path.display(),
                line_no
            )
        });
    }
    let (num_str, mult) = if let Some(s) = cleaned
        .strip_suffix("KiB")
        .or_else(|| cleaned.strip_suffix('K'))
        .or_else(|| cleaned.strip_suffix('k'))
    {
        (s, 1024u64)
    } else if let Some(s) = cleaned
        .strip_suffix("MiB")
        .or_else(|| cleaned.strip_suffix('M'))
        .or_else(|| cleaned.strip_suffix('m'))
    {
        (s, 1024u64 * 1024)
    } else if let Some(s) = cleaned
        .strip_suffix("GiB")
        .or_else(|| cleaned.strip_suffix('G'))
        .or_else(|| cleaned.strip_suffix('g'))
    {
        (s, 1024u64 * 1024 * 1024)
    } else if let Some(s) = cleaned.strip_suffix('B') {
        (s, 1u64)
    } else {
        (cleaned.as_str(), 1u64)
    };
    let base: u64 = num_str.parse().map_err(|_| {
        format!(
            "{}:{}: invalid size/integer '{val}'",
            path.display(),
            line_no
        )
    })?;
    base.checked_mul(mult)
        .ok_or_else(|| format!("{}:{}: size '{val}' overflows u64", path.display(), line_no))
}
