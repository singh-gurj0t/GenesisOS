//! Runs a saved site's page and its scripts (ES modules too) on the host,
//! as Browser would, and prints what they logged: for finding what a site
//! needs that Browser lacks, with a backtrace if the engine fails.
//!
//!   cargo run -p genesis-web --release --example sitecheck -- <folder> <address>
//!
//! `<folder>` holds the page as `index.html` and what it links to under
//! the same paths as on the site (`assets/index-....js`); `<address>` is
//! the page's address, which links are taken relative to.

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (folder, address) = (PathBuf::from(&args[0]), args[1].trim_end_matches('/').to_string());
    let local = {
        let (folder, address) = (folder.clone(), address.clone());
        move |url: &str| -> Option<String> {
            let path = url.strip_prefix(&address)?.split(['?', '#']).next()?.trim_start_matches('/');
            std::fs::read_to_string(folder.join(path)).ok()
        }
    };
    let html = std::fs::read_to_string(folder.join("index.html")).expect("index.html");
    let mut scripts = genesis_web::script::Scripts::new(genesis_web::dom::parse(&html), &format!("{address}/"));
    let modules = local.clone();
    scripts.interp.module_loader = Some(Box::new(move |specifier: &str, referrer: &str| {
        let base = referrer.rsplit_once('/').map_or(referrer, |(base, _)| base);
        let url = match specifier.strip_prefix("./") {
            Some(rest) => format!("{base}/{rest}"),
            None if specifier.starts_with('/') => format!("{address}{specifier}"),
            None => specifier.to_string(),
        };
        modules(&url).map(|text| (url.clone(), text)).ok_or_else(|| format!("no module {url}"))
    }));
    let started = std::time::Instant::now();
    scripts.run_page(&mut |url| local(url));
    // Timers and promises a while longer, as a page's would run.
    for _ in 0..50 {
        scripts.tick(started.elapsed().as_secs_f64() * 1000.0);
    }
    println!("--- after {:.1} s", started.elapsed().as_secs_f64());
    for line in scripts.console() {
        println!("{line}");
    }
    println!("--- body: {}", scripts.body_html().chars().take(400).collect::<String>());
}
