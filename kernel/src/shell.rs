use core::fmt::Write;
use core::time::Duration;
use alloc::string::String;

use crate::console::Console;
use crate::logo;
use crate::global::HEAP;

use dx_platform::device::class::block;
use dx_platform::device::class::framebuffer::Framebuffer;
use dx_platform::device::{self, Resource, State};
use dx_kcore::mem::pmm;
use dx_kcore::runtime::fault::{self, CrashKind};
use dx_kcore::runtime::{klog, power, sched, timer, work};

const HELP: &str = "\
help                             this list
fill <color|logo>                paint the screen
stats <pmm|heap|work|sched|timer|klog>
lslog                            print the kernel log
lsdev [all]                      list devices
lspci                            list PCI functions
lsblk                            list block devices
blkread <disk> <block>           dump a block
sleep <milliseconds>
uptime
crash <panic|read|undef>         fault on purpose
shutdown
";

/// command loop task entry
pub fn run(console: &mut Console, display: Option<&dyn Framebuffer>) -> ! {
    let mut line = String::new();

    loop {
        line.clear();
        console.write("[#] -> ");
        console.read_line(&mut line);
        console.writeln("");

        line.make_ascii_lowercase();
        let mut words = line.split_whitespace();
        let Some(command) = words.next() else {
            continue;
        };
        let argument = words.next();

        match command {
            "help" => console.write(HELP),
            "fill" => fill(console, display, argument),
            "stats" => stats(console, argument),
            "lslog" => lslog(console),
            "lsdev" => lsdev(console, argument == Some("all")),
            "lspci" => lspci(console),
            "lsblk" => lsblk(console),
            "blkread" => blkread(console, argument, words.next()),
            "sleep" => sleep(console, argument),
            "uptime" => {
                let ms = timer::now_ns() / 1_000_000;
                let _ = writeln!(console, "Up {}.{:03} s", ms / 1_000, ms % 1_000);
            }
            "crash" => crash(console, argument),
            "shutdown" => {
                console.writeln("Shutting down... :)");
                let error = power::system_off();
                let _ = writeln!(console, "Shutdown failed: {error}");
            }
            _ => console.writeln("Unknown command, try `help`"),
        }
    }
}

fn fill(console: &mut Console, display: Option<&dyn Framebuffer>, what: Option<&str>) {
    let Some(display) = display else {
        return console.writeln("No display");
    };
    let color = match what {
        Some("red") => 0x00_ff_00_00,
        Some("green") => 0x00_00_ff_00,
        Some("blue") => 0x00_00_00_ff,
        Some("white") => 0x00_ff_ff_ff,
        Some("black" | "logo") => 0x00_00_00_00,
        Some(_) => return console.writeln("Unknown color"),
        None => return console.writeln("Usage: fill <color>"),
    };
    display.fill(color);
    if what == Some("logo") {
        let _ = logo::draw_centered(display);
    }
}

fn stats(console: &mut Console, service: Option<&str>) {
    let _ = match service {
        Some("pmm") => match pmm::stats() {
            Ok(stats) => writeln!(console, "Pmm stats:\nfree frames: {}\ntotal frames: {}", stats.frames_free, stats.frames_total),
            Err(error) => writeln!(console, "ERROR!\n{error}"),
        },
        Some("heap") => writeln!(console, "{:#?}", HEAP.stats()),
        Some("work") => writeln!(console, "{:#?}", work::stats()),
        Some("sched") => writeln!(console, "{:#?}", sched::stats()),
        Some("timer") => writeln!(console, "{:#?}", timer::stats()),
        Some("klog") => writeln!(console, "{:#?}", klog::stats()),
        Some(_) => writeln!(console, "Unknown service"),
        None => writeln!(console, "Usage: stats <service>"),
    };
}

fn lslog(console: &mut Console) {
    let dumped = klog::dump(console, 0);
    let stats = klog::stats();
    if dumped.lost > 0 || stats.dropped > 0 {
        let _ = writeln!(console, "-- {} older records were overwritten --", stats.dropped);
    }
}

/// Lists devices. Those no driver in this kernel knows are left out unless `all`.
fn lsdev(console: &mut Console, all: bool) {
    for device in device::devices() {
        let state = device.state();
        if !all && state == State::NoDriver {
            continue;
        }
        let _ = write!(console, "{:<28} {}", device.name(), state);
        if let Ok(resources) = device.resources() {
            match resources.first() {
                Some(Resource::Mem(range)) => {
                    let _ = write!(console, ", mem {:#x}", range.start().as_usize());
                }
                Some(Resource::Io(ports)) => {
                    let _ = write!(console, ", io {:#x}", ports.base());
                }
                Some(Resource::Irq(_)) | None => {}
            }
        }
        if let Ok(spec) = device.irq(0) {
            let _ = write!(console, ", irq {} ({:?}, {:?})", spec.irq.0, spec.trigger, spec.polarity);
        }
        let _ = writeln!(console);
    }
}

/// Lists PCI functions and their BARs.
fn lspci(console: &mut Console) {
    let mut found = false;
    for device in device::devices() {
        let Some(function) = device.pci() else { continue };
        found = true;
        let _ = writeln!(
            console,
            "{} {:04x}:{:04x} class {:06x}  {}",
            device.name(),
            function.vendor,
            function.device,
            function.class,
            device.state(),
        );
        for (index, bar) in function.bars.iter().enumerate() {
            let Some(bar) = bar else { continue };
            let _ = write!(console, "    bar{index} {:?} size {:#x}", bar.space, bar.size);
            let _ = match bar.address {
                0 => writeln!(console, ", unassigned"),
                address => writeln!(console, " at {address:#x}"),
            };
        }
    }
    if !found {
        console.writeln("No PCI functions");
    }
}

fn lsblk(console: &mut Console) {
    let mut found = false;
    for (number, entry) in block::iter().enumerate() {
        found = true;
        let disk = entry.handle;
        let kib = disk.block_count() * disk.block_size() as u64 / 1024;
        let _ = writeln!(
            console,
            "{number}  {}  {} x {} bytes ({kib} KiB){}",
            entry.device.name(),
            disk.block_count(),
            disk.block_size(),
            if disk.is_read_only() { "  read-only" } else { "" },
        );
    }
    if !found {
        console.writeln("No block devices");
    }
}

/// Prints one block, sixteen bytes to a line.
fn blkread(console: &mut Console, disk: Option<&str>, block: Option<&str>) {
    let parse = |word: Option<&str>| word.and_then(|word| word.parse::<u64>().ok());
    let (Some(disk), Some(block)) = (parse(disk), parse(block)) else {
        return console.writeln("Usage: blkread <disk> <block>");
    };
    let Some(disk) = usize::try_from(disk).ok().and_then(|number| block::iter().nth(number)).map(|entry| entry.handle)
    else {
        return console.writeln("No such disk; see lsblk");
    };

    let mut data = alloc::vec![0u8; disk.block_size()];
    if let Err(error) = disk.read_blocks(block, &mut data) {
        let _ = writeln!(console, "Read failed: {error}");
        return;
    }
    let mut skipping = false;
    for (line, bytes) in data.chunks(16).enumerate() {
        // Runs of zero lines are shown as one `*`.
        if bytes.iter().all(|&byte| byte == 0) {
            if !skipping {
                console.writeln("*");
                skipping = true;
            }
            continue;
        }
        skipping = false;
        let _ = write!(console, "{:04x} ", line * 16);
        for byte in bytes {
            let _ = write!(console, " {byte:02x}");
        }
        let _ = write!(console, "  ");
        for &byte in bytes {
            let shown = if byte.is_ascii_graphic() || byte == b' ' { byte as char } else { '.' };
            let _ = write!(console, "{shown}");
        }
        console.writeln("");
    }
}

fn sleep(console: &mut Console, milliseconds: Option<&str>) {
    let Some(ms) = milliseconds.and_then(|ms| ms.parse().ok()) else {
        return console.writeln("Usage: sleep <milliseconds>");
    };
    let start = timer::now_ns();
    timer::sleep(Duration::from_millis(ms));
    let elapsed_us = timer::now_ns().wrapping_sub(start) / 1_000;
    let _ = writeln!(console, "Slept {}.{:03} ms", elapsed_us / 1_000, elapsed_us % 1_000);
}

fn crash(console: &mut Console, kind: Option<&str>) {
    let kind = match kind {
        Some("panic") => CrashKind::Panic,
        Some("read") => CrashKind::UnmappedRead,
        Some("undef") => CrashKind::UndefinedInstruction,
        _ => return console.writeln("Usage: crash <panic|read|undef>"),
    };
    let _ = writeln!(console, "Crashing on purpose ({kind:?})...");
    fault::crash(kind);
}
