//! YouTube, read without its JavaScript. YouTube's pages arrive as a
//! script and data (`ytInitialData`, and `ytInitialPlayerResponse` on a
//! video's page) that its JavaScript turns into what you see, so a reader
//! that skips scripts finds nothing. This reads the data instead, into a
//! document like any other page's: search results, a channel's or a
//! playlist's videos, or a video's title, figures, description and what to
//! watch next, each with its thumbnail. The videos themselves don't play.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::html::{Block, Document, Kind, Picture, Run};
use crate::json::{self, Value};
use crate::url::{Url, decode_query, encode_query};

/// The most videos listed on one page.
const MAX_ITEMS: usize = 40;
/// The most lines of a video's description shown.
const MAX_DESCRIPTION_LINES: usize = 80;

/// Whether `host` is YouTube's.
pub fn is_youtube(host: &str) -> bool {
    matches!(host, "youtube.com" | "www.youtube.com" | "m.youtube.com")
}

/// Where a search of YouTube for `words` is.
pub fn search(words: &str) -> String {
    format!("https://www.youtube.com/results?search_query={}", encode_query(words.trim()))
}

/// The document for a YouTube page, if `url` is one and its data is there.
pub fn read(url: &Url, html: &str) -> Option<Document> {
    if !is_youtube(url.host()) {
        return None;
    }
    let data = embedded(html, "ytInitialData")?;
    let mut page = Page::default();
    if url.path.starts_with("/watch") {
        page.watch(&data, embedded(html, "ytInitialPlayerResponse").as_ref());
    } else {
        page.listing(url, &data);
    }
    Some(page.document)
}

/// The JSON a script assigns to `name` (`var ytInitialData = {...};`).
fn embedded(html: &str, name: &str) -> Option<Value> {
    let mut from = 0;
    while let Some(found) = html[from..].find(name) {
        let after = from + found + name.len();
        from = after;
        let rest = html[after..].trim_start_matches(['"', ']']).trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        if rest.starts_with('{')
            && let Some((value, _)) = json::parse_prefix(rest)
        {
            return Some(value);
        }
    }
    None
}

/// One thing in a list: a video, a playlist or a channel.
struct Item {
    title: String,
    link: String,
    thumbnail: String,
    size: (u32, u32),
    /// The line under the title: the channel, views, age, length.
    details: Vec<String>,
}

/// A page's words, from any of the ways YouTube's data holds them.
fn words(value: Option<&Value>) -> Option<String> {
    let value = value?;
    let text: String = if let Some(text) = value.as_str() {
        text.to_string()
    } else if let Some(text) = value.get("simpleText").or_else(|| value.get("content")).and_then(Value::as_str) {
        text.to_string()
    } else {
        value.get("runs")?.items().iter().filter_map(|run| run.get("text")?.as_str()).collect()
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The first value under `key`, anywhere inside `value`.
fn find<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(entries) => entries.iter().find_map(|(k, v)| if k == key { Some(v) } else { find(v, key) }),
        Value::Array(items) => items.iter().find_map(|v| find(v, key)),
        _ => None,
    }
}

/// Whether `id` looks like YouTube's (letters, digits, - and _), so it can
/// go into an address as it is.
fn plain_id(id: &str) -> Option<&str> {
    (!id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then_some(id)
}

fn video_item(id: &str, title: String, details: Vec<String>) -> Item {
    Item {
        title,
        link: format!("/watch?v={id}"),
        thumbnail: format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"),
        size: (320, 180),
        details,
    }
}

/// The first picture (a JPEG on YouTube's servers) inside `value`, and its
/// size.
fn first_picture(value: &Value) -> Option<(String, (u32, u32))> {
    match value {
        Value::Object(entries) => {
            if let Some(url) = value.get("url").and_then(Value::as_str)
                && (url.contains("ytimg.com") || url.contains("ggpht.com"))
                && !url.contains(".webp")
            {
                let size = |key| value.get(key).and_then(|v| match v {
                    Value::Number(n) => n.parse().ok(),
                    _ => None,
                });
                let url = if url.starts_with("//") { format!("https:{url}") } else { url.to_string() };
                return Some((url, (size("width").unwrap_or(320), size("height").unwrap_or(180))));
            }
            entries.iter().find_map(|(_, v)| first_picture(v))
        }
        Value::Array(items) => items.iter().find_map(first_picture),
        _ => None,
    }
}

/// A video in a list (search results, a channel's videos, a playlist).
fn video(v: &Value) -> Option<Item> {
    let id = plain_id(v.get("videoId")?.as_str()?)?;
    let title = words(v.get("title")).or_else(|| words(v.get("headline")))?;
    let mut details = Vec::new();
    details.extend(["ownerText", "longBylineText", "shortBylineText"].iter().find_map(|key| words(v.get(key))));
    details.extend(["viewCountText", "shortViewCountText"].iter().find_map(|key| words(v.get(key))));
    details.extend(words(v.get("publishedTimeText")));
    let length = words(v.get("lengthText"))
        .or_else(|| v.get("thumbnailOverlays").and_then(|o| find(o, "thumbnailOverlayTimeStatusRenderer")).and_then(|t| words(t.get("text"))));
    details.extend(length);
    Some(video_item(id, title, details))
}

/// The newer kind of list entry (a "lockup"): a video, or a playlist.
fn lockup(v: &Value) -> Option<Item> {
    let id = plain_id(v.get("contentId")?.as_str()?)?;
    let kind = v.get("contentType").and_then(Value::as_str).unwrap_or("");
    let meta = v.path(&["metadata", "lockupMetadataViewModel"])?;
    let title = words(meta.get("title"))?;
    let mut details = Vec::new();
    if let Some(rows) = meta.path(&["metadata", "contentMetadataViewModel", "metadataRows"]) {
        for row in rows.items() {
            for part in row.get("metadataParts").map(Value::items).unwrap_or(&[]) {
                details.extend(words(part.get("text")));
            }
        }
    }
    let image = v.get("contentImage");
    let badge = image.and_then(|i| find(i, "thumbnailBadgeViewModel")).and_then(|b| words(b.get("text")));
    if kind.contains("PLAYLIST") || kind.contains("PODCAST") {
        let (thumbnail, size) = image.and_then(first_picture).unwrap_or_default();
        details.push(badge.unwrap_or_else(|| String::from("Playlist")));
        return Some(Item { title, link: format!("/playlist?list={id}"), thumbnail, size, details });
    }
    details.extend(badge);
    Some(video_item(id, title, details))
}

/// A Short, from a shelf of them.
fn short(v: &Value) -> Option<Item> {
    let id = plain_id(find(v, "reelWatchEndpoint")?.get("videoId")?.as_str()?)?;
    let title = words(v.path(&["overlayMetadata", "primaryText"]))?;
    let mut details: Vec<String> = words(v.path(&["overlayMetadata", "secondaryText"])).into_iter().collect();
    details.push(String::from("Short"));
    Some(video_item(id, title, details))
}

fn reel(v: &Value) -> Option<Item> {
    let id = plain_id(v.get("videoId")?.as_str()?)?;
    let title = words(v.get("headline"))?;
    let mut details: Vec<String> = words(v.get("viewCountText")).into_iter().collect();
    details.push(String::from("Short"));
    Some(video_item(id, title, details))
}

fn playlist(v: &Value) -> Option<Item> {
    let id = plain_id(v.get("playlistId")?.as_str()?)?;
    let title = words(v.get("title"))?;
    let mut details = Vec::new();
    details.extend(words(v.get("longBylineText")).or_else(|| words(v.get("shortBylineText"))));
    details.push(match v.get("videoCount").and_then(Value::as_str) {
        Some(count) => format!("Playlist of {count} videos"),
        None => String::from("Playlist"),
    });
    let (thumbnail, size) = first_picture(v).unwrap_or_default();
    Some(Item { title, link: format!("/playlist?list={id}"), thumbnail, size, details })
}

fn channel(v: &Value) -> Option<Item> {
    let id = plain_id(v.get("channelId")?.as_str()?)?;
    let title = words(v.get("title"))?;
    let mut details = vec![String::from("Channel")];
    details.extend(words(v.get("videoCountText")));
    details.extend(words(v.get("subscriberCountText")));
    let (thumbnail, size) = v.get("thumbnail").and_then(first_picture).unwrap_or_default();
    Some(Item { title, link: format!("/channel/{id}"), thumbnail, size, details })
}

/// Every video, playlist and channel inside `value`, in order, once each.
fn collect(value: &Value, items: &mut Vec<Item>) {
    match value {
        Value::Object(entries) => {
            for (key, inner) in entries {
                let item = match key.as_str() {
                    "videoRenderer" | "compactVideoRenderer" | "gridVideoRenderer" | "videoWithContextRenderer" | "playlistVideoRenderer" => video(inner),
                    "lockupViewModel" => lockup(inner),
                    "shortsLockupViewModel" => short(inner),
                    "reelItemRenderer" => reel(inner),
                    "playlistRenderer" => playlist(inner),
                    "channelRenderer" => channel(inner),
                    _ => {
                        collect(inner, items);
                        continue;
                    }
                };
                if let Some(item) = item
                    && items.len() < MAX_ITEMS
                    && !items.iter().any(|i| i.link == item.link)
                {
                    items.push(item);
                }
            }
        }
        Value::Array(values) => values.iter().for_each(|v| collect(v, items)),
        _ => {}
    }
}

/// 1234567 as "1,234,567".
fn thousands(number: &str) -> String {
    let digits: Vec<char> = number.chars().filter(char::is_ascii_digit).collect();
    let mut out = String::new();
    for (i, digit) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*digit);
    }
    out
}

/// 754 seconds as "12:34" (and "1:02:34" past an hour).
fn duration(seconds: u64) -> String {
    match seconds {
        3600.. => format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60),
        _ => format!("{}:{:02}", seconds / 60, seconds % 60),
    }
}

/// A plain run of text.
fn plain(text: &str) -> Run {
    Run { text: text.to_string(), bold: false, italic: false, code: false, link: None, image: false, node: None }
}

/// The document being made.
#[derive(Default)]
struct Page {
    document: Document,
}

impl Page {
    fn block(&mut self, kind: Kind, runs: Vec<Run>) {
        self.document.blocks.push(Block { kind, runs, depth: 0, quote: 0 });
    }

    fn link(&mut self, text: &str, href: &str, bold: bool) -> Run {
        self.document.links.push(href.to_string());
        Run { bold, link: Some(self.document.links.len() - 1), ..plain(text) }
    }

    fn note(&mut self, text: &str) {
        self.block(Kind::Paragraph, vec![Run { italic: true, ..plain(text) }]);
    }

    fn picture(&mut self, source: String, (width, height): (u32, u32), href: Option<&str>) {
        let link = href.map(|href| {
            self.document.links.push(href.to_string());
            self.document.links.len() - 1
        });
        self.document.images.push(Picture { source, alt: String::new(), width: Some(width), height: Some(height), link, node: None });
        self.block(Kind::Image(self.document.images.len() - 1), Vec::new());
    }

    /// A video (or playlist, or channel) in a list: its picture, its title
    /// (both lead to it), and the line about it.
    fn entry(&mut self, item: &Item) {
        if !item.thumbnail.is_empty() {
            self.picture(item.thumbnail.clone(), item.size, Some(&item.link));
        }
        let title = self.link(&item.title, &item.link, true);
        self.block(Kind::Paragraph, vec![title]);
        if !item.details.is_empty() {
            self.block(Kind::Paragraph, vec![plain(&item.details.join(" · "))]);
        }
    }

    /// Search results, a channel, a playlist, or the front page.
    fn listing(&mut self, url: &Url, data: &Value) {
        let query = url.path.split_once('?').and_then(|(_, query)| {
            query.split('&').find_map(|pair| pair.strip_prefix("search_query=")).map(decode_query)
        });
        let channel = find(data, "channelMetadataRenderer");
        let playlist = find(data, "playlistMetadataRenderer");
        let heading = match (&query, channel, playlist) {
            (Some(query), _, _) => format!("Results for “{query}”"),
            (None, Some(channel), _) => words(channel.get("title")).unwrap_or_else(|| String::from("YouTube channel")),
            (None, None, Some(playlist)) => words(playlist.get("title")).unwrap_or_else(|| String::from("YouTube playlist")),
            _ => String::from("YouTube"),
        };
        self.document.title = if heading == "YouTube" { heading.clone() } else { format!("{heading} - YouTube") };
        self.block(Kind::Heading(1), vec![plain(&heading)]);
        if let Some(about) = channel.and_then(|c| words(c.get("description"))) {
            let about: String = about.chars().take(400).collect();
            self.block(Kind::Paragraph, vec![plain(&about)]);
        }
        let mut items = Vec::new();
        collect(data, &mut items);
        self.note("Genesis can't play videos yet: YouTube shows here as its videos' pictures and words. To search it, type yt and what you want in the address bar, like “yt lofi music”.");
        if items.is_empty() {
            if query.is_some() {
                self.block(Kind::Paragraph, vec![plain("YouTube found nothing for that.")]);
            } else {
                self.block(Kind::Paragraph, vec![plain("YouTube shows nothing here until you've searched. Some searches to start with:")]);
                for topic in ["Music", "Lofi beats", "Science", "Space", "Cooking", "Gaming", "News", "Learn programming"] {
                    let link = self.link(topic, &search(topic), false);
                    self.block(Kind::Item(String::from("•")), vec![link]);
                }
            }
            return;
        }
        for item in &items {
            self.entry(item);
        }
    }

    /// A video's page: what it is, and what to watch next.
    fn watch(&mut self, data: &Value, player: Option<&Value>) {
        let details = player.and_then(|p| p.get("videoDetails"));
        let primary = find(data, "videoPrimaryInfoRenderer");
        let title = details.and_then(|d| words(d.get("title"))).or_else(|| primary.and_then(|p| words(p.get("title")))).unwrap_or_else(|| String::from("A YouTube video"));
        self.document.title = format!("{title} - YouTube");
        self.block(Kind::Heading(1), vec![plain(&title)]);
        let id = details.and_then(|d| d.get("videoId")).and_then(Value::as_str).and_then(plain_id);

        // Its picture (the one YouTube shows before it plays): the biggest
        // that's as wide as the video (others have black bars), else the
        // biggest up to 1280 across.
        let thumbnails = details.and_then(|d| d.path(&["thumbnail", "thumbnails"])).map(Value::items).unwrap_or(&[]);
        let sized: Vec<(String, (u32, u32))> = thumbnails
            .iter()
            .filter_map(|t| {
                let url = t.get("url")?.as_str()?;
                let number = |key| match t.get(key)? {
                    Value::Number(n) => n.parse::<u32>().ok(),
                    _ => None,
                };
                let size = (number("width")?, number("height")?);
                (!url.contains(".webp")).then(|| (url.to_string(), size))
            })
            .collect();
        let widest = |fits: &dyn Fn(u32, u32) -> bool| sized.iter().filter(|(_, (w, h))| fits(*w, *h)).max_by_key(|(_, (w, _))| *w).cloned();
        let best = widest(&|w, h| w <= 1920 && w * 9 == h * 16).or_else(|| widest(&|w, _| w <= 1280));
        match (best, id) {
            (Some((url, size)), _) => self.picture(url, size, None),
            (None, Some(id)) => self.picture(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"), (480, 360), None),
            _ => {}
        }

        // Who made it, how many have watched, when, and how long it is.
        let mut runs = Vec::new();
        let owner = find(data, "videoOwnerRenderer");
        let author = details.and_then(|d| words(d.get("author"))).or_else(|| owner.and_then(|o| words(o.get("title"))));
        if let Some(author) = author {
            let channel_id = details.and_then(|d| d.get("channelId")).and_then(Value::as_str).and_then(plain_id);
            runs.push(match channel_id {
                Some(channel_id) => self.link(&author, &format!("/channel/{channel_id}"), true),
                None => Run { bold: true, ..plain(&author) },
            });
        }
        let mut figures = Vec::new();
        figures.extend(owner.and_then(|o| words(o.get("subscriberCountText"))));
        let live = details.and_then(|d| d.get("isLiveContent")).and_then(Value::as_bool) == Some(true);
        match details.and_then(|d| d.get("viewCount")).and_then(Value::as_str) {
            Some(views) if !views.is_empty() => figures.push(format!("{} views", thousands(views))),
            _ => figures.extend(primary.and_then(|p| find(p, "videoViewCountRenderer")).and_then(|r| words(r.get("viewCount")).or_else(|| words(r.get("shortViewCount"))))),
        }
        figures.extend(primary.and_then(|p| words(p.get("dateText"))));
        match details.and_then(|d| d.get("lengthSeconds")).and_then(Value::as_str).and_then(|s| s.parse::<u64>().ok()) {
            Some(0) | None if live => figures.push(String::from("Live")),
            Some(seconds) if seconds > 0 => figures.push(duration(seconds)),
            _ => {}
        }
        if !figures.is_empty() {
            let joined = figures.join(" · ");
            runs.push(plain(&if runs.is_empty() { joined } else { format!(" · {joined}") }));
        }
        if !runs.is_empty() {
            self.block(Kind::Paragraph, runs);
        }
        self.note("Genesis can't play videos yet: here's what this one is, and what to watch next.");

        // The description, with its web addresses as links.
        let description = details.and_then(|d| d.get("shortDescription")).and_then(Value::as_str).unwrap_or("");
        if !description.trim().is_empty() {
            self.block(Kind::Heading(2), vec![plain("Description")]);
            let lines: Vec<&str> = description.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
            for line in lines.iter().take(MAX_DESCRIPTION_LINES) {
                let mut runs = Vec::new();
                let mut text = String::new();
                for (i, word) in line.split(' ').enumerate() {
                    if i > 0 {
                        text.push(' ');
                    }
                    if word.starts_with("https://") || word.starts_with("http://") {
                        if !text.is_empty() {
                            runs.push(plain(&core::mem::take(&mut text)));
                        }
                        runs.push(self.link(word, word, false));
                    } else {
                        text.push_str(word);
                    }
                }
                if !text.trim().is_empty() {
                    runs.push(plain(&text));
                }
                self.block(Kind::Paragraph, runs);
            }
            if lines.len() > MAX_DESCRIPTION_LINES {
                self.note("(The rest of the description is on YouTube.)");
            }
        }

        // What to watch next.
        let mut items = Vec::new();
        collect(find(data, "secondaryResults").unwrap_or(data), &mut items);
        let here = id.map(|id| format!("/watch?v={id}"));
        items.retain(|item| Some(&item.link) != here.as_ref());
        if !items.is_empty() {
            self.block(Kind::Heading(2), vec![plain("Up next")]);
            for item in &items {
                self.entry(item);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str, html: &str) -> Option<Document> {
        read(&Url::parse(url).unwrap(), html)
    }

    fn texts(document: &Document) -> Vec<String> {
        document.blocks.iter().map(Block::text).filter(|t| !t.is_empty()).collect()
    }

    #[test]
    fn finds_the_data_in_a_script() {
        let html = r#"<script>window["ytInitialData"] = {"a": 1};</script><script>var ytInitialPlayerResponse = {"b": [2]};var x = 1;</script>"#;
        assert_eq!(embedded(html, "ytInitialData").and_then(|d| d.get("a").cloned()), Some(Value::Number(String::from("1"))));
        assert!(embedded(html, "ytInitialPlayerResponse").is_some());
        assert!(embedded("ytInitialData is mentioned but never set", "ytInitialData").is_none());
    }

    #[test]
    fn reads_search_results() {
        let html = r#"<script>var ytInitialData = {"contents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[
            {"videoRenderer":{"videoId":"abc_DEF-123","title":{"runs":[{"text":"Lofi "},{"text":"beats"}]},"ownerText":{"runs":[{"text":"Lofi Girl"}]},
              "shortViewCountText":{"simpleText":"1.2M views"},"publishedTimeText":{"simpleText":"2 years ago"},"lengthText":{"simpleText":"1:02:03"}}},
            {"videoRenderer":{"videoId":"abc_DEF-123","title":{"simpleText":"The same video again"}}},
            {"lockupViewModel":{"contentId":"PL123","contentType":"LOCKUP_CONTENT_TYPE_PLAYLIST","contentImage":{"collectionThumbnailViewModel":{"primaryThumbnail":{"thumbnailViewModel":{"image":{"sources":[{"url":"https://i.ytimg.com/vi/x/hqdefault.jpg","width":480,"height":270}]},"overlays":[{"thumbnailBadgeViewModel":{"text":"12 videos"}}]}}}},
              "metadata":{"lockupMetadataViewModel":{"title":{"content":"Study mix"},"metadata":{"contentMetadataViewModel":{"metadataRows":[{"metadataParts":[{"text":{"content":"Someone"}}]}]}}}}}},
            {"shortsLockupViewModel":{"onTap":{"innertubeCommand":{"reelWatchEndpoint":{"videoId":"short1"}}},"overlayMetadata":{"primaryText":{"content":"A short"},"secondaryText":{"content":"5K views"}}}},
            {"videoRenderer":{"videoId":"bad id\"><script>","title":{"simpleText":"Not a real id"}}}
        ]}}]}}};</script>"#;
        let document = page("https://www.youtube.com/results?search_query=lofi+beats", html).unwrap();
        assert_eq!(document.title, "Results for “lofi beats” - YouTube");
        let texts = texts(&document);
        assert_eq!(texts[0], "Results for “lofi beats”");
        assert!(texts.contains(&String::from("Lofi beats")));
        assert!(texts.contains(&String::from("Lofi Girl · 1.2M views · 2 years ago · 1:02:03")));
        assert!(texts.contains(&String::from("Someone · 12 videos")));
        assert!(texts.contains(&String::from("5K views · Short")));
        assert!(!texts.iter().any(|t| t.contains("same video") || t.contains("Not a real id")));
        assert!(document.links.contains(&String::from("/watch?v=abc_DEF-123")));
        assert!(document.links.contains(&String::from("/playlist?list=PL123")));
        let pictures: Vec<&str> = document.images.iter().map(|p| p.source.as_str()).collect();
        assert_eq!(pictures, ["https://i.ytimg.com/vi/abc_DEF-123/mqdefault.jpg", "https://i.ytimg.com/vi/x/hqdefault.jpg", "https://i.ytimg.com/vi/short1/mqdefault.jpg"]);
        assert!(document.images[0].link.is_some());
    }

    #[test]
    fn reads_a_video_page() {
        let html = r#"<script>var ytInitialPlayerResponse = {"videoDetails":{"videoId":"vid1","title":"A talk","author":"Some Channel","channelId":"UC1","viewCount":"1234567","lengthSeconds":"754","isLiveContent":false,
            "shortDescription":"First line\nSee https://example.com/notes for more\n\nLast line",
            "thumbnail":{"thumbnails":[{"url":"https://i.ytimg.com/vi/vid1/default.jpg","width":120,"height":90},{"url":"https://i.ytimg.com/vi/vid1/maxresdefault.jpg","width":1920,"height":1080},{"url":"https://i.ytimg.com/vi/vid1/sddefault.jpg","width":640,"height":480}]}}};</script>
            <script>var ytInitialData = {"contents":{"twoColumnWatchNextResults":{"results":{"results":{"contents":[{"videoPrimaryInfoRenderer":{"title":{"runs":[{"text":"A talk"}]},"dateText":{"simpleText":"Mar 1, 2024"}}}]}},
            "secondaryResults":{"secondaryResults":{"results":[{"lockupViewModel":{"contentId":"vid2","contentType":"LOCKUP_CONTENT_TYPE_VIDEO","metadata":{"lockupMetadataViewModel":{"title":{"content":"Another talk"}}}}},
            {"lockupViewModel":{"contentId":"vid1","contentType":"LOCKUP_CONTENT_TYPE_VIDEO","metadata":{"lockupMetadataViewModel":{"title":{"content":"This one again"}}}}}]}}}}};</script>"#;
        let document = page("https://www.youtube.com/watch?v=vid1", html).unwrap();
        assert_eq!(document.title, "A talk - YouTube");
        let texts = texts(&document);
        assert_eq!(texts[0], "A talk");
        assert!(texts.contains(&String::from("Some Channel · 1,234,567 views · Mar 1, 2024 · 12:34")), "{texts:?}");
        assert!(texts.contains(&String::from("See https://example.com/notes for more")));
        assert!(texts.contains(&String::from("Another talk")));
        assert!(!texts.iter().any(|t| t == "This one again"));
        assert_eq!(document.images[0].source, "https://i.ytimg.com/vi/vid1/maxresdefault.jpg");
        assert!(document.links.contains(&String::from("https://example.com/notes")));
        assert!(document.links.contains(&String::from("/channel/UC1")));
    }

    #[test]
    fn the_front_page_suggests_searches() {
        let html = r#"<script>var ytInitialData = {"contents":{"feedNudgeRenderer":{"title":{"simpleText":"Try searching to get started"}}}};</script>"#;
        let document = page("https://www.youtube.com/", html).unwrap();
        assert_eq!(document.title, "YouTube");
        assert!(document.links.iter().any(|l| l.starts_with("https://www.youtube.com/results?search_query=")));
    }

    #[test]
    fn leaves_other_sites_alone() {
        assert!(page("https://example.com/", "<script>var ytInitialData = {};</script>").is_none());
        assert!(page("https://www.youtube.com/", "<p>No data here</p>").is_none());
    }

    #[test]
    fn formats_figures() {
        assert_eq!(thousands("1234567"), "1,234,567");
        assert_eq!(thousands("999"), "999");
        assert_eq!(duration(754), "12:34");
        assert_eq!(duration(3723), "1:02:03");
    }
}
