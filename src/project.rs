use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::driver::{CompileOptions, OptLevel};
use crate::layout::{BoardProfile, MemoryRegion, PrivilegeMode};
use crate::objfmt::OutputFormat;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencySpec {
    Path(PathBuf),
    Git { url: String, rev: String },
}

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
    pub dependencies: BTreeMap<String, DependencySpec>,
    pub package_roots: HashMap<String, PathBuf>,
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
    let mut triple_override: Option<String> = None;
    let mut ptr_bits_override: Option<u8> = None;
    let mut has_fpu_override: Option<bool> = None;
    let mut smp_override: Option<bool> = None;
    let mut privilege_override: Option<PrivilegeMode> = None;
    let mut march_override: Option<Option<String>> = None;
    let mut mcpu_override: Option<Option<String>> = None;
    let mut mabi_override: Option<Option<String>> = None;
    let mut mcmodel_override: Option<Option<String>> = None;
    let mut output_arch_override: Option<String> = None;
    let mut clang_flags_override: Option<Vec<String>> = None;
    let mut irq_hw_frame_override: Option<u64> = None;
    let mut runner_override: Option<Vec<String>> = None;
    let mut flash_origin_override: Option<u64> = None;
    let mut flash_length_override: Option<u64> = None;
    let mut ram_origin_override: Option<u64> = None;
    let mut ram_length_override: Option<u64> = None;
    struct RegionBuilder {
        name: String,
        origin: Option<u64>,
        length: Option<u64>,
        perms: String,
        noload: bool,
        sections: Vec<String>,
    }
    let mut stack_override: Option<u64> = None;
    let mut extra_region_builders: Vec<RegionBuilder> = Vec::new();
    let mut linker_script: Option<PathBuf> = None;
    let mut extra_objects: Vec<PathBuf> = Vec::new();
    let mut dependencies: BTreeMap<String, DependencySpec> = BTreeMap::new();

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
            ("target", "triple") => {
                triple_override = Some(parse_toml_string(val, manifest_path, line_no)?);
            }
            ("target", "ptr_bits") => {
                let bits = parse_size_or_int(val, manifest_path, line_no)?;
                if bits != 32 && bits != 64 {
                    return Err(format!(
                        "{}:{}: target.ptr_bits must be 32 or 64",
                        manifest_path.display(),
                        line_no
                    ));
                }
                ptr_bits_override = Some(bits as u8);
            }
            ("target", "has_fpu") => {
                has_fpu_override = Some(match val {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(format!(
                            "{}:{}: target.has_fpu must be 'true' or 'false'",
                            manifest_path.display(),
                            line_no
                        ));
                    }
                });
            }
            ("target", "smp") => {
                smp_override = Some(match val {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(format!(
                            "{}:{}: target.smp must be 'true' or 'false'",
                            manifest_path.display(),
                            line_no
                        ));
                    }
                });
            }
            ("target", "privilege") => {
                let p = parse_toml_string(val, manifest_path, line_no)?;
                let mode = PrivilegeMode::parse(&p).ok_or_else(|| {
                    format!(
                        "{}:{}: invalid target.privilege '{p}' (expected 'machine', 'supervisor', 'el1', 'el2', or 'default')",
                        manifest_path.display(),
                        line_no
                    )
                })?;
                privilege_override = Some(mode);
            }
            ("target", "march") => {
                let s = parse_toml_string(val, manifest_path, line_no)?;
                march_override = Some((!s.is_empty()).then_some(s));
            }
            ("target", "mcpu") => {
                let s = parse_toml_string(val, manifest_path, line_no)?;
                mcpu_override = Some((!s.is_empty()).then_some(s));
            }
            ("target", "mabi") => {
                let s = parse_toml_string(val, manifest_path, line_no)?;
                mabi_override = Some((!s.is_empty()).then_some(s));
            }
            ("target", "mcmodel") => {
                let s = parse_toml_string(val, manifest_path, line_no)?;
                mcmodel_override = Some((!s.is_empty()).then_some(s));
            }
            ("target", "output_arch") => {
                output_arch_override = Some(parse_toml_string(val, manifest_path, line_no)?);
            }
            ("target", "clang_flags") => {
                clang_flags_override = Some(parse_toml_string_array(val, manifest_path, line_no)?);
            }
            ("target", "irq_hw_frame_bytes") => {
                irq_hw_frame_override = Some(parse_size_or_int(val, manifest_path, line_no)?);
            }
            ("target", "runner") => {
                if val.starts_with('[') {
                    let parts = parse_toml_string_array(val, manifest_path, line_no)?;
                    if parts.is_empty() {
                        return Err(format!(
                            "{}:{}: target.runner cannot be empty",
                            manifest_path.display(),
                            line_no
                        ));
                    }
                    runner_override = Some(parts);
                } else {
                    let cmd = parse_toml_string(val, manifest_path, line_no)?;
                    let parts: Vec<String> = cmd.split_whitespace().map(|s| s.to_owned()).collect();
                    if parts.is_empty() {
                        return Err(format!(
                            "{}:{}: target.runner cannot be empty",
                            manifest_path.display(),
                            line_no
                        ));
                    }
                    runner_override = Some(parts);
                }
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
            ("dependencies", dep_name) => {
                validate_dep_name(dep_name, manifest_path, line_no)?;
                let spec = parse_dependency_spec(val, &root_dir, manifest_path, line_no)?;
                dependencies.insert(dep_name.to_owned(), spec);
            }
            ("memory", custom_name) if val.starts_with('{') => {
                let reg = parse_custom_region_inline(custom_name, val, manifest_path, line_no)?;
                extra_region_builders.push(RegionBuilder {
                    name: reg.name,
                    origin: Some(reg.origin),
                    length: Some(reg.length),
                    perms: reg.perms,
                    noload: reg.noload,
                    sections: reg.sections,
                });
            }
            (sec, field) if sec.starts_with("memory.") => {
                let reg_name = &sec["memory.".len()..];
                validate_region_name(reg_name, manifest_path, line_no)?;
                let pos = if let Some(p) = extra_region_builders
                    .iter()
                    .position(|r| r.name == reg_name)
                {
                    p
                } else {
                    extra_region_builders.push(RegionBuilder {
                        name: reg_name.to_owned(),
                        origin: None,
                        length: None,
                        perms: "rw".to_owned(),
                        noload: false,
                        sections: Vec::new(),
                    });
                    extra_region_builders.len() - 1
                };
                match field {
                    "origin" => {
                        extra_region_builders[pos].origin =
                            Some(parse_size_or_int(val, manifest_path, line_no)?);
                    }
                    "length" => {
                        extra_region_builders[pos].length =
                            Some(parse_size_or_int(val, manifest_path, line_no)?);
                    }
                    "perms" => {
                        extra_region_builders[pos].perms =
                            parse_toml_string(val, manifest_path, line_no)?;
                    }
                    "noload" => {
                        extra_region_builders[pos].noload = match val {
                            "true" => true,
                            "false" => false,
                            _ => {
                                return Err(format!(
                                    "{}:{}: memory.{reg_name}.noload must be 'true' or 'false'",
                                    manifest_path.display(),
                                    line_no
                                ));
                            }
                        };
                    }
                    "sections" => {
                        extra_region_builders[pos].sections =
                            parse_toml_string_array(val, manifest_path, line_no)?;
                    }
                    _ => {
                        return Err(format!(
                            "{}:{}: unknown field '{field}' in '[memory.{reg_name}]' (expected origin, length, perms, noload, sections)",
                            manifest_path.display(),
                            line_no
                        ));
                    }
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

    if let Some(triple) = triple_override {
        // Infer defaults when a custom triple is provided
        if triple.starts_with("riscv32") {
            board.ptr_bits = 32;
            board.output_arch = "riscv".into();
            board.march = Some("rv32imac".into());
            board.mcpu = None;
            board.mabi = Some("ilp32".into());
            board.mcmodel = Some("medany".into());
        } else if triple.starts_with("riscv64") {
            board.ptr_bits = 64;
            board.output_arch = "riscv".into();
        } else if triple.starts_with("thumb") || triple.starts_with("arm") {
            board.ptr_bits = 32;
            board.output_arch = "arm".into();
            board.march = None;
            board.mabi = None;
            board.mcmodel = None;
        } else if triple.starts_with("aarch64") {
            board.ptr_bits = 64;
            board.output_arch = "aarch64".into();
            board.march = None;
            board.mabi = None;
            board.mcmodel = None;
        } else if triple.starts_with("x86_64") {
            board.ptr_bits = 64;
            board.output_arch = "i386:x86-64".into();
            board.march = None;
            board.mcpu = None;
            board.mabi = None;
            board.mcmodel = Some("kernel".into());
        }
        board.name = format!("custom({triple})");
        board.target_triple = triple;
    }
    if let Some(bits) = ptr_bits_override {
        board.ptr_bits = bits;
    }
    if let Some(fpu) = has_fpu_override {
        board.has_fpu = fpu;
    }
    if let Some(smp) = smp_override {
        board.smp = smp;
    }
    if let Some(priv_mode) = privilege_override {
        board.privilege = priv_mode;
    }
    board
        .validate_privilege()
        .map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    if let Some(m) = march_override {
        board.march = m;
    }
    if let Some(c) = mcpu_override {
        board.mcpu = c;
    }
    if let Some(a) = mabi_override {
        board.mabi = a;
    }
    if let Some(mc) = mcmodel_override {
        board.mcmodel = mc;
    }
    if let Some(oa) = output_arch_override {
        board.output_arch = oa;
    }
    if let Some(cf) = clang_flags_override {
        board.extra_clang_flags = cf;
    }
    if let Some(hw) = irq_hw_frame_override {
        board.irq_hw_frame_bytes = hw;
    }
    if let Some(r) = runner_override {
        board.runner = Some(r);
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
    for rb in extra_region_builders {
        let rname = rb.name;
        let orig = rb.origin;
        let len = rb.length;
        let perms = rb.perms;
        let noload = rb.noload;
        let mut sections = rb.sections;
        let Some(origin) = orig else {
            return Err(format!(
                "{}: memory.{rname} requires 'origin'",
                manifest_path.display()
            ));
        };
        let Some(length) = len else {
            return Err(format!(
                "{}: memory.{rname} requires 'length'",
                manifest_path.display()
            ));
        };
        if length == 0 {
            return Err(format!(
                "{}: memory.{rname}.length must be greater than 0",
                manifest_path.display()
            ));
        }
        if sections.is_empty() {
            sections.push(format!(".{rname}"));
        }
        board.extra_regions.push(MemoryRegion {
            name: rname,
            origin,
            length,
            perms,
            noload,
            sections,
        });
    }

    let package_roots = if dependencies.is_empty() {
        HashMap::new()
    } else {
        resolve_dependencies(&root_dir, &dependencies)?
    };

    Ok(ProjectManifest {
        entry: root_dir.join(entry_rel),
        root_dir,
        name,
        board,
        opt,
        format,
        linker_script,
        extra_objects,
        dependencies,
        package_roots,
    })
}

impl ProjectManifest {
    pub fn to_compile_options(&self) -> CompileOptions {
        CompileOptions {
            board: self.board.clone(),
            opt: self.opt,
            format: self.format,
            host: false,
            emit_ll: false,
            emit_ld: false,
            debug_info: false,
            output: None,
            build_dir: self.root_dir.join(".mantle/build"),
            linker_script: self.linker_script.clone(),
            extra_objects: self.extra_objects.clone(),
            package_roots: self.package_roots.clone(),
        }
    }
}

/// Resolves an `import` path relative to `cur_dir`, falling back to declared `[dependencies]`
/// package roots (e.g. `import ring from "core/ring.mantle";` -> `<core_root>/ring.mantle`
/// or `<core_root>/src/ring.mantle`).
pub fn resolve_import_path(
    cur_dir: &Path,
    imp_path: &str,
    package_roots: &HashMap<String, PathBuf>,
) -> PathBuf {
    let direct = cur_dir.join(imp_path);
    if direct.is_file() {
        return direct;
    }
    if let Some((pkg, rest)) = imp_path.split_once('/')
        && let Some(root) = package_roots.get(pkg)
    {
        let flat = root.join(rest);
        if flat.is_file() {
            return flat;
        }
        let in_src = root.join("src").join(rest);
        if in_src.is_file() {
            return in_src;
        }
        return flat;
    }
    direct
}

fn resolve_dependencies(
    root_dir: &Path,
    deps: &BTreeMap<String, DependencySpec>,
) -> Result<HashMap<String, PathBuf>, String> {
    let mut roots = HashMap::new();
    let mut lock_body =
        String::from("# Auto-generated by Mantle — deterministic dependency lockfile\n");

    for (name, spec) in deps {
        match spec {
            DependencySpec::Path(p) => {
                if !p.exists() {
                    return Err(format!(
                        "dependency '{name}' path '{}' does not exist",
                        p.display()
                    ));
                }
                let canon = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
                roots.insert(name.clone(), canon);
                let lock_rel = p
                    .strip_prefix(root_dir)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .replace('\\', "/");
                lock_body.push_str(&format!(
                    "\n[[package]]\nname = \"{name}\"\nsource = \"path:{lock_rel}\"\n"
                ));
            }
            DependencySpec::Git { url, rev } => {
                let short_rev: String = rev
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .take(16)
                    .collect();
                let deps_dir = root_dir.join(".mantle/deps");
                let checkout_dir = deps_dir.join(format!("{name}-{short_rev}"));
                let marker = checkout_dir.join(".mantle_rev");
                let already_ok = checkout_dir.is_dir()
                    && fs::read_to_string(&marker)
                        .ok()
                        .is_some_and(|s| s.trim() == rev);
                if !already_ok {
                    fs::create_dir_all(&deps_dir)
                        .map_err(|e| format!("failed to create '{}': {e}", deps_dir.display()))?;
                    if checkout_dir.exists() {
                        let _ = fs::remove_dir_all(&checkout_dir);
                    }
                    let clone = Command::new("git")
                        .args(["clone", "--no-checkout", url])
                        .arg(&checkout_dir)
                        .output()
                        .map_err(|e| format!("failed to run 'git' for dependency '{name}': {e}"))?;
                    if !clone.status.success() {
                        return Err(format!(
                            "git clone failed for dependency '{name}' ({url}):\n{}",
                            String::from_utf8_lossy(&clone.stderr)
                        ));
                    }
                    let co = Command::new("git")
                        .current_dir(&checkout_dir)
                        .args(["checkout", "--detach", rev])
                        .output()
                        .map_err(|e| format!("failed to checkout rev '{rev}' for '{name}': {e}"))?;
                    if !co.status.success() {
                        return Err(format!(
                            "git checkout '{rev}' failed for dependency '{name}':\n{}",
                            String::from_utf8_lossy(&co.stderr)
                        ));
                    }
                    let _ = fs::write(&marker, format!("{rev}\n"));
                }
                let resolved_sha = Command::new("git")
                    .current_dir(&checkout_dir)
                    .args(["rev-parse", "HEAD"])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                    .unwrap_or_else(|| rev.clone());
                let canon = fs::canonicalize(&checkout_dir).unwrap_or(checkout_dir);
                roots.insert(name.clone(), canon);
                lock_body.push_str(&format!(
                    "\n[[package]]\nname = \"{name}\"\nsource = \"git+{url}\"\nrev = \"{resolved_sha}\"\n"
                ));
            }
        }
    }

    let lock_path = root_dir.join("mantle.lock");
    let existing = fs::read_to_string(&lock_path).ok();
    if existing.as_deref() != Some(lock_body.as_str()) {
        let _ = fs::write(&lock_path, lock_body);
    }
    Ok(roots)
}

fn validate_dep_name(name: &str, path: &Path, line_no: usize) -> Result<(), String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "{}:{}: invalid dependency name '{name}'",
            path.display(),
            line_no
        ));
    }
    Ok(())
}

fn parse_dependency_spec(
    val: &str,
    root_dir: &Path,
    manifest_path: &Path,
    line_no: usize,
) -> Result<DependencySpec, String> {
    let inner = val
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or_else(|| {
            format!(
                "{}:{}: dependency expects inline table '{{ path = \"...\" }}' or '{{ git = \"...\", rev = \"...\" }}'",
                manifest_path.display(),
                line_no
            )
        })?;
    let mut dep_path: Option<String> = None;
    let mut git_url: Option<String> = None;
    let mut git_rev: Option<String> = None;
    for part in inner.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let Some((k, v)) = p.split_once('=') else {
            return Err(format!(
                "{}:{}: expected 'key = value' inside dependency table",
                manifest_path.display(),
                line_no
            ));
        };
        match k.trim() {
            "path" => dep_path = Some(parse_toml_string(v.trim(), manifest_path, line_no)?),
            "git" => git_url = Some(parse_toml_string(v.trim(), manifest_path, line_no)?),
            "rev" => git_rev = Some(parse_toml_string(v.trim(), manifest_path, line_no)?),
            other => {
                return Err(format!(
                    "{}:{}: unknown dependency field '{other}' (expected 'path', 'git', or 'rev')",
                    manifest_path.display(),
                    line_no
                ));
            }
        }
    }
    match (dep_path, git_url, git_rev) {
        (Some(p), None, None) => Ok(DependencySpec::Path(root_dir.join(p))),
        (None, Some(url), Some(rev)) if !rev.is_empty() => Ok(DependencySpec::Git { url, rev }),
        (None, Some(_), _) => Err(format!(
            "{}:{}: git dependency requires an explicit pinned 'rev = \"<commit-or-tag>\"'",
            manifest_path.display(),
            line_no
        )),
        _ => Err(format!(
            "{}:{}: dependency must specify either 'path' or 'git' + 'rev'",
            manifest_path.display(),
            line_no
        )),
    }
}

/// Scaffolds a new Mantle project (`mantle.toml` + `src/main.mantle`) in `dir`.
pub fn scaffold_project(dir: &Path, name: &str, board: &BoardProfile) -> Result<(), String> {
    let manifest_path = dir.join("mantle.toml");
    if manifest_path.exists() {
        return Err(format!(
            "'{}' already exists; refusing to overwrite",
            manifest_path.display()
        ));
    }
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir)
        .map_err(|e| format!("failed to create '{}': {e}", src_dir.display()))?;

    let toml_content = format!(
        r#"[package]
name = "{name}"
entry = "src/main.mantle"

[target]
board = "{board_name}"
opt = "2"
format = "elf"
"#,
        board_name = board.name
    );
    fs::write(&manifest_path, toml_content)
        .map_err(|e| format!("failed to write '{}': {e}", manifest_path.display()))?;

    let main_src = starter_source_for_board(board);
    let main_path = src_dir.join("main.mantle");
    if !main_path.exists() {
        fs::write(&main_path, main_src)
            .map_err(|e| format!("failed to write '{}': {e}", main_path.display()))?;
    }
    Ok(())
}

/// Removes the `.mantle` build cache directory for a project or working directory.
pub fn clean_project(target: Option<&Path>) -> Result<PathBuf, String> {
    let root = match target {
        Some(p) if p.is_file() => p
            .parent()
            .filter(|par| !par.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        Some(p) => p.to_path_buf(),
        None => PathBuf::from("."),
    };
    let mantle_dir = root.join(".mantle");
    if mantle_dir.exists() {
        fs::remove_dir_all(&mantle_dir)
            .map_err(|e| format!("failed to remove '{}': {e}", mantle_dir.display()))?;
    }
    Ok(mantle_dir)
}

fn starter_source_for_board(board: &BoardProfile) -> &'static str {
    if board.target_triple.starts_with("riscv64") {
        r#"mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 {
        tx_empty: bit 5,
    },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

fn uart_putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn uart_puts(s: []const u8) {
    for b in s {
        uart_putc(b);
    }
}

@test
fn test_sanity() {
    let x: u32 = 2 + 2;
    assert_eq(x, 4);
}

@entry
fn kmain() -> ! {
    uart_puts("hello from mantle\n");
    Power.finisher = 0x5555;
    loop {
        cpu_wait();
    }
}
"#
    } else if board.target_triple.starts_with("aarch64") {
        r#"mmio Pl011 @ 0x0900_0000 {
    dr: wo u32 @ 0x00,
    fr: ro u32 @ 0x18 {
        txff: bit 5,
    },
}

fn uart_putc(c: u8) {
    wait !Pl011.fr.txff;
    Pl011.dr = c as u32;
}

fn uart_puts(s: []const u8) {
    for b in s {
        uart_putc(b);
    }
}

@entry
fn kmain() -> ! {
    uart_puts("hello from mantle on aarch64\n");
    loop {
        cpu_wait();
    }
}
"#
    } else if board.target_triple.starts_with("x86_64") {
        r#"static mut COUNTER: u64 = 0;

@entry
fn kmain() -> ! {
    COUNTER +%= 1;
    loop {
        cpu_wait();
    }
}
"#
    } else {
        // ARM Cortex-M / RISC-V 32-bit MCU starter
        r#"static mut TICKS: u32 = 0;

@entry
fn kmain() -> ! {
    TICKS +%= 1;
    loop {
        cpu_wait();
    }
}
"#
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

fn validate_region_name(name: &str, path: &Path, line_no: usize) -> Result<(), String> {
    if name.is_empty()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || matches!(name, "flash" | "ram" | "stack" | "linker_script")
    {
        return Err(format!(
            "{}:{}: invalid custom memory region name '{name}'",
            path.display(),
            line_no
        ));
    }
    Ok(())
}

fn parse_custom_region_inline(
    name: &str,
    val: &str,
    path: &Path,
    line_no: usize,
) -> Result<MemoryRegion, String> {
    validate_region_name(name, path, line_no)?;
    let inner = val
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or_else(|| {
            format!(
                "{}:{}: memory.{name} expects inline table '{{ origin = ..., length = ... }}'",
                path.display(),
                line_no
            )
        })?;
    let mut origin = None;
    let mut length = None;
    let mut perms = "rw".to_owned();
    let mut noload = false;
    let mut sections: Vec<String> = Vec::new();
    // Split on top-level commas (not inside [...] or "...")
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut bracket_depth = 0usize;
    let mut in_quotes = false;
    for (i, b) in inner.bytes().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b'[' if !in_quotes => bracket_depth += 1,
            b']' if !in_quotes => bracket_depth = bracket_depth.saturating_sub(1),
            b',' if !in_quotes && bracket_depth == 0 => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    for part in parts {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let Some((k, v)) = p.split_once('=') else {
            return Err(format!(
                "{}:{}: expected 'key = value' inside memory.{name}",
                path.display(),
                line_no
            ));
        };
        match k.trim() {
            "origin" => origin = Some(parse_size_or_int(v.trim(), path, line_no)?),
            "length" => length = Some(parse_size_or_int(v.trim(), path, line_no)?),
            "perms" => perms = parse_toml_string(v.trim(), path, line_no)?,
            "noload" => {
                noload = match v.trim() {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(format!(
                            "{}:{}: memory.{name}.noload must be 'true' or 'false'",
                            path.display(),
                            line_no
                        ));
                    }
                };
            }
            "sections" => sections = parse_toml_string_array(v.trim(), path, line_no)?,
            other => {
                return Err(format!(
                    "{}:{}: unknown field '{other}' in memory.{name}",
                    path.display(),
                    line_no
                ));
            }
        }
    }
    let Some(origin) = origin else {
        return Err(format!(
            "{}:{}: memory.{name} requires 'origin'",
            path.display(),
            line_no
        ));
    };
    let Some(length) = length else {
        return Err(format!(
            "{}:{}: memory.{name} requires 'length'",
            path.display(),
            line_no
        ));
    };
    if sections.is_empty() {
        sections.push(format!(".{name}"));
    }
    Ok(MemoryRegion {
        name: name.to_owned(),
        origin,
        length,
        perms,
        noload,
        sections,
    })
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
