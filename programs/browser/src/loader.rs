//! The Browser's network: threads that fetch for every tab at once, so the
//! window never waits for it.
//!
//! The window's thread hands over [`Job`]s and goes on drawing; a pool of
//! worker threads takes them, at most [`PER_SERVER`] at a time to any one
//! server (as Chrome does), over the kernel's streams (whose connections
//! are kept open and used again). What comes back goes into the [`Inbox`]
//! the job was given, a piece at a time: the answer's head, its body as it
//! arrives, and its end. The window's thread takes it from there whenever
//! it looks.
//!
//! On the way, the HTTP cache (see `genesis_web::cache`): fresh answers come
//! from memory or from `/data/Browser/cache` without asking the server;
//! stale ones are asked about (`If-None-Match`, `If-Modified-Since`), and a
//! 304 means the kept one is used. Answers that may be kept are, in memory
//! and on disk, each within a size limit.
//!
//! Pages, style sheets and scripts are asked for compressed (gzip), and
//! unpacked as they arrive.
//!
//! Pictures are decoded on the worker (and shrunk if they're wider than
//! the page will ever show them), and a page that turns out to be a file
//! to keep is saved to the Downloads folder as it arrives.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use genesis::net::Stream;
use genesis::sync::{Condvar, Mutex};
use genesis_image::Image;
use genesis_web::cache::{self, Cache, DiskIndex, Lookup, Mode, Stored};
use genesis_web::gzip::Gunzip;
use genesis_web::url::Url;

use crate::downloads;

/// Worker threads, and the most of them working for one server at once.
const WORKERS: usize = 16;
pub const PER_SERVER: usize = 6;
/// Their stacks (decoding a picture wants some room).
const STACK: usize = 512 * 1024;
/// Where answers are kept on disk, and how much room they may take there
/// and in memory; the biggest answer kept.
const CACHE_DIR: &str = "/data/Browser/cache";
const DISK_LIMIT: u64 = 64 << 20;
const MEMORY_LIMIT: usize = 32 << 20;
const MAX_KEPT: usize = 8 << 20;
/// The biggest answer also kept on disk. (Writing a file holds the
/// program's files in the kernel until it's on the disk, and reading a big
/// one back is slower than asking again; a page's own HTML is mostly asked
/// about every time anyway.)
const MAX_ON_DISK: usize = 512 * 1024;
/// How long a read waits before looking whether the job was stopped, and
/// how long nothing may arrive before the server is given up on.
const READ_MS: u64 = 200;
const STALL_MS: u64 = 60_000;
/// The biggest piece of body handed over at once.
const PIECE: usize = 256 * 1024;
/// The most redirects a job follows by itself.
const MAX_REDIRECTS: usize = 8;

pub type JobId = u64;

/// What to do with the answer.
pub enum Kind {
    /// Hand it over as it comes: `Head`, `Data`s, `Done`.
    Stream,
    /// A page: as `Stream`, unless it turns out to be a file to keep (not
    /// something Browser shows), which is saved to the Downloads folder as
    /// it comes: `Downloading`, `Progress`es, `Done`.
    Page,
    /// The whole body (at most `limit` bytes): `Head`, then `Done` with it.
    Whole { limit: usize },
    /// A picture, decoded, no wider than `max_width`: `Picture`.
    Picture { max_width: usize },
    /// Open a WebSocket: `Socket` with the stream (whatever the answer;
    /// the caller checks it), or `Failed`.
    Socket,
}

/// A request for the workers.
pub struct Job {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// The `Cookie` header's value, if any go.
    pub cookie: Option<String>,
    pub kind: Kind,
    /// Follow redirects (only for requests without cookies: the window's
    /// thread follows the others, keeping the cookies they set).
    pub follow: bool,
    pub cache: Mode,
    /// Lower goes first.
    pub priority: u8,
}

impl Job {
    /// A plain GET of `url`.
    pub fn get(url: &str, kind: Kind, priority: u8) -> Job {
        Job { url: url.to_string(), method: String::from("GET"), headers: Vec::new(), body: None, cookie: None, kind, follow: true, cache: Mode::Normal, priority }
    }
}

/// What came for a job.
pub enum Event {
    /// The answer's head: its status and headers (names in lowercase), and
    /// where it came from in the end.
    Head { status: u16, headers: Vec<(String, String)>, url: String, cached: bool },
    Data(Vec<u8>),
    /// The body has all come (with it, for `Whole`).
    Done(Option<Vec<u8>>),
    Picture(Image),
    Socket(Stream),
    /// A page is being saved as a file: where, its name, and its size if
    /// the server said.
    Downloading { path: String, name: String, total: Option<u64> },
    /// So much of a download is saved.
    Progress(u64),
    Failed(String),
}

/// Where a job's events go: taken by whoever is waiting for them.
#[derive(Default)]
pub struct Inbox {
    events: Mutex<VecDeque<(JobId, Event)>>,
}

impl Inbox {
    pub fn new() -> Arc<Inbox> {
        Arc::new(Inbox::default())
    }

    fn put(&self, id: JobId, event: Event) {
        self.events.lock().push_back((id, event));
    }

    pub fn take(&self) -> Vec<(JobId, Event)> {
        self.events.lock().drain(..).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.events.lock().is_empty()
    }
}

struct Queued {
    id: JobId,
    job: Job,
    server: String,
    inbox: Arc<Inbox>,
    stop: Arc<AtomicBool>,
}

struct State {
    queue: Vec<Queued>,
    /// The server each working job is for.
    working: Vec<(JobId, String)>,
    /// How to stop each job not finished.
    stops: BTreeMap<JobId, Arc<AtomicBool>>,
    next: JobId,
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    cache: Mutex<Kept>,
}

/// The cache: answers in memory, and what's on disk.
struct Kept {
    memory: Cache,
    disk: DiskIndex,
    disk_ready: bool,
}

/// The workers, and what they have to do.
#[derive(Clone)]
pub struct Loader {
    shared: Arc<Shared>,
}

/// The server a request goes to (scheme, host and port).
fn server_of(url: &str) -> String {
    match Url::parse(url) {
        Some(url) => format!("{}://{}", url.scheme, url.authority.to_ascii_lowercase()),
        None => String::new(),
    }
}

impl Loader {
    /// Starts the workers.
    pub fn start() -> Loader {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { queue: Vec::new(), working: Vec::new(), stops: BTreeMap::new(), next: 1 }),
            work: Condvar::new(),
            cache: Mutex::new(Kept { memory: Cache::new(MEMORY_LIMIT), disk: DiskIndex::default(), disk_ready: false }),
        });
        for _ in 0..WORKERS {
            let shared = shared.clone();
            // (If one can't start, the others do the work.)
            let _ = genesis::thread::Builder::new().stack_size(STACK).spawn(move || work(&shared));
        }
        Loader { shared }
    }

    /// Queues `job`; its events go to `inbox`.
    pub fn submit(&self, job: Job, inbox: &Arc<Inbox>) -> JobId {
        let mut state = self.shared.state.lock();
        let id = state.next;
        state.next += 1;
        let stop = Arc::new(AtomicBool::new(false));
        state.stops.insert(id, stop.clone());
        let server = server_of(&job.url);
        state.queue.push(Queued { id, job, server, inbox: inbox.clone(), stop });
        drop(state);
        self.shared.work.notify_all();
        id
    }

    /// Stops a job (if it's waiting, it never starts); nothing more comes
    /// for it.
    pub fn cancel(&self, id: JobId) {
        let mut state = self.shared.state.lock();
        if let Some(stop) = state.stops.remove(&id) {
            stop.store(true, Relaxed);
        }
        state.queue.retain(|queued| queued.id != id);
    }

    /// Saves the list of what's kept on disk, if it changed.
    pub fn save_cache_index(&self) {
        let text = {
            let mut kept = self.shared.cache.lock();
            if !kept.disk.changed {
                return;
            }
            kept.disk.changed = false;
            kept.disk.to_text()
        };
        let _ = write_file(&format!("{CACHE_DIR}/index.txt"), text.as_bytes());
    }

    /// Empties the cache, in memory and on disk. Returns how many answers
    /// it held.
    pub fn clear_cache(&self) -> usize {
        let files = {
            let mut kept = self.shared.cache.lock();
            ensure_disk(&mut kept);
            kept.memory.clear();
            kept.disk.clear()
        };
        for file in &files {
            let _ = genesis::delete(&format!("{CACHE_DIR}/{file}"));
        }
        self.save_cache_index();
        files.len()
    }

    /// How much the cache holds: answers and bytes in memory, and on disk.
    pub fn cache_size(&self) -> (usize, usize, usize, u64) {
        let mut kept = self.shared.cache.lock();
        ensure_disk(&mut kept);
        (kept.memory.len(), kept.memory.used(), kept.disk.len(), kept.disk.used())
    }
}

/// Reads the disk cache's list, the first time it's wanted.
fn ensure_disk(kept: &mut Kept) {
    if kept.disk_ready {
        return;
    }
    kept.disk_ready = true;
    let _ = genesis::make_dir("/data/Browser");
    let _ = genesis::make_dir(CACHE_DIR);
    if let Ok(bytes) = genesis::read_file(&format!("{CACHE_DIR}/index.txt")) {
        kept.disk = DiskIndex::parse(&String::from_utf8_lossy(&bytes));
    }
}

/// Cache files are read and written one at a time (a program may have
/// only 16 files open, and the workers are 16).
static DISK: Mutex<()> = Mutex::new(());

fn write_file(path: &str, bytes: &[u8]) -> Result<(), String> {
    let _one_at_a_time = DISK.lock();
    let mut file = genesis::File::create(path).map_err(|e| e.message().to_string())?;
    file.write_bytes(bytes).map_err(|e| e.message().to_string())?;
    file.close().map_err(|e| e.message().to_string())
}

/// A worker: takes the first job whose server has room, does it, and
/// looks for the next.
fn work(shared: &Shared) {
    loop {
        let queued = {
            let mut state = shared.state.lock();
            loop {
                let busy = |server: &str, state: &State| state.working.iter().filter(|(_, s)| s == server).count() >= PER_SERVER;
                let pick = (0..state.queue.len()).filter(|&at| !busy(&state.queue[at].server, &state)).min_by_key(|&at| (state.queue[at].job.priority, state.queue[at].id));
                if let Some(at) = pick {
                    let queued = state.queue.remove(at);
                    state.working.push((queued.id, queued.server.clone()));
                    break queued;
                }
                state = shared.work.wait(state);
            }
        };
        let id = queued.id;
        run(shared, queued);
        let mut state = shared.state.lock();
        state.working.retain(|(job, _)| *job != id);
        state.stops.remove(&id);
        drop(state);
        // A server has room again.
        shared.work.notify_all();
    }
}

/// A job's context while it runs.
struct Running<'a> {
    shared: &'a Shared,
    id: JobId,
    inbox: Arc<Inbox>,
    stop: Arc<AtomicBool>,
}

impl Running<'_> {
    fn send(&self, event: Event) {
        if !self.stopped() {
            self.inbox.put(self.id, event);
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }
}

/// The headers of a stream's answer, names in lowercase.
fn headers_of(stream: &Stream) -> Vec<(String, String)> {
    stream.headers().map(|(n, v)| (n.to_ascii_lowercase(), v.to_string())).collect()
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

/// Where a redirect goes, if the answer is one.
fn redirect(status: u16, headers: &[(String, String)], from: &str) -> Option<String> {
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = header(headers, "location")?;
    Url::parse(from)?.join(location).map(|url| url.to_string())
}

/// Whether a page's answer is something Browser shows (rather than a file
/// to keep).
pub fn shown(status: u16, headers: &[(String, String)]) -> bool {
    let kind = header(headers, "content-type").unwrap_or("text/html").split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    status >= 400
        || kind.is_empty()
        || kind.contains("html")
        || kind.contains("xml")
        || kind.starts_with("text/")
        || kind.contains("json")
        || kind.contains("javascript")
        || kind.starts_with("image/")
        || header(headers, "content-disposition").is_some_and(|d| d.trim().to_ascii_lowercase().starts_with("inline")) && !kind.starts_with("application/octet-stream")
}

fn run(shared: &Shared, queued: Queued) {
    let Queued { id, mut job, inbox, stop, .. } = queued;
    let running = Running { shared, id, inbox, stop };
    if running.stopped() {
        return;
    }
    if matches!(job.kind, Kind::Socket) {
        let headers: Vec<(&str, &str)> = job.headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        match Stream::websocket(&job.url, &headers, job.cookie.as_deref()) {
            Ok(stream) => running.send(Event::Socket(stream)),
            Err(error) => running.send(Event::Failed(format!("{} couldn't be reached: {}", job.url, error.message()))),
        }
        return;
    }
    let mut url = core::mem::take(&mut job.url);
    for _ in 0..=MAX_REDIRECTS {
        match fetch_once(&running, &mut job, &url) {
            Step::Again => job.cache = Mode::Reload,
            Step::Redirect(next) => {
                // After a POST, 301, 302 and 303 go on with a GET.
                if !matches!(job.method.as_str(), "GET" | "HEAD") {
                    job.method = String::from("GET");
                    job.body = None;
                    job.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
                }
                url = next;
            }
            Step::Finished => return,
        }
    }
    running.send(Event::Failed(format!("{url} sent Browser round too many redirects")));
}

enum Step {
    Finished,
    Redirect(String),
    /// Ask again, without the cache (a 304 for an answer no longer kept).
    Again,
}

/// The request's headers as the cache sees them (with the cookies, for
/// `Vary: Cookie`).
fn cache_headers(job: &Job) -> Vec<(String, String)> {
    let mut headers = job.headers.clone();
    if let Some(cookie) = &job.cookie {
        headers.push((String::from("cookie"), cookie.clone()));
    }
    headers
}

/// What the cache has for the job: an answer to use, validators to ask
/// with, or nothing.
fn look_in_cache(shared: &Shared, job: &Job, url: &str) -> Lookup {
    if job.method != "GET" || matches!(job.kind, Kind::Socket) || job.cache == Mode::Bypass {
        return Lookup::Miss;
    }
    let headers = cache_headers(job);
    let now = genesis::clock();
    let mut kept = shared.cache.lock();
    let found = kept.memory.lookup(url, &headers, now, job.cache);
    if !matches!(found, Lookup::Miss) || matches!(job.cache, Mode::Reload) {
        return found;
    }
    // Not in memory: perhaps on disk.
    ensure_disk(&mut kept);
    let Some(file) = kept.disk.find(url, now) else { return Lookup::Miss };
    drop(kept);
    let bytes = {
        let _one_at_a_time = DISK.lock();
        genesis::read_file(&format!("{CACHE_DIR}/{file}")).ok()
    };
    let read = bytes.and_then(|bytes| Stored::from_bytes(&bytes)).filter(|stored| stored.url == url);
    let mut kept = shared.cache.lock();
    match read {
        Some(stored) => {
            kept.memory.store(stored);
            kept.memory.lookup(url, &headers, now, job.cache)
        }
        None => {
            // Gone, or spoiled: forget it.
            kept.disk.remove(url);
            Lookup::Miss
        }
    }
}

/// Keeps an answer (in memory, and on disk).
fn keep(shared: &Shared, stored: Stored) {
    let url = stored.url.clone();
    let bytes = stored.to_bytes();
    {
        let mut kept = shared.cache.lock();
        kept.memory.store(stored);
        ensure_disk(&mut kept);
    }
    if bytes.len() > MAX_ON_DISK {
        return;
    }
    let name = cache::file_name(&url);
    if write_file(&format!("{CACHE_DIR}/{name}"), &bytes).is_err() {
        return;
    }
    let gone = shared.cache.lock().disk.add(&url, bytes.len() as u64, genesis::clock(), DISK_LIMIT);
    for file in gone {
        let _ = genesis::delete(&format!("{CACHE_DIR}/{file}"));
    }
}

/// Hands over an answer from the cache.
fn from_cache(running: &Running, job: &Job, stored: Stored) {
    let Stored { url, status, headers, body, .. } = stored;
    match job.kind {
        Kind::Picture { max_width } => picture(running, &body, max_width),
        Kind::Whole { limit } => {
            running.send(Event::Head { status, headers, url, cached: true });
            running.send(if body.len() <= limit { Event::Done(Some(body)) } else { Event::Failed(String::from("it's too big")) });
        }
        _ => {
            running.send(Event::Head { status, headers, url, cached: true });
            for piece in body.chunks(PIECE) {
                running.send(Event::Data(piece.to_vec()));
            }
            running.send(Event::Done(None));
        }
    }
}

fn picture(running: &Running, bytes: &[u8], max_width: usize) {
    match genesis_image::decode_with(bytes, &genesis::thread::parallel) {
        Ok(image) if image.width * image.height > 1 => {
            let image = if image.width > max_width {
                let height = (image.height * max_width / image.width).max(1);
                image.resized(max_width, height)
            } else {
                image
            };
            running.send(Event::Picture(image));
        }
        Ok(_) => running.send(Event::Failed(String::from("it's empty"))),
        Err(why) => running.send(Event::Failed(String::from(why))),
    }
}

/// One request (no redirects followed here).
fn fetch_once(running: &Running, job: &mut Job, url: &str) -> Step {
    let lookup = look_in_cache(running.shared, job, url);
    let mut validators = Vec::new();
    match lookup {
        Lookup::Fresh(stored) => {
            from_cache(running, job, stored);
            return Step::Finished;
        }
        Lookup::Stale(asking) => validators = asking,
        Lookup::Miss => {}
    }
    let mut headers: Vec<(&str, &str)> = job.headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
    headers.extend(validators.iter().map(|(n, v)| (n.as_str(), v.as_str())));
    let request_time = genesis::clock();
    // Text is asked for compressed (pictures and the like are already).
    let compress = matches!(job.kind, Kind::Page | Kind::Stream | Kind::Whole { .. });
    let opened = if compress {
        Stream::request_compressed(url, &job.method, &headers, job.body.as_deref(), job.cookie.as_deref())
    } else {
        Stream::request(url, &job.method, &headers, job.body.as_deref(), job.cookie.as_deref())
    };
    if running.stopped() {
        return Step::Finished;
    }
    let mut stream = match opened {
        Ok(stream) => stream,
        Err(error) => {
            running.send(Event::Failed(format!("{url} couldn't be reached: {}", error.message())));
            return Step::Finished;
        }
    };
    let status = stream.status();
    let mut response_headers = headers_of(&stream);
    let response_time = genesis::clock();
    // A body sent compressed is unpacked as it comes (and passed on, and
    // kept, as it was before it was packed).
    let mut gunzip = None;
    if header(&response_headers, "content-encoding").is_some_and(|e| e.trim().eq_ignore_ascii_case("gzip")) {
        gunzip = Some(Gunzip::new());
        response_headers.retain(|(name, _)| name != "content-encoding" && name != "content-length");
    }
    // Still good: the kept answer, freshened.
    if status == 304 && !validators.is_empty() {
        let refreshed = running.shared.cache.lock().memory.refresh(url, &response_headers, request_time, response_time);
        if let Some(stored) = refreshed {
            drop(stream);
            // Handed over first; the copy on disk is freshened after.
            let bytes = stored.to_bytes();
            from_cache(running, job, stored);
            let on_disk = running.shared.cache.lock().disk.find(url, genesis::clock()).is_some();
            if on_disk && bytes.len() <= MAX_ON_DISK {
                let _ = write_file(&format!("{CACHE_DIR}/{}", cache::file_name(url)), &bytes);
            }
            return Step::Finished;
        }
        return Step::Again;
    }
    if job.follow
        && let Some(next) = redirect(status, &response_headers, url)
    {
        // (Its body, if any, is read so the connection can be used again.)
        let mut sink = Vec::new();
        let _ = drain(running, &mut stream, &mut None, &mut sink, 64 * 1024);
        return Step::Redirect(next);
    }
    let cache_request = cache_headers(job);
    let storable = cache::storable(&job.method, &cache_request, status, &response_headers);
    match job.kind {
        Kind::Picture { max_width } => {
            if status != 200 {
                running.send(Event::Failed(format!("the server said {status}")));
                return Step::Finished;
            }
            let mut body = Vec::new();
            if let Err(why) = drain(running, &mut stream, &mut gunzip, &mut body, 32 << 20) {
                running.send(Event::Failed(why));
                return Step::Finished;
            }
            if storable && body.len() <= MAX_KEPT
                && let Some(stored) = Cache::entry(url, &job.method, &cache_request, status, &response_headers, body.clone(), request_time, response_time)
            {
                keep(running.shared, stored);
            }
            picture(running, &body, max_width);
        }
        Kind::Whole { limit } => {
            running.send(Event::Head { status, headers: response_headers.clone(), url: url.to_string(), cached: false });
            let mut body = Vec::new();
            match drain(running, &mut stream, &mut gunzip, &mut body, limit) {
                Ok(()) => {
                    if storable && body.len() <= MAX_KEPT
                        && let Some(stored) = Cache::entry(url, &job.method, &cache_request, status, &response_headers, body.clone(), request_time, response_time)
                    {
                        keep(running.shared, stored);
                    }
                    running.send(Event::Done(Some(body)));
                }
                Err(why) => running.send(Event::Failed(why)),
            }
        }
        Kind::Page if status < 300 && !shown(status, &response_headers) => download(running, &mut stream, &mut gunzip, url, &response_headers),
        Kind::Stream | Kind::Page => {
            running.send(Event::Head { status, headers: response_headers.clone(), url: url.to_string(), cached: false });
            let mut kept = storable.then(Vec::new);
            let mut piece = vec![0u8; PIECE];
            let mut quiet_since = genesis::uptime_ms();
            // (For the timing line: bytes read off the connection, reads,
            // and when it started, by the cycle counter.)
            let (mut raw_bytes, mut unpacked, mut reads, started) = (0usize, 0usize, 0usize, genesis::cycles());
            loop {
                if running.stopped() {
                    return Step::Finished;
                }
                match stream.read_timeout(&mut piece, READ_MS) {
                    Ok(Some(0)) => break,
                    Ok(Some(count)) => {
                        quiet_since = genesis::uptime_ms();
                        raw_bytes += count;
                        reads += 1;
                        let data = match unpack(&mut gunzip, &piece[..count]) {
                            Ok(data) => data,
                            Err(why) => {
                                running.send(Event::Failed(why));
                                return Step::Finished;
                            }
                        };
                        unpacked += data.len();
                        if let Some(body) = &mut kept {
                            body.extend_from_slice(&data);
                            if body.len() > MAX_KEPT {
                                kept = None;
                            }
                        }
                        if !data.is_empty() {
                            running.send(Event::Data(data));
                        }
                    }
                    Ok(None) if genesis::uptime_ms() - quiet_since > STALL_MS => {
                        running.send(Event::Failed(String::from("the server stopped sending")));
                        return Step::Finished;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        running.send(Event::Failed(String::from(error.message())));
                        return Step::Finished;
                    }
                }
            }
            if matches!(job.kind, Kind::Page) {
                let ms = (genesis::cycles() - started) / 2_688_000;
                genesis::println!("browser-net: {url}: body {raw_bytes} bytes off the connection ({unpacked} unpacked) in {reads} reads, {ms} ms");
            }
            if let Some(body) = kept
                && let Some(stored) = Cache::entry(url, &job.method, &cache_request, status, &response_headers, body, request_time, response_time)
            {
                keep(running.shared, stored);
            }
            running.send(Event::Done(None));
        }
        Kind::Socket => {}
    }
    Step::Finished
}

/// Bytes read from the connection, unpacked if they came compressed.
fn unpack(gunzip: &mut Option<Gunzip>, raw: &[u8]) -> Result<Vec<u8>, String> {
    match gunzip {
        Some(gunzip) => {
            let mut out = Vec::new();
            gunzip.feed(raw, &mut out).map_err(|why| format!("the server's compressed answer is broken ({why})"))?;
            Ok(out)
        }
        None => Ok(raw.to_vec()),
    }
}

/// Reads the rest of the body onto `out` (at most `limit` bytes), unpacked
/// if it comes compressed.
fn drain(running: &Running, stream: &mut Stream, gunzip: &mut Option<Gunzip>, out: &mut Vec<u8>, limit: usize) -> Result<(), String> {
    let mut piece = vec![0u8; PIECE];
    let mut quiet_since = genesis::uptime_ms();
    loop {
        if running.stopped() {
            return Err(String::from("stopped"));
        }
        match stream.read_timeout(&mut piece, READ_MS) {
            Ok(Some(0)) => return Ok(()),
            Ok(Some(count)) => {
                quiet_since = genesis::uptime_ms();
                out.extend(unpack(gunzip, &piece[..count])?);
                if out.len() > limit {
                    return Err(String::from("it's too big"));
                }
            }
            Ok(None) if genesis::uptime_ms() - quiet_since > STALL_MS => return Err(String::from("the server stopped sending")),
            Ok(None) => {}
            Err(error) => return Err(String::from(error.message())),
        }
    }
}

/// Saves a page's answer to the Downloads folder as it comes.
fn download(running: &Running, stream: &mut Stream, gunzip: &mut Option<Gunzip>, url: &str, headers: &[(String, String)]) {
    let target = Url::parse(url);
    let name = target.as_ref().map(|u| downloads::file_name(u, header(headers, "content-disposition"))).unwrap_or_else(|| String::from("download"));
    let total = header(headers, "content-length").and_then(|l| l.trim().parse::<u64>().ok());
    if let Some(why) = total.and_then(downloads::too_big) {
        running.send(Event::Failed(format!("Browser can't download {name}: {why}")));
        return;
    }
    let (path, mut file) = match downloads::create(&name) {
        Ok(found) => found,
        Err(why) => {
            running.send(Event::Failed(format!("Browser couldn't save {name} in {}: {why}", downloads::FOLDER)));
            return;
        }
    };
    let saved_name = path.rsplit('/').next().unwrap_or(&name).to_string();
    running.send(Event::Downloading { path: path.clone(), name: saved_name, total });
    let mut piece = vec![0u8; PIECE];
    let mut saved: u64 = 0;
    let mut told = (0u64, genesis::uptime_ms());
    let mut quiet_since = genesis::uptime_ms();
    let failure = loop {
        if running.stopped() {
            break Some(String::from("stopped"));
        }
        match stream.read_timeout(&mut piece, READ_MS) {
            Ok(Some(0)) => break None,
            Ok(Some(count)) => {
                quiet_since = genesis::uptime_ms();
                let data = match unpack(gunzip, &piece[..count]) {
                    Ok(data) => data,
                    Err(why) => break Some(why),
                };
                if let Err(error) = file.write_bytes(&data) {
                    break Some(String::from(error.message()));
                }
                saved += data.len() as u64;
                let now = genesis::uptime_ms();
                if saved - told.0 >= 256 * 1024 || now - told.1 >= 250 {
                    told = (saved, now);
                    running.send(Event::Progress(saved));
                }
            }
            Ok(None) if genesis::uptime_ms() - quiet_since > STALL_MS => break Some(String::from("the server stopped sending")),
            Ok(None) => {}
            Err(error) => break Some(String::from(error.message())),
        }
    };
    let cut_short = total.is_some_and(|total| saved < total);
    match failure.or_else(|| cut_short.then(|| String::from("the connection ended before it all came"))) {
        None => match file.close() {
            Ok(()) => {
                running.send(Event::Progress(saved));
                running.send(Event::Done(None));
            }
            Err(error) => {
                let _ = genesis::delete(&path);
                running.send(Event::Failed(String::from(error.message())));
            }
        },
        Some(why) => {
            drop(file);
            let _ = genesis::delete(&path);
            // (A stopped download says so itself.)
            if !running.stopped() {
                running.send(Event::Failed(why));
            }
        }
    }
}
