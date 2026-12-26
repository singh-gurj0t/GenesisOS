//! Linux's /proc, made up as it's read: a folder for each process (its
//! number, state, parent, group, time on a processor and memory, as `ps`
//! and `top` read them; "self" is the reader's own), how busy the
//! processors are, the memory, the time since Genesis started, a few
//! more, and the kernel settings a sandbox reads (`sys/kernel`). Also the
//! little of Linux's /sys programs need (`sys`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::processes::Times;
use super::{HUNDREDTH, State, drm, processes};
use crate::memory as ram;
use crate::sync::Mutex;
use crate::{fs, interrupts, rtc, scheduler, smp};

/// What's at a path in /proc.
pub enum Node {
    File(String),
    Folder(Vec<fs::Listed>),
    /// /proc/self, not followed: the reader's own number.
    Link(String),
}

/// The files at the top of /proc.
const FILES: [&str; 7] = ["meminfo", "uptime", "version", "loadavg", "cpuinfo", "stat", "mounts"];
/// The files in each process's folder.
const PROCESS_FILES: [&str; 5] = ["stat", "status", "cmdline", "comm", "mounts"];

pub fn listed(name: &str, is_dir: bool, marked: bool) -> fs::Listed {
    fs::Listed { name: String::from(name), is_dir, size: 0, modified: (0, 0), marked, holds: None }
}

/// What's at `path` (in /proc, else nothing), for the process whose state
/// is `state`; a link at the end (/proc/self) followed if `follow`.
pub fn lookup(state: &State, path: &str, follow: bool) -> Option<Node> {
    let rest = path.strip_prefix("/proc")?;
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        let mut entries: Vec<fs::Listed> = processes::all().iter().map(|e| listed(&format!("{}", e.pid), true, false)).collect();
        entries.push(listed("self", false, true));
        entries.push(listed("sys", true, false));
        entries.extend(FILES.iter().map(|name| listed(name, false, false)));
        return Some(Node::Folder(entries));
    }
    let (first, inner) = rest.split_once('/').unwrap_or((rest, ""));
    // The kernel's settings: the number of someone with no number here
    // (bwrap reads it before it finds it can't make namespaces).
    if first == "sys" {
        return match inner.trim_end_matches('/') {
            "" => Some(Node::Folder(alloc::vec![listed("kernel", true, false)])),
            "kernel" => Some(Node::Folder(alloc::vec![listed("overflowuid", false, false), listed("overflowgid", false, false)])),
            "kernel/overflowuid" | "kernel/overflowgid" => Some(Node::File(String::from("65534\n"))),
            _ => None,
        };
    }
    let own = processes::entry(state.slot).pid;
    let pid = match first {
        "self" if inner.is_empty() && !follow => return Some(Node::Link(format!("{own}"))),
        "self" => own,
        _ => match first.parse::<u32>() {
            Ok(pid) => pid,
            Err(_) => return inner.is_empty().then(|| file(first)).flatten().map(Node::File),
        },
    };
    let entry = processes::find(pid)?;
    let seen = see(&entry);
    Some(Node::File(match inner {
        "" => {
            let mut entries: Vec<fs::Listed> = PROCESS_FILES.iter().map(|name| listed(name, false, false)).collect();
            entries.push(listed("exe", false, true));
            return Some(Node::Folder(entries));
        }
        "stat" => format!(
            "{} ({}) {} {} {} {} 0 -1 0 0 0 0 0 {} {} {} {} 20 0 {} 0 {} {} {} 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 {} 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
            entry.pid,
            seen.name,
            seen.state,
            entry.parent,
            entry.group,
            entry.session,
            seen.times.user / HUNDREDTH,
            seen.times.system / HUNDREDTH,
            entry.children.user / HUNDREDTH,
            entry.children.system / HUNDREDTH,
            seen.threads,
            seen.started / 10,
            seen.memory,
            seen.memory / ram::PAGE_SIZE,
            seen.core
        ),
        "status" => format!(
            "Name:\t{}\nState:\t{} ({})\nTgid:\t{pid}\nPid:\t{pid}\nPPid:\t{}\nUid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\nVmSize:\t{} kB\nVmRSS:\t{} kB\nThreads:\t{}\n",
            seen.name,
            seen.state,
            match seen.state {
                'R' => "running",
                'Z' => "zombie",
                _ => "sleeping",
            },
            entry.parent,
            seen.memory / 1024,
            seen.memory / 1024,
            seen.threads
        ),
        "cmdline" => seen.command,
        "comm" => format!("{}\n", seen.name),
        "mounts" => mounts(),
        "exe" => return Some(Node::Link(seen.exe)),
        _ => return None,
    }))
}

/// What's known of a process now.
struct Seen {
    name: String,
    exe: String,
    command: String,
    state: char,
    /// Its time on a processor.
    times: Times,
    /// When it started, in milliseconds.
    started: u64,
    memory: u64,
    core: usize,
    threads: usize,
}

fn see(entry: &processes::Entry) -> Seen {
    let threads = super::processes::slot_of(entry.pid).map_or(1, |slot| super::threads::count(slot).max(1));
    let mut seen = Seen { name: String::new(), exe: String::new(), command: String::new(), state: 'Z', times: entry.times, started: 0, memory: 0, core: 0, threads };
    if entry.ended.is_some() {
        return seen;
    }
    if let Some(info) = scheduler::program_info(entry.thread) {
        seen.state = match info.state {
            scheduler::State::Running | scheduler::State::Ready => 'R',
            scheduler::State::Exited { .. } => 'Z',
            _ => 'S',
        };
        seen.started = info.started * 1000 / interrupts::TIMER_HZ;
        seen.memory = info.memory;
        seen.core = info.cpu.unwrap_or(0);
    }
    if let Some(process) = scheduler::process_of(entry.thread)
        && let Some(state) = &process.linux
    {
        seen.times = super::times_of(state);
        seen.name = state.name.clone();
        seen.exe = state.exe.clone();
        // Its arguments, as Linux keeps them: each ending with NUL.
        let mut command = process.name.clone();
        for argument in super::split_arguments(&process.args) {
            command.push('\0');
            command.push_str(&argument);
        }
        command.push('\0');
        seen.command = command;
    }
    seen
}

/// What's at `path` in Linux's /sys, of which Genesis makes up only the
/// processors (`devices/system/cpu`): which are there and online, as
/// Wine counts them for Windows programs (GetLogicalProcessorInformation
/// fails without them) and glibc for `sysconf`; how equal pages are kept
/// once (`kernel/mm/ksm`, where Linux says it of its own: see
/// process/merge.rs); and the graphics chip, when programs see it (see
/// `drm`).
pub fn sys(path: &str) -> Option<Node> {
    let rest = path.strip_prefix("/sys")?.trim_matches('/');
    let folder = |names: &[&str]| Node::Folder(names.iter().map(|name| listed(name, true, false)).collect());
    if let Some(node) = drm::sys(rest) {
        return Some(node);
    }
    let shown = drm::present();
    Some(match rest {
        "" if shown => folder(&["dev", "devices", "kernel"]),
        "" => folder(&["devices", "kernel"]),
        "devices" if shown => folder(&["pci0000:00", "system"]),
        "kernel" => folder(&["mm"]),
        "kernel/mm" => folder(&["ksm"]),
        "kernel/mm/ksm" => Node::Folder(MERGING.iter().map(|name| listed(name, false, false)).collect()),
        "devices" => folder(&["system"]),
        "devices/system" => folder(&["cpu"]),
        "devices/system/cpu" => Node::Folder(["online", "possible", "present"].iter().map(|name| listed(name, false, false)).collect()),
        "devices/system/cpu/online" | "devices/system/cpu/possible" | "devices/system/cpu/present" => {
            let cores = scheduler::cores().iter().flatten().count().max(1);
            Node::File(if cores == 1 { String::from("0\n") } else { format!("0-{}\n", cores - 1) })
        }
        _ => {
            let stats = crate::process::merge::stats();
            Node::File(format!("{}\n", match rest.strip_prefix("kernel/mm/ksm/")? {
                "run" => 1,
                "pages_shared" => stats.kept,
                "pages_sharing" => stats.saved,
                "pages_scanned" => stats.read,
                "full_scans" => stats.rounds,
                "genesis_microseconds" => stats.time,
                _ => return None,
            }))
        }
    })
}

/// What /sys/kernel/mm/ksm has: Linux's names, and how long it has all
/// taken on a processor.
const MERGING: [&str; 6] = ["run", "pages_shared", "pages_sharing", "pages_scanned", "full_scans", "genesis_microseconds"];

/// Where drives are (`mounts`, which `df` reads): Genesis's drives at
/// their folders, and the Linux folder (on the data drive) at the top.
fn mounts() -> String {
    let mut lines = String::new();
    for mount in fs::mounts() {
        let options = if mount.read_only { "ro" } else { "rw" };
        if mount.name.eq_ignore_ascii_case("data") {
            lines.push_str(&format!("{} / vfat {options} 0 0\n", mount.source));
        }
        lines.push_str(&format!("{} /{} vfat {options} 0 0\n", mount.source, mount.name));
    }
    lines
}

/// A file at the top of /proc.
fn file(name: &str) -> Option<String> {
    let stats = ram::stats();
    let cached = crate::fs::cache::pages() * 4096;
    let ms = interrupts::ticks() * 1000 / interrupts::TIMER_HZ;
    Some(match name {
        "meminfo" => format!(
            "MemTotal:       {} kB\nMemFree:        {} kB\nMemAvailable:   {} kB\nBuffers:               0 kB\nCached:         {} kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\n",
            stats.total / 1024,
            stats.free / 1024,
            (stats.free + cached + ram::loose_frames() * 4096) / 1024,
            cached / 1024
        ),
        // (And how long its processors were idle, together.)
        "uptime" => {
            let idle = scheduler::core_times().iter().map(|(_, idle)| idle).sum::<u64>() / HUNDREDTH;
            format!("{}.{:02} {}.{:02}\n", ms / 1000, ms % 1000 / 10, idle / 100, idle % 100)
        }
        "version" => format!("Linux version 6.6.0-genesis (Genesis OS {})\n", crate::OS_VERSION.trim_start_matches('v')),
        "loadavg" => {
            let all = processes::all();
            format!("0.00 0.00 0.00 1/{} {}\n", all.len(), all.iter().map(|e| e.pid).max().unwrap_or(1))
        }
        "cpuinfo" => {
            let cores = scheduler::cores().iter().flatten().count();
            (0..cores).map(|i| format!("processor\t: {i}\nvendor_id\t: GenuineIntel\nmodel name\t: x86-64\n\n")).collect()
        }
        "mounts" => mounts(),
        // How long each processor has been busy, in programs' own code and in
        // the kernel, and idle, in hundredths of a second.
        "stat" => {
            static TOLD: Mutex<[Times; smp::MAX_CPUS]> = Mutex::new([Times::NONE; smp::MAX_CPUS]);
            let mut lines = String::new();
            let mut all = [0; 3];
            for (i, (busy, idle)) in scheduler::core_times().into_iter().enumerate() {
                let Times { user, system } = TOLD.lock()[i].follow(busy);
                let [user, system, idle] = [user, system, idle].map(|time| time / HUNDREDTH);
                lines.push_str(&format!("cpu{i} {user} 0 {system} {idle} 0 0 0 0 0 0\n"));
                all = [all[0] + user, all[1] + system, all[2] + idle];
            }
            let [user, system, idle] = all;
            let processes = processes::all();
            let running = processes.iter().filter(|e| e.ended.is_none() && see(e).state == 'R').count();
            format!(
                "cpu  {user} 0 {system} {idle} 0 0 0 0 0 0\n{lines}intr 0\nctxt 0\nbtime {}\nprocesses {}\nprocs_running {}\nprocs_blocked 0\n",
                rtc::milliseconds().saturating_sub(ms) / 1000,
                processes.len(),
                running.max(1)
            )
        }
        _ => return None,
    })
}
