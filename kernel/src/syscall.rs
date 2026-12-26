//! System calls: the only way a program in user mode can ask the kernel for
//! anything. A program puts a call number in RAX and up to five arguments in
//! RDI, RSI, RDX, R10 and R8, then runs the `syscall` instruction; the result
//! comes back in RAX.

use core::arch::global_asm;
use core::fmt::{self, Write};
use core::sync::atomic::Ordering::Relaxed;

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;

use common::layout::USER_END;
use common::paging::{PRESENT, USER, WRITABLE};

use crate::gdt::{KERNEL_CODE, USER32_CODE};
use crate::gui::client::{self, Event};
use crate::gui::settings;
use crate::process::Process;
use crate::{accounts, audio, clipboard, console, cpu, files, fs, interrupts, keyboard, memory, rtc, scheduler, smp, time, usercopy};

// System call numbers; they must match user/src/lib.rs.
const EXIT: u64 = 0;
const WRITE: u64 = 1;
const READ_KEY: u64 = 2;
const SLEEP: u64 = 3;
const UPTIME_MS: u64 = 4;
const YIELD: u64 = 5;
const OPEN: u64 = 6;
const READ: u64 = 7;
const CLOSE: u64 = 8;
const DELETE: u64 = 9;
const MAKE_DIR: u64 = 10;
const LIST: u64 = 11;
const ARGS: u64 = 12;
const LAST_ERROR: u64 = 13;
const WINDOW_CREATE: u64 = 14;
const WINDOW_PRESENT: u64 = 15;
const WINDOW_EVENT: u64 = 16;
const WINDOW_CLOSE: u64 = 17;
const MEMORY_GROW: u64 = 18;
const WINDOW_SET_TITLE: u64 = 19;
const WINDOW_GUARD_CLOSE: u64 = 20;
const CLIPBOARD_SET: u64 = 21;
const CLIPBOARD_GET: u64 = 22;
const SETTINGS_GET: u64 = 23;
const SETTINGS_SET: u64 = 24;
const SYSTEM_INFO: u64 = 25;
const WINDOW_RESIZE: u64 = 26;
const WINDOW_SET_RESIZABLE: u64 = 27;
const ACCOUNT_INFO: u64 = 28;
const ACCOUNT_PASSWORD: u64 = 29;
const ACCOUNT_RENAME: u64 = 30;
const AUDIO_WRITE: u64 = 31;
const AUDIO_CHIME: u64 = 32;
const NET_FETCH: u64 = 33;
const VAULT_STATE: u64 = 34;
const VAULT_ENABLE: u64 = 35;
const CLOCK: u64 = 36;
const THREAD_START: u64 = 37;
const THREAD_EXIT: u64 = 38;
const THREAD_JOIN: u64 = 39;
const THREAD_DETACH: u64 = 40;
const FUTEX_WAIT: u64 = 41;
const FUTEX_WAKE: u64 = 42;
const NET_STREAM_OPEN: u64 = 43;
const NET_STREAM_HEAD: u64 = 44;
const NET_STREAM_READ: u64 = 45;
const NET_STREAM_CLOSE: u64 = 46;
const AUDIO_PENDING: u64 = 48;
const AUDIO_FLUSH: u64 = 49;
const NET_STREAM_WRITE: u64 = 50;
const INPUT_PIPED: u64 = 51;
const WINDOW_TAKE_FILES: u64 = 52;
const WINDOW_DROPPED: u64 = 53;
const FILE_SIZE: u64 = 54;
const FILE_SEEK: u64 = 55;
const MEMORY_MAP: u64 = 56;
const MEMORY_UNMAP: u64 = 57;
const MEMORY_RESIZE: u64 = 58;
const WINDOW_TRACK_KEYS: u64 = 59;

/// Returned for calls that fail; LAST_ERROR then says why.
const ERROR: u64 = u64::MAX;
/// NET_STREAM_READ's answer when nothing arrived in the time allowed.
const WAITING: u64 = u64::MAX - 1;
/// The most NET_STREAM_READ hands over at once.
const MAX_STREAM_READ: u64 = 1 << 20;
/// The most READ and WRITE move at once.
const MAX_TRANSFER: u64 = 1 << 20;

type Result<T> = core::result::Result<T, &'static str>;

const EFER: u32 = 0xC000_0080;
const EFER_SYSCALL_ENABLE: u64 = 1 << 0;
const STAR: u32 = 0xC000_0081;
const LSTAR: u32 = 0xC000_0082;
/// Where `syscall` from 32-bit code goes, on processors that allow it
/// (AMD's; Intel's say it's an undefined instruction).
const CSTAR: u32 = 0xC000_0083;
const SFMASK: u32 = 0xC000_0084;
/// `sysenter`'s code segment, stack and entry (Intel's 32-bit fast system
/// call, which its processors take in 64-bit code too).
const SYSENTER_CS: u32 = 0x174;
const SYSENTER_ESP: u32 = 0x175;
const SYSENTER_EIP: u32 = 0x176;
/// Flags cleared on entry: interrupts, single-step, direction, alignment check.
/// Interrupts, trap, direction, nested task and alignment check.
const ENTRY_FLAGS_CLEARED: u64 = (1 << 9) | (1 << 8) | (1 << 10) | (1 << 14) | (1 << 18);

/// Sets up system calls on this core (each core has its own settings).
pub fn init_this_cpu() {
    unsafe {
        cpu::write_msr(EFER, cpu::read_msr(EFER) | EFER_SYSCALL_ENABLE);
        // `syscall` loads kernel code and data selectors from bits 32-47;
        // `sysret` builds the user ones from bits 48-63 (+8 data, +16
        // 64-bit code), and returns to 32-bit code with that one itself.
        cpu::write_msr(STAR, (USER32_CODE as u64) << 48 | (KERNEL_CODE as u64) << 32);
        cpu::write_msr(LSTAR, syscall_entry as *const () as u64);
        // (32-bit code's own `syscall`: refused, ENOSYS, as Linux does
        // when it has no 32-bit calls. It must go somewhere: CSTAR's 0
        // would be ring 0 at address 0.)
        cpu::write_msr(CSTAR, compat_syscall_refused as *const () as u64);
        cpu::write_msr(SFMASK, ENTRY_FLAGS_CLEARED);
        // `sysenter` goes nowhere: with no code segment for it, it's a
        // general protection fault (the program's), whatever the firmware
        // left here. (AMD's processors refuse it in 64-bit mode anyway.)
        cpu::write_msr(SYSENTER_CS, 0);
        cpu::write_msr(SYSENTER_ESP, 0);
        cpu::write_msr(SYSENTER_EIP, 0);
    }
}

/// Sets the kernel stack this core's system calls run on: the running
/// thread's, since `syscall` doesn't switch stacks by itself.
pub fn set_kernel_stack(top: u64) {
    smp::current().kernel_rsp.store(top, Relaxed);
}

unsafe extern "C" {
    fn syscall_entry();
    fn compat_syscall_refused();
}

// `syscall` from 32-bit code (see `init_this_cpu`): back at once with
// ENOSYS (`sysret` without REX.W returns to 32-bit code, RIP from ECX and
// RFLAGS from R11). It touches no memory: RSP and GS are still the
// program's.
core::arch::global_asm!(
    ".global compat_syscall_refused",
    "compat_syscall_refused:",
    "mov eax, -38",
    ".byte 0x0f, 0x07",
);

/// A program's registers as it made a system call, saved at the top of
/// its thread's kernel stack (`syscall_entry` pushes them, in the reverse
/// of this order), and put back as it goes on: what's here then is what it
/// gets. RAX holds the call's number, then its result; RCX where it goes
/// on, and R11 its flags (`syscall` and `sysret` use them so). A Linux
/// program's `fork` copies them, `exec` and its signals change them.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Registers {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub r9: u64,
    pub r8: u64,
    pub r10: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rax: u64,
    /// Its flags.
    pub r11: u64,
    /// Where it goes on.
    pub rcx: u64,
    pub rsp: u64,
}

// Swap GS to this core's `Cpu` and switch to its kernel stack (offsets 16
// and 8), save every register the program has (`Registers`: a Linux
// program expects them back as they were, but for RAX, RCX and R11), and
// run `dispatch` with interrupts on, given where they are. The thread may
// come back on another core. The program gets back what's there then.
global_asm!(
    ".global syscall_entry",
    "syscall_entry:",
    "swapgs",
    "mov gs:[16], rsp",
    "mov rsp, gs:[8]",
    "push qword ptr gs:[16]",
    "push rcx",
    "push r11",
    "push rax",
    "push rdi",
    "push rsi",
    "push rdx",
    "push r10",
    "push r8",
    "push r9",
    "push rbx",
    "push rbp",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    // (16 registers: the stack stays 16-byte aligned for the call.)
    "mov rdi, rsp",
    "sti",
    "call {dispatch}",
    "cli",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbp",
    "pop rbx",
    "pop r9",
    "pop r8",
    "pop r10",
    "pop rdx",
    "pop rsi",
    "pop rdi",
    "pop rax",
    "pop r11",
    "pop rcx",
    "pop rsp",
    "swapgs",
    "sysretq",
    dispatch = sym dispatch,
);

extern "sysv64" fn dispatch(registers: &mut Registers) {
    let number = registers.rax;
    if scheduler::is_linux() {
        let args = [registers.rdi, registers.rsi, registers.rdx, registers.r10, registers.r8, registers.r9];
        registers.rax = crate::linux::call(number, args, registers);
        // `sysret` to an address outside the program's half would fault in
        // the kernel: a program can't be sent there (exec and signal
        // returns check, but should one slip through, the program ends).
        if registers.rcx >= USER_END || scheduler::should_stop() {
            scheduler::exit(crate::linux::stop_code());
        }
        // After `rt_sigreturn`: every register back, RCX and R11 too.
        if let Some(frame) = crate::linux::take_full_return() {
            crate::process::drop_to_user(&frame);
        }
        return;
    }
    let result = call(number, registers.rdi, registers.rsi, registers.rdx, registers.r10, registers.r8);
    // A program that was ended stops here, on its way back.
    if scheduler::should_stop() {
        scheduler::exit(-9);
    }
    registers.rax = result;
}

fn call(number: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> u64 {
    match number {
        // (code): ends the whole program, every thread of it.
        EXIT => scheduler::exit_program(a1 as i64),
        // (code): ends the calling thread, one the program started; from
        // the program's first thread, the same as EXIT.
        THREAD_EXIT => {
            let current = scheduler::current_info();
            if !current.worker {
                scheduler::exit_program(a1 as i64);
            }
            if let Some(process) = scheduler::current_process() {
                process.release_stack(current.id);
            }
            scheduler::exit(a1 as i64)
        }
        READ_KEY => keyboard::read_key() as u64,
        SLEEP => {
            scheduler::sleep(a1);
            0
        }
        UPTIME_MS => interrupts::ticks() * 1000 / interrupts::TIMER_HZ,
        // Seconds since 1970 by the PC's clock (which keeps local time on a
        // PC that runs Windows, so it's that far from UTC).
        CLOCK => rtc::now().seconds(),
        YIELD => {
            scheduler::yield_now();
            0
        }
        // (address, expected value, timeout in milliseconds or u64::MAX for
        // none): waits while the 32-bit word at the address holds the
        // value. 0 when woken by FUTEX_WAKE, 1 if the word held something
        // else, 2 when the time ran out (or the wait was interrupted).
        FUTEX_WAIT => {
            let until = (a3 != u64::MAX).then(|| time::tick_after(a3.saturating_mul(time::MILLISECOND)));
            match scheduler::futex_wait(a1, a2 as u32, until) {
                Ok(scheduler::FutexWait::Woken) => 0,
                Ok(scheduler::FutexWait::Changed) => 1,
                Ok(scheduler::FutexWait::TimedOut) => 2,
                Err(problem) => fail(problem),
            }
        }
        // (address, how many): wakes up to that many threads waiting on the
        // word at the address; returns how many it woke.
        FUTEX_WAKE => scheduler::futex_wake(a1, a2),
        _ => {
            let Some(process) = scheduler::current_process() else {
                return ERROR;
            };
            match process_call(&process, number, [a1, a2, a3, a4, a5]) {
                Ok(result) => result,
                Err(problem) => process.fail(problem),
            }
        }
    }
}

/// Records why a call failed, for the program's LAST_ERROR.
fn fail(problem: &str) -> u64 {
    scheduler::current_process().map_or(ERROR, |process| process.fail(problem))
}

/// The calls that work with a process's files, arguments, folders and
/// windows.
fn process_call(process: &Arc<Process>, number: u64, [a1, a2, a3, a4, a5]: [u64; 5]) -> Result<u64> {
    // Programs can't reach Genesis's own folder on a data drive (the
    // account and settings).
    let path = |address, len| -> Result<String> {
        let path = fs::absolute(&process.cwd(), &user_str(address, len)?);
        if fs::is_private(&path) {
            return Err("that folder belongs to Genesis");
        }
        Ok(path)
    };
    match number {
        WRITE => {
            let data = usercopy::vec(a2, a3.min(MAX_TRANSFER))?;
            // (The table is held only to find the file: writing to the
            // disk mustn't hold up the program's other files.)
            let file = process.files.lock().get(a1)?;
            Ok(file.write(&data)? as u64)
        }
        OPEN => {
            if !process.files.lock().has_room() {
                return Err("too many open files");
            }
            let file = files::OpenFile::open(&path(a1, a2)?, a3)?;
            let status = if a3 == files::APPEND { files::ADDS } else { 0 };
            process.files.lock().add_shared(files::shared_with(file, status), 0)
        }
        READ => {
            let len = a3.min(MAX_TRANSFER);
            check_user_memory(a2, len, true)?;
            // Waiting for a key mustn't hold the file table.
            if process.files.lock().is_keyboard(a1) {
                if len == 0 {
                    return Ok(0);
                }
                usercopy::write(a2, &[keyboard::read_key()])?;
                return Ok(1);
            }
            let file = process.files.lock().get(a1)?;
            // Read here first, then copied: the program's memory may go
            // while the file is read (see `usercopy`).
            let mut buffer = vec![0; len as usize];
            let count = file.lock().read(&mut buffer)?;
            usercopy::write(a2, &buffer[..count])?;
            Ok(count as u64)
        }
        CLOSE => {
            let file = process.files.lock().take(a1)?;
            file.lock().close().map(|()| 0)
        }
        FILE_SIZE => {
            let file = process.files.lock().get(a1)?;
            file.lock().size()
        }
        FILE_SEEK => {
            let file = process.files.lock().get(a1)?;
            file.lock().seek(a2).map(|()| 0)
        }
        INPUT_PIPED => Ok(process.files.lock().input_is_piped() as u64),
        DELETE => fs::remove(&path(a1, a2)?).map(|()| 0),
        MAKE_DIR => fs::make_dir(&path(a1, a2)?).map(|()| 0),
        LIST => {
            // One line per entry: "D name" for a folder, "F size name" for a file.
            let listing: String = fs::list(&path(a1, a2)?)?
                .iter()
                .map(|e| if e.is_dir { format!("D {}\n", e.name) } else { format!("F {} {}\n", e.size, e.name) })
                .collect();
            copy_out(listing.as_bytes(), a3, a4, false)
        }
        ARGS => copy_out(process.args.as_bytes(), a1, a2, true),
        LAST_ERROR => copy_out(process.last_error().as_bytes(), a1, a2, true),
        // (title, title length, width, height, where to put the pixels' address)
        WINDOW_CREATE => {
            let title = format!("{}", LossyText(&usercopy::vec(a1, a2.min(256))?));
            check_user_memory(a5, 8, true)?;
            let (handle, pixels) = client::create(process, &title, a3, a4)?;
            usercopy::write(a5, &pixels.to_le_bytes())?;
            Ok(handle)
        }
        WINDOW_PRESENT => {
            process.window(a1)?.present();
            Ok(0)
        }
        // (window, where to put the event, whether to wait, and for how many
        // milliseconds at most, 0 being for as long as it takes): 1 if there
        // was one
        WINDOW_EVENT => {
            check_user_memory(a2, size_of::<Event>() as u64, true)?;
            match process.window(a1)?.next_event(a3 != 0, (a4 != 0).then_some(a4)) {
                Some(event) => {
                    let bytes = unsafe { core::slice::from_raw_parts(&raw const event as *const u8, size_of::<Event>()) };
                    usercopy::write(a2, bytes)?;
                    Ok(1)
                }
                None => Ok(0),
            }
        }
        WINDOW_CLOSE => process.close_window(a1).map(|()| 0),
        // (entry point, argument, stack size in bytes): starts another
        // thread in the program, at the entry point with the argument in
        // RDI, on a stack of its own; returns the thread's id. The entry
        // point must end the thread with THREAD_EXIT, never return.
        THREAD_START => process.start_thread(a1, a2, a3).map(|id| id as u64),
        // (thread, where to put its exit code): waits for a thread the
        // program started to end, and cleans it up.
        THREAD_JOIN => {
            check_user_memory(a2, 8, true)?;
            let code = scheduler::join(a1 as usize)?;
            usercopy::write(a2, &code.to_le_bytes())?;
            Ok(0)
        }
        // (thread): the program won't join it; it's cleaned up once it ends.
        THREAD_DETACH => scheduler::detach_worker(a1 as usize).map(|()| 0),
        // (bytes): where the new memory starts
        MEMORY_GROW => process.grow_heap(a1),
        // (bytes): where the block starts
        MEMORY_MAP => process.map(a1),
        // (block, bytes)
        MEMORY_UNMAP => process.unmap(a1, a2).map(|()| 0),
        // (block, bytes, new bytes): where it is, if it could stay there
        MEMORY_RESIZE => process.resize(a1, a2, a3),
        // (window, title, title length)
        WINDOW_SET_TITLE => {
            let title = format!("{}", LossyText(&usercopy::vec(a2, a3.min(256))?));
            process.window(a1)?.set_title(&title);
            Ok(0)
        }
        // (window): the program opens files dropped on the window (it gets
        // a Drop event for each)
        WINDOW_TAKE_FILES => {
            process.window(a1)?.take_files();
            Ok(0)
        }
        // (window): the program follows keys held (it hears of keys coming
        // up, and of those that type nothing going down)
        WINDOW_TRACK_KEYS => {
            process.window(a1)?.track_keys();
            Ok(0)
        }
        // (window, buffer, capacity): how long the first dropped file's
        // path is (0 if none); copied, and forgotten, only if it fits
        WINDOW_DROPPED => {
            let window = process.window(a1)?;
            window.with_dropped(|path| match path {
                None => (Ok(0), false),
                Some(path) => {
                    let fits = path.len() as u64 <= a3;
                    (copy_out(path.as_bytes(), a2, a3, false), fits)
                }
            })
        }
        // (window, on)
        WINDOW_GUARD_CLOSE => {
            process.window(a1)?.guard_close(a2 != 0);
            Ok(0)
        }
        // (window, width, height): after the user resized it; the pixels
        // stay where they were
        WINDOW_RESIZE => process.resize_window(a1, a2, a3).map(|()| 0),
        // (buffer, capacity): "name=...\npassword=yes|no\n", or nothing
        // without an account
        ACCOUNT_INFO => {
            let info = match accounts::load() {
                Some(account) => format!("name={}\npassword={}\n", account.name, if account.has_password { "yes" } else { "no" }),
                None => String::new(),
            };
            copy_out(info.as_bytes(), a1, a2, false)
        }
        // (current password, its length, new password, its length)
        ACCOUNT_PASSWORD => {
            let current = text_arg(a1, a2)?;
            let new = text_arg(a3, a4)?;
            accounts::change_password(&current, &new).map(|()| 0)
        }
        // (name, length)
        ACCOUNT_RENAME => accounts::rename(&text_arg(a1, a2)?).map(|()| 0),
        // (buffer, capacity): "state=off|on|working\n", and while working
        // "done=...\ntotal=...\n"
        VAULT_STATE => copy_out(crate::vault::state().as_bytes(), a1, a2, false),
        // (password, its length): turns encryption of the files on
        VAULT_ENABLE => accounts::encrypt_files(&text_arg(a1, a2)?).map(|()| 0),
        // (samples, count): 48 kHz stereo, left and right interleaved;
        // waits while half a second is already queued
        AUDIO_WRITE => {
            if audio::description().is_none() {
                return Err("there's no sound card");
            }
            let count = a2.min(audio::MAX_QUEUED as u64 * 2);
            let bytes = usercopy::vec(a1, count * 2)?;
            let samples: alloc::vec::Vec<i16> = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            let owner = scheduler::current() + 1;
            while audio::queued(owner) > audio::MAX_QUEUED && !scheduler::should_stop() {
                scheduler::sleep(10);
            }
            audio::queue(owner, &samples);
            Ok(count)
        }
        AUDIO_CHIME => {
            audio::chime();
            Ok(0)
        }
        // (): how many samples this thread queued haven't been heard yet
        AUDIO_PENDING => {
            if audio::description().is_none() {
                return Err("there's no sound card");
            }
            Ok(audio::pending(scheduler::current() + 1) as u64)
        }
        // (): drops this thread's samples that haven't been mixed yet
        AUDIO_FLUSH => {
            audio::flush(scheduler::current() + 1);
            Ok(0)
        }
        // (url, length, buffer, capacity): the whole response's length;
        // copied only if it fits
        NET_FETCH => {
            // (A form's answer and the cookies may follow the address, each
            // after a line break.)
            let url = long_text_arg(a1, a2, MAX_REQUEST)?;
            let owner = Arc::as_ptr(process) as usize;
            let kept = {
                let mut oversized = OVERSIZED.lock();
                match oversized.take() {
                    Some((whose, address, response)) if whose == owner && address == url => Some(response),
                    other => {
                        *oversized = other;
                        None
                    }
                }
            };
            let response = match kept {
                Some(response) => response,
                // The reason goes back to the program, as its last error.
                None => match crate::net::tcp::http_get(&url) {
                    Ok(response) => response,
                    Err(why) => return Ok(process.fail(&why)),
                },
            };
            if response.len() as u64 > a4 {
                // Too big for the buffer: kept for the call that comes
                // next with a bigger one, so it isn't fetched twice.
                let length = response.len() as u64;
                *OVERSIZED.lock() = Some((owner, url, response));
                return Ok(length);
            }
            copy_out(&response, a3, a4, false)
        }
        // (request, its length): sends a request (the text NET_FETCH takes)
        // and waits for the answer's head; returns a stream to read the
        // body from as it arrives
        NET_STREAM_OPEN => {
            let request = long_text_arg(a1, a2, MAX_REQUEST)?;
            Ok(crate::net::stream::open(&process.streams, &request).unwrap_or_else(|why| process.fail(&why)))
        }
        // (stream, buffer, capacity): the answer's status line and headers,
        // each line ending "\r\n"; their length, copied only if it fits
        NET_STREAM_HEAD => copy_out(crate::net::stream::head(&process.streams, a1)?.as_bytes(), a2, a3, false),
        // (stream, buffer, capacity, milliseconds or u64::MAX to wait for
        // data): how many body bytes it read, 0 at the end, or WAITING if
        // none came in time
        NET_STREAM_READ => {
            let capacity = a3.min(MAX_STREAM_READ);
            if capacity == 0 {
                return Err("there's no room to read into");
            }
            check_user_memory(a2, capacity, true)?;
            let timeout = (a4 != u64::MAX).then_some(a4);
            match crate::net::stream::read(&process.streams, a1, capacity as usize, timeout) {
                Ok(crate::net::stream::Read::Data(data)) => {
                    usercopy::write(a2, &data)?;
                    Ok(data.len() as u64)
                }
                Ok(crate::net::stream::Read::End) => Ok(0),
                Ok(crate::net::stream::Read::Waiting) => Ok(WAITING),
                Err(why) => Ok(process.fail(&why)),
            }
        }
        // (stream): closes it (keeping the connection for the next request
        // if the answer was all read)
        NET_STREAM_CLOSE => crate::net::stream::close(&process.streams, a1).map(|()| 0),
        // (stream, data, length): sends bytes on a stream that switched to
        // a WebSocket
        NET_STREAM_WRITE => {
            if a3 > crate::net::stream::MAX_WRITE as u64 {
                return Err("that's too much to send at once");
            }
            let data = usercopy::vec(a2, a3)?;
            Ok(crate::net::stream::write(&process.streams, a1, &data).map(|()| a3).unwrap_or_else(|why| process.fail(&why)))
        }
        // (window, smallest width, smallest height); 0 and 0 to not allow it
        WINDOW_SET_RESIZABLE => {
            process.window(a1)?.set_resizable(a2.min(2048) as usize, a3.min(2048) as usize);
            Ok(0)
        }
        // (text, length)
        CLIPBOARD_SET => {
            clipboard::set(&usercopy::vec(a1, a2.min(clipboard::MAX as u64))?);
            Ok(0)
        }
        // (buffer, capacity): how long the text is; copied only if it fits
        CLIPBOARD_GET => clipboard::with(|text| copy_out(text, a1, a2, false)),
        // (buffer, capacity): the settings as "name=value" lines
        SETTINGS_GET => copy_out(settings::current().to_text().as_bytes(), a1, a2, false),
        // (text, length): "name=value" lines to change
        SETTINGS_SET => {
            let text = format!("{}", LossyText(&usercopy::vec(a1, a2.min(4096))?));
            settings::change(&text).map(|()| 0)
        }
        // (buffer, capacity): facts about the computer, as "name=value" lines
        SYSTEM_INFO => {
            let ram = memory::stats();
            let screen = console::screen_surface();
            let info = format!(
                "version={}\ncores={}\nmemory={}\nmemory_used={}\nscreen={}x{}\nuptime={}\nsound={}\nnetwork={}\nlid={}\nsleep={}\ndgpu={}\nbattery={}\n",
                crate::OS_VERSION.trim_start_matches('v'),
                scheduler::cores().iter().flatten().count(),
                ram.total / (1024 * 1024),
                (ram.total - ram.free) / (1024 * 1024),
                screen.width,
                screen.height,
                interrupts::ticks() / interrupts::TIMER_HZ,
                audio::description().unwrap_or("none"),
                match crate::net::with(|net| net.config.map(|c| crate::net::ip_text(&c.ip))) {
                    Some(Some(address)) => format!("connected, address {address}"),
                    Some(None) => String::from("connecting"),
                    None => String::from("none"),
                },
                if crate::sleep::has_lid() { "yes" } else { "no" },
                crate::sleep::how(),
                if crate::energy::discrete_graphics().is_some() { "yes" } else { "no" },
                if crate::laptop::battery().is_some() { "yes" } else { "no" },
            );
            copy_out(info.as_bytes(), a1, a2, false)
        }
        _ => Err("there's no such system call"),
    }
}

/// Copies `bytes` to the program's buffer at `address`, `capacity` bytes
/// long, and returns how many bytes there are in all. If they don't fit,
/// copies as many as fit when `partial`, otherwise none.
/// A fetched response too big for the program's buffer, kept for its next
/// call: whose (the process), which address, and the response.
static OVERSIZED: crate::sync::Mutex<Option<(usize, String, alloc::vec::Vec<u8>)>> = crate::sync::Mutex::new(None);

fn copy_out(bytes: &[u8], address: u64, capacity: u64, partial: bool) -> Result<u64> {
    if bytes.len() as u64 <= capacity || partial {
        let count = bytes.len().min(capacity as usize);
        usercopy::write(address, &bytes[..count])?;
    }
    Ok(bytes.len() as u64)
}

/// Shows bytes as text, with invalid UTF-8 replaced by '�'.
pub struct LossyText<'a>(pub &'a [u8]);

impl fmt::Display for LossyText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for chunk in self.0.utf8_chunks() {
            f.write_str(chunk.valid())?;
            if !chunk.invalid().is_empty() {
                f.write_char('\u{FFFD}')?;
            }
        }
        Ok(())
    }
}

/// Checks the program may access `address..address + len`: all of it in
/// the program half, mapped, and reachable from user mode (and writable,
/// if `write`). Only a check: the memory is then used through `usercopy`,
/// as another thread of the program may take it away meanwhile.
pub(crate) fn check_user_memory(address: u64, len: u64, write: bool) -> Result<()> {
    use crate::usercopy::BAD_ADDRESS;
    let end = address.checked_add(len).ok_or(BAD_ADDRESS)?;
    if end > USER_END {
        return Err(BAD_ADDRESS);
    }
    let needed = PRESENT | USER | if write { WRITABLE } else { 0 };
    let tables = cpu::read_cr3();
    let usable = |page| common::paging::lookup(&memory::KernelFrames, tables, page).is_some_and(|(_, flags)| flags & needed == needed);
    let mut page = address / memory::PAGE_SIZE * memory::PAGE_SIZE;
    while page < end {
        // A Linux program's memory gets its pages as they're first touched
        // (see linux/memory.rs): by the call, here.
        if !usable(page) && !(scheduler::is_linux() && crate::linux::fill_for_call(page, write) && usable(page)) {
            return Err(BAD_ADDRESS);
        }
        page += memory::PAGE_SIZE;
    }
    Ok(())
}

/// The longest request a program may send through NET_FETCH: its address,
/// headers and body together.
const MAX_REQUEST: u64 = 512 * 1024;

/// Text from the program, up to `max` bytes (longer is refused, not cut
/// short).
fn long_text_arg(address: u64, len: u64, max: u64) -> Result<String> {
    if len > max {
        return Err("that request is too long");
    }
    String::from_utf8(usercopy::vec(address, len)?).map_err(|_| "that isn't valid text")
}

/// A short piece of text (a name, a password) from the program.
fn text_arg(address: u64, len: u64) -> Result<String> {
    String::from_utf8(usercopy::vec(address, len.min(256))?).map_err(|_| "that isn't valid text")
}

fn user_str(address: u64, len: u64) -> Result<String> {
    String::from_utf8(usercopy::vec(address, len.min(4096))?).map_err(|_| "a name isn't valid text")
}
