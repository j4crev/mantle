use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Elf,
    Bin,
    Hex,
    Obj,
}

impl OutputFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "elf" => Some(OutputFormat::Elf),
            "bin" | "binary" => Some(OutputFormat::Bin),
            "hex" | "ihex" => Some(OutputFormat::Hex),
            "obj" | "object" | "o" => Some(OutputFormat::Obj),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::Elf => "elf",
            OutputFormat::Bin => "bin",
            OutputFormat::Hex => "hex",
            OutputFormat::Obj => "o",
        }
    }
}

struct LoadSegment<'a> {
    addr: u64,
    bytes: &'a [u8],
}

/// Extracts `PT_LOAD` segments with `p_filesz > 0` from an ELF32 or ELF64 little-endian binary.
fn extract_load_segments(elf: &[u8]) -> Result<(u64, Vec<LoadSegment<'_>>), String> {
    if elf.len() < 52 || &elf[0..4] != b"\x7fELF" {
        return Err("format conversion failed: input is not a valid ELF file".into());
    }
    if elf[5] != 1 {
        return Err("format conversion failed: only little-endian ELF is supported".into());
    }

    let mut segments = Vec::new();
    let entry: u64;

    match elf[4] {
        // ELFCLASS64
        2 => {
            if elf.len() < 64 {
                return Err("format conversion failed: truncated ELF64 header".into());
            }
            entry = read_u64(elf, 24);
            let phoff = read_u64(elf, 32) as usize;
            let phentsize = read_u16(elf, 54) as usize;
            let phnum = read_u16(elf, 56) as usize;
            if phentsize < 56 && phnum > 0 {
                return Err("format conversion failed: invalid ELF64 program header size".into());
            }
            for i in 0..phnum {
                let off = phoff + i * phentsize;
                let Some(ph) = elf.get(off..off + phentsize) else {
                    break;
                };
                let p_type = read_u32(ph, 0);
                if p_type != 1 {
                    continue; // PT_LOAD == 1
                }
                let p_offset = read_u64(ph, 8) as usize;
                let p_vaddr = read_u64(ph, 16);
                let p_paddr = read_u64(ph, 24);
                let p_filesz = read_u64(ph, 32) as usize;
                if p_filesz == 0 {
                    continue;
                }
                let Some(slice) = elf.get(p_offset..p_offset + p_filesz) else {
                    return Err("format conversion failed: PT_LOAD segment out of bounds".into());
                };
                let addr = if p_paddr != 0 { p_paddr } else { p_vaddr };
                segments.push(LoadSegment { addr, bytes: slice });
            }
        }
        // ELFCLASS32
        1 => {
            entry = read_u32(elf, 24) as u64;
            let phoff = read_u32(elf, 28) as usize;
            let phentsize = read_u16(elf, 42) as usize;
            let phnum = read_u16(elf, 44) as usize;
            if phentsize < 32 && phnum > 0 {
                return Err("format conversion failed: invalid ELF32 program header size".into());
            }
            for i in 0..phnum {
                let off = phoff + i * phentsize;
                let Some(ph) = elf.get(off..off + phentsize) else {
                    break;
                };
                let p_type = read_u32(ph, 0);
                if p_type != 1 {
                    continue;
                }
                let p_offset = read_u32(ph, 4) as usize;
                let p_vaddr = read_u32(ph, 8) as u64;
                let p_paddr = read_u32(ph, 12) as u64;
                let p_filesz = read_u32(ph, 16) as usize;
                if p_filesz == 0 {
                    continue;
                }
                let Some(slice) = elf.get(p_offset..p_offset + p_filesz) else {
                    return Err("format conversion failed: PT_LOAD segment out of bounds".into());
                };
                let addr = if p_paddr != 0 { p_paddr } else { p_vaddr };
                segments.push(LoadSegment { addr, bytes: slice });
            }
        }
        other => {
            return Err(format!(
                "format conversion failed: unsupported ELF class {other}"
            ));
        }
    }

    segments.sort_by_key(|s| s.addr);
    Ok((entry, segments))
}

/// Converts a linked ELF binary into a raw flat binary image (like `objcopy -O binary`).
pub fn elf_to_bin(elf: &[u8]) -> Result<Vec<u8>, String> {
    let (_entry, segments) = extract_load_segments(elf)?;
    let Some(first) = segments.first() else {
        return Ok(Vec::new());
    };
    let base = first.addr;
    let mut out = Vec::new();
    for seg in &segments {
        let rel = seg
            .addr
            .checked_sub(base)
            .ok_or_else(|| "segment address underflow".to_string())? as usize;
        if rel > out.len() {
            out.resize(rel, 0u8);
        }
        let end = rel + seg.bytes.len();
        if end > out.len() {
            out.resize(end, 0u8);
        }
        out[rel..end].copy_from_slice(seg.bytes);
    }
    Ok(out)
}

/// Converts a linked ELF binary into standard Intel HEX (I32HEX) text.
pub fn elf_to_ihex(elf: &[u8]) -> Result<String, String> {
    let (entry, segments) = extract_load_segments(elf)?;
    let mut out = String::new();
    let mut current_upper: Option<u16> = None;

    for seg in &segments {
        let mut offset = 0usize;
        while offset < seg.bytes.len() {
            let addr = seg.addr + offset as u64;
            if addr > u32::MAX as u64 {
                return Err(format!(
                    "Intel HEX supports 32-bit addresses only, found segment at 0x{addr:x}"
                ));
            }
            let addr32 = addr as u32;
            let upper = (addr32 >> 16) as u16;
            let lower = (addr32 & 0xffff) as u16;

            if current_upper != Some(upper) {
                write_ihex_record(&mut out, 0x0000, 0x04, &upper.to_be_bytes());
                current_upper = Some(upper);
            }

            // Never cross a 64 KiB boundary in a single data record; cap at 16 bytes per line.
            let max_in_page = (0x10000u32 - lower as u32) as usize;
            let chunk_len = (seg.bytes.len() - offset).min(16).min(max_in_page);
            write_ihex_record(
                &mut out,
                lower,
                0x00,
                &seg.bytes[offset..offset + chunk_len],
            );
            offset += chunk_len;
        }
    }

    if entry <= u32::MAX as u64 {
        let e32 = entry as u32;
        write_ihex_record(&mut out, 0x0000, 0x05, &e32.to_be_bytes());
    }
    // EOF record
    write_ihex_record(&mut out, 0x0000, 0x01, &[]);
    Ok(out)
}

fn write_ihex_record(out: &mut String, addr: u16, rec_type: u8, data: &[u8]) {
    let len = data.len() as u8;
    let hi = (addr >> 8) as u8;
    let lo = (addr & 0xff) as u8;
    let mut sum: u8 = len.wrapping_add(hi).wrapping_add(lo).wrapping_add(rec_type);
    write!(out, ":{len:02X}{addr:04X}{rec_type:02X}").unwrap();
    for &b in data {
        sum = sum.wrapping_add(b);
        write!(out, "{b:02X}").unwrap();
    }
    let checksum = (!sum).wrapping_add(1);
    writeln!(out, "{checksum:02X}").unwrap();
}

fn read_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn read_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn read_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}
