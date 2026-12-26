//! The user's account: a name and, if they want one, a password. It's kept
//! in /data/genesis/account.txt; the password itself never is: only a
//! check value, an HMAC of its salted PBKDF2. (Accounts from before kept
//! the PBKDF2 itself; they're changed over at the next sign-in. The PBKDF2
//! is what the key to encrypted files is made from, so it must not be on
//! the drive: see `vault`.)
//!
//! Genesis has one account for now. Without a data disk there's nowhere to
//! keep it, and no lock screen.
//!
//! Only this module touches the account file (programs, the shell and
//! Files can't), and the account is kept in memory once read, so swapping
//! the drive it's on can't change whose password unlocks the computer.
//! Wrong passwords make it wait longer and longer before the next try.

use alloc::format;
use alloc::string::{String, ToString};

use crate::sync::Mutex;
use crate::{crypto, fs, interrupts, keychain, random, vault};

const FOLDER: &str = "/data/genesis";
const FILE: &str = "/data/genesis/account.txt";
/// How many HMAC rounds a password goes through (OWASP's recommendation
/// for PBKDF2-HMAC-SHA256). Accounts made with fewer are brought up to
/// this the next time they're unlocked.
const ROUNDS: u32 = 600_000;
/// The rounds a stored account may claim: fewer is too weak to have been
/// made by Genesis, more would freeze the computer while checking.
const ROUNDS_ALLOWED: core::ops::RangeInclusive<u32> = 1_000..=10_000_000;
/// Wrong passwords allowed before having to wait, and the longest wait.
const FREE_TRIES: u32 = 5;
const LONGEST_WAIT_SECONDS: u64 = 60;
pub const MAX_NAME: usize = 32;
pub const MAX_PASSWORD: usize = 64;

/// The account, as stored.
#[derive(Clone)]
pub struct Account {
    pub name: String,
    pub has_password: bool,
    salt: [u8; 16],
    /// What a password is checked against: the check value, or (for an
    /// account from before) its PBKDF2.
    hash: [u8; 32],
    rounds: u32,
    /// `hash` is the check value.
    checked: bool,
}

/// What's kept to check a password, from its PBKDF2.
fn check_value(stretched: &[u8; 32]) -> [u8; 32] {
    crypto::hmac_sha256(stretched, b"Genesis account check")
}

/// Whether an account can be kept (there's a data disk to keep it on).
pub fn possible() -> bool {
    fs::writable("/data")
}

/// The account as first read (or last changed here).
static ACCOUNT: Mutex<Option<Account>> = Mutex::new(None);
/// Wrong passwords in a row, and until when (in ticks) no try counts.
static FAILURES: Mutex<(u32, u64)> = Mutex::new((0, 0));

/// The account: the one in memory, or read from the data disk the first
/// time.
pub fn load() -> Option<Account> {
    let mut account = ACCOUNT.lock();
    if account.is_none() {
        *account = read();
    }
    account.clone()
}

fn read() -> Option<Account> {
    let text = String::from_utf8(fs::read(FILE).ok()?).ok()?;
    let value = |name: &str| text.lines().find_map(|line| line.split_once('=').filter(|(n, _)| *n == name).map(|(_, v)| v.trim()));
    let mut account = Account {
        name: value("name")?.to_string(),
        has_password: value("password") == Some("yes"),
        salt: [0; 16],
        hash: [0; 32],
        rounds: value("rounds")?.parse().ok().filter(|r| ROUNDS_ALLOWED.contains(r))?,
        checked: false,
    };
    crypto::from_hex(value("salt")?, &mut account.salt)?;
    match value("check") {
        Some(check) => {
            crypto::from_hex(check, &mut account.hash)?;
            account.checked = true;
        }
        None => crypto::from_hex(value("hash")?, &mut account.hash)?,
    }
    Some(account)
}

/// Makes the account, or replaces it.
pub fn create(name: &str, password: &str) -> Result<(), &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Type your name");
    }
    if name.chars().count() > MAX_NAME || name.contains(['\n', '=']) {
        return Err("That name is too long");
    }
    if password.len() > MAX_PASSWORD {
        return Err("That password is too long");
    }
    if password.is_empty() && vault::enabled() {
        return Err("Your files are encrypted, so the password can't be empty");
    }
    let mut salt = [0u8; 16];
    random::secure(&mut salt);
    let stretched = crypto::pbkdf2(password.as_bytes(), &salt, ROUNDS);
    let account = Account { name: name.to_string(), has_password: !password.is_empty(), hash: check_value(&stretched), salt, rounds: ROUNDS, checked: true };
    let before = load();
    save(&account)?;
    // The key to encrypted files is sealed again for the new password; if
    // that can't be done, the old password stays, or the files would be
    // lost.
    if let Err(problem) = vault::rekey(&stretched, &salt, ROUNDS) {
        if let Some(before) = before {
            let _ = save(&before);
        }
        return Err(problem);
    }
    // So are the keychain's secrets (Wi-Fi passwords): losing them would
    // only mean typing them again, so this doesn't stop the change.
    let _ = keychain::rekey(&stretched);
    Ok(())
}

fn save(account: &Account) -> Result<(), &'static str> {
    if !fs::is_dir(FOLDER) {
        fs::make_dir(FOLDER)?;
    }
    let text = format!(
        "name={}\npassword={}\nsalt={}\n{}={}\nrounds={}\n",
        account.name,
        if account.has_password { "yes" } else { "no" },
        crypto::to_hex(&account.salt),
        if account.checked { "check" } else { "hash" },
        crypto::to_hex(&account.hash),
        account.rounds
    );
    fs::write_guarded(FILE, text.as_bytes())?;
    *ACCOUNT.lock() = Some(account.clone());
    Ok(())
}

/// What checking a password found.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Right,
    Wrong,
    /// Too many wrong tries: this one wasn't checked; wait and try again.
    Wait,
}

/// Checks `password` against the account. After a few wrong ones, each
/// further try must wait: 1 second, then 2, 4... up to a minute.
pub fn check(password: &str) -> Check {
    match verify(password) {
        Ok(_) => Check::Right,
        Err(check) => check,
    }
}

/// Checks `password`; if it's right, opens the key to encrypted files and
/// brings the account up to date, and returns it with the password's
/// PBKDF2 for it.
fn verify(password: &str) -> Result<(Account, [u8; 32]), Check> {
    let account = load().ok_or(Check::Wrong)?;
    let now = interrupts::ticks();
    if now < FAILURES.lock().1 {
        return Err(Check::Wait);
    }
    let stretched = crypto::pbkdf2(password.as_bytes(), &account.salt, account.rounds);
    let expected = if account.checked { check_value(&stretched) } else { stretched };
    if !crypto::same(&expected, &account.hash) {
        let mut failures = FAILURES.lock();
        failures.0 += 1;
        if failures.0 >= FREE_TRIES {
            let wait = (1u64 << (failures.0 - FREE_TRIES).min(6)).min(LONGEST_WAIT_SECONDS);
            failures.1 = now + wait * interrupts::TIMER_HZ;
        }
        return Err(Check::Wrong);
    }
    *FAILURES.lock() = (0, 0);
    let _ = vault::unlock(password, &stretched, &account.salt, account.rounds);
    keychain::unlock(&stretched);
    if account.rounds < ROUNDS {
        // Made with fewer rounds than Genesis uses now: strengthen it.
        if create(&account.name, password).is_ok()
            && let Some(now) = load()
        {
            let stretched = crypto::pbkdf2(password.as_bytes(), &now.salt, now.rounds);
            return Ok((now, stretched));
        }
    } else if !account.checked {
        // From before check values: keep one from now on, not the PBKDF2.
        let upgraded = Account { hash: check_value(&stretched), checked: true, ..account.clone() };
        let _ = save(&upgraded);
        return Ok((upgraded, stretched));
    }
    Ok((account, stretched))
}

/// Turns encryption of the files on, given the password (again, to be
/// sure it's wanted, and because it's what will open them).
pub fn encrypt_files(password: &str) -> Result<(), &'static str> {
    let account = load().ok_or("there's no account")?;
    if !account.has_password {
        return Err("set a password first: it's what will open your files");
    }
    let (account, stretched) = verify(password).map_err(|check| match check {
        Check::Wait => "too many wrong passwords: wait a minute and try again",
        _ => "that password isn't right",
    })?;
    vault::enable(&stretched, &account.salt, account.rounds)
}

/// Changes the password, given the current one ("" for none).
pub fn change_password(current: &str, new: &str) -> Result<(), &'static str> {
    let account = load().ok_or("there's no account")?;
    match check(current) {
        Check::Right => create(&account.name, new),
        Check::Wrong => Err("the current password isn't right"),
        Check::Wait => Err("too many wrong passwords: wait a minute and try again"),
    }
}

/// Changes the name, keeping the password.
pub fn rename(name: &str) -> Result<(), &'static str> {
    let mut account = load().ok_or("there's no account")?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.contains(['\n', '=']) {
        return Err("that name won't do");
    }
    account.name = name.to_string();
    save(&account)
}
