//! Turns the addresses in a fault report into function names.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use object::{Object, ObjectSection, ObjectSymbol, SectionKind, SymbolKind};

use crate::arch::Arch;
use crate::util::{self, Result};

const REPORT_HEADER: &str = "=== DYNAMIX STAGE FRIGHT:";
const ANCHOR_SYMBOL: &str = "dynamix_fault_anchor";
/// How far a symbol without a size is trusted to reach.
const UNSIZED_LIMIT: u64 = 0x10000;

#[derive(Args)]
pub struct SymbolizeOptions {
    /// aarch64, armv7, x64, or the path of a kernel ELF file
    kernel: String,
    /// File holding the serial output [default: standard input]
    log: Option<PathBuf>,
}

struct Symbol<'data> {
    address: u64,
    size: u64,
    name: &'data str,
}

struct Frame<'a> {
    number: u32,
    address: u64,
    /// `pc`, `?` for a stack scan candidate, or empty.
    tag: &'a str,
}

pub fn symbolize(options: &SymbolizeOptions) -> Result {
    let path = kernel_path(&options.kernel)?;
    let data = fs::read(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let (symbols, anchor) = read_symbols(&data).map_err(|error| format!("{}: {error}", path.display()))?;
    let lines = addr2line::Loader::new(&path)
        .map_err(|error| format!("cannot read the line tables of {}: {error}", path.display()))?;

    let log = read_log(options.log.as_deref())?;
    let reports = split_reports(&log);
    if reports.is_empty() {
        return Err(format!("no `{REPORT_HEADER}` report found in the log"));
    }

    println!("symbols: {}", path.display());
    if anchor.is_none() {
        println!("warning: {ANCHOR_SYMBOL} not in the symbol file; assuming load slide 0");
    }

    for report in reports {
        println!("\n{}", report[0]);
        print_summary(&report[1..]);

        let slide = report
            .iter()
            .filter_map(|line| line.strip_prefix("anchor:"))
            .filter_map(|value| hex(value.split_whitespace().next()?))
            .next_back()
            .zip(anchor)
            .map_or(0, |(runtime, linked)| runtime.wrapping_sub(linked));
        if slide != 0 {
            println!("load slide: {slide:#x}");
        }

        let mut scanned = false;
        for frame in report.iter().filter_map(|line| parse_frame(line)) {
            scanned |= frame.tag == "?";
            let mut address = frame.address.wrapping_sub(slide);
            if frame.tag != "pc" {
                // A return address points after the call.
                address = address.wrapping_sub(1);
            }

            let Some((name, offset)) = lookup(&symbols, address) else {
                // Stack scan candidates that are not code are just noise.
                if frame.tag != "?" {
                    println!("  #{:<2} {:#018x} {:<2} ??", frame.number, frame.address, frame.tag);
                }
                continue;
            };
            let location = lines
                .find_location(address)
                .ok()
                .flatten()
                .and_then(|at| Some(format!("  ({}:{})", relative(at.file?), at.line?)))
                .unwrap_or_default();
            println!(
                "  #{:<2} {:#018x} {:<2} {:#}+{offset:#x}{location}",
                frame.number,
                frame.address,
                frame.tag,
                rustc_demangle::demangle(name),
            );
        }
        if scanned {
            println!("  (entries marked ? come from a stack scan: some may be stale)");
        }
    }
    Ok(())
}

/// An architecture name means its most recently built kernel.
fn kernel_path(kernel: &str) -> Result<PathBuf> {
    let Ok(arch) = Arch::from_str(kernel, true) else {
        return Ok(util::absolute(Path::new(kernel)));
    };
    ["debug", "release"]
        .iter()
        .map(|profile| util::target_dir().join(arch.target()).join(profile).join("dynamix_kernel"))
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .max()
        .map(|(_, path)| path)
        .ok_or_else(|| format!("no {kernel} kernel has been built"))
}

/// The function symbols sorted by address, and the anchor's link address.
fn read_symbols(data: &[u8]) -> Result<(Vec<Symbol<'_>>, Option<u64>)> {
    let file = object::File::parse(data).map_err(|error| error.to_string())?;
    let mut symbols: Vec<Symbol> = file
        .symbols()
        .filter(|symbol| symbol.kind() == SymbolKind::Text)
        .filter(|symbol| {
            symbol
                .section_index()
                .and_then(|index| file.section_by_index(index).ok())
                .is_some_and(|section| section.kind() == SectionKind::Text)
        })
        .filter_map(|symbol| {
            Some(Symbol {
                address: symbol.address() & !1, // clear the Thumb bit
                size: symbol.size(),
                name: symbol.name().ok()?,
            })
        })
        .collect();
    if symbols.is_empty() {
        return Err("no function symbols (stripped?)".into());
    }
    symbols.sort_by_key(|symbol| (symbol.address, symbol.size));
    let anchor = symbols
        .iter()
        .find(|symbol| symbol.name == ANCHOR_SYMBOL)
        .map(|symbol| symbol.address);
    Ok((symbols, anchor))
}

fn lookup<'data>(symbols: &[Symbol<'data>], address: u64) -> Option<(&'data str, u64)> {
    let after = symbols.partition_point(|symbol| symbol.address <= address);
    let symbol = &symbols[after.checked_sub(1)?];
    let offset = address - symbol.address;
    let limit = if symbol.size == 0 { UNSIZED_LIMIT } else { symbol.size };
    (offset < limit).then_some((symbol.name, offset))
}

fn read_log(path: Option<&Path>) -> Result<String> {
    let bytes = match path {
        Some(path) => fs::read(util::absolute(path)),
        None => {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes).map(|_| bytes)
        }
    }
    .map_err(|error| format!("cannot read the log: {error}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Each report is its header line followed by everything up to the next one.
fn split_reports(log: &str) -> Vec<Vec<&str>> {
    let mut reports: Vec<Vec<&str>> = Vec::new();
    for line in log.lines() {
        if line.starts_with(REPORT_HEADER) {
            reports.push(vec![line]);
        } else if let Some(report) = reports.last_mut() {
            report.push(line);
        }
    }
    reports
}

/// Cause, pc and address, plus continuation lines (a panic message has several).
fn print_summary(lines: &[&str]) {
    lines
        .iter()
        .take_while(|line| !line.starts_with("registers:") && !line.starts_with("backtrace"))
        .skip_while(|line| !["cause :", "pc    :", "addr  :"].iter().any(|key| line.starts_with(key)))
        .filter(|line| !line.trim().is_empty())
        .for_each(|line| println!("{line}"));
}

/// `#<number> <address> [tag]`
fn parse_frame(line: &str) -> Option<Frame<'_>> {
    let mut words = line.split_whitespace();
    let number = words.next()?.strip_prefix('#')?.parse().ok()?;
    let address = hex(words.next()?)?;
    let tag = words.next().unwrap_or("");
    words.next().is_none().then_some(Frame { number, address, tag })
}

fn hex(text: &str) -> Option<u64> {
    u64::from_str_radix(text.strip_prefix("0x")?, 16).ok()
}

fn relative(file: &str) -> String {
    Path::new(file)
        .strip_prefix(util::root())
        .map_or_else(|_| file.to_owned(), |path| path.display().to_string())
}
