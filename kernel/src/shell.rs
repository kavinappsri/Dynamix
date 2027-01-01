use core::fmt::Write;
use core::time::Duration;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::console::Console;
use crate::fault::{self, CrashKind};
use crate::global::HEAP;
use crate::storage;

use filesystem::partition::Kind;
use filesystem::vfs::{self, DirEntry, FsError, NodeKind};
use dx_platform::device::{self, Resource, State};
use dx_kcore::mem::pmm;
use dx_kcore::runtime::{clock, klog, power, sched, timer, work};

const HELP: &str = "\
help                             this list
stats <pmm|heap|work|sched|timer|klog>
lslog                            print the kernel log
lsdev [all]                      list devices
lspci                            list PCI functions
lsblk                            list disks and partitions
blkread <volume> <block>         dump a block
mount [[-w] <volume> <path>]     mount (-w: writable), or list mounts
unmount <path>
ls [<path>]                      list a directory
cd [<path>]                      change directory
pwd                              show the current directory
mv <from> <to>                   rename, or move into a directory
cat <path>                       print a file
write <path> <text>              replace a file with a line of text
append <path> <text>             add a line of text to a file
truncate <path> <bytes>          cut or zero-fill a file
mkdir <path>                     make a directory
rm <path>                        remove a file or an empty directory
sleep <milliseconds>
date                             the time, in UTC
uptime
crash <panic|read|undef>         fault on purpose
shutdown
";

/// command loop task entry
pub fn run(console: &mut Console) -> ! {
    let mut line = String::new();

    // Relative paths start here.
    let mut cwd = String::from("/");

    loop {
        line.clear();
        if cwd == "/" {
            console.write("[#] -> ");
        } else {
            let _ = write!(console, "[#] {cwd} -> ");
        }
        console.read_line(&mut line);
        console.writeln("");

        let mut words = words(&line).into_iter();
        let Some(command) = words.next() else {
            continue;
        };
        let argument = words.next();
        let path = argument.map(|argument| absolute(&cwd, argument));
        let path = path.as_deref();

        match command {
            "help" => console.write(HELP),
            "stats" => stats(console, argument),
            "lslog" => lslog(console),
            "lsdev" => lsdev(console, argument == Some("all")),
            "lspci" => lspci(console),
            "lsblk" => lsblk(console),
            "mount" => {
                let writable = argument == Some("-w");
                let volume = if writable { words.next() } else { argument };
                let path = words.next().map(|path| absolute(&cwd, path));
                mount(console, volume, path.as_deref(), writable);
            }
            "unmount" => unmount(console, path),
            "cd" => cd(console, &mut cwd, path.unwrap_or("/")),
            "pwd" => console.writeln(&cwd),
            "mv" => {
                let to = words.next().map(|path| absolute(&cwd, path));
                mv(console, path, to.as_deref());
            }
            "ls" => ls(console, path.unwrap_or(&cwd)),
            "cat" => cat(console, path),
            "mkdir" => mkdir(console, path),
            "rm" => remove(console, path),
            "blkread" => blkread(console, argument, words.next()),
            "sleep" => sleep(console, argument),
            "date" => date(console),
            "write" | "append" => {
                let text: Vec<_> = words.collect();
                write(console, command, path, &text.join(" "));
            }
            "truncate" => truncate(console, path, words.next()),
            "uptime" => {
                let ms = timer::now_ns() / 1_000_000;
                let _ = writeln!(console, "Up {}.{:03} s", ms / 1_000, ms % 1_000);
            }
            "crash" => crash(console, argument),
            "shutdown" => {
                console.writeln("Shutting down... :)");
                if let Err(error) = storage::VFS.shut_down() {
                    let _ = writeln!(console, "Unmount failed: {error}");
                }
                let error = power::system_off();
                let _ = writeln!(console, "Shutdown failed: {error}");
            }
            _ => console.writeln("Unknown command, try `help`"),
        }

        // The directory may have been moved, removed or unmounted.
        if storage::VFS.open(&cwd).is_err() {
            console.writeln("The current directory is gone; now in /");
            cwd = String::from("/");
        }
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
    let volumes = storage::VOLUMES.all();
    for volume in &volumes {
        let disk = volume.device;
        let kib = disk.block_count().saturating_mul(disk.block_size() as u64) / 1024;
        let _ = write!(console, "{:<9} {kib:>10} KiB", volume.name);
        if let Some(partition) = &volume.partition {
            let _ = write!(console, "  [{}]", partition.describe());
            if let Kind::Gpt { name, .. } = partition
                && !name.is_empty()
            {
                let _ = write!(console, " \"{name}\"");
            }
        }
        if let Some(format) = volume.format {
            let _ = write!(console, "  {format}");
        }
        if let Some(id) = &volume.id {
            let _ = write!(console, "  id={id}");
        }
        if disk.is_read_only() {
            let _ = write!(console, "  read-only");
        }
        console.writeln("");
    }
    if volumes.is_empty() {
        console.writeln("No block devices");
    }
}

/// Splits a line at spaces; double quotes keep a name with spaces together.
fn words(line: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() {
        let (word, after) = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
            None => rest.split_once(char::is_whitespace).unwrap_or((rest, "")),
        };
        words.push(word);
        rest = after.trim_start();
    }
    words
}

fn date(console: &mut Console) {
    let _ = match clock::now() {
        Some(now) => writeln!(console, "{now} UTC"),
        None => writeln!(console, "No clock"),
    };
}

fn mount(console: &mut Console, volume: Option<&str>, path: Option<&str>, writable: bool) {
    match (volume, path) {
        (None, _) => {
            for mount in storage::VFS.mounts() {
                let access = if mount.writable { "rw" } else { "ro" };
                let _ = writeln!(console, "{} on {} ({access})", mount.source, mount.path);
            }
        }
        (Some(volume), Some(path)) => {
            if let Err(error) = storage::mount(volume, path, writable) {
                let _ = writeln!(console, "mount: {error}");
            }
        }
        (Some(_), None) => console.writeln("Usage: mount [-w] <volume> <path>"),
    }
}

fn absolute(cwd: &str, path: &str) -> String {
    if path.starts_with('/') {
        path.into()
    } else {
        alloc::format!("{}/{path}", cwd.trim_end_matches('/'))
    }
}

fn cd(console: &mut Console, cwd: &mut String, path: &str) {
    match storage::VFS.open(path).map(|node| node.kind()) {
        Ok(NodeKind::Directory) => *cwd = vfs::normalize(path),
        Ok(NodeKind::File) => console.writeln("cd: not a directory"),
        Err(error) => {
            let _ = writeln!(console, "cd: {error}");
        }
    }
}

/// Renames `from` to `to`, or moves it into `to` if that is another directory.
fn mv(console: &mut Console, from: Option<&str>, to: Option<&str>) {
    let (Some(from), Some(to)) = (from, to) else {
        return console.writeln("Usage: mv <from> <to>");
    };
    let mut to = String::from(to);
    if let Ok(target) = storage::VFS.open(&to)
        && target.kind() == NodeKind::Directory
        && !storage::VFS.open(from).is_ok_and(|source| core::ptr::addr_eq(Arc::as_ptr(&source), Arc::as_ptr(&target)))
        && let Some(name) = vfs::normalize(from).rsplit('/').next()
    {
        to.push('/');
        to.push_str(name);
    }
    if let Err(error) = storage::VFS.rename(from, &to) {
        let _ = writeln!(console, "mv: {error}");
    }
}

fn unmount(console: &mut Console, path: Option<&str>) {
    let Some(path) = path else {
        return console.writeln("Usage: unmount <path>");
    };
    if let Err(error) = storage::VFS.unmount(path) {
        let _ = writeln!(console, "unmount: {error}");
    }
}

fn ls(console: &mut Console, path: &str) {
    let listing = storage::VFS.open(path).and_then(|node| match node.kind() {
        NodeKind::Directory => node.entries(),
        NodeKind::File => Ok(alloc::vec![DirEntry { name: path.into(), kind: NodeKind::File, len: node.len() }]),
    });
    match listing {
        Ok(entries) => {
            for entry in entries {
                let _ = match entry.kind {
                    NodeKind::Directory => writeln!(console, "{:>10}  {}/", "-", entry.name),
                    NodeKind::File => writeln!(console, "{:>10}  {}", entry.len, entry.name),
                };
            }
        }
        Err(error) => {
            let _ = writeln!(console, "ls: {error}");
        }
    }
}

/// Prints a file, showing bytes that are not plain text as dots.
fn cat(console: &mut Console, path: Option<&str>) {
    let Some(path) = path else {
        return console.writeln("Usage: cat <path>");
    };
    let node = match storage::VFS.open(path) {
        Ok(node) => node,
        Err(error) => {
            let _ = writeln!(console, "cat: {error}");
            return;
        }
    };
    let mut data = alloc::vec![0u8; 512];
    let mut offset = 0;
    let mut last = '\n';
    loop {
        let count = match node.read_at(offset, &mut data) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) => {
                let _ = writeln!(console, "\ncat: {error}");
                return;
            }
        };
        for &byte in &data[..count] {
            last = match byte {
                b'\r' => continue,
                b'\n' | b'\t' | b' '..=b'~' => byte as char,
                _ => '.',
            };
            let _ = console.write_char(last);
        }
        offset += count as u64;
    }
    if last != '\n' {
        console.writeln("");
    }
}

/// Writes a line to a file, replacing it or adding to it. Makes the file if
/// the filesystem can.
fn write(console: &mut Console, command: &str, path: Option<&str>, text: &str) {
    let Some(path) = path else {
        let _ = writeln!(console, "Usage: {command} <path> <text>");
        return;
    };
    let node = match storage::VFS.open(path) {
        Err(FsError::NotFound) => storage::VFS.create(path, NodeKind::File),
        found => found,
    };
    let result = node.and_then(|node| {
        if command == "write" {
            node.truncate(0)?;
        }
        let mut line = String::from(text);
        line.push('\n');
        node.write_at(node.len(), line.as_bytes())
    });
    if let Err(error) = result {
        let _ = writeln!(console, "{command}: {error}");
    }
}

fn truncate(console: &mut Console, path: Option<&str>, length: Option<&str>) {
    let (Some(path), Some(length)) = (path, length.and_then(|word| word.parse::<u64>().ok())) else {
        return console.writeln("Usage: truncate <path> <bytes>");
    };
    if let Err(error) = storage::VFS.open(path).and_then(|node| node.truncate(length)) {
        let _ = writeln!(console, "truncate: {error}");
    }
}

fn mkdir(console: &mut Console, path: Option<&str>) {
    let Some(path) = path else {
        return console.writeln("Usage: mkdir <path>");
    };
    if let Err(error) = storage::VFS.create(path, NodeKind::Directory) {
        let _ = writeln!(console, "mkdir: {error}");
    }
}

fn remove(console: &mut Console, path: Option<&str>) {
    let Some(path) = path else {
        return console.writeln("Usage: rm <path>");
    };
    if let Err(error) = storage::VFS.remove(path) {
        let _ = writeln!(console, "rm: {error}");
    }
}

/// Prints one block, sixteen bytes to a line.
fn blkread(console: &mut Console, volume: Option<&str>, block: Option<&str>) {
    let (Some(volume), Some(block)) = (volume, block.and_then(|word| word.parse::<u64>().ok())) else {
        return console.writeln("Usage: blkread <volume> <block>");
    };
    let Some(disk) = storage::VOLUMES.find(volume).map(|volume| volume.device) else {
        return console.writeln("No such volume; see lsblk");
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
