use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::layout::{BoardProfile, PrivilegeMode};

#[derive(Debug)]
pub struct QemuResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Builds the QEMU command-line arguments for the given board profile and ELF image.
pub fn qemu_args(board: &BoardProfile, elf: &Path) -> Vec<String> {
    qemu_args_with_gdb(board, elf, false)
}

/// Builds QEMU arguments, optionally enabling the GDB server stub (`-s -S`, listening on `tcp::1234`).
pub fn qemu_args_with_gdb(board: &BoardProfile, elf: &Path, gdb: bool) -> Vec<String> {
    let machine = if board.target_triple.starts_with("aarch64")
        && board.privilege == PrivilegeMode::El2
        && board.qemu_machine == "virt"
    {
        "virt,virtualization=on".to_owned()
    } else {
        board.qemu_machine.clone()
    };
    let mut args = vec!["-machine".to_owned(), machine];
    if let Some(ref cpu) = board.qemu_cpu {
        args.push("-cpu".to_owned());
        args.push(cpu.clone());
    }
    if board.qemu_bios_none {
        args.push("-bios".to_owned());
        args.push("none".to_owned());
    }
    args.extend([
        "-nographic".to_owned(),
        "-serial".to_owned(),
        "stdio".to_owned(),
        "-monitor".to_owned(),
        "none".to_owned(),
    ]);
    if board.pvh_boot {
        args.push("-device".to_owned());
        args.push("isa-debug-exit,iobase=0xf4,iosize=0x04".to_owned());
    }
    if gdb {
        args.push("-s".to_owned());
        args.push("-S".to_owned());
    }
    args.extend(["-kernel".to_owned(), elf.display().to_string()]);
    args
}

/// Resolves a custom `target.runner` command from `mantle.toml`, substituting `{elf}` or appending the ELF path.
pub fn runner_command(board: &BoardProfile, elf: &Path) -> Option<(String, Vec<String>)> {
    let parts = board.runner.as_ref()?;
    let (prog, rest) = parts.split_first()?;
    let elf_str = elf.display().to_string();
    let mut had_placeholder = false;
    let mut args: Vec<String> = rest
        .iter()
        .map(|a| {
            if a.contains("{elf}") {
                had_placeholder = true;
                a.replace("{elf}", &elf_str)
            } else {
                a.clone()
            }
        })
        .collect();
    if !had_placeholder {
        args.push(elf_str);
    }
    Some((prog.clone(), args))
}

/// Runs the compiled ELF interactively in QEMU (or custom `target.runner`), streaming output to stdout.
pub fn run_interactive(board: &BoardProfile, elf: &Path) -> Result<i32, String> {
    run_interactive_gdb(board, elf, false)
}

/// Runs the compiled ELF interactively in QEMU (or custom `target.runner`), optionally paused for GDB on `tcp::1234`.
pub fn run_interactive_gdb(board: &BoardProfile, elf: &Path, gdb: bool) -> Result<i32, String> {
    if !gdb && let Some((prog, args)) = runner_command(board, elf) {
        let status = Command::new(&prog)
            .args(&args)
            .status()
            .map_err(|e| format!("failed to launch custom runner '{prog}': {e}"))?;
        return Ok(status.code().unwrap_or(1));
    }
    let status = Command::new(&board.qemu_bin)
        .args(qemu_args_with_gdb(board, elf, gdb))
        .status()
        .map_err(|e| {
            format!(
                "failed to launch '{}' (is QEMU installed on PATH?): {e}",
                board.qemu_bin
            )
        })?;

    Ok(normalize_qemu_exit_code(board, status.code().unwrap_or(1)))
}

/// Normalizes QEMU's `isa-debug-exit` status code on `x86_64-pvh` targets.
/// Writing `val` to port `0xF4` makes QEMU exit with `(val << 1) | 1` (`0` -> `1`, `1` -> `3`).
fn normalize_qemu_exit_code(board: &BoardProfile, raw: i32) -> i32 {
    if board.pvh_boot && raw > 0 && (raw & 1) == 1 {
        raw >> 1
    } else {
        raw
    }
}

/// Builds QEMU arguments for `mantle test`, enabling ARM semihosting on Cortex-M so `SYS_EXIT`
/// shuts QEMU down cleanly once the test suite completes.
pub fn qemu_args_for_test(board: &BoardProfile, elf: &Path) -> Vec<String> {
    let mut args = qemu_args_with_gdb(board, elf, false);
    if board.output_arch == "arm" {
        args.push("-semihosting-config".to_owned());
        args.push("enable=on,target=native".to_owned());
    }
    args
}

/// Runs the compiled ELF in QEMU and captures UART output with a timeout (for automated tests).
pub fn run_captured(
    board: &BoardProfile,
    elf: &Path,
    timeout: Duration,
) -> Result<QemuResult, String> {
    run_captured_with_args(board, qemu_args(board, elf), elf, timeout)
}

/// Runs a compiled `@test` runner ELF in QEMU and captures UART output with a timeout.
pub fn run_captured_test(
    board: &BoardProfile,
    elf: &Path,
    timeout: Duration,
) -> Result<QemuResult, String> {
    run_captured_with_args(board, qemu_args_for_test(board, elf), elf, timeout)
}

fn run_captured_with_args(
    board: &BoardProfile,
    args: Vec<String>,
    elf: &Path,
    timeout: Duration,
) -> Result<QemuResult, String> {
    let mut child = Command::new(&board.qemu_bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            format!(
                "failed to launch '{}' (is QEMU installed on PATH?): {e}",
                board.qemu_bin
            )
        })?;

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "QEMU timed out after {:.1}s running '{}'",
                        timeout.as_secs_f64(),
                        elf.display()
                    ));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(format!("failed waiting on QEMU: {e}")),
        }
    };

    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }

    Ok(QemuResult {
        exit_code: normalize_qemu_exit_code(board, status.code().unwrap_or(1)),
        stdout,
        stderr,
    })
}
