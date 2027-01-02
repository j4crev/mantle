/// Auto-detects the native host LLVM target triple (Linux `x86_64`/`aarch64`/`riscv64`,
/// macOS `arm64`/`x86_64`, etc.) via `clang -dumpmachine`, falling back to `std::env::consts`.
pub fn detect_host_triple() -> String {
    if let Ok(out) = std::process::Command::new("clang")
        .arg("-dumpmachine")
        .output()
        && out.status.success()
    {
        let triple = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !triple.is_empty() {
            return triple;
        }
    }
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu".into(),
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu".into(),
        ("x86_64", "macos") => "x86_64-apple-darwin".into(),
        ("aarch64", "macos") => "arm64-apple-darwin".into(),
        ("riscv64", "linux") => "riscv64-unknown-linux-gnu".into(),
        (arch, os) => format!("{arch}-unknown-{os}"),
    }
}

#[derive(Debug, Clone)]
pub struct MemoryRegion {
    pub name: String,
    pub origin: u64,
    pub length: u64,
    pub perms: String,
    pub noload: bool,
    pub sections: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrivilegeMode {
    /// Board default: Machine mode on RISC-V, EL1 on AArch64, privileged on Cortex-M, ring 0 on x86_64.
    #[default]
    Default,
    /// RISC-V Machine mode (`mstatus`, `"interrupt"="machine"`, `mret`).
    Machine,
    /// RISC-V Supervisor mode (`sstatus`, `"interrupt"="supervisor"`, `sret`).
    Supervisor,
    /// AArch64 Exception Level 1 (`CPACR_EL1`, `VBAR_EL1`, `tlbi vmalle1`).
    El1,
    /// AArch64 Exception Level 2 (`CPTR_EL2`, `VBAR_EL2`, `tlbi alle2`).
    El2,
}

impl PrivilegeMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "default" => Some(Self::Default),
            "machine" | "m" => Some(Self::Machine),
            "supervisor" | "s" => Some(Self::Supervisor),
            "el1" | "EL1" => Some(Self::El1),
            "el2" | "EL2" => Some(Self::El2),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Machine => "machine",
            Self::Supervisor => "supervisor",
            Self::El1 => "el1",
            Self::El2 => "el2",
        }
    }

    pub fn is_riscv_supervisor(self) -> bool {
        self == Self::Supervisor
    }

    pub fn is_aarch64_el2(self) -> bool {
        self == Self::El2
    }
}

#[derive(Debug, Clone)]
pub struct BoardProfile {
    pub name: String,
    pub target_triple: String,
    pub ptr_bits: u8,
    pub has_fpu: bool,
    pub smp: bool,
    pub privilege: PrivilegeMode,
    pub pvh_boot: bool,
    pub march: Option<String>,
    pub mcpu: Option<String>,
    pub mabi: Option<String>,
    pub mcmodel: Option<String>,
    pub extra_clang_flags: Vec<String>,
    pub output_arch: String,
    pub flash_origin: Option<u64>,
    pub flash_length: Option<u64>,
    pub ram_origin: u64,
    pub ram_length: u64,
    pub extra_regions: Vec<MemoryRegion>,
    pub stack_size: u64,
    /// Worst-case bytes pushed onto `sp` automatically by CPU hardware on IRQ entry
    /// (not included in LLVM `.stack_sizes`). E.g. 36 B on ARM Cortex-M4 (32 B basic frame + 4 B align).
    pub irq_hw_frame_bytes: u64,
    pub qemu_bin: String,
    pub qemu_machine: String,
    pub qemu_cpu: Option<String>,
    pub qemu_bios_none: bool,
    /// Optional custom runner command (e.g. `["probe-rs", "run", "--chip", "STM32F407VG", "{elf}"]`).
    pub runner: Option<Vec<String>>,
}

impl BoardProfile {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "riscv64-qemu-virt" | "qemu-virt" => Some(Self::riscv64_qemu_virt()),
            "riscv64-qemu-virt-fp" => Some(Self::riscv64_qemu_virt_fp()),
            "riscv32-esp32c3" | "riscv32" | "rv32imac" => Some(Self::riscv32_esp32c3()),
            "aarch64-qemu-virt" => Some(Self::aarch64_qemu_virt()),
            "arm-cortex-m0+" | "cortex-m0+" | "arm-cortex-m0plus" | "rp2040" => {
                Some(Self::arm_cortex_m0plus())
            }
            "arm-cortex-m4" | "cortex-m4" | "thumbv7em" => Some(Self::arm_cortex_m4()),
            "arm-cortex-m4f" | "cortex-m4f" | "thumbv7em-hf" => Some(Self::arm_cortex_m4f()),
            "arm-cortex-m4-qemu" | "cortex-m4-qemu" | "mps2-an386" => {
                Some(Self::arm_cortex_m4_qemu())
            }
            "arm-cortex-m33" | "cortex-m33" | "thumbv8m" => Some(Self::arm_cortex_m33()),
            "x86_64-freestanding" | "x86_64" => Some(Self::x86_64_freestanding()),
            "x86_64-pvh" | "pvh" | "firecracker" => Some(Self::x86_64_pvh()),
            _ => None,
        }
    }

    pub fn supported_names() -> &'static str {
        "riscv64-qemu-virt, riscv64-qemu-virt-fp, riscv32-esp32c3, aarch64-qemu-virt, arm-cortex-m0+, arm-cortex-m4, arm-cortex-m4f, arm-cortex-m4-qemu, arm-cortex-m33, x86_64-freestanding, x86_64-pvh"
    }

    pub fn validate_privilege(&self) -> Result<(), String> {
        match self.privilege {
            PrivilegeMode::Default => Ok(()),
            PrivilegeMode::Machine | PrivilegeMode::Supervisor => {
                if self.target_triple.starts_with("riscv") {
                    Ok(())
                } else {
                    Err(format!(
                        "privilege mode '{}' is only supported on RISC-V targets (current target: '{}')",
                        self.privilege.as_str(),
                        self.target_triple
                    ))
                }
            }
            PrivilegeMode::El1 | PrivilegeMode::El2 => {
                if self.target_triple.starts_with("aarch64") {
                    Ok(())
                } else {
                    Err(format!(
                        "privilege mode '{}' is only supported on AArch64 targets (current target: '{}')",
                        self.privilege.as_str(),
                        self.target_triple
                    ))
                }
            }
        }
    }

    pub fn riscv64_qemu_virt() -> Self {
        Self {
            name: "riscv64-qemu-virt".into(),
            target_triple: "riscv64-unknown-none-elf".into(),
            ptr_bits: 64,
            has_fpu: false,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: Some("rv64imac".into()),
            mcpu: None,
            mabi: Some("lp64".into()),
            mcmodel: Some("medany".into()),
            extra_clang_flags: Vec::new(),
            output_arch: "riscv".into(),
            flash_origin: None,
            flash_length: None,
            ram_origin: 0x8000_0000,
            ram_length: 128 * 1024 * 1024, // 128 MiB
            stack_size: 64 * 1024,         // 64 KiB
            irq_hw_frame_bytes: 0,
            qemu_bin: "qemu-system-riscv64".into(),
            qemu_machine: "virt".into(),
            qemu_cpu: None,
            qemu_bios_none: true,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    pub fn riscv64_qemu_virt_fp() -> Self {
        Self {
            name: "riscv64-qemu-virt-fp".into(),
            target_triple: "riscv64-unknown-none-elf".into(),
            ptr_bits: 64,
            has_fpu: true,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: Some("rv64imafdc".into()),
            mcpu: None,
            mabi: Some("lp64d".into()),
            mcmodel: Some("medany".into()),
            extra_clang_flags: Vec::new(),
            output_arch: "riscv".into(),
            flash_origin: None,
            flash_length: None,
            ram_origin: 0x8000_0000,
            ram_length: 128 * 1024 * 1024,
            stack_size: 64 * 1024,
            irq_hw_frame_bytes: 0,
            qemu_bin: "qemu-system-riscv64".into(),
            qemu_machine: "virt".into(),
            qemu_cpu: None,
            qemu_bios_none: true,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    pub fn riscv32_esp32c3() -> Self {
        Self {
            name: "riscv32-esp32c3".into(),
            target_triple: "riscv32-unknown-none-elf".into(),
            ptr_bits: 32,
            has_fpu: false,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: Some("rv32imac".into()),
            mcpu: None,
            mabi: Some("ilp32".into()),
            mcmodel: Some("medany".into()),
            extra_clang_flags: Vec::new(),
            output_arch: "riscv".into(),
            flash_origin: Some(0x4200_0000),
            flash_length: Some(4 * 1024 * 1024), // 4 MiB Flash
            ram_origin: 0x3FC8_0000,
            ram_length: 384 * 1024, // 384 KiB SRAM
            stack_size: 16 * 1024,  // 16 KiB
            irq_hw_frame_bytes: 0,
            qemu_bin: "qemu-system-riscv32".into(),
            qemu_machine: "virt".into(),
            qemu_cpu: None,
            qemu_bios_none: true,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    pub fn aarch64_qemu_virt() -> Self {
        Self {
            name: "aarch64-qemu-virt".into(),
            target_triple: "aarch64-unknown-none-elf".into(),
            ptr_bits: 64,
            has_fpu: true,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: None,
            mcpu: Some("cortex-a53".into()),
            mabi: None,
            mcmodel: None,
            extra_clang_flags: Vec::new(),
            output_arch: "aarch64".into(),
            flash_origin: None,
            flash_length: None,
            ram_origin: 0x4000_0000,
            ram_length: 128 * 1024 * 1024, // 128 MiB
            stack_size: 64 * 1024,         // 64 KiB
            irq_hw_frame_bytes: 208, // AArch64 VBAR_EL1 context-save trampoline (x0..x18, x29, x30)
            qemu_bin: "qemu-system-aarch64".into(),
            qemu_machine: "virt".into(),
            qemu_cpu: Some("cortex-a53".into()),
            qemu_bios_none: false,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    pub fn arm_cortex_m0plus() -> Self {
        Self {
            name: "arm-cortex-m0+".into(),
            target_triple: "thumbv6m-none-eabi".into(),
            ptr_bits: 32,
            has_fpu: false,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: None,
            mcpu: Some("cortex-m0plus".into()),
            mabi: None,
            mcmodel: None,
            extra_clang_flags: Vec::new(),
            output_arch: "arm".into(),
            flash_origin: Some(0x1000_0000),
            flash_length: Some(2 * 1024 * 1024), // 2 MiB Flash (RP2040-style)
            ram_origin: 0x2000_0000,
            ram_length: 256 * 1024, // 256 KiB SRAM
            stack_size: 16 * 1024,  // 16 KiB
            irq_hw_frame_bytes: 36, // 32 B ARMv6-M basic exception frame + 4 B STKALIGN
            qemu_bin: "qemu-system-arm".into(),
            qemu_machine: "microbit".into(),
            qemu_cpu: Some("cortex-m0".into()),
            qemu_bios_none: false,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    pub fn arm_cortex_m4() -> Self {
        Self {
            name: "arm-cortex-m4".into(),
            target_triple: "thumbv7em-none-eabi".into(),
            ptr_bits: 32,
            has_fpu: false,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: None,
            mcpu: Some("cortex-m4".into()),
            mabi: None,
            mcmodel: None,
            extra_clang_flags: Vec::new(),
            output_arch: "arm".into(),
            flash_origin: Some(0x0800_0000),
            flash_length: Some(512 * 1024), // 512 KiB Flash
            ram_origin: 0x2000_0000,
            ram_length: 128 * 1024, // 128 KiB SRAM
            stack_size: 16 * 1024,  // 16 KiB
            irq_hw_frame_bytes: 36, // 32 B ARMv7E-M basic exception frame + 4 B STKALIGN
            qemu_bin: "qemu-system-arm".into(),
            qemu_machine: "mps2-an386".into(),
            qemu_cpu: Some("cortex-m4".into()),
            qemu_bios_none: false,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    pub fn arm_cortex_m4f() -> Self {
        Self {
            name: "arm-cortex-m4f".into(),
            target_triple: "thumbv7em-none-eabihf".into(),
            ptr_bits: 32,
            has_fpu: true,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: None,
            mcpu: Some("cortex-m4".into()),
            mabi: None,
            mcmodel: None,
            extra_clang_flags: vec!["-mfpu=fpv4-sp-d16".into(), "-mfloat-abi=hard".into()],
            output_arch: "arm".into(),
            flash_origin: Some(0x0800_0000),
            flash_length: Some(512 * 1024),
            ram_origin: 0x2000_0000,
            ram_length: 128 * 1024,
            stack_size: 16 * 1024,
            irq_hw_frame_bytes: 108, // 32 B basic + 72 B extended FP frame + 4 B STKALIGN
            qemu_bin: "qemu-system-arm".into(),
            qemu_machine: "mps2-an386".into(),
            qemu_cpu: Some("cortex-m4".into()),
            qemu_bios_none: false,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    pub fn arm_cortex_m4_qemu() -> Self {
        Self {
            name: "arm-cortex-m4-qemu".into(),
            target_triple: "thumbv7em-none-eabi".into(),
            ptr_bits: 32,
            has_fpu: false,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: None,
            mcpu: Some("cortex-m4".into()),
            mabi: None,
            mcmodel: None,
            extra_clang_flags: Vec::new(),
            output_arch: "arm".into(),
            flash_origin: Some(0x0000_0000),
            flash_length: Some(4 * 1024 * 1024), // 4 MiB Flash (MPS2 AN386)
            ram_origin: 0x2000_0000,
            ram_length: 4 * 1024 * 1024, // 4 MiB SRAM (MPS2 AN386)
            stack_size: 16 * 1024,       // 16 KiB
            irq_hw_frame_bytes: 36,      // 32 B ARMv7E-M basic exception frame + 4 B STKALIGN
            qemu_bin: "qemu-system-arm".into(),
            qemu_machine: "mps2-an386".into(),
            qemu_cpu: Some("cortex-m4".into()),
            qemu_bios_none: false,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    pub fn arm_cortex_m33() -> Self {
        Self {
            name: "arm-cortex-m33".into(),
            target_triple: "thumbv8m.main-none-eabi".into(),
            ptr_bits: 32,
            has_fpu: false,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: None,
            mcpu: Some("cortex-m33".into()),
            mabi: None,
            mcmodel: None,
            extra_clang_flags: Vec::new(),
            output_arch: "arm".into(),
            flash_origin: Some(0x0800_0000),
            flash_length: Some(512 * 1024), // 512 KiB Flash
            ram_origin: 0x2000_0000,
            ram_length: 128 * 1024, // 128 KiB SRAM
            stack_size: 16 * 1024,  // 16 KiB
            irq_hw_frame_bytes: 36, // 32 B ARMv8-M basic exception frame + 4 B STKALIGN
            qemu_bin: "qemu-system-arm".into(),
            qemu_machine: "mps2-an505".into(),
            qemu_cpu: Some("cortex-m33".into()),
            qemu_bios_none: false,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    pub fn x86_64_freestanding() -> Self {
        Self {
            name: "x86_64-freestanding".into(),
            target_triple: "x86_64-unknown-none-elf".into(),
            ptr_bits: 64,
            has_fpu: false,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: None,
            mcpu: None,
            mabi: None,
            mcmodel: None,
            extra_clang_flags: vec![
                "-mno-red-zone".into(),
                "-mno-mmx".into(),
                "-mno-sse".into(),
                "-mno-sse2".into(),
            ],
            output_arch: "i386:x86-64".into(),
            flash_origin: None,
            flash_length: None,
            ram_origin: 0x0010_0000,
            ram_length: 128 * 1024 * 1024, // 128 MiB
            stack_size: 64 * 1024,         // 64 KiB
            irq_hw_frame_bytes: 0,
            qemu_bin: "qemu-system-x86_64".into(),
            qemu_machine: "q35".into(),
            qemu_cpu: None,
            qemu_bios_none: false,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    /// Cloud-unikernel x86_64 PVH boot profile (direct ELF boot in QEMU `-kernel` and Firecracker).
    pub fn x86_64_pvh() -> Self {
        Self {
            name: "x86_64-pvh".into(),
            target_triple: "x86_64-unknown-none-elf".into(),
            ptr_bits: 64,
            has_fpu: false,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: true,
            march: None,
            mcpu: None,
            mabi: None,
            mcmodel: None,
            extra_clang_flags: vec![
                "-mno-red-zone".into(),
                "-mno-mmx".into(),
                "-mno-sse".into(),
                "-mno-sse2".into(),
            ],
            output_arch: "i386:x86-64".into(),
            flash_origin: None,
            flash_length: None,
            ram_origin: 0x0010_0000,
            ram_length: 128 * 1024 * 1024, // 128 MiB
            stack_size: 64 * 1024,         // 64 KiB
            irq_hw_frame_bytes: 160,       // 40 B x86_64 hw frame + 120 B 15-GPR iretq trampoline
            qemu_bin: "qemu-system-x86_64".into(),
            qemu_machine: "microvm,isa-serial=on,rtc=off".into(),
            qemu_cpu: None,
            qemu_bios_none: false,
            extra_regions: Vec::new(),
            runner: None,
        }
    }

    /// Native host target profile used by `--host` (`mantle test --host`,
    /// `mantle build --host --format obj`, `mantle check --host`).
    pub fn host() -> Self {
        let triple = detect_host_triple();
        let output_arch = if triple.starts_with("x86_64") {
            "i386:x86-64"
        } else if triple.starts_with("aarch64") || triple.starts_with("arm64") {
            "aarch64"
        } else if triple.starts_with("riscv") {
            "riscv"
        } else {
            "host"
        };
        Self {
            name: "host".into(),
            target_triple: triple,
            ptr_bits: usize::BITS as u8,
            has_fpu: true,
            smp: false,
            privilege: PrivilegeMode::Default,
            pvh_boot: false,
            march: None,
            mcpu: None,
            mabi: None,
            mcmodel: None,
            extra_clang_flags: Vec::new(),
            output_arch: output_arch.into(),
            flash_origin: None,
            flash_length: None,
            ram_origin: 0,
            ram_length: 0,
            extra_regions: Vec::new(),
            stack_size: 0,
            irq_hw_frame_bytes: 0,
            qemu_bin: String::new(),
            qemu_machine: String::new(),
            qemu_cpu: None,
            qemu_bios_none: false,
            runner: None,
        }
    }

    pub fn builtin_linker_symbols(&self) -> Vec<String> {
        let mut syms: Vec<String> = vec![
            "__text_start".into(),
            "__text_end".into(),
            "__rodata_start".into(),
            "__rodata_end".into(),
            "__data_start".into(),
            "__data_end".into(),
            "__bss_start".into(),
            "__bss_end".into(),
            "__percpu_start".into(),
            "__percpu_end".into(),
            "__stack_bottom".into(),
            "__stack_top".into(),
        ];
        if self.flash_origin.is_some() {
            syms.push("__data_load".into());
        }
        for reg in &self.extra_regions {
            syms.push(format!("__{}_start", reg.name));
            syms.push(format!("__{}_end", reg.name));
        }
        syms
    }

    pub fn generate_linker_script(&self, entry_symbol: &str) -> String {
        let mut extra_mem = String::new();
        let mut extra_secs = String::new();
        for reg in &self.extra_regions {
            let region_id = reg.name.to_ascii_uppercase();
            let perms = if reg.perms.is_empty() {
                "rw"
            } else {
                reg.perms.as_str()
            };
            extra_mem.push_str(&format!(
                "    {region_id} ({perms}) : ORIGIN = 0x{:08x}, LENGTH = 0x{:x}\n",
                reg.origin, reg.length
            ));
            let noload_str = if reg.noload { " (NOLOAD)" } else { "" };
            let mut inputs = String::new();
            for sec in &reg.sections {
                inputs.push_str(&format!("        *({sec} {sec}.*)\n"));
            }
            if inputs.is_empty() {
                inputs.push_str(&format!("        *(.{} .{}.*)\n", reg.name, reg.name));
            }
            extra_secs.push_str(&format!(
                "\n    .{name}{noload_str} : ALIGN(8) {{\n        __{name}_start = .;\n{inputs}        . = ALIGN(8);\n        __{name}_end = .;\n    }} > {region_id}\n",
                name = reg.name,
            ));
        }

        if let (Some(flash_orig), Some(flash_len)) = (self.flash_origin, self.flash_length) {
            return format!(
                r#"/* Auto-generated by Mantle for board '{board}' */
OUTPUT_ARCH({arch})
ENTRY({entry})

MEMORY {{
    FLASH (rx)  : ORIGIN = 0x{flash_orig:08x}, LENGTH = 0x{flash_len:x}
    RAM   (rwx) : ORIGIN = 0x{ram_origin:08x}, LENGTH = 0x{ram_length:x}
{extra_mem}}}

SECTIONS {{
    .text : {{
        __text_start = .;
        KEEP(*(.vectors))
        KEEP(*(.text.entry))
        KEEP(*(.text.task))
        KEEP(*(.text.irq))
        *(.text .text.*)
        __text_end = .;
    }} > FLASH

    .rodata : ALIGN(4) {{
        __rodata_start = .;
        *(.rodata .rodata.*)
        . = ALIGN(4);
        __rodata_end = .;
    }} > FLASH

    .data : ALIGN(4) {{
        __data_start = .;
        *(.data .data.*)
        . = ALIGN(4);
        __data_end = .;
    }} > RAM AT > FLASH
    __data_load = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(4) {{
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(4);
        __bss_end = .;
    }} > RAM

    .percpu (NOLOAD) : ALIGN(8) {{
        __percpu_start = .;
        *(.percpu .percpu.*)
        . = ALIGN(8);
        __percpu_end = .;
    }} > RAM{extra_secs}

    .stack (NOLOAD) : ALIGN(16) {{
        __stack_bottom = .;
        . += 0x{stack_size:x};
        . = ALIGN(16);
        __stack_top = .;
    }} > RAM

    /DISCARD/ : {{
        *(.ARM.exidx*)
        *(.eh_frame*)
        *(.note*)
        *(.comment*)
    }}
}}
"#,
                board = self.name,
                arch = self.output_arch,
                entry = entry_symbol,
                flash_orig = flash_orig,
                flash_len = flash_len,
                ram_origin = self.ram_origin,
                ram_length = self.ram_length,
                stack_size = self.stack_size,
            );
        }

        let pvh_note_sec = if self.pvh_boot {
            "\n    .note.Xen : ALIGN(4) {\n        KEEP(*(.note.Xen))\n    } > RAM\n"
        } else {
            ""
        };
        let pvh_pt_sec = if self.pvh_boot {
            "\n    .pvh_pt (NOLOAD) : ALIGN(4096) {\n        KEEP(*(.pvh_pt))\n    } > RAM\n"
        } else {
            ""
        };
        let discard_note = if self.pvh_boot {
            ""
        } else {
            "\n        *(.note*)"
        };

        format!(
            r#"/* Auto-generated by Mantle for board '{board}' */
OUTPUT_ARCH({arch})
ENTRY({entry})

MEMORY {{
    RAM (rwx) : ORIGIN = 0x{ram_origin:08x}, LENGTH = 0x{ram_length:x}
{extra_mem}}}

SECTIONS {{
    . = ORIGIN(RAM);{pvh_note_sec}

    .text : {{
        __text_start = .;
        KEEP(*(.text.entry))
        KEEP(*(.text.task))
        KEEP(*(.text.irq))
        *(.text .text.*)
        KEEP(*(.text.vectors))
        __text_end = .;
    }} > RAM

    .rodata : ALIGN(8) {{
        __rodata_start = .;
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
        . = ALIGN(8);
        __rodata_end = .;
    }} > RAM

    .data : ALIGN(8) {{
        __data_start = .;
        *(.data .data.*)
        *(.sdata .sdata.*)
        . = ALIGN(8);
        __data_end = .;
    }} > RAM

    .bss (NOLOAD) : ALIGN(8) {{
        __bss_start = .;
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        . = ALIGN(8);
        __bss_end = .;
    }} > RAM{pvh_pt_sec}

    .percpu (NOLOAD) : ALIGN(8) {{
        __percpu_start = .;
        *(.percpu .percpu.*)
        . = ALIGN(8);
        __percpu_end = .;
    }} > RAM{extra_secs}

    .stack (NOLOAD) : ALIGN(16) {{
        __stack_bottom = .;
        . += 0x{stack_size:x};
        . = ALIGN(16);
        __stack_top = .;
    }} > RAM

    /DISCARD/ : {{
        *(.eh_frame*){discard_note}
        *(.comment*)
    }}
}}
"#,
            board = self.name,
            arch = self.output_arch,
            entry = entry_symbol,
            ram_origin = self.ram_origin,
            ram_length = self.ram_length,
            stack_size = self.stack_size,
        )
    }
}
