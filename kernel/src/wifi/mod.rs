//! Wi-Fi cards: found, and what they'd need. Genesis has no driver for one
//! yet (see the genesis-wifi crate for why, and its first pieces). This
//! finds Intel's cards, reads which chip and radio each has (reading only:
//! nothing in the card is started or changed), names the firmware file that
//! chip runs, and checks the boot drive's genesis\firmware folder for it
//! and for the radio settings that go with it. Until there's a driver, a
//! phone sharing its connection over USB gets Genesis online.
//!
//! The firmware files aren't on Genesis's signed list: the card checks
//! Intel's signature on the firmware itself before it runs any of it.
//!
//! Turning Wi-Fi on (Control Center's Wi-Fi tile, or `wifi start`) goes
//! further, on the AX211: a thread of its own starts the card with its
//! firmware and radio settings, sets it up as a station and scans for
//! networks ([`card`]), then does what it's asked: scan again, join a
//! network, leave it, or turn off.
//!
//! Networks joined are remembered, their passwords in the keychain (sealed
//! with a key from the account's password): after a scan, Wi-Fi joins the
//! strongest one it knows, and at sign-in it turns itself on to (unless it
//! was last turned off).

mod card;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

pub use card::Found;
pub use genesis_wifi::ieee80211::{Network, Security};

use genesis_wifi::ieee80211::Width;

use genesis_wifi::chip::{self, CSR_HW_REV, CSR_HW_RF_ID, Chip, NEWEST_API, OLDEST_API};
use genesis_wifi::firmware::{self, Image, Part};
use genesis_wifi::pnvm;

use crate::bell::Bell;
use crate::sync::Mutex;
use crate::{fs, memory, pci};

/// Where firmware files go on the boot drive.
const FOLDER: &str = "/boot/genesis/firmware";

const TETHERING: &str = "To get online without a cable: plug in a phone with a USB cable and turn on USB tethering.";

static REPORT: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The card found, for turning Wi-Fi on.
static CARD: Mutex<Option<(pci::Device, Chip)>> = Mutex::new(None);
/// What Wi-Fi's thread has done since it was last turned on, step by step
/// (for `wifi` and the hardware report).
static STARTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Wi-Fi's thread is running.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// The networks the last scan found, strongest first.
static NETWORKS: Mutex<Vec<Found>> = Mutex::new(Vec::new());

/// The networks the last scan found, strongest first.
pub fn networks() -> Vec<Found> {
    NETWORKS.lock().clone()
}

/// What Wi-Fi is doing.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum State {
    Off,
    /// Starting the card and scanning.
    Starting,
    /// On, scanning again.
    Scanning,
    /// On, not in a network.
    On,
    /// Joining the network named.
    Joining(String),
    /// In the network named.
    Joined(String),
    /// It stopped; why.
    Failed(String),
}

static STATE: Mutex<State> = Mutex::new(State::Off);

pub fn state() -> State {
    STATE.lock().clone()
}

fn set_state(state: State) {
    *STATE.lock() = state;
}

/// What Wi-Fi's thread is asked to do.
pub enum Request {
    Scan,
    /// Join `network` (with its password, if it has one).
    Join(Network, String),
    /// Join a network it remembers, with the password it kept.
    JoinSaved(Network),
    Leave,
    Off,
    /// The charger came or went: in a network, the card dozes between
    /// beacons (on battery) or stays awake (on the charger).
    PowerSave(bool),
}

/// What a network's password is kept as in the keychain.
fn saved_name(ssid: &[u8]) -> String {
    format!("wifi:{}", crate::crypto::to_hex(ssid))
}

/// Whether the network has been joined before (and its password kept).
pub fn remembered(network: &Network) -> bool {
    crate::keychain::has(&saved_name(&network.ssid))
}

/// Forgets a network: it's no longer joined by itself.
pub fn forget(network: &Network) {
    let _ = crate::keychain::remove(&saved_name(&network.ssid));
}

/// Signed in: if Wi-Fi knows networks and wasn't last turned off, it turns
/// on, and joins the strongest of them it finds.
pub fn signed_in() {
    let known = !crate::keychain::names("wifi:").is_empty();
    if known && present() && crate::gui::settings::current().wifi {
        turn_on();
    }
}

/// The network to join by itself after a scan: the strongest one it
/// remembers, unless it was left by hand since.
fn to_rejoin(found: &[Found], left: &[Vec<u8>]) -> Option<Network> {
    found
        .iter()
        .filter(|f| !f.network.ssid.is_empty() && f.network.security.joinable() && !left.contains(&f.network.ssid))
        .filter(|f| remembered(&f.network))
        .max_by_key(|f| f.signal)
        .map(|f| f.network.clone())
}

static REQUESTS: Mutex<VecDeque<Request>> = Mutex::new(VecDeque::new());
/// Rung for Wi-Fi's thread when something's asked of it, or the network
/// has frames to send.
pub static BELL: Bell = Bell::new();

/// The card interrupted (`interrupts::WIFI_VECTOR`; called with interrupts
/// off): the thread looks.
pub fn interrupted() {
    card::interrupted();
    BELL.ring();
}

/// Asks Wi-Fi's thread to do something (if Wi-Fi is on).
pub fn request(request: Request) {
    if RUNNING.load(SeqCst) {
        REQUESTS.lock().push_back(request);
        BELL.ring();
    }
}

/// News for the island: a title and a line (what went wrong; the top bar
/// and the Wi-Fi panel show the rest).
static NEWS: Mutex<VecDeque<(String, String)>> = Mutex::new(VecDeque::new());

fn tell(title: &str, detail: String) {
    let mut news = NEWS.lock();
    if news.len() < 8 {
        news.push_back((String::from(title), detail));
    }
}

/// The next piece of news for the island, if there is some.
pub fn take_news() -> Option<(String, String)> {
    NEWS.lock().pop_front()
}

/// What the firmware files on the boot drive hold, once they've been found.
static FIRMWARE: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// What was found, for the `wifi` command and the hardware report. The
/// firmware is looked for now, not at boot: a USB stick Genesis started
/// from is only mounted once its USB controller has found it, after the
/// cards are looked at.
pub fn status() -> Vec<String> {
    let mut lines = REPORT.lock().clone();
    let card = CARD.lock().clone();
    match card {
        Some((_, chip)) => lines.extend(firmware_lines(&chip)),
        None if lines.is_empty() => {
            lines.push(String::from("No Wi-Fi card found."));
            on_drive(&mut lines);
        }
        None => {}
    }
    if lines.first().is_some_and(|line| line.starts_with("No Wi-Fi card")) {
        lines.push(String::from(TETHERING));
    } else {
        lines.push(format!("Wi-Fi: {}.", describe(&state())));
        lines.extend(card::hearing());
    }
    let started = STARTED.lock();
    if !started.is_empty() {
        lines.push(String::from("Since Wi-Fi was last turned on:"));
        lines.extend(started.iter().cloned());
    }
    lines
}

/// What the firmware for `chip` on the boot drive holds (kept once found).
fn firmware_lines(chip: &Chip) -> Vec<String> {
    if let Some(lines) = FIRMWARE.lock().clone() {
        return lines;
    }
    let mut lines = Vec::new();
    if look_for_firmware(chip, &mut lines).is_ok() {
        *FIRMWARE.lock() = Some(lines.clone());
    }
    lines
}

/// A state in words.
pub fn describe(state: &State) -> String {
    match state {
        State::Off => String::from("off"),
        State::Starting => String::from("starting"),
        State::Scanning => String::from("looking for networks"),
        State::On => String::from("on, not in a network"),
        State::Joining(name) => format!("joining {name}"),
        State::Joined(name) => format!("in {name}"),
        State::Failed(why) => format!("stopped: {why}"),
    }
}

/// Whether there's a Wi-Fi card Genesis can start.
pub fn present() -> bool {
    CARD.lock().is_some()
}

/// Turns Wi-Fi on: a thread of its own starts the card and scans. Returns
/// whether it's on (or turning on): not without a card.
/// Networks whose routers refused us as Wi-Fi 4 (HT), by name.
static HT_REFUSED: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
/// Networks whose routers refused us on a channel wider than 20 MHz, by
/// name: joined at 20 MHz from then on.
static NARROW: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// How well a 5 GHz router must be heard (dBm) to be preferred to the same
/// network's 2.4 GHz one, and by how much it's preferred then: 5 GHz is
/// faster and less crowded, but carries less far.
const FIVE_GHZ_GOOD: i8 = -70;
const FIVE_GHZ_BONUS: i32 = 15;

/// The routers of `network`'s name (and security) from the last scan, best
/// first: by signal, a 5 GHz one heard well enough ahead (unless the name
/// is in `avoid_5ghz`: a 5 GHz router that gave no address).
fn routers_for(network: &Network, found: &[Found], avoid_5ghz: &[Vec<u8>]) -> Vec<Network> {
    let avoid = avoid_5ghz.contains(&network.ssid);
    let mut routers: Vec<&Found> = found.iter().filter(|f| f.network.ssid == network.ssid && f.network.security == network.security).collect();
    let score = |f: &Found| {
        let five = f.network.channel > 14;
        let bonus = if five && avoid {
            -100
        } else if five && f.signal >= FIVE_GHZ_GOOD {
            FIVE_GHZ_BONUS
        } else {
            0
        };
        f.signal as i32 + bonus
    };
    routers.sort_by_key(|f| -score(f));
    let mut list: Vec<Network> = routers.iter().map(|f| f.network.clone()).collect();
    if list.is_empty() {
        list.push(network.clone());
    }
    list
}

/// Joins one router of a network, stepping down next time when it refuses
/// us: first to 20 MHz, then to the older rates (no HT).
fn join_router(running: &mut card::Running, network: &Network, password: &str, log: &mut Vec<String>) -> Result<card::Joined, String> {
    let network = if HT_REFUSED.lock().contains(&network.ssid) { Network { wmm: false, ..network.clone() } } else { network.clone() };
    let narrow = NARROW.lock().contains(&network.ssid);
    let widest = if narrow { Width::Mhz20 } else { Width::Mhz80 };
    let result = running.join(&network, password, widest, log);
    if let Err(why) = &result
        && why.contains("said no to joining")
        && network.ht_in_use().is_some()
    {
        if !narrow && network.router_width() > Width::Mhz20 {
            log.push(String::from("   It refused us on a wider channel: it's joined at 20 MHz next time."));
            NARROW.lock().push(network.ssid.clone());
        } else {
            log.push(String::from("   It refused Wi-Fi 4 (HT): it's joined the older way next time."));
            HT_REFUSED.lock().push(network.ssid.clone());
        }
    }
    result
}

/// The log of a run whose firmware stopped, carried into the next run's
/// (so the report keeps it), and how often the card was started again.
static CARRIED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static RESTARTS: AtomicUsize = AtomicUsize::new(0);

pub fn turn_on() -> bool {
    RESTARTS.store(0, SeqCst);
    start_thread()
}

/// Starts Wi-Fi's thread, unless it's running.
fn start_thread() -> bool {
    if CARD.lock().is_none() {
        return false;
    }
    if RUNNING.swap(true, SeqCst) {
        return true;
    }
    REQUESTS.lock().clear();
    set_state(State::Starting);
    match crate::scheduler::spawn("Wi-Fi", run, 0) {
        Some(id) => {
            crate::scheduler::detach(id);
            true
        }
        None => {
            RUNNING.store(false, SeqCst);
            set_state(State::Off);
            false
        }
    }
}

/// For `wifi start`: turns Wi-Fi on and waits for it to start and scan.
/// Says how it went.
pub fn start() -> Vec<String> {
    if !turn_on() {
        return alloc::vec![String::from("There's no Intel Wi-Fi card here that Genesis knows the firmware for.")];
    }
    let until = crate::interrupts::ticks() + 40 * crate::interrupts::TIMER_HZ;
    while matches!(state(), State::Starting) && crate::interrupts::ticks() < until {
        crate::scheduler::sleep(50);
    }
    let mut lines = STARTED.lock().clone();
    lines.push(format!("Wi-Fi is {}.", describe(&state())));
    lines
}

/// Notes `log` for `wifi` and the hardware report, and saves the report,
/// all the way onto the drive (USB sticks keep writes in a cache of their
/// own, which a power-off loses).
fn keep(log: &[String]) {
    *STARTED.lock() = log.to_vec();
    let _ = crate::report::save();
    crate::storage::flush_all();
}

/// Why the last try at joining failed, for the Wi-Fi panel (until the
/// next try, scan, or Wi-Fi turning off).
static LAST_FAILURE: Mutex<Option<String>> = Mutex::new(None);

pub fn last_failure() -> Option<String> {
    LAST_FAILURE.lock().clone()
}

/// The furthest numbered step in `log`: how far it got.
fn furthest(log: &[String]) -> String {
    let step = log.iter().rev().find(|line| line.chars().next().is_some_and(|c| c.is_ascii_digit()));
    step.or(log.last()).cloned().unwrap_or_default()
}

/// Wi-Fi's thread: starts the card, scans, then does what it's asked.
fn run(_: usize) {
    let mut log = core::mem::take(&mut *CARRIED.lock());
    let running = boot(&mut log);
    let Some(mut running) = running else {
        keep(&log);
        let why = furthest(&log);
        tell("Wi-Fi didn't start", why.clone());
        set_state(State::Failed(why));
        RUNNING.store(false, SeqCst);
        return;
    };
    let found = running.scan(&mut log);
    running.country_update(&mut log);
    // Networks left by hand aren't joined again by themselves (until Wi-Fi
    // is next turned on); nor are 5 GHz routers that gave no address.
    let mut left: Vec<Vec<u8>> = Vec::new();
    let mut avoid_5ghz: Vec<Vec<u8>> = Vec::new();
    if let Some(network) = to_rejoin(&found, &left) {
        REQUESTS.lock().push_front(Request::JoinSaved(network));
    }
    *NETWORKS.lock() = found;
    keep(&log);
    set_state(State::On);
    let mut joined: Option<card::Joined> = None;
    // When the network was joined, and how many of the traffic summaries
    // (see `TRAFFIC_CHECKS`) the report has had, and where its line is.
    let mut joined_at = 0;
    let mut checks_done = 0;
    let mut traffic_line: Option<usize> = None;
    // Whether a 5 GHz join has been checked for an address yet.
    let mut band_checked = false;
    // Frames to and from this computer so far, and when there were more.
    let (mut traffic, mut traffic_at) = (0, 0);
    loop {
        BELL.answer();
        let mut request = REQUESTS.lock().pop_front();
        if let Some(Request::JoinSaved(network)) = request {
            match crate::keychain::get(&saved_name(&network.ssid)) {
                Some(password) => request = Some(Request::Join(network, password)),
                None => {
                    tell(&format!("Couldn't join {}", network.name()), String::from("its password isn't kept any more"));
                    request = None;
                }
            }
        }
        match request {
            // (Scanning while in a network would take the card off its
            // channel: the list stays as it was.)
            Some(Request::Scan) if joined.is_none() => {
                *LAST_FAILURE.lock() = None;
                set_state(State::Scanning);
                let found = running.scan(&mut log);
                running.country_update(&mut log);
                if let Some(network) = to_rejoin(&found, &left) {
                    REQUESTS.lock().push_front(Request::JoinSaved(network));
                }
                *NETWORKS.lock() = found;
                set_state(State::On);
                keep(&log);
            }
            Some(Request::Scan) => {}
            Some(Request::Join(network, mut password)) => {
                if let Some(old) = joined.take() {
                    running.leave(old, true, &mut log);
                }
                let name = network.name();
                *LAST_FAILURE.lock() = None;
                set_state(State::Joining(name.clone()));
                // Its best router (5 GHz when heard well); if that fails
                // (other than for the password), its next one.
                let routers = routers_for(&network, &NETWORKS.lock(), &avoid_5ghz);
                let mut result = Err(String::from("no router for it"));
                for (i, router) in routers.iter().take(2).enumerate() {
                    if i > 0 {
                        let band = if router.channel > 14 { "5" } else { "2.4" };
                        log.push(format!("   Trying its router on channel {} ({band} GHz) instead.", router.channel));
                    }
                    result = join_router(&mut running, router, &password, &mut log);
                    match &result {
                        Err(why) if !why.contains("password") => {}
                        _ => break,
                    }
                }
                if result.is_ok() {
                    // Remembered, to be joined by itself from now on.
                    if let Err(why) = crate::keychain::set(&saved_name(&network.ssid), &password) {
                        log.push(format!("   Not remembered: {why}."));
                    }
                    left.retain(|ssid| *ssid != network.ssid);
                }
                wipe(&mut password);
                match result {
                    Ok(now) => {
                        log.push(format!("   {}", crate::net::attach_link(now.link.clone())));
                        set_state(State::Joined(name));
                        joined = Some(now);
                        joined_at = now_ms();
                        checks_done = 0;
                        traffic_line = None;
                        band_checked = false;
                        // Once in, it follows the battery.
                        REQUESTS.lock().push_back(Request::PowerSave(crate::energy::on_battery()));
                    }
                    Err(why) => {
                        *LAST_FAILURE.lock() = Some(format!("Couldn't join {name}: {why}"));
                        tell(&format!("Couldn't join {name}"), why);
                        set_state(State::On);
                    }
                }
                keep(&log);
            }
            Some(Request::Leave) => {
                if let Some(old) = joined.take() {
                    left.push(old.network.ssid.clone());
                    running.leave(old, true, &mut log);
                    keep(&log);
                }
                set_state(State::On);
            }
            Some(Request::Off) => {
                *LAST_FAILURE.lock() = None;
                if let Some(old) = joined.take() {
                    running.leave(old, true, &mut log);
                }
                running.stop(&mut log);
                keep(&log);
                set_state(State::Off);
                RUNNING.store(false, SeqCst);
                return;
            }
            Some(Request::PowerSave(manage)) => {
                if joined.is_some() {
                    match running.power_save(manage) {
                        Ok(()) => log.push(format!("   Power saving: {}.", if manage { "on battery, it dozes between beacons when idle" } else { "on the charger, it stays awake" })),
                        Err(why) => log.push(format!("   Power saving: {why}.")),
                    }
                    keep(&log);
                }
            }
            Some(Request::JoinSaved(_)) | None => {}
        }
        // A few times soon after joining: how the traffic's going, in the
        // hardware report (saved to the stick), so a network that gives no
        // address says why.
        if let Some(now) = joined.as_ref()
            && checks_done < TRAFFIC_CHECKS.len()
            && now_ms() >= joined_at + TRAFFIC_CHECKS[checks_done]
        {
            checks_done += 1;
            let address = if crate::net::with(|net| net.ip() != [0; 4]).unwrap_or(false) { "an address" } else { "no address yet" };
            let line = format!("{} After {} s: {address}.", running.traffic_line(now), TRAFFIC_CHECKS[checks_done - 1] / 1000);
            match traffic_line {
                Some(at) if at < log.len() => log[at] = line,
                _ => {
                    traffic_line = Some(log.len());
                    log.push(line);
                }
            }
            keep(&log);
        }
        // On 5 GHz with no address after 30 seconds: its 2.4 GHz router
        // instead, if the last scan heard one (5 GHz hasn't been tried much
        // on real routers yet).
        if let Some(now) = joined.as_ref()
            && !band_checked
            && now.network.channel > 14
            && now_ms() >= joined_at + 30_000
        {
            band_checked = true;
            let addressed = crate::net::with(|net| net.ip() != [0; 4]).unwrap_or(false);
            let other = NETWORKS.lock().iter().any(|f| f.network.ssid == now.network.ssid && f.network.channel <= 14);
            if !addressed && other {
                log.push(format!("   No address from {} on 5 GHz within 30 s: trying its 2.4 GHz router.", now.network.name()));
                avoid_5ghz.push(now.network.ssid.clone());
                REQUESTS.lock().push_front(Request::JoinSaved(now.network.clone()));
                keep(&log);
            }
        }
        // What the card raised, seen to (if it interrupts).
        running.heard();
        // In a network: frames both ways, every millisecond or so.
        if let Some(now) = joined.as_mut() {
            if let Some(why) = running.service(now) {
                let name = now.network.name();
                log.push(format!("   Lost {name}: {why}."));
                if let Some(old) = joined.take() {
                    running.leave(old, false, &mut log);
                }
                // A router that moved channel is found again by a scan
                // (which joins it again).
                if why.contains("moving to channel") {
                    REQUESTS.lock().push_back(Request::Scan);
                }
                keep(&log);
                tell(&format!("Left {name}"), why);
                set_state(State::On);
            }
        } else {
            running.idle();
        }
        // Its interrupts on again; and whether what was found came with one.
        if let Some(news) = running.listened() {
            log.push(news);
            keep(&log);
        }
        if running.failed() {
            log.push(format!("The firmware stopped: {}.", running.error_report()));
            if let Some(old) = joined.take() {
                old.link.alive.store(false, SeqCst);
            }
            running.stop(&mut log);
            // As Linux does: start the card again (a few times at most),
            // which scans and joins a known network again.
            if RESTARTS.fetch_add(1, SeqCst) < 3 {
                log.push(String::from("Starting the card again, as Linux does when its firmware stops."));
                keep(&log);
                *CARRIED.lock() = core::mem::take(&mut log);
                RUNNING.store(false, SeqCst);
                if start_thread() {
                    return;
                }
            }
            keep(&log);
            tell("Wi-Fi stopped", String::from("its firmware reported an error"));
            set_state(State::Failed(String::from("its firmware reported an error")));
            RUNNING.store(false, SeqCst);
            return;
        }
        // The card is looked at all the time while there's traffic, less
        // and less after it; once its interrupts have proved themselves,
        // it's heard when quiet, and looked at only every 100 ms. What's
        // sent rings, so an answer is never waited for long.
        let Some(now) = &joined else {
            BELL.wait(running.patience(20));
            continue;
        };
        let (so_far, at) = (now.traffic.ours.wrapping_add(now.traffic.sent), now_ms());
        if so_far != traffic {
            (traffic, traffic_at) = (so_far, at);
        }
        match at - traffic_at {
            ..50 => crate::scheduler::sleep(1),
            ..500 => drop(BELL.wait(4)),
            _ => drop(BELL.wait(running.patience(10))),
        }
    }
}

/// When, after joining, the hardware report gets the traffic so far (ms).
const TRAFFIC_CHECKS: [u64; 5] = [5_000, 15_000, 30_000, 60_000, 120_000];

fn now_ms() -> u64 {
    crate::interrupts::ticks() * 1000 / crate::interrupts::TIMER_HZ
}

/// Zeroes a password before it's let go.
fn wipe(text: &mut String) {
    // SAFETY: zero bytes are still UTF-8; volatile, so it isn't skipped.
    for byte in unsafe { text.as_bytes_mut() } {
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    text.clear();
}

/// Starts the card (see [`card::start`]), saying how in `log`.
fn boot(log: &mut Vec<String>) -> Option<card::Running> {
    let (device, chip) = CARD.lock().clone()?;
    let Some((name, bytes)) = read_firmware(&chip.firmware) else {
        log.push(format!("Its firmware ({}-{NEWEST_API}.ucode) isn't in genesis\\firmware on the boot drive.", chip.firmware));
        return None;
    };
    let parsed = match firmware::parse(&bytes) {
        Ok(parsed) => parsed,
        Err(why) => {
            log.push(format!("{name} is there, but {why}."));
            return None;
        }
    };
    log.push(format!("Starting the card with {name}:"));
    let settings = fs::read(&format!("{FOLDER}/{}.pnvm", chip.firmware)).ok();
    card::start(&device, &parsed, settings.as_deref(), log)
}

/// For `memtest`: lays the AX211's firmware out in memory as `wifi start`
/// would (touching no card) and checks it, if the firmware is on the boot
/// drive.
pub fn check_layout() -> Option<bool> {
    let (_, bytes) = read_firmware("iwlwifi-so-a0-gf-a0")?;
    Some(firmware::parse(&bytes).is_ok_and(|parsed| card::check_layout(&parsed)))
}

/// The newest firmware file for `prefix` on the boot drive: its name and
/// contents.
fn read_firmware(prefix: &str) -> Option<(String, Vec<u8>)> {
    (OLDEST_API..=NEWEST_API).rev().find_map(|api| {
        let name = format!("{prefix}-{api}.ucode");
        fs::read(&format!("{FOLDER}/{name}")).ok().map(|bytes| (name, bytes))
    })
}

/// Looks at the Wi-Fi cards among `devices`. Returns a line for the boot
/// log, if there's one, and whether Genesis can drive the card.
pub fn init(devices: &[pci::Device]) -> Option<(String, bool)> {
    let mut report = Vec::new();
    let mut summary = None;
    for device in devices.iter().filter(|d| (d.class, d.subclass) == (0x02, 0x80)) {
        let place = format!("{:02x}:{:02x}.{}", device.bus, device.slot, device.function);
        let Some(name) = chip::name(device.device).filter(|_| device.vendor == 0x8086) else {
            report.push(format!("{place} ({:04x}:{:04x}): a Wi-Fi card Genesis doesn't know", device.vendor, device.device));
            summary = summary.or(Some((String::from("a Wi-Fi card Genesis doesn't know; no driver for it yet"), false)));
            continue;
        };
        let subsystem = (device.read(0x2C) >> 16) as u16;
        report.push(format!("{place} (8086:{:04x}, subsystem {subsystem:04x}): {name}", device.device));
        match registers(device) {
            Some((hw_rev, rf_id)) => {
                report.push(format!("Its registers: chip {hw_rev:#010x}, radio {rf_id:#010x}"));
                match chip::identify(hw_rev, rf_id) {
                    Some(found) => {
                        report.push(format!("Chip: {} MAC, {} radio", found.mac, found.radio));
                        if found.mac_type == 0x37 {
                            report.push(String::from("'wifi start' starts it with its firmware (and stops it again): the first step of a driver."));
                        }
                        *CARD.lock() = Some((*device, found));
                    }
                    None => report.push(String::from("Chip: one Genesis doesn't know the firmware for yet")),
                }
            }
            None => report.push(String::from("Its registers couldn't be read (it has no address for them, or didn't answer)")),
        }
        // (Genesis drives it when it knows the chip's firmware.)
        summary = Some(match CARD.lock().is_some() {
            true => (format!("{name}; turn it on in Control Center's Wi-Fi tile"), true),
            false => (format!("{name}; no driver for it yet"), false),
        });
    }
    *REPORT.lock() = report;
    summary
}

/// The card's identity registers, read without starting anything.
fn registers(device: &pci::Device) -> Option<(u32, u32)> {
    if device.power_state().is_some_and(|state| state != 0) {
        device.power_on();
    }
    let bar = device.bar(0).filter(|&bar| bar != 0)?;
    // Its memory switched on (not DMA: it isn't to do anything yet).
    let command = device.read(0x04);
    if command & 2 == 0 {
        device.write(0x04, command | 2);
    }
    let registers = memory::map_device_memory(bar, 0x1000)?;
    let read = |offset: u64| unsafe { ((registers + offset) as *const u32).read_volatile() };
    let (hw_rev, rf_id) = (read(CSR_HW_REV), read(CSR_HW_RF_ID));
    (hw_rev != u32::MAX).then_some((hw_rev, rf_id))
}

/// Looks on the boot drive for the firmware `chip` runs (the newest API
/// version first) and its radio settings, and says what they hold. Returns
/// the firmware file's name, or the name of the file wanted.
fn look_for_firmware(chip: &Chip, report: &mut Vec<String>) -> Result<String, String> {
    let prefix = &chip.firmware;
    let wanted = format!("{prefix}-{NEWEST_API}.ucode");
    for api in (OLDEST_API..=NEWEST_API).rev() {
        let name = format!("{prefix}-{api}.ucode");
        let Ok(bytes) = fs::read(&format!("{FOLDER}/{name}")) else { continue };
        match describe_firmware(&name, &bytes) {
            Ok(line) => {
                report.push(line);
                let settings = format!("{prefix}.pnvm");
                match fs::read(&format!("{FOLDER}/{settings}")) {
                    Ok(bytes) => report.push(describe_settings(&settings, &bytes, Some(chip))),
                    Err(_) => report.push(format!("Radio settings: {settings} isn't there; it's needed too")),
                }
                return Ok(name);
            }
            Err(line) => report.push(line),
        }
    }
    report.push(format!(
        "Firmware: not on the boot drive. It would be {wanted} and {prefix}.pnvm (from the linux-firmware collection, intel/iwlwifi), in genesis\\firmware"
    ));
    Err(wanted)
}

/// Lists the firmware on the boot drive, with no card to match it to.
fn on_drive(report: &mut Vec<String>) {
    let Ok(entries) = fs::list(FOLDER) else { return };
    for entry in entries.iter().filter(|entry| !entry.is_dir) {
        let lower = entry.name.to_ascii_lowercase();
        let (ucode, settings) = (lower.ends_with(".ucode"), lower.ends_with(".pnvm"));
        if !ucode && !settings {
            continue;
        }
        let Ok(bytes) = fs::read(&format!("{FOLDER}/{}", entry.name)) else { continue };
        report.push(match ucode {
            true => describe_firmware(&entry.name, &bytes).unwrap_or_else(|line| line),
            false => describe_settings(&entry.name, &bytes, None),
        });
    }
}

/// A line about the firmware file `name`: Ok if it reads as one.
fn describe_firmware(name: &str, bytes: &[u8]) -> Result<String, String> {
    let found = firmware::parse(bytes).map_err(|why| format!("Firmware: {name} is there, but {why}"))?;
    let version = found.version.map_or(String::new(), |version| format!(", version {version}"));
    let kb = |part: Part| found.part(Image::Runtime, part).0 / 1024;
    let loader = found.iml.map_or(String::new(), |iml| format!(", and its {} KB loader", iml.len() / 1024));
    Ok(format!(
        "Firmware: {name} ({} KB{version}, \"{}\"): {} KB to load: {} KB and {} KB for its two processors, {} KB it fetches as it needs it{loader}",
        bytes.len() / 1024,
        found.description,
        found.size(Image::Runtime) / 1024,
        kb(Part::Lmac),
        kb(Part::Umac),
        kb(Part::Paging),
    ))
}

/// A line about the radio settings file `name`, and whether it has settings
/// for `chip`.
fn describe_settings(name: &str, bytes: &[u8], chip: Option<&Chip>) -> String {
    let blocks = match pnvm::parse(bytes) {
        Ok(blocks) => blocks,
        Err(why) => return format!("Radio settings: {name} is there, but {why}"),
    };
    let version = blocks.iter().find_map(|block| block.version).map_or(String::new(), |version| format!(", version {version:08x}"));
    let fitting = match chip {
        Some(chip) => match blocks.iter().filter(|block| block.fits(chip.mac_type, chip.radio_type)).count() {
            0 => String::from(", none of them for this chip and radio"),
            count => format!(", {count} for this chip and radio (the card says which once it starts)"),
        },
        None => String::new(),
    };
    format!("Radio settings: {name} ({} KB{version}): {} blocks, one per radio module variant{fitting}", bytes.len() / 1024, blocks.len())
}
