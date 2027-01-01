//! Host tests, and boot tests that run the kernel's self-tests in QEMU.

use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};

use crate::arch::Arch;
use crate::build::{self, BuildOptions};
use crate::qemu::{self, QemuOptions};
use crate::util::{self, Result};

/// Printed by the kernel once boot has finished, just before the shell.
const BOOTED: &str = "Dynamix active";

#[derive(Args)]
pub struct TestOptions {
    /// Boot in QEMU with the self-tests, instead of running the host tests
    #[arg(long)]
    boot: bool,
    /// Targets to boot [default: all]
    #[arg(requires = "boot")]
    arches: Vec<Arch>,
    /// Seconds each boot may take
    #[arg(long, default_value_t = 60, requires = "boot")]
    timeout: u64,
}

pub fn test(options: &TestOptions) -> Result {
    if !options.boot {
        return host_tests();
    }
    let arches = if options.arches.is_empty() { Arch::value_variants() } else { &options.arches };
    let timeout = Duration::from_secs(options.timeout);

    let mut failed = Vec::new();
    for &arch in arches {
        println!("== boot test: {}", arch.target());
        if let Err(error) = boot_test(arch, timeout) {
            println!("FAILED: {error}");
            failed.push(arch.target());
        }
    }
    if failed.is_empty() {
        println!("all boot tests passed");
        Ok(())
    } else {
        Err(format!("boot tests failed: {}", failed.join(", ")))
    }
}

fn host_tests() -> Result {
    util::run(util::cargo().args([
        "test",
        "--package",
        "dynamix-hosttests",
        "--features",
        "host-tests",
        "--target",
        &util::host()?,
    ]))
}

/// Kills QEMU however the test ends.
struct Guest(Child);

impl Drop for Guest {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn boot_test(arch: Arch, timeout: Duration) -> Result {
    let image = build::build(arch, &BuildOptions::selftest())?;
    let mut command = qemu::command(arch, &image, &QemuOptions::headless());
    let mut guest = Guest(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", arch.qemu()))?,
    );

    let serial = guest.0.stdout.take().expect("stdout is piped");
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        let mut serial = BufReader::new(serial);
        let mut line = Vec::new();
        while serial.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
            if sender.send(String::from_utf8_lossy(&line).trim_end().to_owned()).is_err() {
                break;
            }
            line.clear();
        }
    });

    let deadline = Instant::now() + timeout;
    let mut transcript = Vec::new();
    let mut passed = 0;
    let mut problem = None;
    let mut end = deadline;
    loop {
        match lines.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(line) => {
                if line.contains("self-test passed") {
                    passed += 1;
                }
                let bad = line.contains("self-test failed") || line.contains("STAGE FRIGHT");
                let booted = line.contains(BOOTED);
                if bad && problem.is_none() {
                    problem = Some(line.clone());
                    // Collect the rest of the report before stopping.
                    end = deadline.min(Instant::now() + Duration::from_secs(2));
                }
                transcript.push(line);
                if booted {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                problem.get_or_insert_with(|| format!("no `{BOOTED}` within {} s", timeout.as_secs()));
                break;
            }
            Err(RecvTimeoutError::Disconnected) => {
                problem.get_or_insert_with(|| "QEMU exited before the boot finished".into());
                break;
            }
        }
    }

    if problem.is_none() && passed == 0 {
        problem = Some("no self-test reported a result".into());
    }
    match problem {
        None => {
            println!("ok: {passed} self-tests passed");
            Ok(())
        }
        Some(problem) => {
            for line in &transcript {
                println!("  | {line}");
            }
            Err(problem)
        }
    }
}
