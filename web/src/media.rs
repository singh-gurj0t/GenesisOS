//! `<video>`, `<audio>` and Media Source Extensions for pages' scripts:
//! `HTMLMediaElement` (and `HTMLVideoElement`, `HTMLAudioElement`, `new
//! Audio()`), `MediaSource`, `SourceBuffer`, `SourceBufferList`,
//! `TimeRanges`, `MediaError`, `URL.createObjectURL` for a MediaSource, and
//! the fullscreen API, on top of `genesis-media`'s model (one per page,
//! [`MediaHost::media`]).
//!
//! Elements join the model when a script first has their object or when
//! the page's tree has them; their attributes (`src`, `<source>`s,
//! `autoplay`, `loop`, `muted`, `controls`, `preload`) are followed as the
//! tree changes. After each script, event or timer, [`pump`] runs the
//! model's parallel work and fires what it queued — events at elements,
//! MediaSources and SourceBuffers, `play()` promises settled — in order.
//!
//! Decoding and drawing are the browser's: it reads the model's track
//! buffers (`MediaHost::media`), fetches what [`MediaHost::fetches`] asks
//! for and feeds it in, and moves the playback clock.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use genesis_js::interp::{Interp, Thrown};
use genesis_js::value::{Kind, Obj, Value};
use genesis_media::{
    AppendMode, BufferId, DomError, ElementId, ElementKind, EndOfStreamError, Event, Media, NetworkState, Preload, ReadyState, SourceId, Src, Target,
    Task, Time, TimeRanges,
};

use crate::dom::{DOCUMENT, NodeId, Tree};
use crate::fetch::{fire_on, hidden, install_listeners, this_object};
use crate::network::dom_exception;
use crate::script::{Page, Scripts, Shared, arg, constructor, method, node_of, property, resolve, shared, text_arg, wrap};

/// What the browser should do for an element's resource.
#[derive(Clone, Debug, PartialEq)]
pub enum Fetch {
    /// Fetch `url` and hand its bytes to `Media::feed` with `generation`.
    Start { element: ElementId, url: String, generation: u32 },
    /// Stop fetching for the element.
    Cancel(ElementId),
}

/// The attributes last seen on an element.
#[derive(Clone, Default, PartialEq)]
struct Seen {
    src: Option<String>,
    autoplay: bool,
    looping: bool,
    controls: bool,
    preload: Option<String>,
    connected: bool,
}

struct Protos {
    #[allow(dead_code)]
    media: Obj,
    video: Obj,
    audio: Obj,
    source: Obj,
    buffer: Obj,
    list: Obj,
    ranges: Obj,
    error: Obj,
}

/// A page's media: the model, and what links it to the page's objects.
pub struct MediaHost {
    pub media: Media,
    /// Each media element's node and model handle, both ways.
    elements: BTreeMap<NodeId, ElementId>,
    nodes: BTreeMap<u32, NodeId>,
    seen: BTreeMap<NodeId, Seen>,
    /// A MediaSource set as `srcObject`, by element.
    objects: BTreeMap<NodeId, SourceId>,
    sources: BTreeMap<u32, Obj>,
    buffers: BTreeMap<u32, Obj>,
    /// Each MediaSource's `sourceBuffers` and `activeSourceBuffers`.
    lists: BTreeMap<u32, (Obj, Obj)>,
    /// `blob:` addresses made for MediaSources.
    blobs: Vec<(String, SourceId)>,
    next_blob: u64,
    /// `play()`'s promises, by the model's number for them.
    promises: BTreeMap<u32, Obj>,
    protos: Option<Protos>,
    /// The tree generation last looked at.
    scanned: u64,
    /// What the browser should fetch or stop fetching.
    pub fetches: Vec<Fetch>,
    /// The element shown full screen, and whether that changed.
    pub fullscreen: Option<NodeId>,
    fullscreen_changed: bool,
}

impl Default for MediaHost {
    fn default() -> MediaHost {
        let mut media = Media::new();
        // Genesis decodes AV1 too (`genesis-av1`).
        media.support.av1 = true;
        MediaHost {
            media,
            elements: BTreeMap::new(),
            nodes: BTreeMap::new(),
            seen: BTreeMap::new(),
            objects: BTreeMap::new(),
            sources: BTreeMap::new(),
            buffers: BTreeMap::new(),
            lists: BTreeMap::new(),
            blobs: Vec::new(),
            next_blob: 1,
            promises: BTreeMap::new(),
            protos: None,
            scanned: u64::MAX,
            fetches: Vec::new(),
            fullscreen: None,
            fullscreen_changed: false,
        }
    }
}

impl MediaHost {
    /// The element's model handle, if it's a media element in the model.
    pub fn element(&self, node: NodeId) -> Option<ElementId> {
        self.elements.get(&node).copied()
    }

    /// The node of a model element.
    pub fn node(&self, element: ElementId) -> Option<NodeId> {
        self.nodes.get(&element.0).copied()
    }

    /// Every media element: (node, handle).
    pub fn all(&self) -> Vec<(NodeId, ElementId)> {
        self.elements.iter().map(|(&n, &e)| (n, e)).collect()
    }

    fn register(&mut self, tree: &Tree, node: NodeId) -> Option<ElementId> {
        if let Some(&e) = self.elements.get(&node) {
            return Some(e);
        }
        let kind = match tree.name(node)? {
            "video" => ElementKind::Video,
            "audio" => ElementKind::Audio,
            _ => return None,
        };
        let e = self.media.create_element(kind);
        // The `muted` content attribute mutes it from the start.
        self.media.set_default_muted(e, tree.attribute(node, "muted").is_some());
        self.elements.insert(node, e);
        self.nodes.insert(e.0, node);
        Some(e)
    }
}

/// The prototype for a node's object if it's a media element (and the
/// element joins the model).
pub(crate) fn proto_for(page: &mut Page, node: NodeId) -> Option<Obj> {
    let name = page.tree.name(node)?;
    if !matches!(name, "video" | "audio") {
        return None;
    }
    let video = name == "video";
    let Page { tree, media, .. } = page;
    media.register(tree, node);
    let protos = media.protos.as_ref()?;
    Some(if video { protos.video.clone() } else { protos.audio.clone() })
}

fn dom_error(i: &Interp, e: DomError) -> Value {
    let (code, message) = match e {
        DomError::InvalidState => (11, "The object is in an invalid state."),
        DomError::NotSupported => (9, "The operation is not supported."),
        DomError::QuotaExceeded => (22, "The SourceBuffer is full, and cannot free space to append additional buffers."),
        DomError::NotFound => (8, "The object can not be found here."),
        DomError::IndexSize => (1, "The index is not in the allowed range."),
        DomError::Abort => (20, "The play() request was interrupted."),
        DomError::NotAllowed => (0, "play() failed because the user didn't interact with the document first."),
        DomError::Type => return i.error("TypeError", "The value provided is not valid."),
    };
    dom_exception(i, e.name(), message, code)
}

fn check<T>(i: &Interp, r: genesis_media::Result<T>) -> Thrown<T> {
    r.map_err(|e| dom_error(i, e))
}

/// The page's media element for a script's `this`.
fn this_element(i: &Interp, page: &Shared, this: &Value) -> Thrown<(NodeId, ElementId)> {
    let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
    let mut p = page.borrow_mut();
    let Page { tree, media, .. } = &mut *p;
    let e = media.register(tree, node).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
    Ok((node, e))
}

fn number_arg(i: &mut Interp, args: &[Value], n: usize) -> Thrown<f64> {
    let v = arg(args, n);
    i.to_number(&v)
}

fn handle(object: &Obj, key: &str) -> Option<u32> {
    match hidden(object, key) {
        Value::Number(n) => Some(n as u32),
        _ => None,
    }
}

fn this_source(i: &Interp, this: &Value) -> Thrown<SourceId> {
    let o = this_object(i, this)?;
    handle(&o, "@@mediasource").map(SourceId).ok_or_else(|| i.error("TypeError", "Illegal invocation"))
}

fn this_buffer(i: &Interp, this: &Value) -> Thrown<BufferId> {
    let o = this_object(i, this)?;
    handle(&o, "@@sourcebuffer").map(BufferId).ok_or_else(|| i.error("TypeError", "Illegal invocation"))
}

/// A `TimeRanges` object for `ranges`.
fn time_ranges(page: &Shared, ranges: &TimeRanges) -> Value {
    let proto = page.borrow().media.protos.as_ref().map(|p| p.ranges.clone());
    let o = Obj::new(proto, Kind::Plain);
    let flat: Vec<Value> = ranges.to_secs().into_iter().flat_map(|(s, e)| [Value::Number(s), Value::Number(e)]).collect();
    o.define("@@ranges", Value::Number(flat.len() as f64 / 2.0), false);
    for (n, v) in flat.into_iter().enumerate() {
        o.define(&format!("@@{n}"), v, false);
    }
    Value::Object(o)
}

fn media_error(page: &Shared, element: ElementId) -> Value {
    let p = page.borrow();
    let Some(e) = p.media.media.error(element) else { return Value::Null };
    let proto = p.media.protos.as_ref().map(|p| p.error.clone());
    let o = Obj::new(proto, Kind::Plain);
    o.define("code", Value::Number(e.code as u8 as f64), true);
    o.define("message", Value::string(e.message.clone()), true);
    Value::Object(o)
}

/// Sets up the page's media: prototypes, constructors, `URL`'s blob
/// addresses, fullscreen.
pub(crate) fn install(i: &mut Interp, page: &Shared) {
    let global = Value::Object(i.global.clone());
    let element_proto = match i.get(&global, "Element").and_then(|c| i.get(&c, "prototype")) {
        Ok(Value::Object(o)) => o,
        _ => return,
    };
    let object = i.protos.object.clone();
    let media = Obj::new(Some(element_proto.clone()), Kind::Plain);
    let video = Obj::new(Some(media.clone()), Kind::Plain);
    let audio = Obj::new(Some(media.clone()), Kind::Plain);
    let source = Obj::new(Some(object.clone()), Kind::Plain);
    let buffer = Obj::new(Some(object.clone()), Kind::Plain);
    let list = Obj::new(Some(object.clone()), Kind::Plain);
    let ranges = Obj::new(Some(object.clone()), Kind::Plain);
    let error = Obj::new(Some(object.clone()), Kind::Plain);
    install_element(i, &media);
    install_video(i, &video);
    install_source(i, &source);
    install_buffer(i, &buffer);
    install_listeners(i, &source);
    install_listeners(i, &buffer);
    install_listeners(i, &list);
    install_ranges(i, &ranges);
    for (n, name) in ["MEDIA_ERR_ABORTED", "MEDIA_ERR_NETWORK", "MEDIA_ERR_DECODE", "MEDIA_ERR_SRC_NOT_SUPPORTED"].iter().enumerate() {
        error.define(name, Value::Number(n as f64 + 1.0), false);
    }
    constructor(i, "HTMLMediaElement", &media, illegal);
    constructor(i, "HTMLVideoElement", &video, illegal);
    constructor(i, "HTMLAudioElement", &audio, illegal);
    constructor(i, "Audio", &audio, new_audio);
    constructor(i, "MediaSource", &source, new_media_source);
    constructor(i, "SourceBuffer", &buffer, illegal);
    constructor(i, "SourceBufferList", &list, illegal);
    constructor(i, "TimeRanges", &ranges, illegal);
    constructor(i, "MediaError", &error, illegal);
    for name in ["HTMLMediaElement", "MediaError"] {
        if let Ok(Value::Object(c)) = i.get(&global, name) {
            let consts: &[(&str, f64)] = if name == "MediaError" {
                &[("MEDIA_ERR_ABORTED", 1.0), ("MEDIA_ERR_NETWORK", 2.0), ("MEDIA_ERR_DECODE", 3.0), ("MEDIA_ERR_SRC_NOT_SUPPORTED", 4.0)]
            } else {
                &[
                    ("NETWORK_EMPTY", 0.0),
                    ("NETWORK_IDLE", 1.0),
                    ("NETWORK_LOADING", 2.0),
                    ("NETWORK_NO_SOURCE", 3.0),
                    ("HAVE_NOTHING", 0.0),
                    ("HAVE_METADATA", 1.0),
                    ("HAVE_CURRENT_DATA", 2.0),
                    ("HAVE_FUTURE_DATA", 3.0),
                    ("HAVE_ENOUGH_DATA", 4.0),
                ]
            };
            for &(k, v) in consts {
                c.define(k, Value::Number(v), false);
                if name == "HTMLMediaElement" {
                    media.define(k, Value::Number(v), false);
                }
            }
        }
    }
    // MediaSource.isTypeSupported(type).
    if let Ok(Value::Object(c)) = i.get(&global, "MediaSource") {
        let f = i.native("isTypeSupported", 1, |i, _, a| {
            let page = shared(i)?;
            let t = text_arg(i, a, 0)?;
            Ok(Value::Bool(page.borrow().media.media.is_type_supported(&t)))
        });
        c.define("isTypeSupported", Value::Object(f), false);
        c.define("canConstructInDedicatedWorker", Value::Bool(false), false);
    }
    // URL.createObjectURL(mediaSource) and revokeObjectURL.
    if let Ok(Value::Object(url)) = i.get(&global, "URL") {
        let previous = url.borrow().own("createObjectURL").is_some();
        let create = i.native("createObjectURL", 1, |i, _, a| {
            let page = shared(i)?;
            let Value::Object(o) = arg(a, 0) else { return i.throw("TypeError", "createObjectURL takes a Blob or MediaSource") };
            let Some(s) = handle(&o, "@@mediasource") else {
                return i.throw("TypeError", "Browser makes object addresses for MediaSources only");
            };
            let mut p = page.borrow_mut();
            let origin = crate::url::Url::parse(&p.url).map_or(String::from("null"), |u| format!("{}://{}", u.scheme, u.authority));
            let n = p.media.next_blob;
            p.media.next_blob += 1;
            let address = format!("blob:{origin}/{:08x}-0000-4000-8000-{:012x}", n as u32, n);
            p.media.blobs.push((address.clone(), SourceId(s)));
            Ok(Value::string(address))
        });
        if !previous {
            url.define("createObjectURL", Value::Object(create), false);
        }
        let revoke = i.native("revokeObjectURL", 1, |i, _, a| {
            let page = shared(i)?;
            let address = text_arg(i, a, 0)?;
            page.borrow_mut().media.blobs.retain(|(b, _)| *b != address);
            Ok(Value::Undefined)
        });
        url.define("revokeObjectURL", Value::Object(revoke), false);
    }
    // Fullscreen: any element can ask; the browser shows its video.
    method(i, &element_proto, "requestFullscreen", 0, |i, this, _| {
        let page = shared(i)?;
        let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
        let promise = i.new_promise();
        {
            let mut p = page.borrow_mut();
            if p.media.fullscreen != Some(node) {
                p.media.fullscreen = Some(node);
                p.media.fullscreen_changed = true;
            }
        }
        i.resolve_promise(&promise, Value::Undefined);
        Ok(Value::Object(promise))
    });
    element_proto.define("webkitRequestFullscreen", i.get(&Value::Object(element_proto.clone()), "requestFullscreen").unwrap_or(Value::Undefined), false);
    if let Ok(Value::Object(document)) = i.get(&global, "document") {
        let proto = document.borrow().proto.clone();
        if let Some(doc_proto) = proto {
            property(
                i,
                &doc_proto,
                "fullscreenElement",
                |i, _, _| {
                    let page = shared(i)?;
                    let node = page.borrow().media.fullscreen;
                    Ok(node.map_or(Value::Null, |n| wrap(&page, n)))
                },
                None,
            );
            property(i, &doc_proto, "fullscreenEnabled", |_, _, _| Ok(Value::Bool(true)), None);
            property(
                i,
                &doc_proto,
                "fullscreen",
                |i, _, _| {
                    let page = shared(i)?;
                    Ok(Value::Bool(page.borrow().media.fullscreen.is_some()))
                },
                None,
            );
            method(i, &doc_proto, "exitFullscreen", 0, |i, _, _| {
                let page = shared(i)?;
                exit_fullscreen(&page);
                let promise = i.new_promise();
                i.resolve_promise(&promise, Value::Undefined);
                Ok(Value::Object(promise))
            });
            doc_proto.define("webkitExitFullscreen", i.get(&Value::Object(doc_proto.clone()), "exitFullscreen").unwrap_or(Value::Undefined), false);
        }
    }
    page.borrow_mut().media.protos = Some(Protos { media, video, audio, source, buffer, list, ranges, error });
}

/// Leaves full screen (Esc, or the page asking).
pub fn exit_fullscreen(page: &Shared) {
    let mut p = page.borrow_mut();
    if p.media.fullscreen.take().is_some() {
        p.media.fullscreen_changed = true;
    }
}

fn illegal(i: &mut Interp, _: &Value, _: &[Value]) -> Thrown<Value> {
    i.throw("TypeError", "Illegal constructor")
}

/// `new Audio(src)`: an `<audio>` with `preload="auto"`.
fn new_audio(i: &mut Interp, _: &Value, a: &[Value]) -> Thrown<Value> {
    let page = shared(i)?;
    let src = arg(a, 0);
    let src = if src.is_nullish() { None } else { Some(i.to_string(&src)?.to_string()) };
    let node = {
        let mut p = page.borrow_mut();
        let Some(node) = p.tree.create_element("audio") else { return i.throw("RangeError", "the page has as many elements as it may") };
        p.tree.set_attribute(node, "preload", "auto");
        if let Some(src) = &src {
            p.tree.set_attribute(node, "src", src);
        }
        node
    };
    let value = wrap(&page, node);
    sync(&page);
    Ok(value)
}

fn new_media_source(i: &mut Interp, _: &Value, _: &[Value]) -> Thrown<Value> {
    let page = shared(i)?;
    let mut p = page.borrow_mut();
    let s = p.media.media.create_source();
    let proto = p.media.protos.as_ref().map(|p| p.source.clone());
    let list_proto = p.media.protos.as_ref().map(|p| p.list.clone());
    let o = Obj::new(proto, Kind::Plain);
    o.define("@@mediasource", Value::Number(s.0 as f64), false);
    let all = Obj::new(list_proto.clone(), Kind::Plain);
    let active = Obj::new(list_proto, Kind::Plain);
    all.define("length", Value::Number(0.0), false);
    active.define("length", Value::Number(0.0), false);
    p.media.sources.insert(s.0, o.clone());
    p.media.lists.insert(s.0, (all, active));
    Ok(Value::Object(o))
}

// The media element.

macro_rules! getter {
    ($i:expr, $proto:expr, $name:expr, |$m:ident, $e:ident| $body:expr) => {
        property(
            $i,
            $proto,
            $name,
            |i, this, _| {
                let page = shared(i)?;
                let (_, $e) = this_element(i, &page, this)?;
                let p = page.borrow();
                let $m = &p.media.media;
                Ok($body)
            },
            None,
        )
    };
}

/// A boolean attribute reflected as a property (`autoplay`, `loop`,
/// `controls`, `defaultMuted` for `muted`).
fn reflect_bool(i: &mut Interp, proto: &Obj, name: &str, attribute: &'static str) {
    let key = Value::str(attribute);
    let getter = i.captured(name, 0, |i, data, this, _| {
        let page = shared(i)?;
        let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
        let attribute = i.to_string(&data[0])?.to_string();
        Ok(Value::Bool(page.borrow().tree.attribute(node, &attribute).is_some()))
    }, vec![key.clone()]);
    let setter = i.captured(name, 1, |i, data, this, a| {
        let page = shared(i)?;
        let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
        let attribute = i.to_string(&data[0])?.to_string();
        let on = genesis_js::interp::truthy(&arg(a, 0));
        {
            let mut p = page.borrow_mut();
            p.changed = true;
            if on {
                p.tree.set_attribute(node, &attribute, "");
            } else {
                p.tree.remove_attribute(node, &attribute);
            }
        }
        sync(&page);
        Ok(Value::Undefined)
    }, vec![key]);
    i.define_accessor(proto, name, Some(getter), Some(setter), false);
}

fn install_element(i: &mut Interp, proto: &Obj) {
    // src: the attribute, resolved; setting it loads.
    property(
        i,
        proto,
        "src",
        |i, this, _| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let p = page.borrow();
            Ok(Value::string(p.tree.attribute(node, "src").map_or(String::new(), |s| resolve(&p.url, s).unwrap_or_else(|| s.to_string()))))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let src = text_arg(i, a, 0)?;
            {
                let mut p = page.borrow_mut();
                p.changed = true;
                p.tree.set_attribute(node, "src", &src);
                // A new src always loads, even the same one.
                if let Some(seen) = p.media.seen.get_mut(&node) {
                    seen.src = None;
                }
                p.media.objects.remove(&node);
            }
            sync(&page);
            Ok(Value::Undefined)
        }),
    );
    property(
        i,
        proto,
        "srcObject",
        |i, this, _| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let p = page.borrow();
            Ok(p.media.objects.get(&node).and_then(|s| p.media.sources.get(&s.0)).map_or(Value::Null, |o| Value::Object(o.clone())))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let (node, e) = this_element(i, &page, this)?;
            let value = arg(a, 0);
            let source = match &value {
                Value::Object(o) => handle(o, "@@mediasource").map(SourceId),
                _ => None,
            };
            if !value.is_nullish() && source.is_none() {
                return i.throw("TypeError", "Browser plays a MediaSource as srcObject (not a MediaStream)");
            }
            {
                let mut p = page.borrow_mut();
                match source {
                    Some(s) => {
                        p.media.objects.insert(node, s);
                        p.media.media.set_src(e, Src::MediaSource(s));
                    }
                    None => {
                        p.media.objects.remove(&node);
                        if let Some(seen) = p.media.seen.get_mut(&node) {
                            seen.src = None;
                        }
                    }
                }
            }
            sync(&page);
            Ok(Value::Undefined)
        }),
    );
    getter!(i, proto, "currentSrc", |m, e| Value::string(m.current_src(e).to_string()));
    property(
        i,
        proto,
        "currentTime",
        |i, this, _| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            Ok(Value::Number(page.borrow().media.media.current_time(e)))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            let t = number_arg(i, a, 0)?;
            if !t.is_finite() {
                return i.throw("TypeError", "Failed to set the 'currentTime' property on 'HTMLMediaElement': The provided double value is non-finite.");
            }
            page.borrow_mut().media.media.set_current_time(e, t);
            Ok(Value::Undefined)
        }),
    );
    getter!(i, proto, "duration", |m, e| Value::Number(m.duration(e)));
    getter!(i, proto, "paused", |m, e| Value::Bool(m.paused(e)));
    getter!(i, proto, "ended", |m, e| Value::Bool(m.ended(e)));
    getter!(i, proto, "seeking", |m, e| Value::Bool(m.seeking(e)));
    getter!(i, proto, "readyState", |m, e| Value::Number(m.ready_state(e) as u8 as f64));
    getter!(i, proto, "networkState", |m, e| Value::Number(m.network_state(e) as u8 as f64));
    for name in ["buffered", "seekable", "played"] {
        let which = Value::str(name);
        let getter = i.captured(name, 0, |i, data, this, _| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            let which = i.to_string(&data[0])?.to_string();
            let ranges = {
                let p = page.borrow();
                let m = &p.media.media;
                match which.as_str() {
                    "buffered" => m.buffered(e),
                    "seekable" => m.seekable(e),
                    _ => m.played(e),
                }
            };
            Ok(time_ranges(&page, &ranges))
        }, vec![which]);
        i.define_accessor(proto, name, Some(getter), None, false);
    }
    property(
        i,
        proto,
        "error",
        |i, this, _| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            Ok(media_error(&page, e))
        },
        None,
    );
    property(
        i,
        proto,
        "volume",
        |i, this, _| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            Ok(Value::Number(page.borrow().media.media.volume(e)))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            let v = number_arg(i, a, 0)?;
            let r = page.borrow_mut().media.media.set_volume(e, v);
            check(i, r)?;
            Ok(Value::Undefined)
        }),
    );
    property(
        i,
        proto,
        "muted",
        |i, this, _| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            Ok(Value::Bool(page.borrow().media.media.muted(e)))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            let on = genesis_js::interp::truthy(&arg(a, 0));
            page.borrow_mut().media.media.set_muted(e, on);
            Ok(Value::Undefined)
        }),
    );
    for (name, default) in [("playbackRate", false), ("defaultPlaybackRate", true)] {
        let data = Value::Bool(default);
        let getter = i.captured(name, 0, |i, data, this, _| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            let p = page.borrow();
            let m = &p.media.media;
            Ok(Value::Number(if genesis_js::interp::truthy(&data[0]) { m.default_playback_rate(e) } else { m.playback_rate(e) }))
        }, vec![data.clone()]);
        let setter = i.captured(name, 1, |i, data, this, a| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            let v = number_arg(i, a, 0)?;
            let r = {
                let mut p = page.borrow_mut();
                let m = &mut p.media.media;
                if genesis_js::interp::truthy(&data[0]) { m.set_default_playback_rate(e, v) } else { m.set_playback_rate(e, v) }
            };
            check(i, r)?;
            Ok(Value::Undefined)
        }, vec![data]);
        i.define_accessor(proto, name, Some(getter), Some(setter), false);
    }
    property(
        i,
        proto,
        "preservesPitch",
        |i, this, _| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            Ok(Value::Bool(page.borrow().media.media.preserves_pitch(e)))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let (_, e) = this_element(i, &page, this)?;
            page.borrow_mut().media.media.set_preserves_pitch(e, genesis_js::interp::truthy(&arg(a, 0)));
            Ok(Value::Undefined)
        }),
    );
    reflect_bool(i, proto, "autoplay", "autoplay");
    reflect_bool(i, proto, "loop", "loop");
    reflect_bool(i, proto, "controls", "controls");
    reflect_bool(i, proto, "defaultMuted", "muted");
    property(
        i,
        proto,
        "preload",
        |i, this, _| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let p = page.borrow();
            let v = p.tree.attribute(node, "preload").map(str::to_ascii_lowercase);
            Ok(Value::str(match v.as_deref() {
                Some("none") => "none",
                Some("metadata") => "metadata",
                _ => "auto",
            }))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let v = text_arg(i, a, 0)?;
            {
                let mut p = page.borrow_mut();
                p.changed = true;
                p.tree.set_attribute(node, "preload", &v);
            }
            sync(&page);
            Ok(Value::Undefined)
        }),
    );
    property(
        i,
        proto,
        "crossOrigin",
        |i, this, _| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            Ok(page.borrow().tree.attribute(node, "crossorigin").map_or(Value::Null, |v| Value::string(v.to_string())))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let v = arg(a, 0);
            let mut p = page.borrow_mut();
            if v.is_nullish() {
                p.tree.remove_attribute(node, "crossorigin");
            } else {
                let v = i.to_string(&v)?.to_string();
                p.tree.set_attribute(node, "crossorigin", &v);
            }
            Ok(Value::Undefined)
        }),
    );
    // No text tracks here yet: an empty list, as a page with none has.
    property(
        i,
        proto,
        "textTracks",
        |i, _, _| {
            let list = Obj::new(Some(i.protos.object.clone()), Kind::Plain);
            list.define("length", Value::Number(0.0), false);
            for name in ["addEventListener", "removeEventListener"] {
                list.define(name, Value::Object(i.native(name, 2, |_, _, _| Ok(Value::Undefined))), false);
            }
            list.define("getTrackById", Value::Object(i.native("getTrackById", 1, |_, _, _| Ok(Value::Null))), false);
            Ok(Value::Object(list))
        },
        None,
    );
    method(i, proto, "canPlayType", 1, |i, _, a| {
        let page = shared(i)?;
        let t = text_arg(i, a, 0)?;
        Ok(Value::str(page.borrow().media.media.can_play_type(&t)))
    });
    method(i, proto, "play", 0, |i, this, _| {
        let page = shared(i)?;
        let (_, e) = this_element(i, &page, this)?;
        let outcome = page.borrow_mut().media.media.play(e);
        let promise = i.new_promise();
        match outcome {
            Ok(id) => {
                page.borrow_mut().media.promises.insert(id, promise.clone());
            }
            Err(err) => {
                let error = dom_error(i, err);
                i.settle(&promise, error, true);
            }
        }
        Ok(Value::Object(promise))
    });
    method(i, proto, "pause", 0, |i, this, _| {
        let page = shared(i)?;
        let (_, e) = this_element(i, &page, this)?;
        page.borrow_mut().media.media.pause(e);
        Ok(Value::Undefined)
    });
    method(i, proto, "load", 0, |i, this, _| {
        let page = shared(i)?;
        let (node, e) = this_element(i, &page, this)?;
        {
            let mut p = page.borrow_mut();
            // Chosen again from the attributes, as they are now.
            let src = current_src(&p, node);
            if let Some(seen) = p.media.seen.get_mut(&node) {
                seen.src = src.as_ref().map(src_key);
            }
            p.media.media.set_src(e, src.unwrap_or(Src::None));
        }
        Ok(Value::Undefined)
    });
    method(i, proto, "fastSeek", 1, |i, this, a| {
        let page = shared(i)?;
        let (_, e) = this_element(i, &page, this)?;
        let t = number_arg(i, a, 0)?;
        page.borrow_mut().media.media.fast_seek(e, t);
        Ok(Value::Undefined)
    });
}

fn install_video(i: &mut Interp, proto: &Obj) {
    getter!(i, proto, "videoWidth", |m, e| Value::Number(m.video_size(e).0 as f64));
    getter!(i, proto, "videoHeight", |m, e| Value::Number(m.video_size(e).1 as f64));
    for name in ["width", "height"] {
        let key = Value::str(name);
        let getter = i.captured(name, 0, |i, data, this, _| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let key = i.to_string(&data[0])?.to_string();
            let v = page.borrow().tree.attribute(node, &key).and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0);
            Ok(Value::Number(v.max(0.0) as u64 as f64))
        }, vec![key.clone()]);
        let setter = i.captured(name, 1, |i, data, this, a| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let key = i.to_string(&data[0])?.to_string();
            let v = number_arg(i, a, 0)?;
            let mut p = page.borrow_mut();
            p.changed = true;
            p.tree.set_attribute(node, &key, &format!("{}", v.max(0.0) as u64));
            Ok(Value::Undefined)
        }, vec![key]);
        i.define_accessor(proto, name, Some(getter), Some(setter), false);
    }
    property(
        i,
        proto,
        "poster",
        |i, this, _| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let p = page.borrow();
            Ok(Value::string(p.tree.attribute(node, "poster").map_or(String::new(), |s| resolve(&p.url, s).unwrap_or_default())))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let node = node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            let v = text_arg(i, a, 0)?;
            let mut p = page.borrow_mut();
            p.changed = true;
            p.tree.set_attribute(node, "poster", &v);
            Ok(Value::Undefined)
        }),
    );
    reflect_bool(i, proto, "playsInline", "playsinline");
    method(i, proto, "getVideoPlaybackQuality", 0, |i, this, _| {
        let page = shared(i)?;
        let (_, e) = this_element(i, &page, this)?;
        let (total, dropped) = page.borrow().media.media.playback_quality(e);
        let o = Obj::new(Some(i.protos.object.clone()), Kind::Plain);
        o.define("creationTime", Value::Number(0.0), true);
        o.define("totalVideoFrames", Value::Number(total as f64), true);
        o.define("droppedVideoFrames", Value::Number(dropped as f64), true);
        o.define("corruptedVideoFrames", Value::Number(0.0), true);
        Ok(Value::Object(o))
    });
}

fn install_ranges(i: &mut Interp, proto: &Obj) {
    property(i, proto, "length", |i, this, _| {
        let o = this_object(i, this)?;
        Ok(hidden(&o, "@@ranges"))
    }, None);
    for (name, offset) in [("start", 0usize), ("end", 1usize)] {
        let data = Value::Number(offset as f64);
        let f = i.captured(name, 1, |i, data, this, a| {
            let o = this_object(i, this)?;
            let n = number_arg(i, a, 0)?;
            let len = match hidden(&o, "@@ranges") {
                Value::Number(l) => l,
                _ => 0.0,
            };
            if !(n >= 0.0 && n < len) {
                return Err(dom_exception(i, "IndexSizeError", &format!("The index provided ({n}) is greater than the maximum bound ({len})."), 1));
            }
            let offset = field(&data[0]);
            Ok(hidden(&o, &format!("@@{}", n as usize * 2 + offset)))
        }, vec![data]);
        proto.define(name, f, false);
    }
}

// MediaSource.

fn install_source(i: &mut Interp, proto: &Obj) {
    property(i, proto, "readyState", |i, this, _| {
        let page = shared(i)?;
        let s = this_source(i, this)?;
        Ok(Value::str(page.borrow().media.media.source_state(s).name()))
    }, None);
    property(
        i,
        proto,
        "duration",
        |i, this, _| {
            let page = shared(i)?;
            let s = this_source(i, this)?;
            Ok(Value::Number(page.borrow().media.media.source_duration(s)))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let s = this_source(i, this)?;
            let v = number_arg(i, a, 0)?;
            let r = page.borrow_mut().media.media.set_source_duration(s, v);
            check(i, r)?;
            Ok(Value::Undefined)
        }),
    );
    for (name, active) in [("sourceBuffers", false), ("activeSourceBuffers", true)] {
        let data = Value::Bool(active);
        let getter = i.captured(name, 0, |i, data, this, _| {
            let page = shared(i)?;
            let s = this_source(i, this)?;
            refresh_lists(&page, s);
            let p = page.borrow();
            let lists = p.media.lists.get(&s.0).ok_or_else(|| i.error("TypeError", "Illegal invocation"))?;
            Ok(Value::Object(if genesis_js::interp::truthy(&data[0]) { lists.1.clone() } else { lists.0.clone() }))
        }, vec![data]);
        i.define_accessor(proto, name, Some(getter), None, false);
    }
    method(i, proto, "addSourceBuffer", 1, |i, this, a| {
        let page = shared(i)?;
        let s = this_source(i, this)?;
        let t = text_arg(i, a, 0)?;
        let r = page.borrow_mut().media.media.add_source_buffer(s, &t);
        let b = check(i, r)?;
        let o = {
            let mut p = page.borrow_mut();
            let proto = p.media.protos.as_ref().map(|p| p.buffer.clone());
            let o = Obj::new(proto, Kind::Plain);
            o.define("@@sourcebuffer", Value::Number(b.0 as f64), false);
            p.media.buffers.insert(b.0, o.clone());
            o
        };
        refresh_lists(&page, s);
        Ok(Value::Object(o))
    });
    method(i, proto, "removeSourceBuffer", 1, |i, this, a| {
        let page = shared(i)?;
        let s = this_source(i, this)?;
        let Value::Object(o) = arg(a, 0) else { return i.throw("TypeError", "parameter 1 is not of type 'SourceBuffer'") };
        let Some(b) = handle(&o, "@@sourcebuffer") else { return i.throw("TypeError", "parameter 1 is not of type 'SourceBuffer'") };
        let r = page.borrow_mut().media.media.remove_source_buffer(s, BufferId(b));
        check(i, r)?;
        refresh_lists(&page, s);
        Ok(Value::Undefined)
    });
    method(i, proto, "endOfStream", 0, |i, this, a| {
        let page = shared(i)?;
        let s = this_source(i, this)?;
        let e = arg(a, 0);
        let error = if e.is_nullish() {
            None
        } else {
            match i.to_string(&e)?.to_string().as_str() {
                "network" => Some(EndOfStreamError::Network),
                "decode" => Some(EndOfStreamError::Decode),
                other => return i.throw("TypeError", format!("The provided value '{other}' is not a valid enum value of type EndOfStreamError.")),
            }
        };
        let r = page.borrow_mut().media.media.end_of_stream(s, error);
        check(i, r)?;
        Ok(Value::Undefined)
    });
    method(i, proto, "setLiveSeekableRange", 2, |i, this, a| {
        let page = shared(i)?;
        let s = this_source(i, this)?;
        let (start, end) = (number_arg(i, a, 0)?, number_arg(i, a, 1)?);
        let r = page.borrow_mut().media.media.set_live_seekable_range(s, start, end);
        check(i, r)?;
        Ok(Value::Undefined)
    });
    method(i, proto, "clearLiveSeekableRange", 0, |i, this, _| {
        let page = shared(i)?;
        let s = this_source(i, this)?;
        let r = page.borrow_mut().media.media.clear_live_seekable_range(s);
        check(i, r)?;
        Ok(Value::Undefined)
    });
}

/// Brings a MediaSource's two SourceBufferLists up to date.
fn refresh_lists(page: &Shared, s: SourceId) {
    let p = page.borrow();
    let Some((all, active)) = p.media.lists.get(&s.0) else { return };
    let m = &p.media.media;
    // A closed or dropped source has no buffers.
    let (b, a) = if m.has_source(s) { (m.source_buffers(s), m.active_source_buffers(s)) } else { (Vec::new(), Vec::new()) };
    for (list, ids) in [(all, b), (active, a)] {
        let old = match hidden(list, "length") {
            Value::Number(n) => n as usize,
            _ => 0,
        };
        for (n, id) in ids.iter().enumerate() {
            if let Some(o) = p.media.buffers.get(&id.0) {
                list.define(&n.to_string(), Value::Object(o.clone()), true);
            }
        }
        for n in ids.len()..old {
            list.define(&n.to_string(), Value::Undefined, false);
        }
        list.define("length", Value::Number(ids.len() as f64), false);
    }
}

// SourceBuffer.

fn install_buffer(i: &mut Interp, proto: &Obj) {
    property(i, proto, "updating", |i, this, _| {
        let page = shared(i)?;
        let b = this_buffer(i, this)?;
        Ok(Value::Bool(page.borrow().media.media.updating(b)))
    }, None);
    property(
        i,
        proto,
        "mode",
        |i, this, _| {
            let page = shared(i)?;
            let b = this_buffer(i, this)?;
            Ok(Value::str(match page.borrow().media.media.mode(b) {
                AppendMode::Segments => "segments",
                AppendMode::Sequence => "sequence",
            }))
        },
        Some(|i, this, a| {
            let page = shared(i)?;
            let b = this_buffer(i, this)?;
            let mode = match text_arg(i, a, 0)?.as_str() {
                "segments" => AppendMode::Segments,
                "sequence" => AppendMode::Sequence,
                _ => return Ok(Value::Undefined),
            };
            let r = page.borrow_mut().media.media.set_mode(b, mode);
            check(i, r)?;
            Ok(Value::Undefined)
        }),
    );
    property(i, proto, "buffered", |i, this, _| {
        let page = shared(i)?;
        let b = this_buffer(i, this)?;
        let r = page.borrow().media.media.buffer_buffered(b);
        let ranges = check(i, r)?;
        Ok(time_ranges(&page, &ranges))
    }, None);
    for (n, name) in ["timestampOffset", "appendWindowStart", "appendWindowEnd"].into_iter().enumerate() {
        let data = Value::Number(n as f64);
        let getter = i.captured(name, 0, |i, data, this, _| {
            let page = shared(i)?;
            let b = this_buffer(i, this)?;
            let m = &page.borrow().media.media;
            Ok(Value::Number(match field(&data[0]) {
                0 => m.timestamp_offset(b),
                1 => m.append_window_start(b),
                _ => m.append_window_end(b),
            }))
        }, vec![data.clone()]);
        let setter = i.captured(name, 1, |i, data, this, a| {
            let page = shared(i)?;
            let b = this_buffer(i, this)?;
            let v = number_arg(i, a, 0)?;
            let r = {
                let m = &mut page.borrow_mut().media.media;
                match field(&data[0]) {
                    0 => m.set_timestamp_offset(b, v),
                    1 => m.set_append_window_start(b, v),
                    _ => m.set_append_window_end(b, v),
                }
            };
            check(i, r)?;
            Ok(Value::Undefined)
        }, vec![data]);
        i.define_accessor(proto, name, Some(getter), Some(setter), false);
    }
    method(i, proto, "appendBuffer", 1, |i, this, a| {
        let page = shared(i)?;
        let b = this_buffer(i, this)?;
        let data = arg(a, 0);
        let Some(bytes) = i.bytes_of(&data) else {
            return i.throw("TypeError", "Failed to execute 'appendBuffer' on 'SourceBuffer': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
        };
        let r = page.borrow_mut().media.media.append_buffer(b, &bytes);
        check(i, r)?;
        Ok(Value::Undefined)
    });
    method(i, proto, "abort", 0, |i, this, _| {
        let page = shared(i)?;
        let b = this_buffer(i, this)?;
        let r = page.borrow_mut().media.media.abort(b);
        check(i, r)?;
        Ok(Value::Undefined)
    });
    method(i, proto, "remove", 2, |i, this, a| {
        let page = shared(i)?;
        let b = this_buffer(i, this)?;
        let (start, end) = (number_arg(i, a, 0)?, number_arg(i, a, 1)?);
        let r = page.borrow_mut().media.media.remove(b, start, end);
        check(i, r)?;
        Ok(Value::Undefined)
    });
    method(i, proto, "changeType", 1, |i, this, a| {
        let page = shared(i)?;
        let b = this_buffer(i, this)?;
        let t = text_arg(i, a, 0)?;
        let r = page.borrow_mut().media.media.change_type(b, &t);
        check(i, r)?;
        Ok(Value::Undefined)
    });
}

/// Which of several fields a captured getter or setter is for.
fn field(data: &Value) -> usize {
    match data {
        Value::Number(n) => *n as usize,
        _ => 0,
    }
}

// Following the tree.

/// What an element plays, from its attributes (or its MediaSource): a
/// `src` attribute, else the first `<source>` child of a type it can play.
fn current_src(p: &Page, node: NodeId) -> Option<Src> {
    if let Some(&s) = p.media.objects.get(&node) {
        return Some(Src::MediaSource(s));
    }
    let url = match p.tree.attribute(node, "src") {
        Some(src) => Some(src.trim().to_string()),
        None => p.tree.element_children(node).into_iter().find_map(|c| {
            if p.tree.name(c) != Some("source") {
                return None;
            }
            let src = p.tree.attribute(c, "src")?;
            match p.tree.attribute(c, "type") {
                Some(t) if p.media.media.can_play_type(t).is_empty() => None,
                _ => Some(src.trim().to_string()),
            }
        }),
    }?;
    if url.is_empty() {
        return Some(Src::Url(String::new()));
    }
    let absolute = resolve(&p.url, &url).unwrap_or(url);
    if let Some((_, s)) = p.media.blobs.iter().find(|(b, _)| *b == absolute) {
        return Some(Src::MediaSource(*s));
    }
    Some(Src::Url(absolute))
}

fn src_key(src: &Src) -> String {
    match src {
        Src::None => String::new(),
        Src::Url(u) => format!("url {u}"),
        Src::MediaSource(s) => format!("ms {}", s.0),
    }
}

/// Brings the model up to date with the tree: new media elements, and
/// their attributes.
pub(crate) fn sync(page: &Shared) {
    let mut p = page.borrow_mut();
    if p.tree.generation == p.media.scanned {
        return;
    }
    p.media.scanned = p.tree.generation;
    let found: Vec<NodeId> = {
        let tree = &p.tree;
        let mut v = tree.by_name(DOCUMENT, "video");
        v.extend(tree.by_name(DOCUMENT, "audio"));
        v
    };
    {
        let Page { tree, media, .. } = &mut *p;
        for node in found {
            media.register(tree, node);
        }
    }
    for (node, e) in p.media.all() {
        let tree = &p.tree;
        let src = current_src(&p, node);
        let now = Seen {
            src: src.as_ref().map(src_key),
            autoplay: tree.attribute(node, "autoplay").is_some(),
            looping: tree.attribute(node, "loop").is_some(),
            controls: tree.attribute(node, "controls").is_some(),
            preload: tree.attribute(node, "preload").map(str::to_ascii_lowercase),
            connected: tree.connected(node),
        };
        let before = p.media.seen.get(&node).cloned().unwrap_or_default();
        if now == before {
            continue;
        }
        let m = &mut p.media.media;
        m.set_autoplay(e, now.autoplay);
        m.set_loop(e, now.looping);
        m.set_controls(e, now.controls);
        m.set_preload(
            e,
            match now.preload.as_deref() {
                Some("none") => Preload::None,
                Some("metadata") => Preload::Metadata,
                _ => Preload::Auto,
            },
        );
        // Taken out of the document while playing: it pauses.
        if before.connected && !now.connected && !m.paused(e) {
            m.pause(e);
        }
        if now.src != before.src {
            m.set_src(e, src.unwrap_or(Src::None));
        }
        p.media.seen.insert(node, now);
    }
}

/// Runs the media's parallel work and fires what it queued, until it's
/// all done; then the fullscreen change, if any.
pub(crate) fn pump(i: &mut Interp, page: &Shared) {
    for _ in 0..64 {
        sync(page);
        let tasks = {
            let mut p = page.borrow_mut();
            p.media.media.process();
            p.media.media.take_tasks()
        };
        if tasks.is_empty() {
            break;
        }
        for task in tasks {
            deliver(i, page, task);
        }
        let sources: Vec<u32> = page.borrow().media.lists.keys().copied().collect();
        for s in sources {
            refresh_lists(page, SourceId(s));
        }
        let now = i.queue.time;
        i.run_ready(now);
    }
    let changed = core::mem::take(&mut page.borrow_mut().media.fullscreen_changed);
    if changed {
        crate::script::fire_node(i, page, DOCUMENT, "fullscreenchange");
    }
}

fn deliver(i: &mut Interp, page: &Shared, task: Task) {
    match task {
        Task::Event(target, event) => {
            let name = event.name();
            match target {
                Target::Element(e) => {
                    let node = page.borrow().media.node(e);
                    if let Some(node) = node {
                        if event == Event::Resize || event == Event::LoadedMetadata {
                            set_layout_size(page, node, e);
                        }
                        crate::script::fire_node(i, page, node, name);
                    }
                }
                Target::Source(s) => {
                    let o = page.borrow().media.sources.get(&s.0).cloned();
                    if let Some(o) = o {
                        fire_on(i, &o, name, Vec::new());
                    }
                }
                Target::Buffer(b) => {
                    let o = page.borrow().media.buffers.get(&b.0).cloned();
                    if let Some(o) = o {
                        fire_on(i, &o, name, Vec::new());
                    }
                }
                Target::SourceBuffers(s) | Target::ActiveSourceBuffers(s) => {
                    refresh_lists(page, s);
                    let o = page.borrow().media.lists.get(&s.0).map(|l| if matches!(target, Target::SourceBuffers(_)) { l.0.clone() } else { l.1.clone() });
                    if let Some(o) = o {
                        fire_on(i, &o, name, Vec::new());
                    }
                }
            }
        }
        Task::ResolvePlay(_, ids) => {
            for id in ids {
                let promise = page.borrow_mut().media.promises.remove(&id);
                if let Some(promise) = promise {
                    i.resolve_promise(&promise, Value::Undefined);
                }
            }
        }
        Task::RejectPlay(_, ids, error) => {
            for id in ids {
                let promise = page.borrow_mut().media.promises.remove(&id);
                if let Some(promise) = promise {
                    let e = dom_error(i, error);
                    i.settle(&promise, e, true);
                }
            }
        }
        Task::Fetch { element, url, generation } => page.borrow_mut().media.fetches.push(Fetch::Start { element, url, generation }),
        Task::CancelFetch(element) => page.borrow_mut().media.fetches.push(Fetch::Cancel(element)),
    }
}

/// The picture's size goes to layout (a `<video>` without a CSS size takes
/// its video's).
fn set_layout_size(page: &Shared, node: NodeId, e: ElementId) {
    let mut p = page.borrow_mut();
    let size = p.media.media.video_size(e);
    if size != (0, 0) && p.tree.media_sizes.get(&node) != Some(&size) {
        p.tree.media_sizes.insert(node, size);
        p.tree.generation += 1;
        p.changed = true;
    }
}

impl Scripts {
    /// The page's media (for the browser's player).
    pub fn media(&self) -> core::cell::RefMut<'_, MediaHost> {
        core::cell::RefMut::map(self.page.borrow_mut(), |p| &mut p.media)
    }

    /// Runs the media's work and fires its events (after the browser has
    /// changed something: data fed, the clock moved, a control clicked).
    pub fn media_pump(&mut self) {
        self.interp.reset_steps();
        let page = self.page.clone();
        pump(&mut self.interp, &page);
    }

    /// Moves the media's clock to `now` (milliseconds the browser counts),
    /// firing `timeupdate`, `ended` and the rest.
    pub fn media_tick(&mut self, now_ms: f64) {
        self.page.borrow_mut().media.media.tick(Time::from_secs_f64(now_ms / 1000.0).unwrap_or(Time::ZERO));
        self.media_pump();
    }

    /// What the browser should fetch, or stop fetching, for media.
    pub fn take_media_fetches(&mut self) -> Vec<Fetch> {
        core::mem::take(&mut self.page.borrow_mut().media.fetches)
    }

    /// Whether any media element is playing or loading (the browser keeps
    /// ticking while one is).
    pub fn media_active(&self) -> bool {
        let p = self.page.borrow();
        let m = &p.media.media;
        p.media.elements.values().any(|&e| !m.paused(e) || m.network_state(e) == NetworkState::Loading || m.seeking(e) || m.ready_state(e) == ReadyState::HaveNothing && m.network_state(e) != NetworkState::Empty && m.network_state(e) != NetworkState::NoSource)
            || m.has_work()
    }

    /// The user interacted with the page: media may start with sound.
    pub fn media_user_activation(&mut self) {
        self.page.borrow_mut().media.media.user_activation();
    }

    /// Esc, or the browser's own control: leaves full screen.
    pub fn exit_fullscreen(&mut self) {
        let page = self.page.clone();
        exit_fullscreen(&page);
        self.media_pump();
    }

    /// The browser's own full screen button: shows `node` full screen.
    pub fn request_fullscreen(&mut self, node: NodeId) {
        {
            let mut p = self.page.borrow_mut();
            if p.media.fullscreen != Some(node) {
                p.media.fullscreen = Some(node);
                p.media.fullscreen_changed = true;
            }
        }
        self.media_pump();
    }

    /// The node shown full screen, if any.
    pub fn fullscreen(&self) -> Option<NodeId> {
        self.page.borrow().media.fullscreen
    }
}
