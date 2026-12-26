#[derive(Debug, Clone)]
pub struct BoardProfile {
    pub name: String,
    pub target_triple: String,
    pub ptr_bits: u8,
    pub has_fpu: bool,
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
            _ => None,
        }
    }

    pub fn supported_names() -> &'static str {
        "riscv64-qemu-virt, riscv64-qemu-virt-fp, riscv32-esp32c3, aarch64-qemu-virt, arm-cortex-m0+, arm-cortex-m4, arm-cortex-m4f, arm-cortex-m4-qemu, arm-cortex-m33, x86_64-freestanding"
    }

    pub fn riscv64_qemu_virt() -> Self {
        Self {
            name: "riscv64-qemu-virt".into(),
            target_triple: "riscv64-unknown-none-elf".into(),
            ptr_bits: 64,
            has_fpu: false,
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
            runner: None,
        }
    }

    pub fn riscv64_qemu_virt_fp() -> Self {
        Self {
            name: "riscv64-qemu-virt-fp".into(),
            target_triple: "riscv64-unknown-none-elf".into(),
            ptr_bits: 64,
            has_fpu: true,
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
            runner: None,
        }
    }

    pub fn riscv32_esp32c3() -> Self {
        Self {
            name: "riscv32-esp32c3".into(),
            target_triple: "riscv32-unknown-none-elf".into(),
            ptr_bits: 32,
            has_fpu: false,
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
            runner: None,
        }
    }

    pub fn aarch64_qemu_virt() -> Self {
        Self {
            name: "aarch64-qemu-virt".into(),
            target_triple: "aarch64-unknown-none-elf".into(),
            ptr_bits: 64,
            has_fpu: true,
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
            runner: None,
        }
    }

    pub fn arm_cortex_m0plus() -> Self {
        Self {
            name: "arm-cortex-m0+".into(),
            target_triple: "thumbv6m-none-eabi".into(),
            ptr_bits: 32,
            has_fpu: false,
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
            runner: None,
        }
    }

    pub fn arm_cortex_m4() -> Self {
        Self {
            name: "arm-cortex-m4".into(),
            target_triple: "thumbv7em-none-eabi".into(),
            ptr_bits: 32,
            has_fpu: false,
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
            runner: None,
        }
    }

    pub fn arm_cortex_m4f() -> Self {
        Self {
            name: "arm-cortex-m4f".into(),
            target_triple: "thumbv7em-none-eabihf".into(),
            ptr_bits: 32,
            has_fpu: true,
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
            runner: None,
        }
    }

    pub fn arm_cortex_m4_qemu() -> Self {
        Self {
            name: "arm-cortex-m4-qemu".into(),
            target_triple: "thumbv7em-none-eabi".into(),
            ptr_bits: 32,
            has_fpu: false,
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
            runner: None,
        }
    }

    pub fn arm_cortex_m33() -> Self {
        Self {
            name: "arm-cortex-m33".into(),
            target_triple: "thumbv8m.main-none-eabi".into(),
            ptr_bits: 32,
            has_fpu: false,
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
            runner: None,
        }
    }

    pub fn x86_64_freestanding() -> Self {
        Self {
            name: "x86_64-freestanding".into(),
            target_triple: "x86_64-unknown-none-elf".into(),
            ptr_bits: 64,
            has_fpu: false,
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
            runner: None,
        }
    }

    pub fn builtin_linker_symbols(&self) -> &'static [&'static str] {
        if self.flash_origin.is_some() {
            &[
                "__text_start",
                "__text_end",
                "__rodata_start",
                "__rodata_end",
                "__data_start",
                "__data_end",
                "__data_load",
                "__bss_start",
                "__bss_end",
                "__stack_bottom",
                "__stack_top",
            ]
        } else {
            &[
                "__text_start",
                "__text_end",
                "__rodata_start",
                "__rodata_end",
                "__data_start",
                "__data_end",
                "__bss_start",
                "__bss_end",
                "__stack_bottom",
                "__stack_top",
            ]
        }
    }

    pub fn generate_linker_script(&self, entry_symbol: &str) -> String {
        if let (Some(flash_orig), Some(flash_len)) = (self.flash_origin, self.flash_length) {
            return format!(
                r#"/* Auto-generated by Mantle for board '{board}' */
OUTPUT_ARCH({arch})
ENTRY({entry})

MEMORY {{
    FLASH (rx)  : ORIGIN = 0x{flash_orig:08x}, LENGTH = 0x{flash_len:x}
    RAM   (rwx) : ORIGIN = 0x{ram_origin:08x}, LENGTH = 0x{ram_length:x}
}}

SECTIONS {{
    .text : {{
        __text_start = .;
        KEEP(*(.vectors))
        KEEP(*(.text.entry))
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

        format!(
            r#"/* Auto-generated by Mantle for board '{board}' */
OUTPUT_ARCH({arch})
ENTRY({entry})

MEMORY {{
    RAM (rwx) : ORIGIN = 0x{ram_origin:08x}, LENGTH = 0x{ram_length:x}
}}

SECTIONS {{
    . = ORIGIN(RAM);

    .text : {{
        __text_start = .;
        KEEP(*(.text.entry))
        KEEP(*(.text.irq))
        *(.text .text.*)
        . = ALIGN(2048);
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
    }} > RAM

    .stack (NOLOAD) : ALIGN(16) {{
        __stack_bottom = .;
        . += 0x{stack_size:x};
        . = ALIGN(16);
        __stack_top = .;
    }} > RAM

    /DISCARD/ : {{
        *(.eh_frame*)
        *(.note*)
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
