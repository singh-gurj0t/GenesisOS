//! Running a page's JavaScript, on Genesis's own engine (genesis-js), with
//! what scripts expect a browser to give them: `document` and its elements
//! (finding them, changing their text, attributes, classes and styles,
//! adding and removing them, `innerHTML`), events (`addEventListener`,
//! `onclick`, bubbling, `preventDefault`), `window`, `location`,
//! `navigator`, timers, `localStorage` (kept while the page is open),
//! `alert` and `console`.
//!
//! [`Scripts`] holds a page's tree and the engine that runs its scripts.
//! The browser runs the page's scripts once it's read ([`Scripts::run_page`]),
//! sends it the user's clicks ([`Scripts::fire`]), runs its timers as time
//! passes ([`Scripts::tick`]), and shows the page again when the scripts
//! have changed it.
//!
//! Their requests (`fetch`, `XMLHttpRequest`) and `document.cookie` are in
//! [`crate::fetch`]. Not here yet: modules, and layout (sizes and positions
//! read as 0).

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use genesis_js::interp::{Interp, Thrown, strict_equals, truthy};
use genesis_js::value::{Captured, Kind, Native, Obj, Slot, Value};

use crate::cookies::Jar;
use crate::dom::{DOCUMENT, Data, NodeId, Selector, Tree};
use crate::fetch::Fetcher;
use crate::url::Url;

/// The most statements one script (or one event, or one tick of timers)
/// may run, and a page's scripts in all as it loads.
const STEPS_PER_RUN: u64 = 3_000_000;
const STEPS_PER_PAGE: u64 = 12_000_000;
/// The most scripts fetched for a page, and the biggest.
pub const MAX_FETCHED_SCRIPTS: usize = 32;
pub const MAX_SCRIPT_SIZE: usize = 1 << 20;
/// The most console lines kept.
const MAX_CONSOLE: usize = 200;

/// What a page's scripts see and change, shared by the browser and the
/// engine's native functions.
pub struct Page {
    pub tree: Tree,
    /// The page's address.
    pub url: String,
    /// What the scripts logged, and their errors.
    pub console: Vec<String>,
    /// The scripts changed the tree since the browser last looked.
    pub changed: bool,
    /// Where a script sent the page (`location.href = ...`).
    pub navigate: Option<String>,
    /// What `alert` said.
    pub alerts: Vec<String>,
    /// The window's size, for `innerWidth` and `innerHeight`.
    pub size: (i32, i32),
    /// Still running the page's own scripts (`document.readyState`).
    loading: bool,
    listeners: Vec<Listener>,
    /// Each node's object, once a script has had it (so it stays the same
    /// object, with whatever the script put on it).
    wrappers: Vec<Option<Obj>>,
    protos: Option<Protos>,
    /// localStorage's and sessionStorage's keys and values.
    storage: [Vec<(String, String)>; 2],
    /// The scripts' requests in flight, and how the browser sends them
    /// (see `crate::network`); the browser's cookies, and whether a script
    /// set one meant to last (for the browser to save).
    pub(crate) net: crate::network::Net,
    pub(crate) jar: Option<Rc<RefCell<Jar>>>,
    pub(crate) cookies_changed: bool,
    /// The page's layout as scripts see it (see `crate::geometry`).
    pub(crate) geometry: crate::geometry::State,
    /// `<video>`, `<audio>` and MediaSources (see `crate::media`).
    pub media: crate::media::MediaHost,
    /// Where `crypto`'s random bytes come from (the host's generator);
    /// without one, the engine's own.
    pub random: Option<alloc::boxed::Box<dyn FnMut(&mut [u8])>>,
}

impl Page {
    /// The object a script has for node `id`, if it's had it.
    pub(crate) fn wrapper(&self, id: NodeId) -> Option<Obj> {
        self.wrappers.get(id).cloned().flatten()
    }

    pub(crate) fn log(&mut self, line: &str) {
        if self.console.len() >= MAX_CONSOLE {
            self.console.remove(0);
        }
        self.console.push(line.to_string());
    }
}

pub(crate) type Shared = Rc<RefCell<Page>>;

struct Protos {
    element: Obj,
    text: Obj,
    document: Obj,
    class_list: Obj,
    style: Obj,
    event: Obj,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    Node(NodeId),
    Window,
}

struct Listener {
    target: Target,
    kind: String,
    callback: Value,
    capture: bool,
    once: bool,
}

/// A page and the engine running its scripts.
pub struct Scripts {
    pub interp: Interp,
    pub page: Rc<RefCell<Page>>,
}

/// Names of the web platform that pages check for (`x instanceof
/// ShadowRoot`, `typeof MutationObserver`) and Browser doesn't have
/// otherwise: types in their families (so `instanceof` answers rather than
/// throws), a few that do nothing yet (observers), `performance.timing`,
/// and Node's `isEqualNode`.
const PLATFORM_GAPS: &str = r#"(() => {
  const g = globalThis;
  const type = (name, parent, body) => {
    if (typeof g[name] !== 'undefined') return;
    const f = body || function () { throw new TypeError('Illegal constructor'); };
    Object.defineProperty(f, 'name', { value: name });
    if (parent && g[parent]) {
      f.prototype = Object.create(g[parent].prototype);
      Object.defineProperty(f.prototype, 'constructor', { value: f, writable: true, configurable: true });
      Object.setPrototypeOf(f, g[parent]);
    }
    Object.defineProperty(g, name, { value: f, writable: true, configurable: true });
  };
  type('DocumentFragment', 'Node');
  type('ShadowRoot', 'DocumentFragment');
  type('CharacterData', 'Node');
  type('Comment', 'CharacterData');
  type('SVGElement', 'Element');
  type('SVGGraphicsElement', 'SVGElement');
  type('SVGSVGElement', 'SVGGraphicsElement');
  for (const name of ['HTMLInputElement', 'HTMLFormElement', 'HTMLButtonElement', 'HTMLTextAreaElement', 'HTMLSelectElement',
    'HTMLAnchorElement', 'HTMLImageElement', 'HTMLDivElement', 'HTMLSpanElement', 'HTMLCanvasElement', 'HTMLIFrameElement',
    'HTMLLabelElement', 'HTMLOptionElement', 'HTMLTemplateElement', 'HTMLBodyElement', 'HTMLHeadElement', 'HTMLScriptElement',
    'HTMLStyleElement', 'HTMLLinkElement', 'HTMLMetaElement']) type(name, 'HTMLElement');
  const event = (name, parent) => type(name, parent, function (kind, init) {
    const e = new Event(kind, init);
    Object.setPrototypeOf(e, g[name].prototype);
    if (init) for (const key of Object.keys(init)) if (!(key in Event.prototype)) e[key] = init[key];
    return e;
  });
  event('UIEvent', 'Event');
  for (const name of ['KeyboardEvent', 'MouseEvent', 'FocusEvent', 'InputEvent', 'CompositionEvent']) event(name, 'UIEvent');
  event('PointerEvent', 'MouseEvent');
  event('WheelEvent', 'MouseEvent');
  type('Window');
  type('DOMException', 'Error', function (message, name) {
    const e = new Error(message === undefined ? '' : String(message));
    Object.setPrototypeOf(e, g.DOMException.prototype);
    e.name = name === undefined ? 'Error' : String(name);
    return e;
  });
  if (typeof g.Blob === 'function') type('File', 'Blob', function (parts, name, options) {
    const f = new Blob(parts, options);
    Object.setPrototypeOf(f, g.File.prototype);
    f.name = String(name);
    f.lastModified = (options && options.lastModified) || Date.now();
    return f;
  });
  const observer = (name) => type(name, null, function (callback) {
    if (!new.target) throw new TypeError("Failed to construct '" + name + "': use 'new'");
    this.callback = callback;
  });
  for (const name of ['MutationObserver', 'PerformanceObserver']) {
    observer(name);
    const p = g[name].prototype;
    if (!p.observe) {
      p.observe = function () {};
      p.disconnect = function () {};
      p.takeRecords = function () { return []; };
    }
  }
  if (g.PerformanceObserver && !g.PerformanceObserver.supportedEntryTypes) g.PerformanceObserver.supportedEntryTypes = [];
  if (g.performance && !g.performance.timing) {
    const timing = {};
    for (const key of ['navigationStart', 'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd',
      'requestStart', 'responseStart', 'responseEnd', 'domLoading', 'domInteractive', 'domContentLoadedEventStart',
      'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd']) timing[key] = 0;
    g.performance.timing = timing;
    g.performance.navigation = { type: 0, redirectCount: 0 };
  }
  if (g.Node && !g.Node.prototype.isEqualNode) {
    g.Node.prototype.isEqualNode = function (other) {
      if (!other || this.nodeType !== other.nodeType) return false;
      if (this.nodeType === 1) return this.outerHTML === other.outerHTML;
      if (this.nodeType === 3 || this.nodeType === 8) return this.textContent === other.textContent;
      return this === other;
    };
    g.Node.prototype.isSameNode = function (other) { return this === other; };
  }
  if (g.Node && !g.Node.prototype.compareDocumentPosition) {
    const positions = { DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4,
      DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16, DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: 32 };
    for (const key of Object.keys(positions)) {
      if (!(key in g.Node)) g.Node[key] = positions[key];
      if (!(key in g.Node.prototype)) g.Node.prototype[key] = positions[key];
    }
    // Where `other` is from this node: before (2) or after (4) it in the
    // document, containing it (8, with 2) or inside it (16, with 4).
    g.Node.prototype.compareDocumentPosition = function (other) {
      if (this === other) return 0;
      const path = (node) => { const out = []; for (let n = node; n; n = n.parentNode) out.unshift(n); return out; };
      const a = path(this), b = path(other);
      if (a[0] !== b[0]) return 1 | 32 | 2;
      let i = 0;
      while (i < a.length && i < b.length && a[i] === b[i]) i++;
      if (i === a.length) return 16 | 4;
      if (i === b.length) return 8 | 2;
      const siblings = Array.prototype.slice.call(a[i - 1].childNodes);
      return siblings.indexOf(b[i]) < siblings.indexOf(a[i]) ? 2 : 4;
    };
  }
})();"#;

impl Scripts {
    /// Whether a page has scripts to run: `<script>`s, or handlers in its
    /// attributes (`onclick="..."`).
    pub fn wanted(tree: &Tree) -> bool {
        tree.nodes.iter().any(|node| match &node.data {
            Data::Element { name, attributes } => {
                name == "script" || name == "video" || name == "audio" || attributes.iter().any(|(k, _)| k.starts_with("on"))
            }
            _ => false,
        })
    }

    pub fn new(tree: Tree, url: &str) -> Scripts {
        let page = Rc::new(RefCell::new(Page {
            tree,
            url: url.to_string(),
            console: Vec::new(),
            changed: false,
            navigate: None,
            alerts: Vec::new(),
            size: (1024, 768),
            loading: true,
            listeners: Vec::new(),
            wrappers: Vec::new(),
            protos: None,
            storage: [Vec::new(), Vec::new()],
            net: crate::network::Net::default(),
            jar: None,
            cookies_changed: false,
            geometry: crate::geometry::State::default(),
            media: crate::media::MediaHost::default(),
            random: None,
        }));
        let mut interp = Interp::new();
        interp.hold_timers = true;
        interp.max_steps = STEPS_PER_RUN;
        let console = page.clone();
        interp.print = Box::new(move |line| {
            if let Ok(mut page) = console.try_borrow_mut() {
                page.log(line);
            }
        });
        interp.host = Some(Box::new(page.clone()));
        interp.describe_host = Some(describe);
        install(&mut interp, &page);
        if let Err(problem) = interp.run(PLATFORM_GAPS) {
            page.borrow_mut().log(&problem);
        }
        Scripts { interp, page }
    }

    /// The addresses of the scripts `run_page` will ask `fetch` for, in
    /// the order it will (so a browser can fetch them all at once
    /// beforehand).
    pub fn sources(tree: &Tree, url: &str) -> Vec<String> {
        tree.by_name(DOCUMENT, "script")
            .into_iter()
            .filter(|&s| runs(tree, s))
            .filter_map(|s| tree.attribute(s, "src").and_then(|src| resolve(url, src)))
            .take(MAX_FETCHED_SCRIPTS)
            .collect()
    }

    /// Runs the page's scripts, in order (fetching those it gives an
    /// address for with `fetch`, which returns their text); then tells it
    /// it's loaded.
    pub fn run_page(&mut self, fetch: &mut dyn FnMut(&str) -> Option<String>) {
        crate::network::page_scripts_started(&self.page);
        // Classic scripts first, then modules (which are deferred: they
        // run once the page is read, in order).
        let scripts: Vec<NodeId> = {
            let page = self.page.borrow();
            let all: Vec<NodeId> = page.tree.by_name(DOCUMENT, "script").into_iter().filter(|&s| runs(&page.tree, s)).collect();
            let (modules, classic): (Vec<NodeId>, Vec<NodeId>) = all.into_iter().partition(|&s| is_module(&page.tree, s));
            classic.into_iter().chain(modules).collect()
        };
        let mut fetched = 0;
        let mut steps = 0;
        for script in scripts {
            let (source, url, module, page_url) = {
                let page = self.page.borrow();
                let module = is_module(&page.tree, script);
                match page.tree.attribute(script, "src") {
                    Some(src) => (None, resolve(&page.url, src), module, page.url.clone()),
                    None => (Some(page.tree.text_content(script)), None, module, page.url.clone()),
                }
            };
            let address = url.clone().unwrap_or(page_url);
            let source = match (source, url) {
                (Some(source), _) => source,
                (None, Some(url)) if fetched < MAX_FETCHED_SCRIPTS => {
                    fetched += 1;
                    match fetch(&url) {
                        Some(text) if text.len() <= MAX_SCRIPT_SIZE => text,
                        Some(_) => {
                            self.log(&format!("Script {url} is too big to run"));
                            continue;
                        }
                        None => {
                            self.log(&format!("Couldn't load script {url}"));
                            continue;
                        }
                    }
                }
                (None, Some(url)) => {
                    self.log(&format!("Didn't load script {url}: the page has more than {MAX_FETCHED_SCRIPTS}"));
                    continue;
                }
                (None, None) => continue,
            };
            if module {
                // Its imports are fetched as the engine asks for them
                // (`interp.module_loader`, which Browser sets).
                if let Err(problem) = self.interp.run_module(&address, &source) {
                    self.log(&problem);
                }
            } else if let Err(problem) = self.interp.run(&source) {
                self.log(&problem);
            }
            steps += self.interp.steps();
            if steps > STEPS_PER_PAGE {
                self.log("Stopped running the page's scripts: they ran for too long");
                break;
            }
        }
        self.page.borrow_mut().loading = false;
        self.fire(DOCUMENT, "DOMContentLoaded");
        self.fire_window("load");
    }

    /// Sends an event to a node (a click, say), up through its ancestors
    /// to the window. Returns whether the browser should go on and do
    /// what it would (follow the link): whether no script prevented it.
    pub fn fire(&mut self, node: NodeId, kind: &str) -> bool {
        self.interp.reset_steps();
        let page = self.page.clone();
        let event = new_event(&page, kind, !matches!(kind, "focus" | "blur" | "load"), true);
        let go = dispatch(&mut self.interp, &page, Target::Node(node), &event);
        self.settle();
        go
    }

    fn fire_window(&mut self, kind: &str) {
        self.interp.reset_steps();
        let page = self.page.clone();
        let event = new_event(&page, kind, false, false);
        dispatch(&mut self.interp, &page, Target::Window, &event);
        self.settle();
    }

    /// Runs promise jobs, and the timers already due (and scripts the
    /// scripts added).
    fn settle(&mut self) {
        let now = self.interp.queue.time;
        self.interp.run_ready(now);
        crate::network::find_new_scripts(&mut self.interp, &self.page);
        crate::media::pump(&mut self.interp, &self.page);
    }

    /// Runs the timers due by `now` (milliseconds since the page opened).
    /// Returns when the next is due, if one is waiting.
    pub fn tick(&mut self, now: f64) -> Option<f64> {
        let next = self.interp.run_ready(now);
        crate::network::find_new_scripts(&mut self.interp, &self.page);
        crate::media::pump(&mut self.interp, &self.page);
        next.or_else(|| self.next_timer())
    }

    /// Hands the browser the scripts' requests, and delivers what has come
    /// for them (running what waits on it). Returns whether anything came.
    pub fn pump_network(&mut self) -> bool {
        self.interp.reset_steps();
        let arrived = crate::network::pump(&mut self.interp, &self.page);
        if arrived {
            self.settle();
        }
        arrived
    }

    /// Whether the scripts have requests (or WebSockets) in flight.
    pub fn network_busy(&self) -> bool {
        self.page.borrow().net.busy()
    }

    /// How the page's scripts' requests are sent (see `crate::network`).
    pub fn set_network(&mut self, driver: crate::network::Driver) {
        self.page.borrow_mut().net.driver = Some(driver);
    }

    /// Where `crypto.getRandomValues` and `randomUUID` get their bytes: a
    /// secure generator of the host's.
    pub fn set_random(&mut self, random: alloc::boxed::Box<dyn FnMut(&mut [u8])>) {
        self.page.borrow_mut().random = Some(random);
    }

    /// What the scripts logged, and their errors, oldest first.
    pub fn console(&self) -> Vec<String> {
        self.page.borrow().console.clone()
    }

    /// The page's body as HTML, as the scripts left it.
    pub fn body_html(&self) -> String {
        let page = self.page.borrow();
        page.tree.first_named("body").map(|body| page.tree.inner_html(body)).unwrap_or_default()
    }

    /// Runs some code on the page (a `javascript:` link's).
    pub fn run_code(&mut self, code: &str) {
        if let Err(problem) = self.interp.run(code) {
            self.log(&problem);
        }
    }

    /// Whether the scripts changed the page since this was last asked.
    pub fn take_changed(&mut self) -> bool {
        core::mem::take(&mut self.page.borrow_mut().changed)
    }

    /// Where a script sent the page, if it did.
    pub fn take_navigation(&mut self) -> Option<String> {
        self.page.borrow_mut().navigate.take()
    }

    pub fn take_alerts(&mut self) -> Vec<String> {
        core::mem::take(&mut self.page.borrow_mut().alerts)
    }

    /// When the next timer is due, if one is waiting.
    pub fn next_timer(&self) -> Option<f64> {
        self.interp.queue.timers.iter().map(|t| t.due).min_by(f64::total_cmp)
    }

    /// What's typed in a box, for scripts to read as its `value` (it
    /// doesn't count as the scripts changing the page).
    pub fn set_value(&mut self, node: NodeId, value: &str) {
        let mut page = self.page.borrow_mut();
        if value_of(&page.tree, node) == value {
            return;
        }
        if page.tree.name(node) == Some("textarea") {
            page.tree.set_text_content(node, value);
        } else {
            page.tree.set_attribute(node, "value", value);
        }
    }

    pub fn log(&mut self, line: &str) {
        self.page.borrow_mut().log(line);
    }

    /// Sends the page's scripts' requests through `fetcher`, which waits
    /// for each answer (for tests, and hosts without a network of their
    /// own).
    pub fn set_fetcher(&mut self, fetcher: Fetcher) {
        self.set_network(crate::network::waiting_driver(fetcher));
    }

    /// The browser's cookies, for `document.cookie`.
    pub fn share_jar(&mut self, jar: Rc<RefCell<Jar>>) {
        crate::fetch::share_jar(&mut self.page.borrow_mut(), jar);
    }

    /// Whether a script set a cookie meant to last since this was last
    /// asked (the browser saves them).
    pub fn take_cookies_changed(&mut self) -> bool {
        core::mem::take(&mut self.page.borrow_mut().cookies_changed)
    }
}

/// Whether a `<script>` is JavaScript Genesis runs (not data, a template,
/// or a module, which needs `import`).
pub(crate) fn script_runs(tree: &Tree, script: NodeId) -> bool {
    runs(tree, script)
}

/// Fires a simple event (`load`, `error`) at a node.
pub(crate) fn fire_node(i: &mut Interp, page: &Shared, node: NodeId, kind: &str) {
    let event = new_event(page, kind, false, false);
    dispatch(i, page, Target::Node(node), &event);
}

fn runs(tree: &Tree, script: NodeId) -> bool {
    // (`nomodule` scripts are for browsers without modules.)
    if tree.attribute(script, "nomodule").is_some() {
        return false;
    }
    is_module(tree, script) || {
        let kind = tree.attribute(script, "type").unwrap_or("").trim().to_ascii_lowercase();
        matches!(kind.as_str(), "" | "text/javascript" | "application/javascript" | "text/ecmascript" | "application/ecmascript" | "application/x-javascript")
    }
}

/// Whether a `<script>` is an ES module (`type="module"`).
fn is_module(tree: &Tree, script: NodeId) -> bool {
    tree.attribute(script, "type").is_some_and(|kind| kind.trim().eq_ignore_ascii_case("module"))
}

/// `link` from the page at `base`, as an address.
pub(crate) fn resolve(base: &str, link: &str) -> Option<String> {
    let base = Url::parse(base)?;
    base.join(link).map(|url| url.to_string())
}

// Reaching the page and its nodes from native functions.

pub(crate) fn shared(i: &Interp) -> Thrown<Shared> {
    match i.host.as_ref().and_then(|host| host.downcast_ref::<Shared>()) {
        Some(page) => Ok(page.clone()),
        None => Err(i.error("TypeError", "this only works on a web page")),
    }
}

pub(crate) fn node_of(value: &Value) -> Option<NodeId> {
    let Value::Object(object) = value else { return None };
    match object.borrow().kind {
        Kind::Host(id) => Some(id),
        _ => None,
    }
}

fn this_node(i: &Interp, this: &Value) -> Thrown<NodeId> {
    node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))
}

pub(crate) fn arg(args: &[Value], n: usize) -> Value {
    args.get(n).cloned().unwrap_or(Value::Undefined)
}

pub(crate) fn text_arg(i: &mut Interp, args: &[Value], n: usize) -> Thrown<String> {
    Ok(i.to_string(&arg(args, n))?.to_string())
}

fn node_arg(i: &Interp, args: &[Value], n: usize) -> Thrown<NodeId> {
    node_of(&arg(args, n)).ok_or_else(|| i.error("TypeError", format!("parameter {} is not of type 'Node'", n + 1)))
}

/// The object standing for a node: the same one each time.
pub(crate) fn wrap(page: &Shared, id: NodeId) -> Value {
    let mut p = page.borrow_mut();
    if let Some(Some(object)) = p.wrappers.get(id) {
        return Value::Object(object.clone());
    }
    let media = crate::media::proto_for(&mut p, id);
    let proto = media.unwrap_or_else(|| {
        let protos = p.protos.as_ref().expect("the page's prototypes");
        match p.tree.nodes[id].data {
            Data::Document => protos.document.clone(),
            Data::Element { .. } => protos.element.clone(),
            Data::Text(_) => protos.text.clone(),
        }
    });
    let object = Obj::new(Some(proto), Kind::Host(id));
    if p.wrappers.len() <= id {
        p.wrappers.resize(id + 1, None);
    }
    p.wrappers[id] = Some(object.clone());
    Value::Object(object)
}

fn wrap_or_null(page: &Shared, id: Option<NodeId>) -> Value {
    id.map_or(Value::Null, |id| wrap(page, id))
}

fn wrap_all(i: &Interp, page: &Shared, ids: Vec<NodeId>) -> Value {
    let items = ids.into_iter().map(|id| wrap(page, id)).collect();
    i.array(items)
}

fn target_value(i: &Interp, page: &Shared, target: Target) -> Value {
    match target {
        Target::Node(id) => wrap(page, id),
        Target::Window => Value::Object(i.global.clone()),
    }
}

/// Reads the tree.
fn read<R>(page: &Shared, f: impl FnOnce(&Tree) -> R) -> R {
    f(&page.borrow().tree)
}

/// Changes the tree (the page is shown again after).
fn change<R>(page: &Shared, f: impl FnOnce(&mut Tree) -> R) -> R {
    let mut p = page.borrow_mut();
    p.changed = true;
    f(&mut p.tree)
}

/// Puts `child` in `parent` before `before`: a fragment's children, for a
/// fragment.
fn insert(i: &Interp, page: &Shared, parent: NodeId, child: NodeId, before: Option<NodeId>) -> Thrown<()> {
    let result = change(page, |tree| {
        if tree.name(child) == Some("#document-fragment") {
            for c in tree.children(child).to_vec() {
                tree.insert(parent, c, before)?;
            }
            Ok(())
        } else {
            tree.insert(parent, child, before)
        }
    });
    result.map_err(|problem| i.error("Error", problem))
}

/// Nodes from arguments that may be nodes or strings (`append("text", el)`).
fn nodes_from(i: &mut Interp, page: &Shared, args: &[Value]) -> Thrown<Vec<NodeId>> {
    let mut nodes = Vec::new();
    for value in args {
        match node_of(value) {
            Some(id) => nodes.push(id),
            None => {
                let text = i.to_string(value)?.to_string();
                let made = change(page, |tree| tree.create_text(&text));
                nodes.push(made.ok_or_else(|| too_many(i))?);
            }
        }
    }
    Ok(nodes)
}

fn too_many(i: &Interp) -> Value {
    i.error("RangeError", "the page has as many elements as it may")
}

fn selector(i: &mut Interp, args: &[Value]) -> Thrown<Selector> {
    let text = text_arg(i, args, 0)?;
    Selector::parse(&text).ok_or_else(|| i.error("SyntaxError", format!("'{text}' is not a valid selector")))
}

// Defining things on prototypes.

pub(crate) fn method(i: &Interp, on: &Obj, name: &str, length: usize, f: Native) {
    on.define(name, Value::Object(i.native(name, length, f)), false);
}

pub(crate) fn property(i: &Interp, on: &Obj, name: &str, get: Native, set: Option<Native>) {
    let getter = Value::Object(i.native(name, 0, get));
    let setter = set.map(|f| Value::Object(i.native(name, 1, f)));
    i.define_accessor(on, name, Some(getter), setter, false);
}

/// A property whose getter and setter know which one they are (`data`).
fn captured_property(i: &Interp, on: &Obj, name: &str, data: Value, get: Captured, set: Captured) {
    let getter = i.captured(name, 0, get, vec![data.clone()]);
    let setter = i.captured(name, 1, set, vec![data]);
    i.define_accessor(on, name, Some(getter), Some(setter), false);
}

/// A constructor whose `prototype` is `proto` (for `instanceof`).
pub(crate) fn constructor(i: &Interp, name: &str, proto: &Obj, f: Native) {
    let function = i.native(name, 0, f);
    function.define("prototype", Value::Object(proto.clone()), false);
    proto.define("constructor", Value::Object(function.clone()), false);
    i.global.define(name, Value::Object(function), false);
}

fn illegal(i: &mut Interp, _: &Value, _: &[Value]) -> Thrown<Value> {
    i.throw("TypeError", "Illegal constructor")
}

// Events.

pub(crate) fn new_event(page: &Shared, kind: &str, bubbles: bool, cancelable: bool) -> Obj {
    let proto = page.borrow().protos.as_ref().expect("the page's prototypes").event.clone();
    let event = Obj::new(Some(proto), Kind::Plain);
    fill_event(&event, kind, bubbles, cancelable);
    event
}

fn fill_event(event: &Obj, kind: &str, bubbles: bool, cancelable: bool) {
    event.define("type", Value::str(kind), true);
    event.define("bubbles", Value::Bool(bubbles), true);
    event.define("cancelable", Value::Bool(cancelable), true);
    event.define("defaultPrevented", Value::Bool(false), true);
    event.define("target", Value::Null, true);
    event.define("currentTarget", Value::Null, true);
    event.define("eventPhase", Value::Number(0.0), true);
    for key in ["clientX", "clientY", "pageX", "pageY", "button", "detail"] {
        event.define(key, Value::Number(0.0), true);
    }
}

fn flag(object: &Obj, key: &str) -> bool {
    matches!(object.borrow().own(key), Some(Slot::Data { value: Value::Bool(true), .. }))
}

fn event_type(event: &Obj) -> String {
    match event.borrow().own("type") {
        Some(Slot::Data { value: Value::String(s), .. }) => s.to_string(),
        _ => String::new(),
    }
}

/// Sends `event` to `target`: listeners that capture, from the window
/// down; then the target's; then, if it bubbles, up from its parent to the
/// window. Returns whether nothing prevented its default.
fn dispatch(i: &mut Interp, page: &Shared, target: Target, event: &Obj) -> bool {
    let kind = event_type(event);
    let path: Vec<Target> = {
        let p = page.borrow();
        match target {
            Target::Window => vec![Target::Window],
            Target::Node(node) => {
                let mut path = Vec::new();
                let mut current = Some(node);
                while let Some(n) = current {
                    path.push(Target::Node(n));
                    current = p.tree.parent(n);
                }
                if p.tree.connected(node) {
                    path.push(Target::Window);
                }
                path
            }
        }
    };
    event.define("target", target_value(i, page, target), true);
    let mut phases: Vec<(Target, u8)> = path[1..].iter().rev().map(|&t| (t, 1)).collect();
    phases.push((path[0], 2));
    if flag(event, "bubbles") {
        phases.extend(path[1..].iter().map(|&t| (t, 3)));
    }
    let event_value = Value::Object(event.clone());
    for (current, phase) in phases {
        let this = target_value(i, page, current);
        event.define("currentTarget", this.clone(), true);
        event.define("eventPhase", Value::Number(phase as f64), true);
        let callbacks: Vec<(Value, bool, bool)> = page
            .borrow()
            .listeners
            .iter()
            .filter(|l| l.target == current && l.kind == kind && (phase == 2 || l.capture == (phase == 1)))
            .map(|l| (l.callback.clone(), l.capture, l.once))
            .collect();
        for (callback, capture, once) in callbacks {
            if once {
                page.borrow_mut().listeners.retain(|l| !(l.target == current && l.kind == kind && l.capture == capture && strict_equals(&l.callback, &callback)));
            }
            let result = if callback.is_callable() {
                i.call(&callback, this.clone(), vec![event_value.clone()])
            } else {
                // An object with a handleEvent method.
                match i.get(&callback, "handleEvent") {
                    Ok(handle) if handle.is_callable() => i.call(&handle, callback.clone(), vec![event_value.clone()]),
                    Ok(_) => Ok(Value::Undefined),
                    Err(thrown) => Err(thrown),
                }
            };
            if let Err(thrown) = result {
                i.report(&thrown, "Uncaught");
            }
            if flag(event, "stopImmediate") {
                break;
            }
        }
        // The `onclick` property, or attribute.
        if phase != 1
            && !flag(event, "stopImmediate")
            && let Some(handler) = on_handler(i, page, current, &kind, &this)
        {
            match i.call(&handler, this.clone(), vec![event_value.clone()]) {
                // Returning false prevents the default.
                Ok(Value::Bool(false)) => event.define("defaultPrevented", Value::Bool(true), true),
                Ok(_) => {}
                Err(thrown) => i.report(&thrown, "Uncaught"),
            }
        }
        if flag(event, "cancelBubble") {
            break;
        }
    }
    event.define("currentTarget", Value::Null, true);
    event.define("eventPhase", Value::Number(0.0), true);
    !flag(event, "defaultPrevented")
}

/// The `on<kind>` handler on a node or the window: a function put there by
/// a script, or code in the element's attribute (the body's, for the
/// window's `load`).
fn on_handler(i: &mut Interp, page: &Shared, current: Target, kind: &str, this: &Value) -> Option<Value> {
    let key = format!("on{}", kind.to_ascii_lowercase());
    if let Ok(handler) = i.get(this, &key)
        && handler.is_callable()
    {
        return Some(handler);
    }
    let code = {
        let p = page.borrow();
        let node = match current {
            Target::Node(node) => Some(node),
            Target::Window if kind == "load" => p.tree.first_named("body"),
            Target::Window => None,
        };
        node.and_then(|n| p.tree.attribute(n, &key)).map(ToString::to_string)
    }?;
    match i.function_from("event", &code) {
        Ok(handler) => Some(handler),
        Err(problem) => {
            page.borrow_mut().log(&problem);
            None
        }
    }
}

/// `addEventListener(type, callback, options)` on a node or the window.
fn add_listener(i: &mut Interp, this: &Value, args: &[Value]) -> Thrown<Value> {
    let page = shared(i)?;
    let target = node_of(this).map_or(Target::Window, Target::Node);
    let kind = text_arg(i, args, 0)?;
    let callback = arg(args, 1);
    if !matches!(callback, Value::Object(_)) {
        return Ok(Value::Undefined);
    }
    let (capture, once) = listener_options(i, &arg(args, 2))?;
    let mut p = page.borrow_mut();
    let exists = p.listeners.iter().any(|l| l.target == target && l.kind == kind && l.capture == capture && strict_equals(&l.callback, &callback));
    if !exists {
        p.listeners.push(Listener { target, kind, callback, capture, once });
    }
    Ok(Value::Undefined)
}

fn remove_listener(i: &mut Interp, this: &Value, args: &[Value]) -> Thrown<Value> {
    let page = shared(i)?;
    let target = node_of(this).map_or(Target::Window, Target::Node);
    let kind = text_arg(i, args, 0)?;
    let callback = arg(args, 1);
    let (capture, _) = listener_options(i, &arg(args, 2))?;
    page.borrow_mut().listeners.retain(|l| !(l.target == target && l.kind == kind && l.capture == capture && strict_equals(&l.callback, &callback)));
    Ok(Value::Undefined)
}

fn listener_options(i: &mut Interp, options: &Value) -> Thrown<(bool, bool)> {
    Ok(match options {
        Value::Object(_) => {
            let capture = i.get(options, "capture")?;
            let once = i.get(options, "once")?;
            (truthy(&capture), truthy(&once))
        }
        other => (truthy(other), false),
    })
}

fn dispatch_event(i: &mut Interp, this: &Value, args: &[Value]) -> Thrown<Value> {
    let page = shared(i)?;
    let target = node_of(this).map_or(Target::Window, Target::Node);
    let Value::Object(event) = arg(args, 0) else { return i.throw("TypeError", "parameter 1 is not of type 'Event'") };
    Ok(Value::Bool(dispatch(i, &page, target, &event)))
}

// Styles, classes and attributes.

/// The declarations in an element's style attribute.
fn styles(tree: &Tree, id: NodeId) -> Vec<(String, String)> {
    tree.attribute(id, "style")
        .unwrap_or("")
        .split(';')
        .filter_map(|declaration| {
            let (name, value) = declaration.split_once(':')?;
            let name = name.trim().to_ascii_lowercase();
            (!name.is_empty()).then(|| (name, value.trim().to_string()))
        })
        .collect()
}

fn set_style(tree: &mut Tree, id: NodeId, name: &str, value: &str) {
    let mut list = styles(tree, id);
    list.retain(|(n, _)| n != name);
    if !value.is_empty() {
        list.push((name.to_string(), value.to_string()));
    }
    let text: Vec<String> = list.iter().map(|(n, v)| format!("{n}: {v}")).collect();
    if text.is_empty() {
        tree.remove_attribute(id, "style");
    } else {
        tree.set_attribute(id, "style", &(text.join("; ") + ";"));
    }
}

/// `backgroundColor` as CSS writes it: `background-color`.
fn kebab(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// `data-user-id` as `dataset` names it: `userId`.
fn camel(name: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in name.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// The style properties scripts can set by name (`el.style.display`).
const STYLE_PROPERTIES: &[&str] = &[
    "display", "visibility", "color", "background", "backgroundColor", "backgroundImage", "width", "height", "minWidth", "minHeight", "maxWidth",
    "maxHeight", "margin", "marginTop", "marginBottom", "marginLeft", "marginRight", "padding", "paddingTop", "paddingBottom", "paddingLeft",
    "paddingRight", "border", "borderColor", "borderRadius", "font", "fontSize", "fontWeight", "fontFamily", "fontStyle", "textAlign",
    "textDecoration", "lineHeight", "whiteSpace", "position", "top", "left", "right", "bottom", "zIndex", "opacity", "transform", "transition",
    "animation", "cursor", "overflow", "flex", "flexDirection", "justifyContent", "alignItems", "gap", "float", "boxShadow", "pointerEvents",
    "outline", "content", "filter",
];

fn classes(tree: &Tree, id: NodeId) -> Vec<String> {
    tree.attribute(id, "class").unwrap_or("").split_whitespace().map(ToString::to_string).collect()
}

fn set_classes(tree: &mut Tree, id: NodeId, list: &[String]) {
    tree.set_attribute(id, "class", &list.join(" "));
}

/// String attributes reflected as properties as they are.
const REFLECTED: &[(&str, &str)] = &[
    ("name", "name"),
    ("type", "type"),
    ("placeholder", "placeholder"),
    ("title", "title"),
    ("alt", "alt"),
    ("rel", "rel"),
    ("target", "target"),
    ("method", "method"),
    ("lang", "lang"),
    ("dir", "dir"),
    ("htmlFor", "for"),
    ("role", "role"),
];

/// Attributes that are there or not (`el.hidden = true`).
const FLAGS: &[(&str, &str)] = &[
    ("hidden", "hidden"),
    ("checked", "checked"),
    ("disabled", "disabled"),
    ("selected", "selected"),
    ("required", "required"),
    ("readOnly", "readonly"),
    ("multiple", "multiple"),
    ("open", "open"),
];

/// Attributes holding addresses, read as full addresses.
const ADDRESSES: &[&str] = &["href", "src", "action"];

fn data_text(data: &[Value]) -> String {
    match data.first() {
        Some(Value::String(s)) => s.to_string(),
        _ => String::new(),
    }
}

/// A form control's value.
fn value_of(tree: &Tree, id: NodeId) -> String {
    match tree.name(id) {
        Some("textarea") => tree.text_content(id),
        Some("select") => {
            let options = tree.by_name(id, "option");
            let chosen = options.iter().copied().find(|&o| tree.attribute(o, "selected").is_some()).or_else(|| options.first().copied());
            chosen.map(|o| value_of(tree, o)).unwrap_or_default()
        }
        Some("option") => tree.attribute(id, "value").map_or_else(|| tree.words(id), ToString::to_string),
        Some("input") if tree.attribute(id, "type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio")) => {
            tree.attribute(id, "value").unwrap_or("on").to_string()
        }
        _ => tree.attribute(id, "value").unwrap_or("").to_string(),
    }
}

fn set_value_of(tree: &mut Tree, id: NodeId, value: &str) {
    match tree.name(id) {
        Some("textarea") => tree.set_text_content(id, value),
        Some("select") => {
            for option in tree.by_name(id, "option") {
                if value_of(tree, option) == value {
                    tree.set_attribute(option, "selected", "");
                } else {
                    tree.remove_attribute(option, "selected");
                }
            }
        }
        _ => tree.set_attribute(id, "value", value),
    }
}

/// How a console shows a node: `<div id="x">`, `#text "..."`.
fn describe(i: &mut Interp, value: &Value) -> String {
    let (Ok(page), Some(id)) = (shared(i), node_of(value)) else { return String::from("[object]") };
    let page = page.borrow();
    let tree = &page.tree;
    match tree.nodes.get(id).map(|n| &n.data) {
        Some(Data::Document) => String::from("#document"),
        Some(Data::Text(text)) => format!("#text {text:?}"),
        Some(Data::Element { name, attributes }) => {
            let mut out = format!("<{name}");
            for (key, value) in attributes.iter().take(4) {
                out.push_str(&format!(" {key}=\"{value}\""));
            }
            out.push('>');
            out
        }
        None => String::from("[object]"),
    }
}

// Base64, for atob and btoa.

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= chunk.len() {
                out.push(BASE64[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut count = 0;
    let mut out = Vec::new();
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        let value = BASE64.iter().position(|&b| b == c)? as u32;
        bits = bits << 6 | value;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

// Setting it all up.

fn install(i: &mut Interp, page: &Shared) {
    let object = i.protos.object.clone();
    let node = Obj::new(Some(object.clone()), Kind::Plain);
    let element = Obj::new(Some(node.clone()), Kind::Plain);
    let text = Obj::new(Some(node.clone()), Kind::Plain);
    let document = Obj::new(Some(node.clone()), Kind::Plain);
    let class_list = Obj::new(Some(object.clone()), Kind::Plain);
    let style = Obj::new(Some(object.clone()), Kind::Plain);
    let event = Obj::new(Some(object.clone()), Kind::Plain);
    let storage = Obj::new(Some(object.clone()), Kind::Plain);
    page.borrow_mut().protos = Some(Protos {
        element: element.clone(),
        text: text.clone(),
        document: document.clone(),
        class_list: class_list.clone(),
        style: style.clone(),
        event: event.clone(),
    });
    install_node(i, &node);
    install_element(i, &element);
    install_text(i, &text);
    install_document(i, &document);
    install_class_list(i, &class_list);
    install_style(i, &style);
    install_event(i, &event);
    install_storage(i, &storage);
    install_window(i, page, &storage);
    constructor(i, "Node", &node, illegal);
    constructor(i, "Element", &element, illegal);
    let element_constructor = i.get(&Value::Object(i.global.clone()), "Element").unwrap_or(Value::Undefined);
    i.global.define("HTMLElement", element_constructor, false);
    constructor(i, "Text", &text, illegal);
    constructor(i, "Document", &document, illegal);
    crate::fetch::install(i, page);
    crate::geometry::install(i, page);
    crate::media::install(i, page);
}

fn install_node(i: &mut Interp, node: &Obj) {
    property(
        i,
        node,
        "nodeType",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::Number(match read(&page, |t| t.nodes[id].data.clone()) {
                Data::Element { .. } => 1.0,
                Data::Text(_) => 3.0,
                Data::Document => 9.0,
            }))
        },
        None,
    );
    property(
        i,
        node,
        "nodeName",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::string(match read(&page, |t| t.nodes[id].data.clone()) {
                Data::Element { name, .. } => name.to_ascii_uppercase(),
                Data::Text(_) => String::from("#text"),
                Data::Document => String::from("#document"),
            }))
        },
        None,
    );
    property(
        i,
        node,
        "parentNode",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let parent = read(&page, |t| t.parent(id));
            Ok(wrap_or_null(&page, parent))
        },
        None,
    );
    property(
        i,
        node,
        "parentElement",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let parent = read(&page, |t| t.parent(id).filter(|&p| t.is_element(p)));
            Ok(wrap_or_null(&page, parent))
        },
        None,
    );
    property(
        i,
        node,
        "childNodes",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let children = read(&page, |t| t.children(id).to_vec());
            Ok(wrap_all(i, &page, children))
        },
        None,
    );
    property(
        i,
        node,
        "firstChild",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let child = read(&page, |t| t.children(id).first().copied());
            Ok(wrap_or_null(&page, child))
        },
        None,
    );
    property(
        i,
        node,
        "lastChild",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let child = read(&page, |t| t.children(id).last().copied());
            Ok(wrap_or_null(&page, child))
        },
        None,
    );
    property(
        i,
        node,
        "nextSibling",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let sibling = read(&page, |t| t.sibling(id, 1, false));
            Ok(wrap_or_null(&page, sibling))
        },
        None,
    );
    property(
        i,
        node,
        "previousSibling",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let sibling = read(&page, |t| t.sibling(id, -1, false));
            Ok(wrap_or_null(&page, sibling))
        },
        None,
    );
    property(
        i,
        node,
        "textContent",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            if id == DOCUMENT {
                return Ok(Value::Null);
            }
            Ok(Value::string(read(&page, |t| t.text_content(id))))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let value = arg(a, 0);
            let text = if value.is_nullish() { String::new() } else { i.to_string(&value)?.to_string() };
            if id != DOCUMENT {
                change(&page, |t| t.set_text_content(id, &text));
            }
            Ok(Value::Undefined)
        }),
    );
    for name in ["nodeValue", "data"] {
        property(
            i,
            node,
            name,
            |i, this, _| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                Ok(match read(&page, |t| t.nodes[id].data.clone()) {
                    Data::Text(text) => Value::string(text),
                    _ => Value::Null,
                })
            },
            Some(|i, this, a| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let text = text_arg(i, a, 0)?;
                if read(&page, |t| matches!(t.nodes[id].data, Data::Text(_))) {
                    change(&page, |t| t.set_text_content(id, &text));
                }
                Ok(Value::Undefined)
            }),
        );
    }
    property(
        i,
        node,
        "isConnected",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::Bool(read(&page, |t| t.connected(id))))
        },
        None,
    );
    property(
        i,
        node,
        "ownerDocument",
        |i, _, _| {
            let page = shared(i)?;
            Ok(wrap(&page, DOCUMENT))
        },
        None,
    );
    method(i, node, "appendChild", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let child = node_arg(i, a, 0)?;
        insert(i, &page, id, child, None)?;
        Ok(arg(a, 0))
    });
    method(i, node, "insertBefore", 2, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let child = node_arg(i, a, 0)?;
        let before = node_of(&arg(a, 1));
        insert(i, &page, id, child, before)?;
        Ok(arg(a, 0))
    });
    method(i, node, "removeChild", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let child = node_arg(i, a, 0)?;
        if read(&page, |t| t.parent(child)) != Some(id) {
            return i.throw("Error", "The node to be removed is not a child of this node.");
        }
        change(&page, |t| t.detach(child));
        Ok(arg(a, 0))
    });
    method(i, node, "replaceChild", 2, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let new = node_arg(i, a, 0)?;
        let old = node_arg(i, a, 1)?;
        if read(&page, |t| t.parent(old)) != Some(id) {
            return i.throw("Error", "The node to be replaced is not a child of this node.");
        }
        insert(i, &page, id, new, Some(old))?;
        change(&page, |t| t.detach(old));
        Ok(arg(a, 1))
    });
    method(i, node, "cloneNode", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let deep = truthy(&arg(a, 0));
        let copy = page.borrow_mut().tree.clone_node(id, deep).ok_or_else(|| too_many(i))?;
        Ok(wrap(&page, copy))
    });
    method(i, node, "contains", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        Ok(Value::Bool(node_of(&arg(a, 0)).is_some_and(|other| read(&page, |t| t.contains(id, other)))))
    });
    method(i, node, "hasChildNodes", 0, |i, this, _| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        Ok(Value::Bool(read(&page, |t| !t.children(id).is_empty())))
    });
    method(i, node, "addEventListener", 2, add_listener);
    method(i, node, "removeEventListener", 2, remove_listener);
    method(i, node, "dispatchEvent", 1, dispatch_event);
}

fn install_element(i: &mut Interp, element: &Obj) {
    property(
        i,
        element,
        "tagName",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::string(read(&page, |t| t.name(id).unwrap_or("").to_ascii_uppercase())))
        },
        None,
    );
    property(
        i,
        element,
        "localName",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::string(read(&page, |t| t.name(id).unwrap_or("").to_string())))
        },
        None,
    );
    for (name, attribute) in [("id", "id"), ("className", "class")].into_iter().chain(REFLECTED.iter().copied()) {
        captured_property(
            i,
            element,
            name,
            Value::str(attribute),
            |i, d, this, _| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let key = data_text(d);
                Ok(Value::string(read(&page, |t| t.attribute(id, &key).unwrap_or("").to_string())))
            },
            |i, d, this, a| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let key = data_text(d);
                let value = text_arg(i, a, 0)?;
                change(&page, |t| t.set_attribute(id, &key, &value));
                Ok(Value::Undefined)
            },
        );
    }
    for (name, attribute) in FLAGS.iter().copied() {
        captured_property(
            i,
            element,
            name,
            Value::str(attribute),
            |i, d, this, _| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let key = data_text(d);
                Ok(Value::Bool(read(&page, |t| t.attribute(id, &key).is_some())))
            },
            |i, d, this, a| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let key = data_text(d);
                let on = truthy(&arg(a, 0));
                change(&page, |t| if on { t.set_attribute(id, &key, "") } else { t.remove_attribute(id, &key) });
                Ok(Value::Undefined)
            },
        );
    }
    for attribute in ADDRESSES.iter().copied() {
        captured_property(
            i,
            element,
            attribute,
            Value::str(attribute),
            |i, d, this, _| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let key = data_text(d);
                let p = page.borrow();
                let value = p.tree.attribute(id, &key).map(|v| resolve(&p.url, v).unwrap_or_else(|| v.to_string())).unwrap_or_default();
                Ok(Value::string(value))
            },
            |i, d, this, a| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let key = data_text(d);
                let value = text_arg(i, a, 0)?;
                change(&page, |t| t.set_attribute(id, &key, &value));
                Ok(Value::Undefined)
            },
        );
    }
    property(
        i,
        element,
        "value",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::string(read(&page, |t| value_of(t, id))))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let value = text_arg(i, a, 0)?;
            change(&page, |t| set_value_of(t, id, &value));
            Ok(Value::Undefined)
        }),
    );
    for name in ["innerText", "outerText"] {
        property(
            i,
            element,
            name,
            |i, this, _| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                Ok(Value::string(read(&page, |t| t.text_content(id))))
            },
            Some(|i, this, a| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let text = text_arg(i, a, 0)?;
                change(&page, |t| t.set_text_content(id, &text));
                Ok(Value::Undefined)
            }),
        );
    }
    property(
        i,
        element,
        "innerHTML",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::string(read(&page, |t| t.inner_html(id))))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let html = text_arg(i, a, 0)?;
            change(&page, |t| t.set_inner_html(id, &html));
            Ok(Value::Undefined)
        }),
    );
    property(
        i,
        element,
        "outerHTML",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::string(read(&page, |t| t.outer_html(id))))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let html = text_arg(i, a, 0)?;
            change(&page, |t| {
                if let Some(parent) = t.parent(id) {
                    for node in t.parse_fragment(&html) {
                        let _ = t.insert(parent, node, Some(id));
                    }
                    t.detach(id);
                }
            });
            Ok(Value::Undefined)
        }),
    );
    property(
        i,
        element,
        "children",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let children = read(&page, |t| t.element_children(id));
            Ok(wrap_all(i, &page, children))
        },
        None,
    );
    property(
        i,
        element,
        "childElementCount",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::Number(read(&page, |t| t.element_children(id).len()) as f64))
        },
        None,
    );
    property(
        i,
        element,
        "firstElementChild",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let child = read(&page, |t| t.element_children(id).first().copied());
            Ok(wrap_or_null(&page, child))
        },
        None,
    );
    property(
        i,
        element,
        "lastElementChild",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let child = read(&page, |t| t.element_children(id).last().copied());
            Ok(wrap_or_null(&page, child))
        },
        None,
    );
    property(
        i,
        element,
        "nextElementSibling",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let sibling = read(&page, |t| t.sibling(id, 1, true));
            Ok(wrap_or_null(&page, sibling))
        },
        None,
    );
    property(
        i,
        element,
        "previousElementSibling",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let sibling = read(&page, |t| t.sibling(id, -1, true));
            Ok(wrap_or_null(&page, sibling))
        },
        None,
    );
    property(
        i,
        element,
        "classList",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let proto = page.borrow().protos.as_ref().expect("the page's prototypes").class_list.clone();
            Ok(Value::Object(Obj::new(Some(proto), Kind::Host(id))))
        },
        None,
    );
    property(
        i,
        element,
        "style",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let proto = page.borrow().protos.as_ref().expect("the page's prototypes").style.clone();
            Ok(Value::Object(Obj::new(Some(proto), Kind::Host(id))))
        },
        None,
    );
    property(
        i,
        element,
        "dataset",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let data: Vec<(String, String)> =
                read(&page, |t| t.attributes(id).iter().filter_map(|(k, v)| k.strip_prefix("data-").map(|k| (camel(k), v.clone()))).collect());
            let object = i.object();
            for (key, value) in data {
                object.define(&key, Value::string(value), true);
            }
            Ok(Value::Object(object))
        },
        None,
    );
    // Layout isn't known to scripts: sizes and positions are 0.
    for name in ["offsetWidth", "offsetHeight", "offsetTop", "offsetLeft", "clientWidth", "clientHeight", "scrollWidth", "scrollHeight", "scrollTop", "scrollLeft"] {
        property(i, element, name, |_, _, _| Ok(Value::Number(0.0)), Some(|_, _, _| Ok(Value::Undefined)));
    }
    method(i, element, "getBoundingClientRect", 0, |i, _, _| {
        let rect = i.object();
        for key in ["x", "y", "width", "height", "top", "left", "right", "bottom"] {
            rect.define(key, Value::Number(0.0), true);
        }
        Ok(Value::Object(rect))
    });
    method(i, element, "getAttribute", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let key = text_arg(i, a, 0)?.to_ascii_lowercase();
        Ok(read(&page, |t| t.attribute(id, &key).map(ToString::to_string)).map_or(Value::Null, Value::string))
    });
    method(i, element, "setAttribute", 2, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let key = text_arg(i, a, 0)?;
        let value = text_arg(i, a, 1)?;
        change(&page, |t| t.set_attribute(id, &key, &value));
        Ok(Value::Undefined)
    });
    method(i, element, "removeAttribute", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let key = text_arg(i, a, 0)?;
        change(&page, |t| t.remove_attribute(id, &key));
        Ok(Value::Undefined)
    });
    method(i, element, "hasAttribute", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let key = text_arg(i, a, 0)?.to_ascii_lowercase();
        Ok(Value::Bool(read(&page, |t| t.attribute(id, &key).is_some())))
    });
    method(i, element, "toggleAttribute", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let key = text_arg(i, a, 0)?.to_ascii_lowercase();
        let has = read(&page, |t| t.attribute(id, &key).is_some());
        let on = if matches!(arg(a, 1), Value::Undefined) { !has } else { truthy(&arg(a, 1)) };
        change(&page, |t| if on { t.set_attribute(id, &key, "") } else { t.remove_attribute(id, &key) });
        Ok(Value::Bool(on))
    });
    method(i, element, "getAttributeNames", 0, |i, this, _| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let names = read(&page, |t| t.attributes(id).iter().map(|(k, _)| Value::string(k.clone())).collect());
        Ok(i.array(names))
    });
    install_finding(i, element);
    method(i, element, "closest", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let selector = selector(i, a)?;
        let found = read(&page, |t| {
            let mut current = Some(id);
            while let Some(n) = current {
                if t.matches(n, &selector) {
                    return Some(n);
                }
                current = t.parent(n);
            }
            None
        });
        Ok(wrap_or_null(&page, found))
    });
    method(i, element, "matches", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let selector = selector(i, a)?;
        Ok(Value::Bool(read(&page, |t| t.matches(id, &selector))))
    });
    method(i, element, "remove", 0, |i, this, _| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        change(&page, |t| t.detach(id));
        Ok(Value::Undefined)
    });
    method(i, element, "append", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        for node in nodes_from(i, &page, a)? {
            insert(i, &page, id, node, None)?;
        }
        Ok(Value::Undefined)
    });
    method(i, element, "prepend", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let first = read(&page, |t| t.children(id).first().copied());
        for node in nodes_from(i, &page, a)? {
            insert(i, &page, id, node, first)?;
        }
        Ok(Value::Undefined)
    });
    method(i, element, "replaceChildren", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let nodes = nodes_from(i, &page, a)?;
        change(&page, |t| t.clear(id));
        for node in nodes {
            insert(i, &page, id, node, None)?;
        }
        Ok(Value::Undefined)
    });
    method(i, element, "before", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        if let Some(parent) = read(&page, |t| t.parent(id)) {
            for node in nodes_from(i, &page, a)? {
                insert(i, &page, parent, node, Some(id))?;
            }
        }
        Ok(Value::Undefined)
    });
    method(i, element, "after", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        if let Some(parent) = read(&page, |t| t.parent(id)) {
            let next = read(&page, |t| t.sibling(id, 1, false));
            for node in nodes_from(i, &page, a)? {
                insert(i, &page, parent, node, next)?;
            }
        }
        Ok(Value::Undefined)
    });
    method(i, element, "replaceWith", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        if let Some(parent) = read(&page, |t| t.parent(id)) {
            for node in nodes_from(i, &page, a)? {
                if node != id {
                    insert(i, &page, parent, node, Some(id))?;
                }
            }
            change(&page, |t| t.detach(id));
        }
        Ok(Value::Undefined)
    });
    method(i, element, "insertAdjacentHTML", 2, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let position = text_arg(i, a, 0)?.to_ascii_lowercase();
        let html = text_arg(i, a, 1)?;
        let nodes = page.borrow_mut().tree.parse_fragment(&html);
        adjacent(i, &page, id, &position, nodes)
    });
    method(i, element, "insertAdjacentElement", 2, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let position = text_arg(i, a, 0)?.to_ascii_lowercase();
        let node = node_arg(i, a, 1)?;
        adjacent(i, &page, id, &position, vec![node])?;
        Ok(arg(a, 1))
    });
    method(i, element, "insertAdjacentText", 2, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let position = text_arg(i, a, 0)?.to_ascii_lowercase();
        let text = text_arg(i, a, 1)?;
        let node = page.borrow_mut().tree.create_text(&text).ok_or_else(|| too_many(i))?;
        adjacent(i, &page, id, &position, vec![node])
    });
    method(i, element, "click", 0, |i, this, _| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let event = new_event(&page, "click", true, true);
        if dispatch(i, &page, Target::Node(id), &event) {
            // What a click does: ticks a box, or follows a link.
            let (kind, link) = read(&page, |t| {
                let kind = t.attribute(id, "type").unwrap_or("").to_ascii_lowercase();
                let mut current = Some(id);
                let mut link = None;
                while let Some(n) = current {
                    if t.name(n) == Some("a") {
                        link = t.attribute(n, "href").map(ToString::to_string);
                        break;
                    }
                    current = t.parent(n);
                }
                (kind, link)
            });
            if kind == "checkbox" || kind == "radio" {
                change(&page, |t| if t.attribute(id, "checked").is_some() && kind == "checkbox" { t.remove_attribute(id, "checked") } else { t.set_attribute(id, "checked", "") });
            }
            if let Some(href) = link
                && !href.starts_with('#')
            {
                let mut p = page.borrow_mut();
                p.navigate = resolve(&p.url, &href);
            }
        }
        Ok(Value::Undefined)
    });
    for name in ["focus", "blur", "scrollIntoView", "scrollTo", "scrollBy", "select", "setSelectionRange", "reportValidity"] {
        method(i, element, name, 0, |_, _, _| Ok(Value::Undefined));
    }
    method(i, element, "checkValidity", 0, |_, _, _| Ok(Value::Bool(true)));
}

/// Puts nodes beside or inside `id` (`insertAdjacentHTML`'s positions).
fn adjacent(i: &mut Interp, page: &Shared, id: NodeId, position: &str, nodes: Vec<NodeId>) -> Thrown<Value> {
    let (parent, before) = read(page, |t| match position {
        "beforebegin" => (t.parent(id), Some(id)),
        "afterbegin" => (Some(id), t.children(id).first().copied()),
        "beforeend" => (Some(id), None),
        "afterend" => (t.parent(id), t.sibling(id, 1, false)),
        _ => (None, None),
    });
    let Some(parent) = parent else {
        return i.throw("SyntaxError", format!("'{position}' is not a valid position"));
    };
    for node in nodes {
        insert(i, page, parent, node, before)?;
    }
    Ok(Value::Undefined)
}

/// Finding elements inside a node: on elements and the document.
fn install_finding(i: &mut Interp, on: &Obj) {
    method(i, on, "querySelector", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let selector = selector(i, a)?;
        let found = read(&page, |t| t.descendants(id).into_iter().find(|&n| t.matches(n, &selector)));
        Ok(wrap_or_null(&page, found))
    });
    method(i, on, "querySelectorAll", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let selector = selector(i, a)?;
        let found = read(&page, |t| t.select(id, &selector));
        Ok(wrap_all(i, &page, found))
    });
    method(i, on, "getElementsByTagName", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let name = text_arg(i, a, 0)?;
        let found = read(&page, |t| t.by_name(id, &name));
        Ok(wrap_all(i, &page, found))
    });
    method(i, on, "getElementsByClassName", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let classes = text_arg(i, a, 0)?;
        let found = read(&page, |t| t.by_class(id, &classes));
        Ok(wrap_all(i, &page, found))
    });
}

fn install_text(i: &mut Interp, text: &Obj) {
    property(
        i,
        text,
        "length",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let text = read(&page, |t| t.text_content(id));
            Ok(Value::Number(genesis_js::interp::length16(&text) as f64))
        },
        None,
    );
    method(i, text, "remove", 0, |i, this, _| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        change(&page, |t| t.detach(id));
        Ok(Value::Undefined)
    });
}

fn install_document(i: &mut Interp, document: &Obj) {
    install_finding(i, document);
    for (name, element) in [("documentElement", "html"), ("head", "head"), ("body", "body")] {
        captured_property(
            i,
            document,
            name,
            Value::str(element),
            |i, d, _, _| {
                let page = shared(i)?;
                let name = data_text(d);
                let found = read(&page, |t| t.first_named(&name));
                Ok(wrap_or_null(&page, found))
            },
            |_, _, _, _| Ok(Value::Undefined),
        );
    }
    property(
        i,
        document,
        "title",
        |i, _, _| {
            let page = shared(i)?;
            let title = read(&page, |t| t.first_named("title").map(|n| t.words(n)).unwrap_or_default());
            Ok(Value::string(title))
        },
        Some(|i, _, a| {
            let page = shared(i)?;
            let text = text_arg(i, a, 0)?;
            change(&page, |t| {
                let title = t.first_named("title").or_else(|| {
                    let head = t.first_named("head")?;
                    let title = t.create_element("title")?;
                    t.append(head, title).ok()?;
                    Some(title)
                });
                if let Some(title) = title {
                    t.set_text_content(title, &text);
                }
            });
            Ok(Value::Undefined)
        }),
    );
    property(
        i,
        document,
        "readyState",
        |i, _, _| {
            let page = shared(i)?;
            Ok(Value::str(if page.borrow().loading { "loading" } else { "complete" }))
        },
        None,
    );
    for name in ["URL", "documentURI"] {
        property(
            i,
            document,
            name,
            |i, _, _| {
                let page = shared(i)?;
                Ok(Value::string(page.borrow().url.clone()))
            },
            None,
        );
    }
    property(i, document, "location", |i, _, _| i.get(&Value::Object(i.global.clone()), "location"), None);
    property(i, document, "defaultView", |i, _, _| Ok(Value::Object(i.global.clone())), None);
    property(i, document, "hidden", |_, _, _| Ok(Value::Bool(false)), None);
    property(i, document, "visibilityState", |_, _, _| Ok(Value::str("visible")), None);
    property(
        i,
        document,
        "activeElement",
        |i, _, _| {
            let page = shared(i)?;
            let body = read(&page, |t| t.first_named("body"));
            Ok(wrap_or_null(&page, body))
        },
        None,
    );
    method(i, document, "getElementById", 1, |i, _, a| {
        let page = shared(i)?;
        let id = text_arg(i, a, 0)?;
        let found = read(&page, |t| t.by_id(DOCUMENT, &id));
        Ok(wrap_or_null(&page, found))
    });
    method(i, document, "getElementsByName", 1, |i, _, a| {
        let page = shared(i)?;
        let name = text_arg(i, a, 0)?;
        let found = read(&page, |t| t.descendants(DOCUMENT).into_iter().filter(|&n| t.attribute(n, "name") == Some(name.as_str())).collect());
        Ok(wrap_all(i, &page, found))
    });
    method(i, document, "createElement", 1, |i, _, a| {
        let page = shared(i)?;
        let name = text_arg(i, a, 0)?;
        let made = page.borrow_mut().tree.create_element(&name).ok_or_else(|| too_many(i))?;
        if name.eq_ignore_ascii_case("script") {
            page.borrow_mut().net.created_script(made);
        }
        Ok(wrap(&page, made))
    });
    method(i, document, "createElementNS", 2, |i, _, a| {
        let page = shared(i)?;
        let name = text_arg(i, a, 1)?;
        let made = page.borrow_mut().tree.create_element(&name).ok_or_else(|| too_many(i))?;
        Ok(wrap(&page, made))
    });
    method(i, document, "createTextNode", 1, |i, _, a| {
        let page = shared(i)?;
        let text = text_arg(i, a, 0)?;
        let made = page.borrow_mut().tree.create_text(&text).ok_or_else(|| too_many(i))?;
        Ok(wrap(&page, made))
    });
    // (Comments aren't kept: an empty text stands in.)
    method(i, document, "createComment", 1, |i, _, _| {
        let page = shared(i)?;
        let made = page.borrow_mut().tree.create_text("").ok_or_else(|| too_many(i))?;
        Ok(wrap(&page, made))
    });
    method(i, document, "createDocumentFragment", 0, |i, _, _| {
        let page = shared(i)?;
        let made = page.borrow_mut().tree.create_element("#document-fragment").ok_or_else(|| too_many(i))?;
        Ok(wrap(&page, made))
    });
    method(i, document, "createEvent", 1, |i, _, _| {
        let page = shared(i)?;
        Ok(Value::Object(new_event(&page, "", false, false)))
    });
    // While the page loads, what's written goes at the end of the body.
    for name in ["write", "writeln"] {
        method(i, document, name, 1, |i, _, a| {
            let page = shared(i)?;
            let mut html = String::new();
            for n in 0..a.len() {
                html.push_str(&text_arg(i, a, n)?);
            }
            if page.borrow().loading {
                change(&page, |t| {
                    if let Some(body) = t.first_named("body") {
                        for node in t.parse_fragment(&html) {
                            let _ = t.append(body, node);
                        }
                    }
                });
            }
            Ok(Value::Undefined)
        });
    }
    method(i, document, "hasFocus", 0, |_, _, _| Ok(Value::Bool(true)));
}

fn install_class_list(i: &mut Interp, list: &Obj) {
    method(i, list, "add", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let mut names = Vec::new();
        for n in 0..a.len() {
            names.push(text_arg(i, a, n)?);
        }
        change(&page, |t| {
            let mut list = classes(t, id);
            for name in names {
                if !list.contains(&name) {
                    list.push(name);
                }
            }
            set_classes(t, id, &list);
        });
        Ok(Value::Undefined)
    });
    method(i, list, "remove", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let mut names = Vec::new();
        for n in 0..a.len() {
            names.push(text_arg(i, a, n)?);
        }
        change(&page, |t| {
            let mut list = classes(t, id);
            list.retain(|c| !names.contains(c));
            set_classes(t, id, &list);
        });
        Ok(Value::Undefined)
    });
    method(i, list, "toggle", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let name = text_arg(i, a, 0)?;
        let has = read(&page, |t| t.has_class(id, &name));
        let on = if matches!(arg(a, 1), Value::Undefined) { !has } else { truthy(&arg(a, 1)) };
        change(&page, |t| {
            let mut list = classes(t, id);
            list.retain(|c| *c != name);
            if on {
                list.push(name);
            }
            set_classes(t, id, &list);
        });
        Ok(Value::Bool(on))
    });
    method(i, list, "contains", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let name = text_arg(i, a, 0)?;
        Ok(Value::Bool(read(&page, |t| t.has_class(id, &name))))
    });
    method(i, list, "replace", 2, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let old = text_arg(i, a, 0)?;
        let new = text_arg(i, a, 1)?;
        let has = read(&page, |t| t.has_class(id, &old));
        if has {
            change(&page, |t| {
                let list: Vec<String> = classes(t, id).into_iter().map(|c| if c == old { new.clone() } else { c }).collect();
                set_classes(t, id, &list);
            });
        }
        Ok(Value::Bool(has))
    });
    method(i, list, "item", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let n = i.to_number(&arg(a, 0))? as usize;
        Ok(read(&page, |t| classes(t, id).get(n).cloned()).map_or(Value::Null, Value::string))
    });
    property(
        i,
        list,
        "length",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::Number(read(&page, |t| classes(t, id).len()) as f64))
        },
        None,
    );
    for name in ["value", "toString"] {
        let get: Native = |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::string(read(&page, |t| classes(t, id).join(" "))))
        };
        if name == "value" {
            property(i, list, name, get, None);
        } else {
            method(i, list, name, 0, get);
        }
    }
}

fn install_style(i: &mut Interp, style: &Obj) {
    for name in STYLE_PROPERTIES {
        captured_property(
            i,
            style,
            name,
            Value::string(kebab(name)),
            |i, d, this, _| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let key = data_text(d);
                Ok(Value::string(read(&page, |t| styles(t, id).into_iter().find(|(n, _)| *n == key).map(|(_, v)| v).unwrap_or_default())))
            },
            |i, d, this, a| {
                let page = shared(i)?;
                let id = this_node(i, this)?;
                let key = data_text(d);
                let value = if arg(a, 0).is_nullish() { String::new() } else { text_arg(i, a, 0)? };
                change(&page, |t| set_style(t, id, &key, &value));
                Ok(Value::Undefined)
            },
        );
    }
    method(i, style, "setProperty", 2, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let key = text_arg(i, a, 0)?.to_ascii_lowercase();
        let value = if arg(a, 1).is_nullish() { String::new() } else { text_arg(i, a, 1)? };
        change(&page, |t| set_style(t, id, &key, &value));
        Ok(Value::Undefined)
    });
    method(i, style, "removeProperty", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let key = text_arg(i, a, 0)?.to_ascii_lowercase();
        change(&page, |t| set_style(t, id, &key, ""));
        Ok(Value::Undefined)
    });
    method(i, style, "getPropertyValue", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_node(i, this)?;
        let key = text_arg(i, a, 0)?.to_ascii_lowercase();
        Ok(Value::string(read(&page, |t| styles(t, id).into_iter().find(|(n, _)| *n == key).map(|(_, v)| v).unwrap_or_default())))
    });
    property(
        i,
        style,
        "cssText",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            Ok(Value::string(read(&page, |t| t.attribute(id, "style").unwrap_or("").to_string())))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let id = this_node(i, this)?;
            let text = text_arg(i, a, 0)?;
            change(&page, |t| t.set_attribute(id, "style", &text));
            Ok(Value::Undefined)
        }),
    );
}

fn install_event(i: &mut Interp, event: &Obj) {
    method(i, event, "preventDefault", 0, |_, this, _| {
        if let Value::Object(event) = this
            && flag(event, "cancelable")
        {
            event.define("defaultPrevented", Value::Bool(true), true);
        }
        Ok(Value::Undefined)
    });
    method(i, event, "stopPropagation", 0, |_, this, _| {
        if let Value::Object(event) = this {
            event.define("cancelBubble", Value::Bool(true), false);
        }
        Ok(Value::Undefined)
    });
    method(i, event, "stopImmediatePropagation", 0, |_, this, _| {
        if let Value::Object(event) = this {
            event.define("cancelBubble", Value::Bool(true), false);
            event.define("stopImmediate", Value::Bool(true), false);
        }
        Ok(Value::Undefined)
    });
    method(i, event, "initEvent", 3, |i, this, a| {
        if let Value::Object(event) = this {
            let kind = text_arg(i, a, 0)?;
            fill_event(event, &kind, truthy(&arg(a, 1)), truthy(&arg(a, 2)));
        }
        Ok(Value::Undefined)
    });
    // new Event(type, { bubbles, cancelable }), and CustomEvent's detail.
    let make: Native = |i, this, a| {
        let Value::Object(event) = this else { return i.throw("TypeError", "Failed to construct 'Event': use new") };
        let kind = text_arg(i, a, 0)?;
        let options = arg(a, 1);
        let (bubbles, cancelable) = match &options {
            Value::Object(_) => (truthy(&i.get(&options, "bubbles")?), truthy(&i.get(&options, "cancelable")?)),
            _ => (false, false),
        };
        fill_event(event, &kind, bubbles, cancelable);
        if let Value::Object(_) = &options {
            let detail = i.get(&options, "detail")?;
            event.define("detail", if detail.is_nullish() { Value::Null } else { detail }, true);
        }
        Ok(this.clone())
    };
    constructor(i, "Event", event, make);
    let custom = Obj::new(Some(event.clone()), Kind::Plain);
    constructor(i, "CustomEvent", &custom, make);
}

fn install_storage(i: &mut Interp, storage: &Obj) {
    fn store(i: &Interp, this: &Value) -> Thrown<usize> {
        Ok(this_node(i, this)?.min(1))
    }
    method(i, storage, "getItem", 1, |i, this, a| {
        let page = shared(i)?;
        let which = store(i, this)?;
        let key = text_arg(i, a, 0)?;
        Ok(page.borrow().storage[which].iter().find(|(k, _)| *k == key).map_or(Value::Null, |(_, v)| Value::string(v.clone())))
    });
    method(i, storage, "setItem", 2, |i, this, a| {
        let page = shared(i)?;
        let which = store(i, this)?;
        let key = text_arg(i, a, 0)?;
        let value = text_arg(i, a, 1)?;
        let mut p = page.borrow_mut();
        let list = &mut p.storage[which];
        match list.iter().position(|(k, _)| *k == key) {
            Some(at) => list[at].1 = value,
            None if list.len() < 1000 => list.push((key, value)),
            None => return Err(i.error("Error", "the storage is full")),
        }
        Ok(Value::Undefined)
    });
    method(i, storage, "removeItem", 1, |i, this, a| {
        let page = shared(i)?;
        let which = store(i, this)?;
        let key = text_arg(i, a, 0)?;
        page.borrow_mut().storage[which].retain(|(k, _)| *k != key);
        Ok(Value::Undefined)
    });
    method(i, storage, "clear", 0, |i, this, _| {
        let page = shared(i)?;
        let which = store(i, this)?;
        page.borrow_mut().storage[which].clear();
        Ok(Value::Undefined)
    });
    method(i, storage, "key", 1, |i, this, a| {
        let page = shared(i)?;
        let which = store(i, this)?;
        let n = i.to_number(&arg(a, 0))? as usize;
        Ok(page.borrow().storage[which].get(n).map_or(Value::Null, |(k, _)| Value::string(k.clone())))
    });
    property(
        i,
        storage,
        "length",
        |i, this, _| {
            let page = shared(i)?;
            let which = store(i, this)?;
            Ok(Value::Number(page.borrow().storage[which].len() as f64))
        },
        None,
    );
}

/// The location object's parts, from the page's address.
fn location_part(url: &str, part: &str) -> String {
    let Some(parsed) = Url::parse(url) else { return String::new() };
    let (path, query) = parsed.path.split_once('?').map_or((parsed.path.as_str(), ""), |(p, q)| (p, q));
    match part {
        "href" => url.to_string(),
        "protocol" => format!("{}:", parsed.scheme),
        "host" => parsed.authority.clone(),
        "hostname" => parsed.host().to_string(),
        "port" => parsed.authority.split_once(':').map(|(_, p)| p.to_string()).unwrap_or_default(),
        "pathname" => path.to_string(),
        "search" if !query.is_empty() => format!("?{query}"),
        "origin" => format!("{}://{}", parsed.scheme, parsed.authority),
        _ => String::new(),
    }
}

fn install_window(i: &mut Interp, page: &Shared, storage: &Obj) {
    let global = i.global.clone();
    let window = Value::Object(global.clone());
    for name in ["window", "self", "top", "parent", "frames"] {
        global.define(name, window.clone(), false);
    }
    global.define("document", wrap(page, DOCUMENT), false);
    method(i, &global, "addEventListener", 2, add_listener);
    method(i, &global, "removeEventListener", 2, remove_listener);
    method(i, &global, "dispatchEvent", 1, dispatch_event);

    // location
    let location = i.object();
    for part in ["href", "protocol", "host", "hostname", "port", "pathname", "search", "hash", "origin"] {
        captured_property(
            i,
            &location,
            part,
            Value::str(part),
            |i, d, _, _| {
                let page = shared(i)?;
                let url = page.borrow().url.clone();
                Ok(Value::string(location_part(&url, &data_text(d))))
            },
            |i, d, _, a| {
                // Setting the address goes there.
                if data_text(d) == "href" {
                    let page = shared(i)?;
                    let target = text_arg(i, a, 0)?;
                    let mut p = page.borrow_mut();
                    p.navigate = resolve(&p.url, &target);
                }
                Ok(Value::Undefined)
            },
        );
    }
    for name in ["assign", "replace"] {
        method(i, &location, name, 1, |i, _, a| {
            let page = shared(i)?;
            let target = text_arg(i, a, 0)?;
            let mut p = page.borrow_mut();
            p.navigate = resolve(&p.url, &target);
            Ok(Value::Undefined)
        });
    }
    method(i, &location, "reload", 0, |i, _, _| {
        let page = shared(i)?;
        let mut p = page.borrow_mut();
        p.navigate = Some(p.url.clone());
        Ok(Value::Undefined)
    });
    method(i, &location, "toString", 0, |i, _, _| {
        let page = shared(i)?;
        Ok(Value::string(page.borrow().url.clone()))
    });
    global.define("location", Value::Object(location), false);

    // navigator
    let navigator = i.object();
    navigator.define("userAgent", Value::str("Mozilla/5.0 (Genesis OS) Browser/0.3"), true);
    navigator.define("language", Value::str("en-US"), true);
    navigator.define("languages", i.array(vec![Value::str("en-US"), Value::str("en")]), true);
    navigator.define("platform", Value::str("Genesis"), true);
    navigator.define("vendor", Value::str(""), true);
    navigator.define("onLine", Value::Bool(true), true);
    navigator.define("cookieEnabled", Value::Bool(false), true);
    global.define("navigator", Value::Object(navigator), false);

    // Storage: kept while the page is open.
    global.define("localStorage", Value::Object(Obj::new(Some(storage.clone()), Kind::Host(0))), false);
    global.define("sessionStorage", Value::Object(Obj::new(Some(storage.clone()), Kind::Host(1))), false);

    // Dialogs: alert shows in the status bar; nothing is asked.
    method(i, &global, "alert", 1, |i, _, a| {
        let page = shared(i)?;
        let text = if a.is_empty() { String::new() } else { text_arg(i, a, 0)? };
        let mut p = page.borrow_mut();
        p.log(&format!("alert: {text}"));
        p.alerts.push(text);
        Ok(Value::Undefined)
    });
    method(i, &global, "confirm", 1, |i, _, a| {
        let page = shared(i)?;
        let text = text_arg(i, a, 0)?;
        page.borrow_mut().log(&format!("confirm (answered no): {text}"));
        Ok(Value::Bool(false))
    });
    method(i, &global, "prompt", 1, |i, _, a| {
        let page = shared(i)?;
        let text = text_arg(i, a, 0)?;
        page.borrow_mut().log(&format!("prompt (not answered): {text}"));
        Ok(Value::Null)
    });

    // Animation frames come as timers, about 60 a second.
    method(i, &global, "requestAnimationFrame", 1, |i, _, a| {
        let set_timeout = i.get(&Value::Object(i.global.clone()), "setTimeout")?;
        i.call(&set_timeout, Value::Undefined, vec![arg(a, 0), Value::Number(16.0)])
    });
    method(i, &global, "cancelAnimationFrame", 1, |i, _, a| {
        let clear = i.get(&Value::Object(i.global.clone()), "clearTimeout")?;
        i.call(&clear, Value::Undefined, vec![arg(a, 0)])
    });
    method(i, &global, "getComputedStyle", 1, |i, _, a| i.get(&arg(a, 0), "style"));
    method(i, &global, "matchMedia", 1, |i, _, a| {
        let query = text_arg(i, a, 0)?;
        let list = i.object();
        list.define("matches", Value::Bool(false), true);
        list.define("media", Value::string(query), true);
        for name in ["addListener", "removeListener", "addEventListener", "removeEventListener"] {
            method(i, &list, name, 1, |_, _, _| Ok(Value::Undefined));
        }
        Ok(Value::Object(list))
    });
    for name in ["scrollTo", "scrollBy", "scroll", "focus", "blur", "print", "close", "stop"] {
        method(i, &global, name, 0, |_, _, _| Ok(Value::Undefined));
    }
    for name in ["scrollX", "scrollY", "pageXOffset", "pageYOffset", "screenX", "screenY"] {
        global.define(name, Value::Number(0.0), false);
    }
    global.define("devicePixelRatio", Value::Number(1.0), false);
    for (name, height) in [("innerWidth", false), ("outerWidth", false), ("innerHeight", true), ("outerHeight", true)] {
        let get: Native = if height {
            |i, _, _| Ok(Value::Number(shared(i)?.borrow().size.1 as f64))
        } else {
            |i, _, _| Ok(Value::Number(shared(i)?.borrow().size.0 as f64))
        };
        property(i, &global, name, get, None);
    }

    // history: one page, which doesn't change.
    let history = i.object();
    history.define("length", Value::Number(1.0), true);
    history.define("state", Value::Null, true);
    for name in ["pushState", "replaceState", "back", "forward", "go"] {
        method(i, &history, name, 0, |_, _, _| Ok(Value::Undefined));
    }
    global.define("history", Value::Object(history), false);

    let performance = i.object();
    method(i, &performance, "now", 0, |i, _, _| Ok(Value::Number(i.queue.time)));
    performance.define("timeOrigin", Value::Number(0.0), false);
    // No timeline is kept: its lists are empty, and marks are dropped.
    for name in ["getEntries", "getEntriesByType", "getEntriesByName"] {
        method(i, &performance, name, 0, |i, _, _| Ok(i.array(Vec::new())));
    }
    for name in ["mark", "measure", "clearMarks", "clearMeasures", "clearResourceTimings", "setResourceTimingBufferSize"] {
        method(i, &performance, name, 0, |_, _, _| Ok(Value::Undefined));
    }
    global.define("performance", Value::Object(performance), false);

    // crypto: random values and UUIDs (no `subtle`: scripts check for it).
    let crypto = i.object();
    method(i, &crypto, "getRandomValues", 1, |i, _, a| {
        let target = arg(a, 0);
        let page = shared(i)?;
        let mut fallback = |bytes: &mut [u8]| {
            for byte in bytes {
                *byte = 0;
            }
        };
        let filled = {
            let mut p = page.borrow_mut();
            match p.random.as_mut() {
                Some(random) => i.fill_typed(&target, &mut **random),
                None => i.fill_typed(&target, &mut fallback),
            }
        };
        match filled {
            Some(len) if len <= 65_536 => Ok(target),
            Some(_) => i.throw("QuotaExceededError", "Failed to execute 'getRandomValues': the array is over 65536 bytes."),
            None => i.throw("TypeError", "Failed to execute 'getRandomValues': the array isn't an integer typed array."),
        }
    });
    method(i, &crypto, "randomUUID", 0, |i, _, _| {
        let page = shared(i)?;
        let mut bytes = [0u8; 16];
        match page.borrow_mut().random.as_mut() {
            Some(random) => random(&mut bytes),
            None => {
                for byte in &mut bytes {
                    *byte = (i.next_random() * 256.0) as u8;
                }
            }
        }
        // Version 4, variant 10xx.
        bytes[6] = bytes[6] & 0x0F | 0x40;
        bytes[8] = bytes[8] & 0x3F | 0x80;
        let hex: String = bytes.iter().map(|b| alloc::format!("{b:02x}")).collect();
        let uuid = alloc::format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]);
        Ok(Value::String(uuid.as_str().into()))
    });
    global.define("crypto", Value::Object(crypto), false);

    method(i, &global, "btoa", 1, |i, _, a| {
        let text = text_arg(i, a, 0)?;
        if text.chars().any(|c| c as u32 > 255) {
            return i.throw("Error", "The string to be encoded contains characters outside of the Latin1 range.");
        }
        let bytes: Vec<u8> = text.chars().map(|c| c as u8).collect();
        Ok(Value::string(base64_encode(&bytes)))
    });
    method(i, &global, "atob", 1, |i, _, a| {
        let text = text_arg(i, a, 0)?;
        match base64_decode(&text) {
            Some(bytes) => Ok(Value::string(bytes.iter().map(|&b| b as char).collect())),
            None => i.throw("Error", "The string to be decoded is not correctly encoded."),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom;

    fn page(html: &str) -> Scripts {
        let mut scripts = Scripts::new(dom::parse(html), "https://example.com/dir/page.html?x=1");
        scripts.run_page(&mut |url| (url == "https://example.com/dir/app.js").then(|| String::from("window.fromFile = 'loaded';")));
        scripts
    }

    fn eval(scripts: &mut Scripts, code: &str) -> String {
        let value = scripts.interp.run(code).unwrap_or_else(|e| panic!("{code}: {e}"));
        scripts.interp.display(&value)
    }

    fn body(scripts: &Scripts) -> String {
        let page = scripts.page.borrow();
        let body = page.tree.first_named("body").unwrap();
        page.tree.inner_html(body)
    }

    #[test]
    fn scripts_change_the_page() {
        let mut s = page(
            "<p id=greeting>Hello</p><ul></ul>\
             <script>
               document.getElementById('greeting').textContent = 'Hi, ' + document.title;
               const list = document.querySelector('ul');
               for (const word of ['one', 'two']) {
                 const li = document.createElement('li');
                 li.className = 'item';
                 li.append(word);
                 list.appendChild(li);
               }
             </script><title>Test</title>",
        );
        assert!(s.page.borrow().console.is_empty(), "{:?}", s.page.borrow().console);
        assert!(s.take_changed());
        assert!(body(&s).starts_with("<p id=\"greeting\">Hi, Test</p><ul><li class=\"item\">one</li><li class=\"item\">two</li></ul>"), "{}", body(&s));
        assert_eq!(eval(&mut s, "document.querySelectorAll('li.item').length"), "2");
        assert_eq!(eval(&mut s, "document.querySelector('ul').innerHTML"), "<li class=\"item\">one</li><li class=\"item\">two</li>");
        eval(&mut s, "document.querySelector('ul').innerHTML = '<li>three & <b>four</b></li>'");
        assert_eq!(eval(&mut s, "document.querySelector('li b').textContent"), "four");
        assert_eq!(eval(&mut s, "document.body.children[1].tagName"), "UL");
        // The same element is the same object.
        assert_eq!(eval(&mut s, "document.getElementById('greeting') === document.body.firstElementChild"), "true");
        assert_eq!(eval(&mut s, "document.getElementById('greeting') instanceof HTMLElement"), "true");
        // Classes, styles, attributes, data-.
        eval(&mut s, "const p = document.getElementById('greeting'); p.classList.add('big', 'red'); p.classList.toggle('red'); p.style.display = 'none'; p.style.backgroundColor = 'blue'; p.setAttribute('data-user-id', '7')");
        assert_eq!(eval(&mut s, "p.className + '|' + p.getAttribute('style') + '|' + p.dataset.userId + '|' + p.hidden"), "big|display: none; background-color: blue;|7|false");
        let shown = crate::html::document_of(&s.page.borrow().tree);
        assert!(!shown.blocks.iter().any(|b| b.text().contains("Hi")), "a hidden element isn't shown");
        assert_eq!(eval(&mut s, "p.style.display"), "none");
        eval(&mut s, "p.style.display = ''; p.remove()");
        assert_eq!(eval(&mut s, "document.getElementById('greeting')"), "null");
        assert_eq!(eval(&mut s, "p.isConnected"), "false");
    }

    #[test]
    fn events_bubble_and_can_be_prevented() {
        let mut s = page(
            "<div id=outer><a id=link href='/next'>Go <b id=inner>now</b></a></div>\
             <button id=b onclick=\"this.textContent = 'Clicked ' + event.type\">Press</button>\
             <script>
               var log = [];
               document.getElementById('outer').addEventListener('click', e => log.push('outer:' + e.target.id));
               document.getElementById('link').addEventListener('click', function (e) { log.push('link:' + this.id); e.preventDefault(); });
               document.addEventListener('click', e => log.push('document'), true);
               window.addEventListener('load', () => log.push('loaded'));
               document.addEventListener('DOMContentLoaded', () => log.push('ready'));
             </script>",
        );
        assert_eq!(eval(&mut s, "log.join()"), "ready,loaded");
        let inner = s.page.borrow().tree.by_id(DOCUMENT, "inner").unwrap();
        // The link's listener prevents following it.
        assert!(!s.fire(inner, "click"));
        assert_eq!(eval(&mut s, "log.join()"), "ready,loaded,document,link:link,outer:inner");
        let button = s.page.borrow().tree.by_id(DOCUMENT, "b").unwrap();
        assert!(s.fire(button, "click"));
        assert_eq!(eval(&mut s, "document.getElementById('b').textContent"), "Clicked click");
        // stopPropagation, once, removeEventListener, and onclick set by a script.
        eval(&mut s, "log = []; const outer = document.getElementById('outer'); const f = () => log.push('f'); outer.addEventListener('click', f); outer.removeEventListener('click', f); \
                      outer.addEventListener('click', () => log.push('once'), { once: true }); document.getElementById('inner').onclick = e => { log.push('inner'); e.stopPropagation(); }");
        s.fire(inner, "click");
        s.fire(inner, "click");
        assert_eq!(eval(&mut s, "log.join()"), "document,inner,document,inner");
        // An event a script makes.
        assert_eq!(eval(&mut s, "let got; outer.addEventListener('ping', e => got = e.detail); outer.dispatchEvent(new CustomEvent('ping', { detail: 42 })); got"), "42");
    }

    #[test]
    fn window_location_timers_and_storage() {
        let mut s = page("<script src=app.js></script><script>var t = 0; setTimeout(() => { t = 1; document.title = 'later'; }, 500); localStorage.setItem('k', 'v');</script><script src=missing.js></script>");
        assert_eq!(eval(&mut s, "fromFile"), "loaded");
        assert!(s.page.borrow().console.iter().any(|l| l.contains("Couldn't load script https://example.com/dir/missing.js")));
        assert_eq!(eval(&mut s, "location.hostname + location.pathname + location.search"), "example.com/dir/page.html?x=1");
        assert_eq!(eval(&mut s, "localStorage.getItem('k') + localStorage.length"), "v1");
        // Timers wait for their time.
        assert_eq!(eval(&mut s, "t"), "0");
        assert_eq!(s.tick(100.0), Some(500.0));
        assert_eq!(eval(&mut s, "t"), "0");
        assert_eq!(s.tick(600.0), None);
        assert_eq!(eval(&mut s, "t + document.title"), "1later");
        // Going elsewhere.
        eval(&mut s, "location.href = '../other?q=2'");
        assert_eq!(s.take_navigation().as_deref(), Some("https://example.com/other?q=2"));
        assert_eq!(eval(&mut s, "btoa('Hi!') + atob('SGkh')"), "SGkhHi!");
        // Errors go to the console, and the page carries on.
        s.run_code("document.querySelector('[')");
        assert!(s.page.borrow().console.last().unwrap().contains("not a valid selector"));
        s.run_code("alert('hello')");
        assert_eq!(s.take_alerts(), ["hello"]);
    }

    #[test]
    fn runaway_scripts_stop() {
        let s = page("<script>while (true) {}</script><p>still here</p>");
        assert!(s.page.borrow().console.iter().any(|l| l.contains("too long")), "{:?}", s.page.borrow().console);
    }
}

#[cfg(test)]
mod platform_gaps {
    use super::*;

    #[test]
    fn names_pages_check_for() {
        let mut scripts = Scripts::new(crate::dom::parse("<p>x</p><p>x</p><p>y</p>"), "https://example.com/");
        scripts.run_page(&mut |_| None);
        let check = "[ShadowRoot, SVGElement, HTMLInputElement, HTMLFormElement, DocumentFragment, DOMException, MutationObserver, \
            PerformanceObserver, File, Window, KeyboardEvent, MouseEvent, PointerEvent, FocusEvent, InputEvent].every(f => typeof f === 'function') \
            && !(document.body instanceof ShadowRoot) && document.body instanceof Node && new KeyboardEvent('keydown') instanceof Event \
            && new DOMException('no', 'NotFoundError').name === 'NotFoundError' && performance.timing.navigationStart === 0 \
            && document.body.children[0].isEqualNode(document.body.children[1]) && !document.body.children[0].isEqualNode(document.body.children[2])             && document.body.children[0].compareDocumentPosition(document.body.children[2]) === 4             && document.body.children[2].compareDocumentPosition(document.body.children[0]) === 2             && document.body.compareDocumentPosition(document.body.children[1]) === 20             && document.body.children[1].compareDocumentPosition(document.body) === 10";
        let value = scripts.interp.run(check).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(scripts.interp.display(&value), "true");
    }
}
