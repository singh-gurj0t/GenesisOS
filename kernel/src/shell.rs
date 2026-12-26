//! The command line: reads what the user types and runs it.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::fmt::{self, Write};

use common::paging;

use core::sync::atomic::Ordering::Relaxed;

use alloc::format;

use crate::block::SECTOR_SIZE;
use crate::scheduler::{self, State};
use crate::{console, fat, fs, heap, interrupts, keyboard, memory, pci, process, smp, storage};

/// Where the boot drive keeps programs.
const PROGRAM_FOLDER: &str = "/boot/genesis/programs";

/// The longest line that can be typed (web addresses get long).
const MAX_LINE: usize = 512;
const CTRL_C: u8 = 3;
const CTRL_L: u8 = 12;
const KIB: usize = 1024;
const MIB: u64 = 1024 * 1024;

const COMMANDS: &[(&str, &str)] = &[
    ("help", "Show this list; 'a | b' sends a's output to b, '> file' saves it ('>>' adds to it)"),
    ("grep", "Lines with some words, of what's piped in or a file: 'help | grep wifi'; -i ignores case"),
    ("head", "The first lines (10, or as many as you say): 'ls | head 5'"),
    ("tail", "The last lines: 'cat notes.txt | tail 3'"),
    ("sort", "Lines in order (-r backwards): 'programs | sort'"),
    ("wc", "Counts lines, words and bytes: 'ls /boot | wc'"),
    ("about", "Show the OS version"),
    ("uptime", "Show how long the computer has been running"),
    ("mem", "Show memory usage"),
    ("memtest", "Test the memory manager and heap"),
    ("gfxbench", "Time the desktop's drawing, with SSE and without"),
    ("diskbench", "Time writing and reading a file on a drive, e.g. 'diskbench /data 32' (MB); it's checked and deleted after"),
    ("frames", "Show how long the desktop took to draw, part by part, since last asked"),
    ("programs", "List the programs on the boot drive"),
    ("run", "Run a program, e.g. 'run hello'; add '&' to run it in the background"),
    ("ls", "List a folder, e.g. 'ls /boot'"),
    ("cd", "Change folder, e.g. 'cd /data'"),
    ("cat", "Show a text file"),
    ("write", "Write text to a file, e.g. 'write notes.txt Hello'"),
    ("cp", "Copy a file or folder, e.g. 'cp notes.txt backup.txt'"),
    ("rename", "Rename a file or folder, e.g. 'rename notes.txt ideas.txt'"),
    ("mv", "Move a file or folder, e.g. 'mv notes.txt /data/old' (into that folder) or 'mv a.txt b.txt'"),
    ("mkdir", "Create a folder"),
    ("rm", "Delete a file or an empty folder; 'rm -r' deletes a folder and everything in it"),
    ("disks", "List disks, partitions and where they're mounted"),
    ("format", "Format a blank disk as FAT32, e.g. 'format sata1' (labelled GENESIS, which Genesis uses for /data)"),
    ("lspci", "List the devices on the PCI bus"),
    ("usb", "List what's plugged into the USB ports"),
    ("touchpad", "Say how the touchpad was found (or why not)"),
    ("wifi", "Say which Wi-Fi card this PC has; 'wifi start' tries starting its firmware (AX211)"),
    ("bluetooth", "Say what Bluetooth is doing; 'start' turns it on (Intel's controllers, on USB), 'find' lists the devices around, 'pair NAME' pairs with one, 'forget NAME' forgets it, 'off' turns it off; 'simulate' tries it with a simulated controller ('type TEXT' types on its keyboard, 'move X Y' moves its mouse)"),
    ("gpu", "Say what Intel graphics this PC has, reading its registers; 'gpu blit' tries its blitter (an engine) on a test picture, 'gpu render' its render engine too, 'gpu flip' shows pictures by it for a moment, 'gpu screen on' the desktop, for 15 seconds unless 'gpu screen keep' follows; 'gpu sleep on' has it sleep between jobs, to save power ('off' again; 'gpu sleep' says how much it does); 'gpu node on' shows Linux programs a simulated one, 'gpu calls' what they asked it"),
    ("battery", "Show the battery and charger, and what the firmware's AML did (Fn keys, the power button, the lid, sleeping)"),
    ("power", "Show where the power goes: the battery's drain, the processor's watts and idle states, and which devices are awake; 'power 60' measures over a minute; 'power gpu off' turns the discrete graphics off ('on' again)"),
    ("standby", "Say how this PC sleeps; 'standby 10' sleeps now for 10 seconds, 'standby now' until the lid opens or the power button's pressed"),
    ("report", "Save the hardware report to the GENESIS drive"),
    ("net", "Show the network connection"),
    ("ping", "Check a computer answers, e.g. 'ping 10.0.2.2'"),
    ("firewall", "Show which ports are open and what's been blocked; 'firewall pings on' answers pings; 'firewall open 8080' lets other computers reach a Linux server"),
    ("dns", "Look up a name's address, e.g. 'dns example.com'"),
    ("trace", "Send a Linux program's system calls to the serial port as it makes them, e.g. 'trace apk' ('trace apk 20': those taking 20 ms or more; 'trace a,b' two programs; 'trace wayland': the desktop's Wayland messages; 'trace keys': keys as Wayland programs hear them, with their times); 'trace off' stops"),
    ("fetch", "Download a page, or save a file: 'fetch https://example.com/cat.jpg cat.jpg'"),
    ("ps", "List running threads"),
    ("wakeups", "Count what wakes the processor for some seconds: 'wakeups 10' (the fewer, the longer a battery lasts)"),
    ("cpus", "List the CPU cores and what each is running"),
    ("spin", "Keep every core busy in the background, e.g. 'spin 5' (seconds)"),
    ("sleep", "Pause the shell, e.g. 'sleep 2' (seconds)"),
    ("echo", "Print the text that follows"),
    ("clear", "Clear the screen (or press Ctrl+L)"),
    ("breakpoint", "Trigger a CPU breakpoint and recover from it"),
    ("crash", "Trigger a CPU fault; also 'crash stack' and 'crash code'"),
    ("kill", "End a program, by the thread number 'ps' shows, e.g. 'kill 6'"),
    ("shutdown", "Turn the computer off"),
    ("reboot", "Restart the computer"),
];

pub fn run() -> ! {
    println!("Type 'help' to see what you can do.");
    let mut line = [0; MAX_LINE];
    // The current folder.
    let mut cwd = String::from(if fs::mounts().iter().any(|m| m.name == "data") { "/data" } else { "/" });
    loop {
        prompt(&cwd);
        let len = read_line(&mut line, &cwd);
        // Only printable ASCII gets into the buffer, so this never fails.
        let text = core::str::from_utf8(&line[..len]).unwrap_or_default();
        run_line(text.trim(), &mut cwd);
    }
}

/// A line as typed: commands joined by pipes (`a | b`: what `a` prints is
/// what `b` reads), and its last output saved to a file (`> file`, or
/// `>> file` to add to it). Stages run one after another.
fn run_line(line: &str, cwd: &mut String) {
    let (commands, target) = match line.split_once('>') {
        Some((commands, rest)) => {
            let (append, path) = match rest.strip_prefix('>') {
                Some(path) => (true, path.trim()),
                None => (false, rest.trim()),
            };
            if path.is_empty() {
                return error(format_args!("Say which file to save to, e.g. 'help > help.txt'."));
            }
            (commands.trim(), Some((fs::absolute(cwd, path), append)))
        }
        None => (line, None),
    };
    let stages: Vec<&str> = commands.split('|').map(str::trim).collect();
    let first = stages[0].split(' ').next().unwrap_or("");
    if stages.len() == 1 && target.is_none() && !FILTERS.contains(&first) {
        return execute(commands, cwd);
    }
    if stages.iter().any(|s| s.is_empty()) {
        return error(format_args!("A pipe needs a command on each side of it, e.g. 'help | grep wifi'."));
    }
    let mut input: Option<Vec<u8>> = None;
    for (i, stage) in stages.iter().enumerate() {
        let shown = i + 1 == stages.len() && target.is_none();
        match run_stage(stage, input.take(), shown, cwd) {
            Some(output) => input = Some(output),
            None => return, // it went wrong (and said so)
        }
    }
    if let (Some((path, append)), Some(output)) = (target, input) {
        let contents = if append {
            let mut old = fs::read(&path).unwrap_or_default();
            old.extend_from_slice(&output);
            old
        } else {
            output
        };
        if let Err(problem) = fs::write(&path, &contents) {
            error(format_args!("Couldn't save to {path}: {problem}."));
        }
    }
}

/// One stage of a pipe, given what the one before printed (`input`):
/// shown on the screen if it's the last (`shown`), else returned to be
/// the next one's input. None if it couldn't run. What goes along a pipe
/// is bytes (a program's output can be anything: a gzip file, say); the
/// filters read it as text.
fn run_stage(stage: &str, input: Option<Vec<u8>>, shown: bool, cwd: &mut String) -> Option<Vec<u8>> {
    let (command, rest) = stage.split_once(' ').unwrap_or((stage, ""));
    // A program (by name or path, or with 'run'), not one of the shell's
    // own commands: what it reads is the input, and what it prints is
    // caught.
    let program = command == "run" || (!COMMANDS.iter().any(|(name, _)| *name == command) && program_exists(cwd, command));
    let output = if FILTERS.contains(&command) {
        // (Reading a file, its name isn't part of what the filter's told.)
        let told = match (&input, filter_file(command, rest)) {
            (None, Some(path)) => rest.trim_end().strip_suffix(path).unwrap_or(rest),
            _ => rest,
        };
        let text = match input {
            Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            // A filter with no pipe reads a file: 'grep wifi notes.txt'.
            None => match filter_file(command, rest).map(|path| fs::read(&fs::absolute(cwd, path))) {
                Some(Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
                Some(Err(problem)) => {
                    error(format_args!("{command}: {problem}."));
                    return None;
                }
                None => {
                    error(format_args!("{command} reads what's piped into it, e.g. 'help | {command}'."));
                    return None;
                }
            },
        };
        filter(command, told, &text)?.into_bytes()
    } else if program {
        let line = if command == "run" { rest.trim() } else { stage };
        run_piped(cwd, line, input.unwrap_or_default())?
    } else if input.is_some() {
        error(format_args!("'{command}' doesn't read a pipe: try grep, head, tail, sort, wc, or a program."));
        return None;
    } else {
        console::catch_start();
        execute(stage, cwd);
        console::catch_end().into_bytes()
    };
    if shown {
        print!("{}", crate::syscall::LossyText(&output));
        if !output.is_empty() && !output.ends_with(b"\n") {
            println!();
        }
    }
    Some(output)
}

/// Commands that read what's piped into them.
const FILTERS: [&str; 5] = ["grep", "head", "tail", "sort", "wc"];

/// The file a filter given no pipe reads: its last word ('grep wifi
/// notes.txt'), if it names one.
fn filter_file<'a>(command: &str, rest: &'a str) -> Option<&'a str> {
    let words: Vec<&str> = rest.split_whitespace().collect();
    let needed = match command {
        "grep" => 2,
        _ => 1,
    };
    let last = *words.last()?;
    (words.len() >= needed && last.parse::<usize>().is_err() && !last.starts_with('-')).then_some(last)
}

/// A filter over `text`: grep (lines with some words; `-i` ignores case),
/// head and tail (the first or last lines, 10 unless told), sort (`-r`
/// backwards) and wc (lines, words and bytes).
fn filter(command: &str, rest: &str, text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let words: Vec<&str> = rest.split_whitespace().collect();
    let count = || words.iter().find_map(|w| w.trim_start_matches('-').parse::<usize>().ok()).unwrap_or(10);
    let joined = |lines: &[&str]| lines.iter().map(|l| alloc::format!("{l}\n")).collect::<String>();
    Some(match command {
        "grep" => {
            let ignore_case = words.first() == Some(&"-i");
            let words = if ignore_case { &words[1..] } else { &words[..] };
            // (With no pipe, the last word was the file.)
            let pattern = match words.len() {
                0 => {
                    error(format_args!("grep needs something to look for, e.g. 'help | grep wifi'."));
                    return None;
                }
                _ => words.join(" "),
            };
            let pattern = if ignore_case { pattern.to_ascii_lowercase() } else { pattern };
            let found: Vec<&str> = lines
                .iter()
                .copied()
                .filter(|line| if ignore_case { line.to_ascii_lowercase().contains(&pattern) } else { line.contains(&pattern) })
                .collect();
            joined(&found)
        }
        "head" => joined(&lines[..count().min(lines.len())]),
        "tail" => joined(&lines[lines.len() - count().min(lines.len())..]),
        "sort" => {
            let mut sorted = lines.clone();
            sorted.sort_unstable();
            if words.first() == Some(&"-r") {
                sorted.reverse();
            }
            joined(&sorted)
        }
        _ => {
            let word_count = text.split_whitespace().count();
            alloc::format!("{} lines, {word_count} words, {} bytes\n", lines.len(), text.len())
        }
    })
}

/// A program in a pipe ('run name args'): `input` is what it reads (its
/// standard input; none if empty), and what it prints is returned.
fn run_piped(cwd: &str, command_line: &str, input: Vec<u8>) -> Option<Vec<u8>> {
    let (target, args) = command_line.split_once(' ').unwrap_or((command_line, ""));
    let (name, file, path) = match load_program(cwd, target) {
        Ok(program) => program,
        Err(problem) => {
            error(format_args!("Couldn't run '{target}': {problem}."));
            return None;
        }
    };
    let caught = alloc::sync::Arc::new(crate::sync::Mutex::new(Vec::new()));
    let piped = (!input.is_empty()).then_some(input);
    let files = crate::files::FileTable::piped(piped, Some(caught.clone()));
    match process::spawn_program(&name, &path, file.bytes(), file.cached(), args.trim(), cwd, files, false) {
        Err(problem) => {
            error(format_args!("Couldn't start {name}: {problem}."));
            None
        }
        Ok(id) => {
            if let Some(code) = scheduler::wait(id)
                && code != 0
            {
                error(format_args!("{name} exited with code {code}."));
            }
            Some(core::mem::take(&mut *caught.lock()))
        }
    }
}

fn prompt(cwd: &str) {
    console::print_in(console::PROMPT, format_args!("genesis:{cwd}> "));
}

/// Reads one line into `buf` and returns its length.
fn read_line(buf: &mut [u8], cwd: &str) -> usize {
    let mut len = 0;
    loop {
        console::show_cursor(true);
        let key = keyboard::read_key();
        console::show_cursor(false);
        match key {
            b'\n' => {
                println!();
                return len;
            }
            keyboard::BACKSPACE if len > 0 => {
                len -= 1;
                console::backspace();
            }
            CTRL_C => {
                println!("^C");
                return 0;
            }
            CTRL_L => {
                console::clear();
                prompt(cwd);
                print!("{}", core::str::from_utf8(&buf[..len]).unwrap_or_default());
            }
            b' '..=b'~' if len < buf.len() => {
                buf[len] = key;
                len += 1;
                print!("{}", key as char);
            }
            _ => {}
        }
    }
}

fn execute(line: &str, cwd: &mut String) {
    let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
    let rest = rest.trim();
    let path = |p: &str| fs::absolute(cwd, p);
    match command {
        "" => {}
        "help" => {
            for (name, description) in COMMANDS {
                println!("  {name:<12}{description}");
            }
        }
        "about" => println!(
            "{} {}, an operating system written from scratch in Rust.",
            crate::OS_NAME,
            crate::OS_VERSION
        ),
        "uptime" => {
            let seconds = interrupts::ticks() / interrupts::TIMER_HZ;
            println!("Up for {}h {}m {}s", seconds / 3600, seconds / 60 % 60, seconds % 60);
        }
        "mem" => mem(),
        "memtest" => memtest(),
        "gfxbench" => gfxbench(),
        "frames" => {
            for line in crate::gui::profile::report() {
                println!("{line}");
            }
        }
        "programs" => programs(),
        "run" => run_program(cwd, rest),
        "ls" | "dir" => ls(&path(rest)),
        "cd" => {
            let target = path(if rest.is_empty() { "/" } else { rest });
            if fs::is_dir(&target) {
                *cwd = target;
            } else {
                error(format_args!("No folder called '{rest}'."));
            }
        }
        "pwd" => println!("{cwd}"),
        "cat" | "type" => cat(&path(rest)),
        "write" => {
            let (file, text) = rest.split_once(' ').unwrap_or((rest, ""));
            report_change(fs::write(&path(file), format!("{text}\n").as_bytes()), format_args!("Wrote {file}"));
        }
        "cp" | "copy" => {
            let (from, to) = rest.split_once(' ').unwrap_or((rest, ""));
            let (from_path, mut to_path) = (path(from), path(to.trim()));
            // Copying into a folder keeps the name.
            if fs::is_dir(&to_path) && fs::exists(&from_path) {
                to_path = fs::absolute(&to_path, from_path.rsplit('/').next().unwrap_or(from));
            }
            report_change(fs::copy(&from_path, &to_path), format_args!("Copied {from} to {to_path}"));
        }
        "mv" | "move" => {
            let (from, to) = rest.split_once(' ').unwrap_or((rest, ""));
            let (from_path, mut to_path) = (path(from), path(to.trim()));
            // Moving into a folder keeps the name.
            if fs::is_dir(&to_path) && fs::exists(&from_path) {
                to_path = fs::absolute(&to_path, from_path.rsplit('/').next().unwrap_or(from));
            }
            report_change(fs::move_to(&from_path, &to_path), format_args!("Moved {from} to {to_path}"));
        }
        "rename" | "ren" => {
            let (from, to) = rest.split_once(' ').unwrap_or((rest, ""));
            report_change(fs::rename(&path(from), to.trim()), format_args!("Renamed {from} to {}", to.trim()));
        }
        "mkdir" => report_change(fs::make_dir(&path(rest)), format_args!("Created the folder {rest}")),
        "rm" | "del" => match rest.strip_prefix("-r ") {
            Some(target) => report_change(fs::remove_all(&path(target.trim())), format_args!("Deleted {} and everything in it", target.trim())),
            None => report_change(fs::remove(&path(rest)), format_args!("Deleted {rest}")),
        },
        "disks" => disks(),
        "format" => format_volume(rest),
        "lspci" => lspci(),
        "net" => network(),
        "firewall" => firewall(rest),
        "trace" => match rest.trim() {
            "" => println!("Say which Linux program, e.g. 'trace apk'; 'trace off' stops."),
            "off" => {
                crate::linux::trace(None, 0);
                println!("Not tracing any more.");
            }
            words => {
                let (name, slowest) = match words.split_once(' ') {
                    Some((name, ms)) => (name, ms.trim().parse().unwrap_or(0)),
                    None => (words, 0),
                };
                crate::linux::trace(Some(name), slowest);
                println!("Tracing '{name}': its system calls taking {slowest} ms or more go to the serial port.");
            }
        },
        "report" => match crate::report::save() {
            Ok(size) => println!(
                "Saved the hardware report to {} ({} KiB). On another computer it's genesis\\hardware-report.txt on the GENESIS drive.",
                crate::report::PATH,
                size.div_ceil(1024)
            ),
            Err(why) => error(format_args!("Couldn't save the hardware report: {why}.")),
        },
        "power" if matches!(rest.trim(), "gpu off" | "gpu on") => {
            let on = rest.trim() == "gpu on";
            println!("Turning the discrete graphics {}...", if on { "on" } else { "off" });
            println!("  {}", crate::energy::switch_discrete_graphics(on));
        }
        "power" => {
            let rest = rest.trim();
            let seconds = if rest.is_empty() { Some(2) } else { rest.parse::<u64>().ok().filter(|s| (1..=600).contains(s)) };
            match seconds {
                Some(seconds) => {
                    println!("Measuring for {seconds} s...");
                    crate::energy::measure(seconds).iter().for_each(|line| println!("  {line}"));
                }
                None => println!("power takes a number of seconds, from 1 to 600."),
            }
        }
        "battery" => {
            match crate::laptop::battery() {
                Some(b) => {
                    let how = match (b.charging, b.plugged_in) {
                        (true, _) => "charging",
                        (false, true) => "plugged in, not charging",
                        (false, false) => "on battery",
                    };
                    let time = b.minutes.map(|m| format!(", {} h {:02} min {}", m / 60, m % 60, if b.charging { "to full" } else { "left" })).unwrap_or_default();
                    println!("Battery {}%, {how}{time}.", b.percent);
                }
                None => println!("No battery read (not a laptop, or the firmware's AML couldn't read it)."),
            }
            crate::laptop::report().iter().for_each(|line| println!("  {line}"));
        }
        "standby" => match rest.trim() {
            "" => {
                println!("This PC sleeps by {}.", crate::sleep::how());
                if crate::sleep::has_lid() {
                    let sleeps = crate::gui::settings::current().lid_sleep;
                    println!("Closing the lid {} (Settings, Power).", if sleeps { "puts it to sleep" } else { "does nothing" });
                }
                println!("'standby 10' sleeps now for 10 seconds; 'standby now' until the lid opens or the power button's pressed.");
                println!("'battery' then shows how the sleep went.");
            }
            "now" => crate::sleep::request(None),
            seconds => match seconds.parse::<u64>() {
                Ok(seconds) if seconds > 0 => crate::sleep::request(Some(seconds)),
                _ => println!("standby takes a number of seconds, or 'now'."),
            },
        },
        "bluetooth" => {
            let (word, more) = rest.trim().split_once(' ').unwrap_or((rest.trim(), ""));
            let lines = match word {
                "start" | "on" => {
                    println!("Starting the Bluetooth controller (its firmware takes up to half a minute)...");
                    crate::bluetooth::start(false)
                }
                "simulate" => crate::bluetooth::start(true),
                "find" => {
                    println!("Looking for devices (about ten seconds)...");
                    crate::bluetooth::find()
                }
                "pair" => crate::bluetooth::pair(more),
                "yes" | "no" => crate::bluetooth::answer(word == "yes"),
                "forget" => crate::bluetooth::forget(more),
                // (With Enter at the end; on its own, the pairing number.)
                "type" => {
                    let text = if more.is_empty() { String::new() } else { format!("{more}\n") };
                    crate::bluetooth::request(crate::bluetooth::Request::Type(text));
                    Vec::new()
                }
                "move" => {
                    let mut numbers = more.split_whitespace().map(|number| number.parse().unwrap_or(0));
                    let (dx, dy) = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
                    crate::bluetooth::request(crate::bluetooth::Request::Move(dx, dy));
                    Vec::new()
                }
                "off" => {
                    crate::bluetooth::turn_off();
                    alloc::vec![String::from("Bluetooth is off.")]
                }
                _ => crate::bluetooth::status(),
            };
            lines.iter().for_each(|line| println!("  {line}"));
        }
        "wifi" if rest.trim() == "start" => {
            println!("Starting the Wi-Fi card's firmware (a few seconds)...");
            crate::wifi::start().iter().for_each(|line| println!("  {line}"));
        }
        "wifi" => {
            let lines = crate::wifi::status();
            if lines.is_empty() {
                println!("No Wi-Fi card found. To get online without a cable, plug in a phone and turn on USB tethering.");
            }
            lines.iter().for_each(|line| println!("  {line}"));
        }
        "gpu" if rest.trim() == "blit" => {
            println!("Giving the GPU's blitter its first job (a fraction of a second; at most a second if it doesn't answer)...");
            crate::gpu::blit().iter().for_each(|line| println!("  {line}"));
        }
        "gpu" if rest.trim() == "render" => {
            println!("Trying the GPU's render engine and blitter...");
            crate::gpu::render().iter().for_each(|line| println!("  {line}"));
        }
        "gpu" if rest.trim().starts_with("sleep") => {
            let lines = match rest.trim()[5..].trim() {
                "" => crate::gpu::say_sleep(),
                "on" => {
                    println!("Having the GPU sleep between jobs, and looking whether it does...");
                    crate::gpu::set_sleep(true)
                }
                "off" => crate::gpu::set_sleep(false),
                _ => {
                    println!("Type 'gpu sleep on', 'gpu sleep off' or 'gpu sleep'.");
                    return;
                }
            };
            lines.iter().for_each(|line| println!("  {line}"));
        }
        "gpu" if rest.trim() == "flip" => {
            println!("Showing pictures by the GPU for a second or two: a white line goes down the screen...");
            crate::gpu::flip().iter().for_each(|line| println!("  {line}"));
        }
        "gpu" if rest.trim().starts_with("screen") => {
            use crate::gpu::screen::Ask;
            let what = match rest.trim()[6..].trim() {
                "" => Ask::Say,
                "on" => Ask::On,
                "keep" => Ask::Keep,
                "off" => Ask::Off,
                "sim" => Ask::Simulated { stuck: false },
                "sim stuck" => Ask::Simulated { stuck: true },
                _ => {
                    println!("Type 'gpu screen on', 'gpu screen keep', 'gpu screen off' or 'gpu screen'.");
                    return;
                }
            };
            crate::gpu::screen::ask(what).iter().for_each(|line| println!("  {line}"));
        }
        "gpu" if rest.trim().starts_with("node") => match rest.trim()[4..].trim() {
            "" => crate::linux::show_gpu(None).iter().for_each(|line| println!("  {line}")),
            "on" => crate::linux::show_gpu(Some(true)).iter().for_each(|line| println!("  {line}")),
            "off" => crate::linux::show_gpu(Some(false)).iter().for_each(|line| println!("  {line}")),
            _ => println!("Type 'gpu node on', 'gpu node off' or 'gpu node'."),
        },
        "gpu" if matches!(rest.trim(), "calls" | "calls all") => {
            let lines = crate::linux::gpu_calls(if rest.trim() == "calls" { 30 } else { usize::MAX });
            if lines.is_empty() {
                println!("  No program has asked the GPU anything ('gpu node on' lets them).");
            }
            lines.iter().for_each(|line| println!("  {line}"));
        }
        "gpu" => {
            crate::gpu::probe().iter().for_each(|line| println!("  {line}"));
        }
        "touchpad" => {
            let lines = crate::touchpad::status();
            if lines.is_empty() {
                println!("No touchpad driver running: Genesis found no Intel serial (I2C) controllers.");
            }
            lines.iter().for_each(|line| println!("  {line}"));
        }
        "usb" => match crate::usb::describe() {
            None => println!("No USB controller found (Genesis knows xHCI controllers)."),
            Some(lines) if lines.is_empty() => println!("Nothing is plugged into the USB ports."),
            Some(lines) => {
                lines.iter().for_each(|line| println!("  {line}"));
                println!("{}", crate::usb::attention());
            }
        },
        "ping" => ping(rest),
        "dns" => match crate::net::resolve(rest) {
            Ok(ip) => println!("{rest} is at {}", crate::net::ip_text(&ip)),
            Err(problem) => error(format_args!("Couldn't look up {rest}: {problem}.")),
        },
        "fetch" => fetch(rest, cwd),
        "ps" => ps(),
        "wakeups" => wakeups(rest.trim().parse().unwrap_or(10)),
        "cpus" => cpus(),
        "spin" => spin(rest.trim().parse().unwrap_or(5)),
        "sleep" => scheduler::sleep(rest.trim().parse().unwrap_or(1) * 1000),
        "echo" => println!("{}", rest.trim()),
        "clear" => console::clear(),
        "breakpoint" => breakpoint(),
        "crash" => crash(rest.trim()),
        "reboot" => crate::power::restart(),
        "shutdown" => crate::power::shut_down(),
        "kill" => match rest.trim().parse() {
            Ok(id) => match scheduler::kill(id) {
                Ok(name) => console::ok(format_args!("Ended {name}.")),
                Err(problem) => error(format_args!("Couldn't end thread {id}: {problem}.")),
            },
            Err(_) => error(format_args!("Say which thread to end, e.g. 'kill 6' ('ps' lists them).")),
        },
        "diskbench" => diskbench(cwd, rest),
        // Not a built-in command: maybe it's a program.
        _ if program_exists(cwd, command) => run_program(cwd, line),
        _ => error(format_args!("Unknown command '{command}'. Type 'help' or 'programs' for a list.")),
    }
}

fn breakpoint() {
    let before = interrupts::breakpoints();
    unsafe { asm!("int3") };
    if interrupts::breakpoints() > before {
        console::ok(format_args!("Breakpoint exception caught and handled; the kernel kept running."));
    } else {
        error(format_args!("The breakpoint handler did not run."));
    }
}

/// Times the desktop's heaviest drawing at 1920x1080, a few times each, in
/// plain Rust and with SSE, and shows how long each took.
fn gfxbench() {
    use crate::gui::surface::{Color, Surface, fast};

    let (width, height) = (1920, 1080);
    // Something like a wallpaper: smooth colour with fine grain.
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut picture = |surface: &mut Surface| {
        for y in 0..surface.height {
            for (x, pixel) in surface.row_mut(y).iter_mut().enumerate() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let grain = (seed & 15) as u32;
                *pixel = ((x * 255 / width) as u32 + grain).min(255) << 16 | ((y * 255 / height) as u32) << 8 | (128 + grain);
            }
        }
    };
    let (mut screen, mut other) = (Surface::new(width, height), Surface::new(width, height));
    picture(&mut screen);
    picture(&mut other);
    let window = other.copy_part((0, 0, 980, 560));
    let popup = other.copy_part((0, 0, 360, 520));
    let glass = Color(30, 30, 33);

    // Timed with the processor's cycle counter, which keeps time better
    // than the timer in a virtual machine.
    let mhz = cycle_counter_mhz();
    // Microseconds per run: at least a quarter of a second of runs, after
    // one to warm up.
    let mut time = |f: &mut dyn FnMut(&mut Surface)| -> u64 {
        f(&mut screen);
        let (start, mut runs) = (cycles(), 0u64);
        while cycles() - start < mhz * 250_000 || runs < 3 {
            f(&mut screen);
            runs += 1;
        }
        (cycles() - start) / runs / mhz
    };
    let jobs: [(&str, &mut dyn FnMut(&mut Surface)); 7] = [
        ("Frost the launcher (720x620)", &mut |s| s.frost((600, 7, 720, 620), 24, glass, 150)),
        ("Frost the shelf (900x70)", &mut |s| s.frost((510, 1000, 900, 70), 35, glass, 150)),
        ("Fade a popup in (360x520)", &mut |s| s.fade_toward(&popup, (780, 300), 128)),
        ("Dim the screen (Task View)", &mut |s| s.blend_rect(0, 0, 1920, 1080, Color(0, 0, 0), 40)),
        ("Stretch a window (980x560 up 20%)", &mut |s| s.blit_scaled(&window, (370, 200, 1176, 672), 12, 200)),
        ("Shadow under a window (1000x700)", &mut |s| s.drop_shadow((460, 190, 1000, 700), 12, 40, 90, (460, 190, 1000, 700))),
        ("Glass from the wallpaper (whole screen)", &mut |s| s.blur_from(&other, glass, 150)),
    ];
    let was = fast::enabled();
    println!("  {:<40}{:>10}{:>10}", "Drawing", "Plain", "SSE");
    for (name, job) in jobs {
        fast::set_enabled(false);
        let plain = time(job);
        fast::set_enabled(true);
        let sse = time(job);
        let ms = |micros: u64| format!("{}.{:03} ms", micros / 1000, micros % 1000);
        let faster = if sse > 0 { format!("{}.{}x", plain / sse, plain * 10 / sse % 10) } else { String::from("-") };
        println!("  {name:<40}{:>10}{:>10}  {faster}", ms(plain), ms(sse));
    }
    fast::set_enabled(was);
    println!("(Timed by a {mhz} MHz cycle counter.) A frame lasts 16.7 ms at 60 Hz, 6.9 ms at 144 Hz.");
}

use crate::cpu::{cycle_counter_mhz, cycles};

fn mem() {
    let ram = memory::stats();
    let heap = heap::stats();
    println!(
        "RAM:  {} MiB total, {} MiB in use, {} MiB free",
        ram.total / MIB,
        (ram.total - ram.free) / MIB,
        ram.free / MIB
    );
    println!("Heap: {} KiB in use, {} KiB mapped", heap.used / KIB, heap.mapped / KIB);
    println!("File cache: {} MiB (pages only it has go back when memory's short)", fs::cache::pages() * memory::PAGE_SIZE / MIB);
    let equal = process::merge::stats();
    if equal.kept > 0 {
        println!(
            "Equal pages of Linux programs: {} MiB more would be in use, but for {} MiB kept once ({} rounds, {} ms of a processor's time)",
            equal.saved * memory::PAGE_SIZE / MIB,
            equal.kept * memory::PAGE_SIZE / MIB,
            equal.rounds,
            equal.time / 1000
        );
    }
    let stopped = crate::usercopy::STOPPED.load(core::sync::atomic::Ordering::Relaxed);
    if stopped > 0 {
        println!("Copies stopped short by memory their program took away: {stopped}");
    }
}

fn programs() {
    match fs::list(PROGRAM_FOLDER) {
        Ok(files) => {
            for file in files.iter().filter(|f| !f.is_dir) {
                let name = file.name.strip_suffix(".elf").unwrap_or(&file.name);
                println!("  {:<16}{} KiB", name, file.size.div_ceil(1024));
            }
        }
        // No disk driver for the boot drive: fall back to the programs the
        // bootloader loaded into memory.
        Err(_) => {
            for program in process::programs() {
                println!("  {:<16}{} KiB", program.name(), program.len.div_ceil(1024));
            }
        }
    }
}

/// A program to run: one of Genesis's, as the bootloader loaded it, or a
/// file named by its path.
enum ProgramFile {
    Loaded(&'static [u8]),
    Read(process::Program),
}

impl ProgramFile {
    fn bytes(&self) -> &[u8] {
        match self {
            ProgramFile::Loaded(bytes) => bytes,
            ProgramFile::Read(program) => &program.bytes,
        }
    }

    /// The page cache's handle on its file, if it's one read through it.
    fn cached(&self) -> Option<alloc::sync::Arc<crate::fs::cache::Mapped>> {
        match self {
            ProgramFile::Loaded(_) => None,
            ProgramFile::Read(program) => program.cached.clone(),
        }
    }
}

/// Finds the program `target` names: a path ("/data/mine.elf"), or the
/// name of one of Genesis's programs. Those run from the copies the
/// bootloader loaded at startup, which (with Secure Boot) it checked
/// against Genesis's signed list: never from the boot drive's files,
/// which could have changed since. Otherwise, a Linux program in the Linux
/// folder's folders for programs ("apk"). A path may be a Linux program's
/// ("/bin/ls", in the Linux folder), and a link to the program (named for
/// what it does, as BusyBox's are) is followed. Returns its name, file,
/// and where it is (as a Linux program sees it).
fn load_program(cwd: &str, target: &str) -> Result<(String, ProgramFile, String), &'static str> {
    if target.contains('/') || target.ends_with(".elf") {
        let path = fs::absolute(cwd, target);
        let name = path.rsplit('/').next().unwrap_or("").trim_end_matches(".elf");
        let place = crate::linux::program_at(&path).unwrap_or_else(|| path.clone());
        return Ok((String::from(name), ProgramFile::Read(process::read_program(&place)?), crate::linux::seen(&place)));
    }
    if let Some(module) = process::find(target) {
        return Ok((String::from(target), ProgramFile::Loaded(process::module_file(module)), format!("{PROGRAM_FOLDER}/{target}.elf")));
    }
    if let Some(place) = crate::linux::find_program(target) {
        return Ok((String::from(target), ProgramFile::Read(process::read_program(&place)?), crate::linux::seen(&place)));
    }
    Err(if fs::exists(&format!("{PROGRAM_FOLDER}/{target}.elf")) {
        "it wasn't loaded at startup (it doesn't match Genesis's signed list)"
    } else {
        "no such program; type 'programs' to see them"
    })
}

/// Whether `target` names a program `load_program` would find, without
/// reading it.
fn program_exists(cwd: &str, target: &str) -> bool {
    if target.contains('/') || target.ends_with(".elf") {
        return crate::linux::program_at(&fs::absolute(cwd, target)).is_some();
    }
    process::find(target).is_some() || crate::linux::find_program(target).is_some()
}

/// Runs "program arguments...", in the background if it ends with '&'.
fn run_program(cwd: &str, command_line: &str) {
    let (command_line, background) = match command_line.strip_suffix('&') {
        Some(rest) => (rest.trim(), true),
        None => (command_line, false),
    };
    let (target, args) = command_line.split_once(' ').unwrap_or((command_line, ""));
    let (name, file, path) = match load_program(cwd, target) {
        Ok(program) => program,
        Err(problem) => {
            error(format_args!("Couldn't run '{target}': {problem}."));
            return;
        }
    };
    let name = name.as_str();
    // (A Linux program run in the foreground has the terminal: see
    // linux/terminal.rs. It's the shell's again once it ends.)
    let files = crate::files::FileTable::new();
    match process::spawn_program(name, &path, file.bytes(), file.cached(), args.trim(), cwd, files, !background) {
        Err(problem) => error(format_args!("Couldn't start {name}: {problem}.")),
        Ok(id) if background => {
            scheduler::detach(id);
            println!("Started {name} in the background as thread {id}.");
        }
        Ok(id) => {
            let code = scheduler::wait(id);
            crate::linux::terminal_back();
            match code {
                Some(0) => {}
                Some(code) => println!("{name} exited with code {code}."),
                None => error(format_args!("Lost track of {name}.")),
            }
        }
    }
}

fn ls(path: &str) {
    let mut entries = match fs::list(path) {
        Ok(entries) => entries,
        Err(problem) => return error(format_args!("Can't list {path}: {problem}.")),
    };
    entries.sort_by_key(|e| (!e.is_dir, e.name.to_ascii_lowercase()));
    if entries.is_empty() {
        println!("  (empty)");
    }
    // Names as wide as the longest (at least 32), so long ones don't run
    // into their sizes.
    let width = entries.iter().map(|e| e.name.chars().count() + 2).max().unwrap_or(0).max(32);
    for entry in entries {
        let date = entry.modified_text().unwrap_or_default();
        if entry.is_dir {
            println!("  {:<w$}{date}", format!("{}/", entry.name), w = width + 12);
        } else {
            println!("  {:<width$}{:<12}{date}", entry.name, size_text(entry.size as u64));
        }
    }
}

fn size_text(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..MIB => format!("{} KiB", bytes.div_ceil(1024)),
        _ => format!("{} MiB", bytes.div_ceil(MIB)),
    }
}

fn cat(path: &str) {
    match fs::read(path) {
        Err(problem) => error(format_args!("Can't read {path}: {problem}.")),
        Ok(bytes) => match core::str::from_utf8(&bytes) {
            Ok(text) => {
                print!("{text}");
                if !text.is_empty() && !text.ends_with('\n') {
                    println!();
                }
            }
            Err(_) => println!("({} of binary data, not text)", size_text(bytes.len() as u64)),
        },
    }
}

/// Prints `done` if `result` is a success, or the problem if not.
fn report_change(result: fs::Result<()>, done: fmt::Arguments) {
    match result {
        Ok(()) => println!("{done}."),
        Err(problem) => error(format_args!("Couldn't do that: {problem}.")),
    }
}

fn disks() {
    let mounts = fs::mounts();
    let disks = storage::disks();
    if disks.is_empty() {
        println!("No disks found (Genesis knows SATA, NVMe and USB drives).");
    }
    for disk in disks {
        let size = disk.device.sectors() * SECTOR_SIZE as u64;
        println!("  {:<10}{:<24}{}", disk.name, disk.model, size_text(size));
        for volume in storage::volumes(&disk) {
            let size = size_text(volume.device.sectors() * SECTOR_SIZE as u64);
            let indent = if volume.name == disk.name { "    whole disk" } else { "    " };
            let label = if volume.name == disk.name { "" } else { volume.name.as_str() };
            // A Genesis stick is both /boot (read-only) and /data.
            let places: Vec<_> = mounts.iter().filter(|m| m.source == volume.name).collect();
            match places.first() {
                Some(mount) => {
                    let at: Vec<String> = places.iter().map(|m| format!("/{}{}", m.name, if m.read_only { " (read-only)" } else { "" })).collect();
                    println!("{indent}{label}  {size}, {} at {}", mount.kind(), at.join(" and "));
                }
                None => println!("{indent}{label}  {size}, no filesystem (try 'format {}')", volume.name),
            }
        }
    }
}

/// Writes a file of the given size (16 MB unless said) in a folder, reads
/// it back, checks every byte, says how fast each went, and deletes it.
fn diskbench(cwd: &str, arguments: &str) {
    let (folder, megabytes) = arguments.trim().split_once(' ').unwrap_or((arguments.trim(), "16"));
    if folder.is_empty() {
        return error(format_args!("Say which folder to time, e.g. 'diskbench /data 32' (on a GENESIS drive)."));
    }
    let Some(bytes) = megabytes.trim().parse::<usize>().ok().filter(|mb| (1..=256).contains(mb)).map(|mb| mb << 20) else {
        return error(format_args!("Say a size from 1 to 256 MB."));
    };
    let path = format!("{}/diskbench.tmp", fs::absolute(cwd, folder).trim_end_matches('/'));
    // Bytes that don't repeat, so a misplaced block can't pass for right.
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let data: Vec<u8> = (0..bytes)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    let mhz = cycle_counter_mhz();
    let since = |from: u64| ((cycles() - from) / mhz / 1000).max(1);
    let rate = |ms: u64| format!("{:.1} MB/s", bytes as f64 / 1000.0 / ms as f64);
    let started = cycles();
    if let Err(problem) = fs::write(&path, &data) {
        return error(format_args!("Couldn't write {path}: {problem}."));
    }
    let wrote = since(started);
    let started = cycles();
    let back = fs::read(&path);
    let read = since(started);
    let _ = fs::remove(&path);
    match back {
        Ok(back) if back == data => {
            println!("{} MB written in {wrote} ms ({}), read in {read} ms ({}); every byte read back right.", bytes >> 20, rate(wrote), rate(read))
        }
        Ok(_) => error(format_args!("What was read back from {path} isn't what was written!")),
        Err(problem) => error(format_args!("Couldn't read {path} back: {problem}.")),
    }
}

fn format_volume(arguments: &str) {
    let (name, label) = arguments.split_once(' ').map_or((arguments, "GENESIS"), |(n, l)| (n, l.trim()));
    let label: String = label.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(11).collect::<String>().to_ascii_uppercase();
    let volume = storage::disks().iter().flat_map(|disk| storage::volumes(disk)).find(|v| v.name == name);
    let Some(volume) = volume else {
        return error(format_args!("No disk or partition called '{name}'. Type 'disks' to see them."));
    };
    if let Some(mount) = fs::mounts().iter().find(|m| m.source == name) {
        return error(format_args!("{name} is in use, mounted at /{}.", mount.name));
    }
    // Only blank disks, so a typo can never wipe someone's data.
    if !storage::is_blank(&volume) {
        return error(format_args!("{name} isn't blank. To protect your data, only blank disks can be formatted."));
    }
    println!("Formatting {name} as FAT32, labelled {label}...");
    if let Err(problem) = fat::format(&volume.device, &label) {
        return error(format_args!("Formatting failed: {problem}."));
    }
    match fs::mount(&volume) {
        Ok(folder) => console::ok(format_args!("Formatted {name} and mounted it at /{folder}")),
        Err(problem) => error(format_args!("Formatted {name}, but couldn't mount it: {problem}.")),
    }
}

fn lspci() {
    for device in pci::devices() {
        println!(
            "  {:02x}:{:02x}.{}  {:04x}:{:04x}  {}",
            device.bus,
            device.slot,
            device.function,
            device.vendor,
            device.device,
            device.description()
        );
    }
}

fn ps() {
    println!("  ID  NAME              STATE");
    for thread in scheduler::snapshot() {
        let state = match thread.state {
            State::Ready => "ready",
            State::Running => "running",
            State::Blocked => "waiting",
            State::Sleeping { .. } => "sleeping",
            State::Exited { .. } => "exited",
        };
        // (A thread a program started for itself is marked with a +.)
        let name = format!("{}{}", thread.name(), if thread.worker { " +" } else { "" });
        match thread.cpu {
            Some(cpu) => println!("  {:<3} {:<16}  {state} on CPU {cpu}", thread.id, name),
            None => println!("  {:<3} {:<16}  {state}", thread.id, name),
        }
    }
}

/// What wakes the processor: how many turns each thread takes in `seconds`,
/// and how often the cores go back to sleep.
fn wakeups(seconds: u64) {
    let seconds = seconds.clamp(1, 600);
    let look = || {
        let threads: Vec<_> = scheduler::snapshot().into_iter().filter(|thread| !thread.idle && !thread.worker).collect();
        (threads, scheduler::core_sleeps(), scheduler::core_times(), crate::time::nanoseconds())
    };
    let before = look();
    scheduler::sleep(seconds * 1000);
    let after = look();
    let took = (after.3 - before.3).max(1);
    // (Tenths a second, and tenths of a percent.)
    let rate = |count: u64| (count as u128 * 10_000_000_000 / took as u128) as u64;
    let share = |time: u64| (time as u128 * 1000 / took as u128) as u64;
    let tenths = |value: u64| format!("{}.{}", value / 10, value % 10);
    let sleeps: u64 = after.1.iter().zip(&before.1).map(|(after, before)| after - before).sum();
    let idle: u64 = after.2.iter().zip(&before.2).map(|(after, before)| after.1 - before.1).sum();
    let cores = after.1.len() as u64;
    println!("In {seconds} s, {cores} cores went to sleep {} times a second in all, and idled {}%.", tenths(rate(sleeps)), tenths(share(idle) / cores));
    println!("  TURNS/S     CPU  THREAD");
    let mut rows: Vec<(u64, u64, &scheduler::ThreadInfo)> = (after.0.iter())
        .map(|now| {
            let was = before.0.iter().find(|was| was.id == now.id && was.started == now.started).map(|was| was.ran).unwrap_or_default();
            (rate(now.ran.turns - was.turns), share(now.ran.time - was.time), now)
        })
        .filter(|row| row.0 > 0)
        .collect();
    rows.sort_by_key(|row| core::cmp::Reverse(row.0));
    for (turns, time, thread) in rows {
        println!("  {:>7}  {:>5}%  {}", tenths(turns), tenths(time), thread.name());
    }
}

fn network() {
    let status = crate::net::with(|net| (net.mac, net.config, net.received, net.sent, net.dhcp.lease_seconds, net.link_up(), net.speed(), net.card(), net.through_phone(), net.through_wifi()));
    let Some((mac, config, received, sent, lease, link, speed, (card, errors), phone, wifi)) = status else {
        return println!(
            "No network card (Genesis knows Intel e1000 and Realtek RTL8111/8168 cards).\n\
             To get online through a phone: plug it in with a USB cable and turn on\n\
             USB tethering (Android: Settings, Network, Hotspot & tethering)."
        );
    };
    let text = crate::net::ip_text;
    println!("  Card       {card}, address {}", crate::net::mac_text(&mac));
    match (link, speed, phone) {
        _ if wifi && link => println!("  Link       Wi-Fi"),
        _ if wifi => println!("  Link       Wi-Fi left its network"),
        (true, _, true) => println!("  Link       through the phone's Wi-Fi or mobile data"),
        (false, _, true) => println!("  Link       the phone was unplugged, or stopped sharing"),
        (true, Some(speed), false) => println!("  Cable      connected, {speed}"),
        (true, None, false) => println!("  Cable      connected"),
        (false, _, false) => println!("  Cable      unplugged (or the other end is off)"),
    }
    match config {
        Some(c) => {
            println!("  Address    {} (mask {})", text(&c.ip), text(&c.mask));
            println!("  Router     {}", text(&c.gateway));
            println!("  Names      {} (DNS)", text(&c.dns));
            println!("  Lease      {} hours, from DHCP", lease / 3600);
        }
        None => println!("  Address    none yet: still asking the network (DHCP)"),
    }
    println!("  Packets    {received} in, {sent} out");
    if errors > 0 {
        println!("  Dropped    {errors} damaged or oversized frames");
    }
    println!("  Firewall   on: no open ports ('firewall' says more)");
}

/// The firewall: what's open, what it has turned away, and whether pings
/// from other computers are answered.
fn firewall(arguments: &str) {
    // A port opened or closed for a Linux program's server.
    let words: Vec<&str> = arguments.split_whitespace().collect();
    if let [verb @ ("open" | "close"), port] = words.as_slice() {
        let Ok(port) = port.parse::<u16>() else {
            return error(format_args!("Say which port, e.g. 'firewall open 8080'."));
        };
        let open = *verb == "open";
        let done = crate::net::with(|net| {
            net.firewall.open.retain(|&p| p != port);
            if open {
                net.firewall.open.push(port);
            }
        });
        if done.is_none() {
            return error(format_args!("There's no network card."));
        }
        return if open {
            println!("Port {port} is open: other computers can reach a Linux program waiting there (until 'firewall close {port}' or a restart).");
        } else {
            println!("Port {port} is closed to other computers again (programs on this computer still reach it).");
        };
    }
    let answer = match arguments.trim() {
        "" => None,
        "pings on" => Some(true),
        "pings off" => Some(false),
        _ => return error(format_args!("Try 'firewall', 'firewall pings on' or 'off', or 'firewall open 8080' or 'close 8080'.")),
    };
    if let Some(answer) = answer {
        crate::net::with(|net| net.firewall.answer_pings = answer);
        // Saved with the settings, so it stays that way.
        let _ = crate::gui::settings::change(if answer { "pings=on" } else { "pings=off" });
    }
    let Some((pings, blocked, ports)) = crate::net::with(|net| (net.firewall.answer_pings, net.firewall.blocked, net.open_ports())) else {
        return println!("No network card, so nothing can reach this computer over a network.");
    };
    println!("Firewall: on. Genesis runs no servers, so nothing on the network can start a");
    println!("connection to it. Only replies to what Genesis asked for get in; anything else");
    println!("is dropped without an answer, so to a port scan this computer isn't there.");
    println!("A Linux program waiting for connections is reached from this computer only,");
    println!("unless you open its port ('firewall open 8080').");
    println!();
    if ports.is_empty() {
        println!("  Open ports   none");
    } else {
        println!("  Open now     (each for one conversation Genesis started)");
        for port in ports {
            println!("               {port}");
        }
    }
    let pings = if pings { "answered ('firewall pings off' ignores them)" } else { "ignored ('firewall pings on' answers them)" };
    println!("  Pings        {pings}");
    println!(
        "  Turned away  {} connection attempts or stray TCP, {} UDP, {} pings, {} other",
        blocked.tcp, blocked.udp, blocked.pings, blocked.other
    );
}

fn ping(host: &str) {
    if host.is_empty() {
        return error(format_args!("Say what to ping, e.g. 'ping 10.0.2.2'."));
    }
    let ip = match crate::net::resolve(host) {
        Ok(ip) => ip,
        Err(problem) => return error(format_args!("Couldn't find {host}: {problem}.")),
    };
    let address = crate::net::ip_text(&ip);
    let mut answered = 0;
    for sequence in 1..=4u16 {
        match crate::net::ping(ip, sequence) {
            Some(ms) => {
                answered += 1;
                println!("Reply from {address}: {ms} ms");
            }
            None => println!("No reply from {address}"),
        }
        if sequence < 4 {
            scheduler::sleep(500);
        }
    }
    println!("{answered} of 4 answered.");
}

fn fetch(arguments: &str, cwd: &str) {
    let (url, file) = match arguments.split_once(' ') {
        Some((url, file)) => (url, Some(file.trim())),
        None => (arguments, None),
    };
    if url.is_empty() {
        return error(format_args!("Say what to fetch, e.g. 'fetch https://example.com', or 'fetch https://example.com/cat.jpg cat.jpg' to save it."));
    }
    let fetched = crate::net::tcp::fetch(url);
    // How it was secured, to say alongside.
    let over = match &fetched {
        Ok(crate::net::tcp::Fetched { security: Some(security), .. }) => format!(" over {security}"),
        _ => String::new(),
    };
    match (fetched.map(|f| f.response), file) {
        // Saving: what came after the headers goes into the file.
        (Ok(response), Some(file)) => {
            let body_start = response.windows(4).position(|w| w == b"\r\n\r\n").map_or(0, |at| at + 4);
            let status = core::str::from_utf8(&response[..body_start.min(response.len())]).unwrap_or("").lines().next().unwrap_or("");
            if !status.contains(" 200") {
                return error(format_args!("Didn't save {url}: the server said '{}'.", status.trim()));
            }
            let path = fs::absolute(cwd, file);
            match fs::write(&path, &response[body_start..]) {
                Ok(()) => console::ok(format_args!("Saved {} to {path}{over}", size_text((response.len() - body_start) as u64))),
                Err(problem) => error(format_args!("Couldn't save {path}: {problem}.")),
            }
        }
        (Ok(response), None) => {
            let text = String::from_utf8_lossy(&response);
            let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
            for line in head.lines() {
                println!("{line}");
            }
            println!();
            let shown: String = body.chars().take(1200).collect();
            println!("{shown}");
            if body.chars().count() > 1200 {
                println!("...");
            }
            console::ok(format_args!("Fetched {} bytes from {url}{over}", response.len()));
        }
        (Err(problem), _) => error(format_args!("Couldn't fetch {url}: {problem}.")),
    }
}

fn cpus() {
    for (cpu, running) in scheduler::cores().into_iter().flatten() {
        let running = running.as_ref().map_or("?", |t| t.name());
        println!("  CPU {:<3} APIC ID {:<3} running {running}", cpu.index, cpu.apic_id.load(Relaxed));
    }
}

/// Starts one busy thread per core, so every core has work.
fn spin(seconds: u64) {
    let cores = smp::cpus().count();
    let mut started = 0;
    for _ in 0..cores {
        match scheduler::spawn("spin", busy_work, seconds as usize) {
            Some(id) => {
                scheduler::detach(id);
                started += 1;
            }
            None => break,
        }
    }
    println!("{started} threads will keep {cores} cores busy for {seconds} s. The shell stays responsive.");
}

/// Runs flat out without ever giving up the CPU; only preemption stops it
/// from freezing everything else.
fn busy_work(seconds: usize) {
    let end = interrupts::ticks() + seconds as u64 * interrupts::TIMER_HZ;
    let mut rounds = 0u64;
    while interrupts::ticks() < end {
        rounds += 1;
        core::hint::spin_loop();
    }
    console::ok(format_args!("spin: worked nonstop for {seconds} s ({rounds} rounds) without freezing anything"));
}

/// Other threads (the desktop, the console's history) use the heap while
/// the test runs; this much difference doesn't count as a leak.
const LEAK_TOLERANCE: usize = 16 * KIB;

fn memtest() {
    // Everything is checked before anything is printed: printing uses the
    // heap too.
    let used_before = heap::stats().used;

    let boxes: Vec<Box<[u64; 4]>> = (0..10_000).map(|i| Box::new([i, i + 1, i + 2, i + 3])).collect();
    let intact = boxes.iter().zip(0..).all(|(b, i)| b[0] == i && b[3] == i + 3);

    let big = vec![0xA5u8; 16 * MIB as usize];
    let big_ok = heap::stats().mapped >= 16 * MIB as usize && big.iter().all(|&b| b == 0xA5);

    let mut text = String::new();
    for i in 0..1000 {
        let _ = write!(text, "{i} ");
    }
    let text_ok = text.starts_with("0 1 2 ") && text.ends_with("998 999 ");

    drop((boxes, big, text));
    let freed = heap::stats().used <= used_before + LEAK_TOLERANCE;
    let paging_ok = paging_test();

    report(intact, "10,000 small allocations hold their values");
    report(big_ok, "16 MiB allocation (the heap grows to fit it)");
    report(text_ok, "A string grown by 1,000 appends");
    report(freed, "Everything freed again, nothing leaked");
    report(paging_ok, "Mapped a fresh page, used it and unmapped it");
    report(contiguous_test(), "32 pages in a row: zeroed, usable, and given back");
    if let Some(laid_out) = crate::wifi::check_layout() {
        report(laid_out, "Laid out the Wi-Fi firmware as for starting the card (no card touched)");
    }
}

/// Takes 32 frames in a row, checks they're page-aligned, zeroed and hold
/// what's written, and gives them back.
fn contiguous_test() -> bool {
    const PAGES: u64 = 32;
    let Some(start) = memory::allocate_contiguous(PAGES) else { return false };
    let base = memory::phys_to_virt(start);
    let words = (PAGES * memory::PAGE_SIZE / 8) as usize;
    let word = |i: usize| (base + i as u64 * 8) as *mut u64;
    let zeroed = (0..words).all(|i| unsafe { word(i).read_volatile() } == 0);
    (0..words).for_each(|i| unsafe { word(i).write_volatile(i as u64 ^ 0x5A5A) });
    let held = (0..words).all(|i| unsafe { word(i).read_volatile() } == i as u64 ^ 0x5A5A);
    memory::free_contiguous(start, PAGES);
    start % memory::PAGE_SIZE == 0 && zeroed && held
}

/// Maps a free frame at an unused address, writes through the new mapping
/// and reads back through the direct map, then removes the mapping.
fn paging_test() -> bool {
    let Some(frame) = memory::allocate_frame() else { return false };
    let page = memory::SCRATCH_PAGE;
    if memory::map_page(page, frame, paging::WRITABLE).is_none() {
        memory::free_frame(frame);
        return false;
    }
    unsafe { (page as *mut u64).write_volatile(0x1234_5678) };
    let seen = unsafe { (memory::phys_to_virt(frame) as *const u64).read_volatile() };
    let translated = memory::translate(page) == Some(frame);
    let unmapped = memory::unmap_page(page) == Some(frame) && memory::translate(page).is_none();
    memory::flush_everywhere(page, 1);
    memory::free_frame(frame);
    seen == 0x1234_5678 && translated && unmapped
}

fn report(passed: bool, what: &str) {
    if passed {
        console::ok(format_args!("{what}"));
    } else {
        error(format_args!("FAILED: {what}"));
    }
}

fn crash(what: &str) {
    if what == "stack" {
        println!("Recursing until the kernel stack runs into its guard page...");
        overflow_stack(0);
        return;
    }
    if what == "code" {
        println!("Overwriting the kernel's own code, which is read-only...");
        unsafe { (crash as *const () as *mut u8).write_volatile(0xC3) };
        error(format_args!("No fault: kernel code was writable."));
        return;
    }
    println!("Reading from an address that isn't mapped...");
    // Nothing is mapped there, so the CPU raises a page fault.
    let value = unsafe { core::ptr::read_volatile(0x7FFF_DEAD_BEEF as *const u8) };
    error(format_args!("No fault: that address was mapped after all (read {value:#x})."));
}

#[allow(unconditional_recursion)]
#[inline(never)]
fn overflow_stack(depth: u64) -> u64 {
    let padding = core::hint::black_box([depth; 32]);
    overflow_stack(depth + 1) + padding[0]
}

fn error(message: fmt::Arguments) {
    console::print_in(console::RED, format_args!("{message}\n"));
}
