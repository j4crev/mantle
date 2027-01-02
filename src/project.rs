use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::driver::{CompileOptions, DEFAULT_TEST_TIMEOUT_SECS, OptLevel};
use crate::layout::{BoardProfile, MemoryRegion, PrivilegeMode};
use crate::objfmt::OutputFormat;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencySpec {
    Path(PathBuf),
    Git { url: String, rev: String },
}

/// Optional per-package `[test]` override profile loaded from `mantle.toml`.
/// Applied strictly by `mantle test` (`check`, `build`, `run`, `size`, `disasm` ignore it).
#[derive(Debug, Clone)]
pub struct TestProfile {
    pub entry: PathBuf,
    pub board: BoardProfile,
    pub opt: OptLevel,
    pub linker_script: Option<PathBuf>,
    pub extra_objects: Vec<PathBuf>,
    pub dependencies: BTreeMap<String, DependencySpec>,
    pub package_roots: HashMap<String, PathBuf>,
    pub timeout_secs: Option<u64>,
    /// Deferred resolution error from `[test.dependencies]` so non-test commands and LSP
    /// remain unaffected while `mantle test` reports the error.
    pub deps_error: Option<String>,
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
    pub test: Option<TestProfile>,
}

/// A resolved member package declared under `[workspace].members`.
#[derive(Debug, Clone)]
pub struct WorkspaceMember {
    /// Workspace-relative POSIX path (e.g. `"user/netd"` or `"abi"`).
    pub rel_path: String,
    /// Directory containing the member's `mantle.toml`.
    pub dir: PathBuf,
    /// Full path to the member's `mantle.toml`.
    pub manifest_path: PathBuf,
    /// Member package name (`[package].name`, or directory basename fallback).
    pub name: String,
}

/// A parsed `[workspace]` manifest.
#[derive(Debug, Clone)]
pub struct WorkspaceManifest {
    pub root_dir: PathBuf,
    pub members: Vec<WorkspaceMember>,
}

/// Result of loading a `mantle.toml` that may be either a single package or a workspace.
#[derive(Debug, Clone)]
pub enum LoadedManifest {
    Package(Box<ProjectManifest>),
    Workspace(WorkspaceManifest),
}

/// Loads and parses a `mantle.toml` package manifest file (zero external dependencies).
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

    // Optional `[test]` and `[test.dependencies]` override accumulators
    let mut has_test_section = false;
    let mut test_entry_rel: Option<String> = None;
    let mut test_board_override: Option<BoardProfile> = None;
    let mut test_opt_override: Option<OptLevel> = None;
    let mut test_ram_origin_override: Option<u64> = None;
    let mut test_ram_length_override: Option<u64> = None;
    let mut test_flash_origin_override: Option<u64> = None;
    let mut test_flash_length_override: Option<u64> = None;
    let mut test_stack_override: Option<u64> = None;
    let mut test_linker_script_override: Option<Option<PathBuf>> = None;
    let mut test_extra_objects_override: Option<Vec<PathBuf>> = None;
    let mut test_runner_override: Option<Vec<String>> = None;
    let mut test_privilege_override: Option<PrivilegeMode> = None;
    let mut test_smp_override: Option<bool> = None;
    let mut test_clang_flags_override: Option<Vec<String>> = None;
    let mut test_timeout_override: Option<u64> = None;
    let mut test_dependencies: BTreeMap<String, DependencySpec> = BTreeMap::new();

    let mut has_workspace_section = false;
    let mut has_package_section = false;

    let logical_lines = parse_logical_lines(&raw, manifest_path)?;
    let mut section = String::new();
    for (line_no, line) in logical_lines {
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_owned();
            match section.as_str() {
                "workspace" => has_workspace_section = true,
                "test" | "test.dependencies" => {
                    has_test_section = true;
                    has_package_section = true;
                }
                _ => has_package_section = true,
            }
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
            ("workspace", "members" | "exclude") => {
                // Validated when loaded as a workspace; ignored if a hybrid manifest also has [package].
                let _ = parse_toml_string_array(val, manifest_path, line_no)?;
            }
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
                has_fpu_override = Some(parse_toml_bool(
                    val,
                    "target.has_fpu",
                    manifest_path,
                    line_no,
                )?);
            }
            ("target", "smp") => {
                smp_override = Some(parse_toml_bool(val, "target.smp", manifest_path, line_no)?);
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
                runner_override = Some(parse_runner(val, "target.runner", manifest_path, line_no)?);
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
            ("test", "entry") => {
                test_entry_rel = Some(parse_toml_string(val, manifest_path, line_no)?);
            }
            ("test", "board") => {
                let bname = parse_toml_string(val, manifest_path, line_no)?;
                let tb = BoardProfile::from_name(&bname).ok_or_else(|| {
                    format!(
                        "{}:{}: unknown board '{bname}' in [test].board",
                        manifest_path.display(),
                        line_no
                    )
                })?;
                test_board_override = Some(tb);
            }
            ("test", "opt") => {
                let o = parse_toml_string(val, manifest_path, line_no)?;
                let parsed = OptLevel::parse(&o).ok_or_else(|| {
                    format!(
                        "{}:{}: invalid [test].opt level '{o}' (expected '0', '2', or 'z')",
                        manifest_path.display(),
                        line_no
                    )
                })?;
                test_opt_override = Some(parsed);
            }
            ("test", "ram") => {
                let (orig, len) = parse_region_table(val, "ram", manifest_path, line_no)?;
                if let Some(o) = orig {
                    test_ram_origin_override = Some(o);
                }
                if let Some(l) = len {
                    test_ram_length_override = Some(l);
                }
            }
            ("test", "flash") => {
                let (orig, len) = parse_region_table(val, "flash", manifest_path, line_no)?;
                if let Some(o) = orig {
                    test_flash_origin_override = Some(o);
                }
                if let Some(l) = len {
                    test_flash_length_override = Some(l);
                }
            }
            ("test", "stack") => {
                test_stack_override = Some(parse_size_or_int(val, manifest_path, line_no)?);
            }
            ("test", "linker_script") => {
                let rel = parse_toml_string(val, manifest_path, line_no)?;
                test_linker_script_override = Some(if rel.is_empty() {
                    None
                } else {
                    Some(root_dir.join(rel))
                });
            }
            ("test", "extra_objects" | "libs") => {
                let items = parse_toml_string_array(val, manifest_path, line_no)?;
                let resolved = items.into_iter().map(|rel| root_dir.join(rel)).collect();
                test_extra_objects_override = Some(resolved);
            }
            ("test", "runner") => {
                test_runner_override =
                    Some(parse_runner(val, "test.runner", manifest_path, line_no)?);
            }
            ("test", "privilege") => {
                let p = parse_toml_string(val, manifest_path, line_no)?;
                let mode = PrivilegeMode::parse(&p).ok_or_else(|| {
                    format!(
                        "{}:{}: invalid test.privilege '{p}' (expected 'machine', 'supervisor', 'el1', 'el2', or 'default')",
                        manifest_path.display(),
                        line_no
                    )
                })?;
                test_privilege_override = Some(mode);
            }
            ("test", "smp") => {
                test_smp_override = Some(parse_toml_bool(val, "test.smp", manifest_path, line_no)?);
            }
            ("test", "clang_flags") => {
                test_clang_flags_override =
                    Some(parse_toml_string_array(val, manifest_path, line_no)?);
            }
            ("test", "timeout") => {
                test_timeout_override = Some(parse_positive_u64(
                    val,
                    "[test].timeout",
                    manifest_path,
                    line_no,
                )?);
            }
            ("test.dependencies", dep_name) => {
                validate_dep_name(dep_name, manifest_path, line_no)?;
                let spec = parse_dependency_spec(val, &root_dir, manifest_path, line_no)?;
                test_dependencies.insert(dep_name.to_owned(), spec);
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
                        extra_region_builders[pos].noload = parse_toml_bool(
                            val,
                            &format!("memory.{reg_name}.noload"),
                            manifest_path,
                            line_no,
                        )?;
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

    if has_workspace_section && !has_package_section {
        return Err(format!(
            "{}: workspace manifest defines '[workspace]' without a '[package]' section",
            manifest_path.display()
        ));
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

    let (package_roots, test_package_roots, test_deps_error) =
        if dependencies.is_empty() && test_dependencies.is_empty() {
            (HashMap::new(), HashMap::new(), None)
        } else {
            resolve_all_dependencies(&root_dir, &dependencies, &test_dependencies)?
        };

    let test = if has_test_section {
        let board_swapped = test_board_override
            .as_ref()
            .is_some_and(|tb| tb.name != board.name);
        let mut test_board = if board_swapped {
            test_board_override.unwrap()
        } else {
            board.clone()
        };
        let mut test_linker_script = if board_swapped {
            None
        } else {
            linker_script.clone()
        };
        let mut test_extra_objects = if board_swapped {
            Vec::new()
        } else {
            extra_objects.clone()
        };

        if let Some(smp) = test_smp_override {
            test_board.smp = smp;
        }
        if let Some(priv_mode) = test_privilege_override {
            test_board.privilege = priv_mode;
        }
        test_board
            .validate_privilege()
            .map_err(|e| format!("{}: [test] {e}", manifest_path.display()))?;
        if let Some(cf) = test_clang_flags_override {
            test_board.extra_clang_flags = cf;
        }
        if let Some(r) = test_runner_override {
            test_board.runner = Some(r);
        }
        if let Some(orig) = test_flash_origin_override {
            test_board.flash_origin = Some(orig);
        }
        if let Some(len) = test_flash_length_override {
            test_board.flash_length = Some(len);
        }
        if test_board.flash_origin.is_some() != test_board.flash_length.is_some() {
            return Err(format!(
                "{}: [test].flash requires both 'origin' and 'length'",
                manifest_path.display()
            ));
        }
        if let Some(orig) = test_ram_origin_override {
            test_board.ram_origin = orig;
        }
        if let Some(len) = test_ram_length_override {
            test_board.ram_length = len;
        }
        if let Some(stk) = test_stack_override {
            if stk == 0 {
                return Err(format!(
                    "{}: [test].stack must be greater than 0",
                    manifest_path.display()
                ));
            }
            test_board.stack_size = stk;
        }
        if let Some(ls) = test_linker_script_override {
            test_linker_script = ls;
        }
        if let Some(objs) = test_extra_objects_override {
            test_extra_objects = objs;
        }

        let mut merged_test_deps = dependencies.clone();
        for (k, v) in test_dependencies {
            merged_test_deps.insert(k, v);
        }

        let test_entry = match test_entry_rel {
            Some(rel) => root_dir.join(rel),
            None => root_dir.join(&entry_rel),
        };

        Some(TestProfile {
            entry: test_entry,
            board: test_board,
            opt: test_opt_override.unwrap_or(opt),
            linker_script: test_linker_script,
            extra_objects: test_extra_objects,
            dependencies: merged_test_deps,
            package_roots: test_package_roots,
            timeout_secs: test_timeout_override,
            deps_error: test_deps_error,
        })
    } else {
        None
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
        test,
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
            test_timeout: Duration::from_secs(DEFAULT_TEST_TIMEOUT_SECS),
        }
    }

    /// Returns the entry file to compile when running `mantle test`.
    /// Uses `[test].entry` when configured, falling back to `[package].entry`.
    pub fn test_entry(&self) -> &Path {
        self.test
            .as_ref()
            .map(|t| t.entry.as_path())
            .unwrap_or(self.entry.as_path())
    }

    /// Like `to_test_compile_options`, but returns any deferred `[test.dependencies]` resolution error.
    pub fn try_to_test_compile_options(&self) -> Result<CompileOptions, String> {
        if let Some(ref test) = self.test
            && let Some(ref err) = test.deps_error
        {
            return Err(err.clone());
        }
        Ok(self.to_test_compile_options())
    }

    /// Returns `CompileOptions` for `mantle test`, applying `[test]` overrides (if present)
    /// and isolating build artifacts in `.mantle/build/test` so normal build caches are never clobbered.
    pub fn to_test_compile_options(&self) -> CompileOptions {
        if let Some(ref test) = self.test {
            CompileOptions {
                board: test.board.clone(),
                opt: test.opt,
                format: OutputFormat::Elf,
                host: false,
                emit_ll: false,
                emit_ld: false,
                debug_info: false,
                output: None,
                build_dir: self.root_dir.join(".mantle/build/test"),
                linker_script: test.linker_script.clone(),
                extra_objects: test.extra_objects.clone(),
                package_roots: test.package_roots.clone(),
                test_timeout: Duration::from_secs(
                    test.timeout_secs.unwrap_or(DEFAULT_TEST_TIMEOUT_SECS),
                ),
            }
        } else {
            let mut opts = self.to_compile_options();
            opts.build_dir = self.root_dir.join(".mantle/build/test");
            opts
        }
    }
}

/// Returns `true` if `manifest_path` declares a `[workspace]` section.
pub fn manifest_has_workspace(manifest_path: &Path) -> Result<bool, String> {
    let raw = fs::read_to_string(manifest_path)
        .map_err(|e| format!("failed to read '{}': {e}", manifest_path.display()))?;
    for (_, line) in parse_logical_lines(&raw, manifest_path)? {
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            if sec == "workspace" {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Walks up ancestor directories from `start` looking for a `mantle.toml` containing `[workspace]`.
pub fn find_ancestor_workspace(start: &Path) -> Result<Option<PathBuf>, String> {
    let start_dir = if start.is_file() {
        start
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    } else {
        start.to_path_buf()
    };
    let abs = fs::canonicalize(&start_dir).unwrap_or(start_dir);
    let mut cur = Some(abs.as_path());
    while let Some(dir) = cur {
        let candidate = dir.join("mantle.toml");
        if candidate.is_file() && manifest_has_workspace(&candidate)? {
            return Ok(Some(candidate));
        }
        cur = dir.parent();
    }
    Ok(None)
}

/// Loads `manifest_path` as either a `[workspace]` or a single `ProjectManifest`.
pub fn load_project_or_workspace(manifest_path: &Path) -> Result<LoadedManifest, String> {
    if manifest_has_workspace(manifest_path)? {
        Ok(LoadedManifest::Workspace(load_workspace(manifest_path)?))
    } else {
        Ok(LoadedManifest::Package(Box::new(load_manifest(
            manifest_path,
        )?)))
    }
}

/// Parses a `[workspace]` manifest and expands explicit member paths and trailing `/*` globs.
pub fn load_workspace(manifest_path: &Path) -> Result<WorkspaceManifest, String> {
    let raw = fs::read_to_string(manifest_path)
        .map_err(|e| format!("failed to read '{}': {e}", manifest_path.display()))?;
    let root_dir = manifest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let logical_lines = parse_logical_lines(&raw, manifest_path)?;
    let mut has_workspace = false;
    let mut member_patterns: Option<Vec<String>> = None;
    let mut exclude_patterns: Vec<String> = Vec::new();
    let mut section = String::new();

    for (line_no, line) in logical_lines {
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_owned();
            if section == "workspace" {
                has_workspace = true;
            }
            continue;
        }
        if section != "workspace" {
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
        match key {
            "members" => {
                member_patterns = Some(parse_toml_string_array(val, manifest_path, line_no)?);
            }
            "exclude" => {
                exclude_patterns = parse_toml_string_array(val, manifest_path, line_no)?;
            }
            other => {
                return Err(format!(
                    "{}:{}: unknown config key '[workspace].{other}' (expected 'members' or 'exclude')",
                    manifest_path.display(),
                    line_no
                ));
            }
        }
    }

    if !has_workspace {
        return Err(format!(
            "{}: missing '[workspace]' section",
            manifest_path.display()
        ));
    }
    let patterns = member_patterns.ok_or_else(|| {
        format!(
            "{}: '[workspace]' requires 'members = [...]'",
            manifest_path.display()
        )
    })?;
    if patterns.is_empty() {
        return Err(format!(
            "{}: '[workspace].members' cannot be empty",
            manifest_path.display()
        ));
    }

    let mut excluded: HashSet<PathBuf> = HashSet::new();
    for pat in &exclude_patterns {
        for (dir, _) in expand_workspace_pattern(&root_dir, pat, manifest_path, true)? {
            let canon = fs::canonicalize(&dir).unwrap_or(dir);
            excluded.insert(canon);
        }
    }

    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut members: Vec<WorkspaceMember> = Vec::new();
    for pat in &patterns {
        let expanded = expand_workspace_pattern(&root_dir, pat, manifest_path, false)?;
        for (dir, rel_path) in expanded {
            let canon = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if excluded.contains(&canon) || !seen.insert(canon) {
                continue;
            }
            let member_manifest = dir.join("mantle.toml");
            if is_virtual_workspace(&member_manifest)? {
                return Err(format!(
                    "{}: workspace member '{}' ('{}') is itself a virtual workspace, not a package",
                    manifest_path.display(),
                    rel_path,
                    member_manifest.display()
                ));
            }
            let name = peek_package_name(&member_manifest, &dir)?;
            members.push(WorkspaceMember {
                rel_path,
                dir,
                manifest_path: member_manifest,
                name,
            });
        }
    }

    if members.is_empty() {
        return Err(format!(
            "{}: '[workspace].members' resolved to zero packages",
            manifest_path.display()
        ));
    }

    Ok(WorkspaceManifest { root_dir, members })
}

impl WorkspaceManifest {
    /// Selects workspace members matching `filters` (by package name, relative path, or unique
    /// directory basename). When `filters` is empty, returns all workspace members in order.
    pub fn select_members(&self, filters: &[String]) -> Result<Vec<WorkspaceMember>, String> {
        if filters.is_empty() {
            return Ok(self.members.clone());
        }
        let mut selected_indices: Vec<usize> = Vec::new();
        for raw_filter in filters {
            let norm = normalize_rel_path(raw_filter);
            let mut matched: Vec<usize> = self
                .members
                .iter()
                .enumerate()
                .filter(|(_, m)| m.name == *raw_filter || m.rel_path == norm)
                .map(|(idx, _)| idx)
                .collect();
            if matched.is_empty() {
                matched = self
                    .members
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| {
                        m.dir
                            .file_name()
                            .and_then(|s| s.to_str())
                            .is_some_and(|base| base == norm)
                    })
                    .map(|(idx, _)| idx)
                    .collect();
                if matched.len() > 1 {
                    let choices: Vec<String> = matched
                        .iter()
                        .map(|&idx| {
                            format!(
                                "{} ({})",
                                self.members[idx].name, self.members[idx].rel_path
                            )
                        })
                        .collect();
                    return Err(format!(
                        "ambiguous workspace member '{raw_filter}'; matches: {}",
                        choices.join(", ")
                    ));
                }
            }
            if matched.is_empty() {
                let avail: Vec<String> = self
                    .members
                    .iter()
                    .map(|m| format!("{} ({})", m.name, m.rel_path))
                    .collect();
                return Err(format!(
                    "workspace member '{raw_filter}' not found (available: {})",
                    avail.join(", ")
                ));
            }
            for idx in matched {
                if !selected_indices.contains(&idx) {
                    selected_indices.push(idx);
                }
            }
        }
        Ok(selected_indices
            .into_iter()
            .map(|idx| self.members[idx].clone())
            .collect())
    }
}

/// Removes `.mantle` build directories for each selected workspace member (and optionally root).
pub fn clean_workspace(
    ws: &WorkspaceManifest,
    members: &[WorkspaceMember],
    include_root: bool,
) -> Result<Vec<PathBuf>, String> {
    let mut cleaned = Vec::new();
    for m in members {
        cleaned.push(clean_project(Some(&m.dir))?);
    }
    if include_root {
        let root_mantle = ws.root_dir.join(".mantle");
        if root_mantle.exists() {
            cleaned.push(clean_project(Some(&ws.root_dir))?);
        }
    }
    Ok(cleaned)
}

fn normalize_rel_path(p: &str) -> String {
    let slashed = p.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in slashed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

fn validate_workspace_pattern(pattern: &str, manifest_path: &Path) -> Result<String, String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "{}: workspace member pattern cannot be empty",
            manifest_path.display()
        ));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || Path::new(trimmed).is_absolute() {
        return Err(format!(
            "{}: workspace member pattern '{pattern}' must be a relative path inside the workspace",
            manifest_path.display()
        ));
    }
    let slashed = trimmed.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in slashed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!(
                "{}: workspace member pattern '{pattern}' cannot contain '..' path traversal",
                manifest_path.display()
            ));
        }
        parts.push(seg);
    }
    for comp in Path::new(&slashed).components() {
        match comp {
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err(format!(
                    "{}: workspace member pattern '{pattern}' must be a relative path inside the workspace",
                    manifest_path.display()
                ));
            }
            std::path::Component::ParentDir => {
                return Err(format!(
                    "{}: workspace member pattern '{pattern}' cannot contain '..' path traversal",
                    manifest_path.display()
                ));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        Ok(".".to_owned())
    } else {
        Ok(parts.join("/"))
    }
}

fn expand_workspace_pattern(
    root_dir: &Path,
    pattern: &str,
    manifest_path: &Path,
    allow_empty: bool,
) -> Result<Vec<(PathBuf, String)>, String> {
    let norm = validate_workspace_pattern(pattern, manifest_path)?;
    if norm == "*" || norm.ends_with("/*") {
        let prefix = if norm == "*" {
            ""
        } else {
            &norm[..norm.len() - 2]
        };
        if prefix.contains('*') {
            return Err(format!(
                "{}: unsupported glob pattern '{pattern}' in [workspace] (only explicit paths and trailing '/*' globs are supported)",
                manifest_path.display()
            ));
        }
        let search_dir = if prefix.is_empty() {
            root_dir.to_path_buf()
        } else {
            root_dir.join(prefix)
        };
        if !search_dir.is_dir() {
            if allow_empty {
                return Ok(Vec::new());
            }
            return Err(format!(
                "{}: workspace member glob '{pattern}' base directory '{}' does not exist",
                manifest_path.display(),
                search_dir.display()
            ));
        }
        let mut entries: Vec<(String, PathBuf)> = Vec::new();
        let rd = fs::read_dir(&search_dir)
            .map_err(|e| format!("failed to read '{}': {e}", search_dir.display()))?;
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(|s| s.to_owned()) else {
                continue;
            };
            if name.starts_with('.') || name == "target" {
                continue;
            }
            if p.join("mantle.toml").is_file() {
                let rel = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                entries.push((rel, p));
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        if entries.is_empty() && !allow_empty {
            return Err(format!(
                "{}: workspace member glob '{pattern}' matched no packages containing 'mantle.toml'",
                manifest_path.display()
            ));
        }
        return Ok(entries.into_iter().map(|(rel, p)| (p, rel)).collect());
    }

    if norm.contains('*') {
        return Err(format!(
            "{}: unsupported glob pattern '{pattern}' in [workspace] (only explicit paths and trailing '/*' globs are supported)",
            manifest_path.display()
        ));
    }

    let dir = if norm == "." {
        root_dir.to_path_buf()
    } else {
        root_dir.join(&norm)
    };
    if !dir.join("mantle.toml").is_file() {
        if allow_empty {
            return Ok(Vec::new());
        }
        return Err(format!(
            "{}: workspace member '{pattern}' has no 'mantle.toml' at '{}'",
            manifest_path.display(),
            dir.join("mantle.toml").display()
        ));
    }
    Ok(vec![(dir, norm)])
}

fn is_virtual_workspace(manifest_path: &Path) -> Result<bool, String> {
    let raw = fs::read_to_string(manifest_path)
        .map_err(|e| format!("failed to read '{}': {e}", manifest_path.display()))?;
    let mut has_ws = false;
    let mut has_pkg = false;
    for (_, line) in parse_logical_lines(&raw, manifest_path)? {
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            if sec == "workspace" {
                has_ws = true;
            } else {
                has_pkg = true;
            }
        }
    }
    Ok(has_ws && !has_pkg)
}

fn peek_package_name(manifest_path: &Path, dir: &Path) -> Result<String, String> {
    let raw = fs::read_to_string(manifest_path)
        .map_err(|e| format!("failed to read '{}': {e}", manifest_path.display()))?;
    let mut section = String::new();
    for (line_no, line) in parse_logical_lines(&raw, manifest_path)? {
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_owned();
            continue;
        }
        if section == "package"
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == "name"
        {
            return parse_toml_string(v.trim(), manifest_path, line_no);
        }
    }
    Ok(dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("mantle_app")
        .to_owned())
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

fn resolve_single_dependency(
    root_dir: &Path,
    name: &str,
    spec: &DependencySpec,
) -> Result<(PathBuf, String), String> {
    match spec {
        DependencySpec::Path(p) => {
            if !p.exists() {
                return Err(format!(
                    "dependency '{name}' path '{}' does not exist",
                    p.display()
                ));
            }
            let canon = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            let lock_rel = p
                .strip_prefix(root_dir)
                .unwrap_or(p)
                .to_string_lossy()
                .replace('\\', "/");
            let entry = format!("\n[[package]]\nname = \"{name}\"\nsource = \"path:{lock_rel}\"\n");
            Ok((canon, entry))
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
            let entry = format!(
                "\n[[package]]\nname = \"{name}\"\nsource = \"git+{url}\"\nrev = \"{resolved_sha}\"\n"
            );
            Ok((canon, entry))
        }
    }
}

type PackageRootsMap = HashMap<String, PathBuf>;

fn resolve_all_dependencies(
    root_dir: &Path,
    base_deps: &BTreeMap<String, DependencySpec>,
    test_deps: &BTreeMap<String, DependencySpec>,
) -> Result<(PackageRootsMap, PackageRootsMap, Option<String>), String> {
    let mut base_roots = HashMap::new();
    let mut lock_entries: Vec<(String, String)> = Vec::new();

    for (name, spec) in base_deps {
        let (canon, entry) = resolve_single_dependency(root_dir, name, spec)?;
        base_roots.insert(name.clone(), canon);
        lock_entries.push((name.clone(), entry));
    }

    let mut test_roots = base_roots.clone();
    let mut test_deps_error: Option<String> = None;
    for (name, spec) in test_deps {
        if base_deps.get(name) == Some(spec) {
            continue;
        }
        match resolve_single_dependency(root_dir, name, spec) {
            Ok((canon, entry)) => {
                test_roots.insert(name.clone(), canon);
                lock_entries.push((name.clone(), entry));
            }
            Err(err) => {
                if test_deps_error.is_none() {
                    test_deps_error = Some(err);
                }
            }
        }
    }

    if !lock_entries.is_empty() {
        lock_entries.sort();
        lock_entries.dedup();
        let mut lock_body =
            String::from("# Auto-generated by Mantle — deterministic dependency lockfile\n");
        for (_, entry) in lock_entries {
            lock_body.push_str(&entry);
        }

        let lock_path = root_dir.join("mantle.lock");
        let existing = fs::read_to_string(&lock_path).ok();
        if existing.as_deref() != Some(lock_body.as_str()) {
            let _ = fs::write(&lock_path, lock_body);
        }
    }
    Ok((base_roots, test_roots, test_deps_error))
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

fn parse_logical_lines(raw: &str, manifest_path: &Path) -> Result<Vec<(usize, String)>, String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut start_line = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, raw_line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let stripped = strip_comment(raw_line).trim();
        if stripped.is_empty() {
            continue;
        }
        if buf.is_empty() {
            start_line = line_no;
            buf.push_str(stripped);
        } else {
            buf.push(' ');
            buf.push_str(stripped);
        }
        for b in stripped.bytes() {
            if in_quotes {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_quotes = false;
                }
                continue;
            }
            match b {
                b'"' => in_quotes = true,
                b'[' => bracket_depth += 1,
                b']' => {
                    if bracket_depth == 0 {
                        return Err(format!(
                            "{}:{}: unexpected ']'",
                            manifest_path.display(),
                            line_no
                        ));
                    }
                    bracket_depth -= 1;
                }
                b'{' => brace_depth += 1,
                b'}' => {
                    if brace_depth == 0 {
                        return Err(format!(
                            "{}:{}: unexpected '}}'",
                            manifest_path.display(),
                            line_no
                        ));
                    }
                    brace_depth -= 1;
                }
                _ => {}
            }
        }
        if in_quotes {
            return Err(format!(
                "{}:{}: unterminated string literal",
                manifest_path.display(),
                line_no
            ));
        }
        if bracket_depth == 0 && brace_depth == 0 {
            out.push((start_line, std::mem::take(&mut buf)));
        }
    }

    if !buf.is_empty() {
        return Err(format!(
            "{}:{}: unterminated array or inline table",
            manifest_path.display(),
            start_line
        ));
    }
    Ok(out)
}

fn parse_toml_bool(val: &str, field: &str, path: &Path, line_no: usize) -> Result<bool, String> {
    match val {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!(
            "{}:{}: {field} must be 'true' or 'false'",
            path.display(),
            line_no
        )),
    }
}

fn parse_runner(
    val: &str,
    field: &str,
    manifest_path: &Path,
    line_no: usize,
) -> Result<Vec<String>, String> {
    if val.starts_with('[') {
        let parts = parse_toml_string_array(val, manifest_path, line_no)?;
        if parts.is_empty() {
            return Err(format!(
                "{}:{}: {field} cannot be empty",
                manifest_path.display(),
                line_no
            ));
        }
        Ok(parts)
    } else {
        let cmd = parse_toml_string(val, manifest_path, line_no)?;
        let parts: Vec<String> = cmd.split_whitespace().map(|s| s.to_owned()).collect();
        if parts.is_empty() {
            return Err(format!(
                "{}:{}: {field} cannot be empty",
                manifest_path.display(),
                line_no
            ));
        }
        Ok(parts)
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
        } else if b == b'"' {
            in_quotes = true;
        } else if b == b'#' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn parse_toml_string(val: &str, path: &Path, line_no: usize) -> Result<String, String> {
    let bytes = val.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return Err(format!(
            "{}:{}: expected quoted string",
            path.display(),
            line_no
        ));
    }
    let inner = &val[1..val.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                return Err(format!(
                    "{}:{}: unexpected unescaped '\"' in string (missing comma?)",
                    path.display(),
                    line_no
                ));
            }
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    return Err(format!(
                        "{}:{}: unsupported escape sequence '\\{other}' in string",
                        path.display(),
                        line_no
                    ));
                }
                None => {
                    return Err(format!(
                        "{}:{}: unterminated escape sequence in string",
                        path.display(),
                        line_no
                    ));
                }
            },
            other => out.push(other),
        }
    }
    Ok(out)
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
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, b) in inner.bytes().enumerate() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            continue;
        }
        match b {
            b'"' => in_quotes = true,
            b',' => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if in_quotes {
        return Err(format!(
            "{}:{}: unterminated string literal in array",
            path.display(),
            line_no
        ));
    }
    parts.push(&inner[start..]);
    let last_idx = parts.len() - 1;
    let mut out = Vec::new();
    for (idx, part) in parts.into_iter().enumerate() {
        let p = part.trim();
        if p.is_empty() {
            if idx == last_idx && idx > 0 {
                continue;
            }
            return Err(format!(
                "{}:{}: unexpected empty element in string array",
                path.display(),
                line_no
            ));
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

fn parse_positive_u64(val: &str, field: &str, path: &Path, line_no: usize) -> Result<u64, String> {
    if val.is_empty()
        || val.starts_with('_')
        || val.ends_with('_')
        || val.contains("__")
        || !val.bytes().all(|b| b.is_ascii_digit() || b == b'_')
    {
        return Err(format!(
            "{}:{}: invalid {field} '{val}' (expected positive integer seconds >= 1)",
            path.display(),
            line_no
        ));
    }
    let cleaned: String = val.chars().filter(|&c| c != '_').collect();
    let parsed = cleaned.parse::<u64>().map_err(|e| match e.kind() {
        std::num::IntErrorKind::PosOverflow => format!(
            "{}:{}: {field} '{val}' overflows u64",
            path.display(),
            line_no
        ),
        _ => format!(
            "{}:{}: invalid {field} '{val}' (expected positive integer seconds >= 1)",
            path.display(),
            line_no
        ),
    })?;
    if parsed == 0 {
        return Err(format!(
            "{}:{}: {field} must be greater than 0",
            path.display(),
            line_no
        ));
    }
    Ok(parsed)
}
