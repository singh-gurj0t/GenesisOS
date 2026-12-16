//! Cookies (RFC 6265, the parts browsers agree on): what a site asks to be
//! sent back to it with later requests, kept in a jar.
//!
//! A site sets one with a `Set-Cookie` header. The jar keeps it for the
//! site's host (or, with a Domain attribute, for that domain and the hosts
//! in it), for a path, until it expires (or, without an expiry, until the
//! browser closes). Requests to matching addresses send it back in a
//! `Cookie` header.
//!
//! Rules that keep cookies from being used against the user:
//! - a site can't set a cookie for a domain it isn't in, nor for a whole
//!   public domain (".com", or ".co.uk" and its like);
//! - Secure ones go only over HTTPS, and only HTTPS sites may set them;
//! - SameSite ones ("Lax", which is what a cookie gets if it doesn't say,
//!   or "Strict") aren't sent when another site's page sends a form here
//!   (nor, if Strict, when another site's page links here);
//! - Browser sends and keeps them only for pages themselves, never for the
//!   pictures in them, so sites can't follow the user from site to site.
//!
//! Times are seconds on the computer's own clock. An expiry date is taken
//! relative to the server's `Date` header, so a clock that keeps local time
//! (or is just wrong) doesn't matter.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::url::Url;

/// The most cookies kept, and for one site; the biggest one; and the
/// longest `Cookie` header sent.
const MAX_COOKIES: usize = 3000;
const MAX_PER_SITE: usize = 60;
const MAX_SIZE: usize = 4096;
const MAX_HEADER: usize = 8192;

/// Second-level names that, under a two-letter country, are public
/// domains anyone can have a name in (co.uk, com.au, gov.in...).
const PUBLIC_SECOND_LEVELS: [&str; 16] = ["co", "com", "org", "net", "gov", "edu", "ac", "ne", "or", "go", "gen", "nic", "ind", "res", "firm", "mil"];

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    /// The host it's for, or the domain (without a dot in front).
    pub domain: String,
    /// Only for `domain` itself, not the hosts in it.
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub same_site: SameSite,
    /// When it expires; `None` for one that lasts until the browser closes.
    pub expires: Option<u64>,
    /// Only for requests: the page's scripts don't see it (`HttpOnly`).
    pub http_only: bool,
}

/// Where a request comes from: another site's page (a link or a form on
/// it), and whether it sends a form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Context {
    pub cross_site: bool,
    pub post: bool,
}

#[derive(Default, Debug)]
pub struct Jar {
    pub cookies: Vec<Cookie>,
}

fn is_ip(host: &str) -> bool {
    host.contains(':') || host.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Whether `domain` is one anyone can have a name in: a top-level one
/// ("com"), or one like "co.uk".
fn public_suffix_like(domain: &str) -> bool {
    let labels: Vec<&str> = domain.split('.').collect();
    match labels.as_slice() {
        [_] => true,
        [second, top] => top.len() == 2 && PUBLIC_SECOND_LEVELS.contains(second),
        _ => false,
    }
}

/// The site a host belongs to: its registered name ("example.com" for
/// "www.example.com", "bbc.co.uk" for "www.bbc.co.uk").
pub fn site(host: &str) -> String {
    let host = host.to_ascii_lowercase();
    if is_ip(&host) {
        return host;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let keep = if labels.len() >= 3 && public_suffix_like(&labels[labels.len() - 2..].join(".")) { 3 } else { 2 };
    labels[labels.len().saturating_sub(keep)..].join(".")
}

/// Whether `host` is `domain` or a host in it.
fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain || (!is_ip(host) && host.len() > domain.len() && host.ends_with(domain) && host[..host.len() - domain.len()].ends_with('.'))
}

/// The path a cookie gets if it doesn't say: the request's "folder".
fn default_path(path: &str) -> String {
    let path = path.split('?').next().unwrap_or("");
    match path.rfind('/') {
        Some(0) | None => String::from("/"),
        Some(last) => path[..last].to_string(),
    }
}

fn path_matches(request: &str, cookie: &str) -> bool {
    request == cookie || (request.starts_with(cookie) && (cookie.ends_with('/') || request[cookie.len()..].starts_with('/')))
}

/// Control characters (tabs and line breaks among them) aren't allowed.
fn has_control(text: &str) -> bool {
    text.chars().any(|c| c.is_control())
}

/// Days from 1970-01-01 to the date (in the proleptic Gregorian calendar).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) as i64 + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Seconds since 1970 for a date and time.
pub fn seconds(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> u64 {
    let days = days_from_civil(year, month, day);
    (days * 86_400 + (hour * 3600 + minute * 60 + second) as i64).max(0) as u64
}

/// A date as cookies and HTTP write them ("Wed, 21 Oct 2015 07:28:00 GMT",
/// "Wednesday, 21-Oct-15 07:28:00 GMT", ...), the forgiving way RFC 6265
/// reads them: a time, a day, a month and a year, in any order.
pub fn parse_date(text: &str) -> Option<u64> {
    let (mut time, mut day, mut month, mut year) = (None, None, None, None);
    let number = |token: &str| token.chars().all(|c| c.is_ascii_digit()).then(|| token.parse::<u32>().ok()).flatten();
    for token in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == ':')).filter(|t| !t.is_empty()) {
        if time.is_none() && token.contains(':') {
            let parts: Vec<Option<u32>> = token.split(':').map(|p| (1..=2).contains(&p.len()).then(|| number(p)).flatten()).collect();
            if let [Some(h), Some(m), Some(s)] = parts.as_slice() {
                time = Some((*h, *m, *s));
            }
            continue;
        }
        if day.is_none() && token.len() <= 2 && let Some(n) = number(token) {
            day = Some(n);
            continue;
        }
        if month.is_none() && token.len() >= 3 && let Some(m) = MONTHS.iter().position(|m| token[..3].eq_ignore_ascii_case(m)) {
            month = Some(m as u32 + 1);
            continue;
        }
        if year.is_none() && (2..=4).contains(&token.len()) && let Some(n) = number(token) {
            year = Some(match n {
                70..=99 => n + 1900,
                0..=69 => n + 2000,
                n => n,
            });
        }
    }
    let ((hour, minute, second), day, month, year) = (time?, day?, month?, year?);
    if !(1..=31).contains(&day) || year < 1601 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some(seconds(year as i64, month, day, hour, minute, second))
}

impl Jar {
    /// Takes in a `Set-Cookie` header from a response to `url`, which came
    /// at `now` (with the server's `Date`, if it said). Returns whether a
    /// cookie that lasts beyond this session changed, so it's worth saving.
    pub fn store(&mut self, url: &Url, header: &str, now: u64, server_date: Option<u64>) -> bool {
        self.keep(url, header, now, server_date, false)
    }

    /// Keeps a cookie a page's script sets (`document.cookie = ...`), as a
    /// response would, except that a script can't set an HttpOnly one, or
    /// replace one. Returns whether it's one meant to last.
    pub fn store_from_script(&mut self, url: &Url, text: &str, now: u64) -> bool {
        self.keep(url, text, now, None, true)
    }

    fn keep(&mut self, url: &Url, header: &str, now: u64, server_date: Option<u64>, script: bool) -> bool {
        let host = url.host().to_ascii_lowercase();
        let mut parts = header.split(';');
        let Some((name, value)) = parts.next().and_then(|pair| pair.split_once('=')) else { return false };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() || name.len() + value.len() > MAX_SIZE || has_control(name) || has_control(value) {
            return false;
        }
        let mut cookie = Cookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: host.clone(),
            host_only: true,
            path: default_path(&url.path),
            secure: false,
            same_site: SameSite::Lax,
            expires: None,
            http_only: false,
        };
        let (mut max_age, mut expires_at, mut domain) = (None, None, None);
        for attribute in parts {
            let (key, value) = attribute.split_once('=').map_or((attribute.trim(), ""), |(k, v)| (k.trim(), v.trim()));
            match key.to_ascii_lowercase().as_str() {
                "expires" => expires_at = parse_date(value),
                "max-age" => max_age = value.parse::<i64>().ok(),
                "domain" if !value.is_empty() => domain = Some(value.trim_start_matches('.').to_ascii_lowercase()),
                "path" if value.starts_with('/') => cookie.path = value.to_string(),
                "secure" => cookie.secure = true,
                "httponly" => cookie.http_only = true,
                "samesite" => {
                    cookie.same_site = match value.to_ascii_lowercase().as_str() {
                        "strict" => SameSite::Strict,
                        "none" => SameSite::None,
                        _ => SameSite::Lax,
                    }
                }
                _ => {}
            }
        }
        if let Some(domain) = domain {
            if domain == host {
                // (A public domain may only be its own host's.)
            } else if public_suffix_like(&domain) || !domain_matches(&host, &domain) {
                return false;
            } else {
                cookie.domain = domain;
                cookie.host_only = false;
            }
        }
        if cookie.secure && url.scheme != "https" {
            return false;
        }
        // SameSite=None needs Secure; without it, it's Lax.
        if cookie.same_site == SameSite::None && !cookie.secure {
            cookie.same_site = SameSite::Lax;
        }
        if (cookie.name.starts_with("__Secure-") && !cookie.secure)
            || (cookie.name.starts_with("__Host-") && (!cookie.secure || !cookie.host_only || cookie.path != "/"))
        {
            return false;
        }
        cookie.expires = match (max_age, expires_at) {
            (Some(age), _) => Some(if age <= 0 { 0 } else { now.saturating_add(age as u64) }),
            (None, Some(at)) => Some(match server_date {
                Some(date) => (now as i64).saturating_add(at as i64 - date as i64).max(0) as u64,
                None => at,
            }),
            (None, None) => None,
        };
        // Scripts can't set cookies kept from them, or shadow one: none of
        // the same name as an HttpOnly one for this host.
        if script
            && (cookie.http_only
                || self.cookies.iter().any(|c| {
                    let place = if c.host_only { host == c.domain } else { domain_matches(&host, &c.domain) };
                    c.http_only && c.name == cookie.name && place
                }))
        {
            return false;
        }
        // It replaces any of the same name for the same place.
        let old = self
            .cookies
            .iter()
            .position(|c| c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path && c.host_only == cookie.host_only)
            .map(|i| self.cookies.remove(i));
        let lasting = old.is_some_and(|c| c.expires.is_some()) || cookie.expires.is_some();
        if cookie.expires.is_some_and(|at| at <= now) {
            // (Setting one that's already expired is how a site deletes it.)
            return lasting;
        }
        let its_site = site(&cookie.domain);
        while self.cookies.iter().filter(|c| site(&c.domain) == its_site).count() >= MAX_PER_SITE {
            let oldest = self.cookies.iter().position(|c| site(&c.domain) == its_site).unwrap();
            self.cookies.remove(oldest);
        }
        if self.cookies.len() >= MAX_COOKIES {
            self.cookies.remove(0);
        }
        self.cookies.push(cookie);
        lasting
    }

    /// The `Cookie` header for a request to `url` at `now`, if there are
    /// cookies to send: the most specific paths first.
    pub fn header(&self, url: &Url, now: u64, context: Context) -> Option<String> {
        self.matching(url, now, context, false)
    }

    /// What a page at `url` reads in `document.cookie`: its cookies, but
    /// not the HttpOnly ones.
    pub fn for_script(&self, url: &Url, now: u64) -> String {
        self.matching(url, now, Context::default(), true).unwrap_or_default()
    }

    fn matching(&self, url: &Url, now: u64, context: Context, script: bool) -> Option<String> {
        let host = url.host().to_ascii_lowercase();
        let path = url.path.split('?').next().unwrap_or("/");
        let https = url.scheme == "https";
        let mut matching: Vec<&Cookie> = self
            .cookies
            .iter()
            .filter(|c| {
                let place = if c.host_only { host == c.domain } else { domain_matches(&host, &c.domain) };
                let allowed = match c.same_site {
                    SameSite::Strict => !context.cross_site,
                    SameSite::Lax => !context.cross_site || !context.post,
                    SameSite::None => true,
                };
                place && allowed && !(script && c.http_only) && path_matches(path, &c.path) && (!c.secure || https) && c.expires.is_none_or(|at| at > now)
            })
            .collect();
        matching.sort_by(|a, b| b.path.len().cmp(&a.path.len()));
        let mut header = String::new();
        for cookie in matching {
            let piece = format!("{}={}", cookie.name, cookie.value);
            if header.len() + piece.len() + 2 > MAX_HEADER {
                break;
            }
            if !header.is_empty() {
                header.push_str("; ");
            }
            header.push_str(&piece);
        }
        (!header.is_empty()).then_some(header)
    }

    /// Drops those that have expired.
    pub fn forget_expired(&mut self, now: u64) {
        self.cookies.retain(|c| c.expires.is_none_or(|at| at > now));
    }

    /// Each site with cookies, and how many it has.
    pub fn sites(&self) -> Vec<(String, usize)> {
        let mut sites: Vec<(String, usize)> = Vec::new();
        for cookie in &self.cookies {
            let its_site = site(&cookie.domain);
            match sites.iter_mut().find(|(s, _)| *s == its_site) {
                Some((_, count)) => *count += 1,
                None => sites.push((its_site, 1)),
            }
        }
        sites.sort();
        sites
    }

    /// Forgets a site's cookies. Returns whether it had any.
    pub fn remove_site(&mut self, which: &str) -> bool {
        let before = self.cookies.len();
        self.cookies.retain(|c| site(&c.domain) != which);
        self.cookies.len() != before
    }

    pub fn clear(&mut self) {
        self.cookies.clear();
    }

    /// The cookies that outlast the session, one a line: domain, host-only,
    /// path, secure, SameSite, expiry, name, value and HttpOnly, between
    /// tabs.
    pub fn to_text(&self, now: u64) -> String {
        let mut text = String::new();
        for c in self.cookies.iter().filter(|c| c.expires.is_some_and(|at| at > now)) {
            let same_site = match c.same_site {
                SameSite::Strict => "strict",
                SameSite::Lax => "lax",
                SameSite::None => "none",
            };
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\t{same_site}\t{}\t{}\t{}\t{}\n",
                c.domain,
                c.host_only as u8,
                c.path,
                c.secure as u8,
                c.expires.unwrap_or(0),
                c.name,
                c.value,
                c.http_only as u8
            ));
        }
        text
    }

    pub fn from_text(text: &str) -> Jar {
        let cookies = text
            .lines()
            .filter_map(|line| {
                let fields: Vec<&str> = line.split('\t').collect();
                // (Files from before HttpOnly was kept have eight fields.)
                let (fields, http_only) = match fields.as_slice() {
                    [rest @ .., flag] if rest.len() == 8 => (rest, *flag == "1"),
                    all => (all, false),
                };
                let [domain, host_only, path, secure, same_site, expires, name, value] = fields else { return None };
                Some(Cookie {
                    name: name.to_string(),
                    value: value.to_string(),
                    domain: domain.to_string(),
                    host_only: *host_only == "1",
                    path: path.to_string(),
                    secure: *secure == "1",
                    same_site: match *same_site {
                        "strict" => SameSite::Strict,
                        "none" => SameSite::None,
                        _ => SameSite::Lax,
                    },
                    expires: Some(expires.parse().ok()?),
                    http_only,
                })
            })
            .collect();
        Jar { cookies }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;
    const SAME: Context = Context { cross_site: false, post: false };

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn sent(jar: &Jar, to: &str) -> Option<String> {
        jar.header(&url(to), NOW, SAME)
    }

    #[test]
    fn reads_dates() {
        assert_eq!(parse_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(parse_date("Sunday, 06-Nov-94 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(parse_date("Thu, 01-Jan-1970 00:00:01 GMT"), Some(1));
        assert_eq!(parse_date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1_445_412_480));
        assert_eq!(parse_date("Tue, 29 Feb 2028 23:59:59 GMT"), Some(seconds(2028, 2, 29, 23, 59, 59)));
        assert_eq!(parse_date("not a date"), None);
        assert_eq!(parse_date("Wed, 21 Oct 2015 25:28:00 GMT"), None);
    }

    #[test]
    fn keeps_and_sends() {
        let mut jar = Jar::default();
        jar.store(&url("https://www.example.com/shop/cart"), "id=42; Path=/", NOW, None);
        jar.store(&url("https://www.example.com/shop/cart"), "tab=items", NOW, None);
        // The second's path is the page's folder, /shop; more specific first.
        assert_eq!(sent(&jar, "https://www.example.com/shop/cart?x=1").as_deref(), Some("tab=items; id=42"));
        assert_eq!(sent(&jar, "https://www.example.com/").as_deref(), Some("id=42"));
        assert_eq!(sent(&jar, "https://www.example.com/shopping").as_deref(), Some("id=42"));
        // Only that host: no Domain attribute.
        assert_eq!(sent(&jar, "https://example.com/"), None);
        assert_eq!(sent(&jar, "https://other.example.com/"), None);
        // The same name again replaces it.
        jar.store(&url("https://www.example.com/"), "id=43; Path=/", NOW, None);
        assert_eq!(sent(&jar, "https://www.example.com/").as_deref(), Some("id=43"));
        assert_eq!(jar.cookies.len(), 2);
    }

    #[test]
    fn domains() {
        let mut jar = Jar::default();
        assert!(jar.store(&url("https://www.example.com/"), "a=1; Domain=.example.com; Max-Age=60", NOW, None));
        assert_eq!(sent(&jar, "https://shop.example.com/").as_deref(), Some("a=1"));
        assert_eq!(sent(&jar, "https://example.com/").as_deref(), Some("a=1"));
        assert_eq!(sent(&jar, "https://notexample.com/"), None);
        // Not for a domain the site isn't in, nor a public one.
        let mut jar = Jar::default();
        jar.store(&url("https://www.example.com/"), "b=1; Domain=evil.com", NOW, None);
        jar.store(&url("https://www.example.com/"), "c=1; Domain=com", NOW, None);
        jar.store(&url("https://www.bbc.co.uk/"), "d=1; Domain=co.uk", NOW, None);
        assert!(jar.cookies.is_empty());
        jar.store(&url("https://www.bbc.co.uk/"), "e=1; Domain=bbc.co.uk", NOW, None);
        assert_eq!(sent(&jar, "https://news.bbc.co.uk/").as_deref(), Some("e=1"));
        assert_eq!(site("www.bbc.co.uk"), "bbc.co.uk");
        assert_eq!(site("en.wikipedia.org"), "wikipedia.org");
        assert_eq!(site("192.168.1.1"), "192.168.1.1");
    }

    #[test]
    fn secure_and_same_site() {
        let mut jar = Jar::default();
        jar.store(&url("https://example.com/"), "s=1; Secure", NOW, None);
        assert_eq!(sent(&jar, "http://example.com/"), None);
        assert_eq!(sent(&jar, "https://example.com/").as_deref(), Some("s=1"));
        // Only HTTPS may set them.
        jar.store(&url("http://example.com/"), "t=1; Secure", NOW, None);
        assert_eq!(jar.cookies.len(), 1);
        // __Host- ones must be Secure, host-only and for /.
        jar.store(&url("https://example.com/a/b"), "__Host-x=1; Secure", NOW, None);
        jar.store(&url("https://example.com/"), "__Host-y=1; Secure; Path=/", NOW, None);
        assert_eq!(jar.cookies.iter().filter(|c| c.name.starts_with("__Host-")).count(), 1);

        let mut jar = Jar::default();
        jar.store(&url("https://example.com/"), "lax=1", NOW, None);
        jar.store(&url("https://example.com/"), "strict=1; SameSite=Strict", NOW, None);
        jar.store(&url("https://example.com/"), "none=1; SameSite=None; Secure", NOW, None);
        let to = url("https://example.com/");
        let header = |cross_site, post| jar.header(&to, NOW, Context { cross_site, post });
        assert_eq!(header(false, true).as_deref(), Some("lax=1; strict=1; none=1"));
        // A link from another site: not Strict ones.
        assert_eq!(header(true, false).as_deref(), Some("lax=1; none=1"));
        // A form from another site: only SameSite=None.
        assert_eq!(header(true, true).as_deref(), Some("none=1"));
    }

    #[test]
    fn expiry() {
        let mut jar = Jar::default();
        let page = url("https://example.com/");
        // Max-Age, from now; Expires, relative to the server's clock (an
        // hour after its Date, though this computer's clock is far off).
        assert!(jar.store(&page, "a=1; Max-Age=60", NOW, None));
        assert!(jar.store(&page, "b=1; Expires=Wed, 21 Oct 2015 08:28:00 GMT", NOW, parse_date("Wed, 21 Oct 2015 07:28:00 GMT")));
        assert!(!jar.store(&page, "c=1", NOW, None));
        assert_eq!(jar.cookies[0].expires, Some(NOW + 60));
        assert_eq!(jar.cookies[1].expires, Some(NOW + 3600));
        assert_eq!(jar.header(&page, NOW + 120, SAME).as_deref(), Some("b=1; c=1"));
        // Deleting: Max-Age=0.
        assert!(jar.store(&page, "b=; Max-Age=0", NOW, None));
        assert_eq!(sent(&jar, "https://example.com/").as_deref(), Some("a=1; c=1"));
        jar.forget_expired(NOW + 120);
        assert_eq!(jar.cookies.len(), 1);
    }

    #[test]
    fn scripts_dont_see_http_only_cookies() {
        let mut jar = Jar::default();
        let page = url("https://www.example.com/");
        jar.store(&page, "session=secret; HttpOnly; Max-Age=60", NOW, None);
        jar.store(&page, "theme=dark", NOW, None);
        assert_eq!(jar.for_script(&page, NOW), "theme=dark");
        assert_eq!(sent(&jar, "https://www.example.com/").as_deref(), Some("session=secret; theme=dark"));
        // A script can't replace it, or make one.
        jar.store_from_script(&page, "session=stolen", NOW);
        jar.store_from_script(&page, "other=x; HttpOnly", NOW);
        jar.store_from_script(&page, "lang=en", NOW);
        assert_eq!(jar.for_script(&page, NOW), "theme=dark; lang=en");
        assert!(sent(&jar, "https://www.example.com/").unwrap().contains("session=secret"));
        // It's kept as HttpOnly, and files from before that read as they did.
        let back = Jar::from_text(&jar.to_text(NOW));
        assert!(back.cookies.iter().any(|c| c.name == "session" && c.http_only));
        let old = "example.com\t1\t/\t1\tlax\t1900000000\tname\tvalue\n";
        assert_eq!(Jar::from_text(old).cookies.len(), 1);
    }

    #[test]
    fn saved_and_read_back() {
        let mut jar = Jar::default();
        let page = url("https://www.example.com/");
        jar.store(&page, "keep=yes; Max-Age=3600; Domain=example.com; Secure; SameSite=Strict", NOW, None);
        jar.store(&page, "session=1", NOW, None);
        let text = jar.to_text(NOW);
        assert_eq!(text.lines().count(), 1);
        let back = Jar::from_text(&text);
        assert_eq!(back.cookies, [jar.cookies[0].clone()]);
        assert_eq!(jar.sites(), [(String::from("example.com"), 2)]);
        assert!(jar.remove_site("example.com"));
        assert!(jar.cookies.is_empty());
        // Nothing odd gets in.
        jar.store(&page, "bad=a\tb", NOW, None);
        jar.store(&page, "=nameless", NOW, None);
        jar.store(&page, "no equals sign", NOW, None);
        assert!(jar.cookies.is_empty());
    }
}
