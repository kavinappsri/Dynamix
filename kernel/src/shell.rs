use core::fmt::Write;
use alloc::string::String;
use alloc::vec::Vec;

use crate::console::Console;
use crate::logo;
use crate::global::HEAP;

use dx_platform::device::class::framebuffer::Framebuffer;
use dx_kcore::runtime::fault::{self, CrashKind};


pub enum Command {
    Fill,
    Shutdown,
    Stats,
    Crash,
    Lslog,
    Sleep,
    Uptime,
    Lsdev,
    Unknown,
}

/// command loop task entry
pub fn run(console: &mut Console, display: Option<&dyn Framebuffer>) -> ! {
    let mut input_buffer = String::new();

    loop {
        // cleared at the top,
        input_buffer.clear();

        console.write("[#] -> ");
        console.read_line(&mut input_buffer);
        console.writeln("");

        input_buffer = input_buffer.to_lowercase();
        let args: Vec<&str> = input_buffer.split_whitespace().collect();

        let cmd = match args.first() {
            Some(&"fill") => Command::Fill,
            Some(&"shutdown") => Command::Shutdown,
            Some(&"stats") => Command::Stats,
            Some(&"crash") => Command::Crash,
            Some(&"lslog") => Command::Lslog,
            Some(&"sleep") => Command::Sleep,
            Some(&"uptime") => Command::Uptime,
            Some(&"lsdev") => Command::Lsdev,
            _ => Command::Unknown,
        };

        match cmd {
            Command::Fill => {
                let Some(display) = display else {
                    let _ = writeln!(console, "No display");
                    continue;
                };
                let Some(color) = args.get(1) else {
                    let _ = writeln!(console, "Usage: fill <color>");
                    continue;
                };

                match *color {
                    "red" => {
                        display.fill(0x00_ff_00_00);
                    }
                    "green" => {
                        display.fill(0x00_00_ff_00);
                    }
                    "blue" => {
                        display.fill(0x00_00_00_ff);
                    }
                    "white" => {
                        display.fill(0x00_ff_ff_ff);
                    }
                    "black" => {
                        display.fill(0x00_00_00_00);
                    }
                    "logo" => {
                        display.fill(0x00_00_00_00);
                        let _ = logo::draw_centered(display);
                    }
                    _ => {
                        let _ = writeln!(console, "Unknown color");
                    }
                }
            }
            Command::Shutdown => {
                let _ = writeln!(console, "Shutting down... :)");
                dx_kcore::runtime::power::system_off();
            }
            Command::Stats => {
                let Some(service) = args.get(1) else {
                    let _ = writeln!(console, "Usage: stats <service>");
                    continue;
                };

                match *service {
                    "pmm" => {
                        match dx_kcore::mem::pmm::stats() {
                            Ok(stats) => {
                                let _ = writeln!(console, "Pmm stats:\nfree frames: {}\ntotal frames: {}", stats.frames_free, stats.frames_total);
                            }
                            Err(e) => {
                                let _ = writeln!(console, "ERROR!\n{e}");
                            }
                        }
                    }
                    "heap" => {
                        let stats = HEAP.stats();
                        let _ = writeln!(console, "{:#?}", stats);
                    }
                    "work" => {
                        let _ = writeln!(console, "{:#?}", dx_kcore::runtime::work::stats());
                    }
                    "sched" => {
                        let _ = writeln!(console, "{:#?}", dx_kcore::runtime::sched::stats());
                    }
                    "timer" => {
                        let _ = writeln!(console, "{:#?}", dx_kcore::runtime::timer::stats());
                    }
                    "klog" => {
                        let _ = writeln!(console, "{:#?}", dx_kcore::runtime::klog::stats());
                    }
                    _ => {
                        let _ = writeln!(console, "Unknown service");
                    }
                }
            }
            Command::Lslog => {
                let dumped = dx_kcore::runtime::klog::dump(console, 0);
                let stats = dx_kcore::runtime::klog::stats();
                if dumped.lost > 0 || stats.dropped > 0 {
                    let _ = writeln!(console, "-- {} older records were overwritten --", stats.dropped);
                }
            }
            Command::Sleep => {
                let Some(ms) = args.get(1).and_then(|ms| ms.parse::<u64>().ok()) else {
                    let _ = writeln!(console, "Usage: sleep <milliseconds>");
                    continue;
                };
                let start = dx_kcore::runtime::timer::now_ns();
                dx_kcore::runtime::timer::sleep(core::time::Duration::from_millis(ms));
                let elapsed_us = dx_kcore::runtime::timer::now_ns().wrapping_sub(start) / 1_000;
                let _ = writeln!(console, "Slept {}.{:03} ms", elapsed_us / 1_000, elapsed_us % 1_000);
            }
            Command::Uptime => {
                let ms = dx_kcore::runtime::timer::now_ns() / 1_000_000;
                let _ = writeln!(console, "Up {}.{:03} s", ms / 1_000, ms % 1_000);
            }
            Command::Lsdev => {
                // Devices no driver in this kernel knows are left out unless asked for.
                let all = args.get(1).copied() == Some("all");
                for device in dx_platform::device::devices() {
                    let state = device.state();
                    if !all && state == dx_platform::device::State::NoDriver {
                        continue;
                    }
                    let _ = write!(console, "{:<28} {}", device.name(), state);
                    if let Ok(resources) = device.resources() {
                        for resource in resources.iter().take(1) {
                            match resource {
                                dx_platform::device::Resource::Mem(range) => {
                                    let _ = write!(console, ", mem {:#x}", range.start().as_usize());
                                }
                                dx_platform::device::Resource::Io(ports) => {
                                    let _ = write!(console, ", io {:#x}", ports.base());
                                }
                                dx_platform::device::Resource::Irq(_) => {}
                            }
                        }
                    }
                    if let Ok(spec) = device.irq(0) {
                        let _ = write!(console, ", irq {} ({:?}, {:?})", spec.irq.0, spec.trigger, spec.polarity);
                    }
                    let _ = writeln!(console);
                }
            }
            Command::Crash => {
                let kind = match args.get(1).copied() {
                    Some("panic") => CrashKind::Panic,
                    Some("read") => CrashKind::UnmappedRead,
                    Some("undef") => CrashKind::UndefinedInstruction,
                    _ => {
                        let _ = writeln!(console, "Usage: crash <panic|read|undef>");
                        continue;
                    }
                };
                let _ = writeln!(console, "Crashing on purpose ({kind:?})...");
                fault::crash(kind);
            }
            Command::Unknown => {
                let _ = writeln!(console, "Unknown command");
            }
        }
    }
}