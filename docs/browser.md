# Browser

Browser reads web pages, over HTTPS (Genesis's own TLS) or HTTP, the way a
reader view shows them: their text, headings, lists, links and code, in the
desktop's fonts and colours. Pages with style sheets are drawn in their own
colours and laid out as boxes, as in Chrome, pages' scripts run on
Genesis's own JavaScript engine, and loading never makes the window wait. It's an ordinary app from the boot drive
(`browser &` in the terminal starts it too), and its window can be resized,
snapped and maximized.

[Limits](limits.md#browser) lists what it can't do yet.

## Tabs, addresses and links

Browser has **tabs**: **+** or Ctrl+T opens one, **×** or Ctrl+W closes it,
and Ctrl+Tab goes to the next. A new tab shows search boxes for the web,
Wikipedia and YouTube, with the first ready to type in.

Type an address in the bar at the top, or some words to search for them
(with DuckDuckGo Lite). Click a link to follow it; **←** and **→** (or
Alt+Left and Alt+Right) go back and forward, and Ctrl+L goes to the address
bar. **Ctrl+click** a link to open it in a new tab behind this one.

**Ctrl+F** finds words on the page: every match is highlighted, and Enter
(or the arrows) goes from one to the next.

## Loading

**Loading never makes you wait**: pages, style sheets, scripts and pictures
come over threads of their own, up to six connections at a time to each
site (as in Chrome), kept open and used again, so the window and every
other tab go on working; each tab loads on its own, with a spinner in its
tab and a bar under the toolbar, and **Esc** (or **Stop**, where Reload
was) stops it. A page **shows as it arrives**: once its first part is in
(and the style sheets found so far), then more as the rest comes.

Browser keeps the files pages use (an **HTTP cache**, in memory and in
`/data/Browser/cache`, up to 64 MB) for as long as their sites say, and
asks a site whether a file that may have changed has (`ETag`,
`Last-Modified`), so pages come faster the next time; `genesis://cache`
says how much is kept, and clears it.

## Bookmarks and history

The **star** beside the address (or Ctrl+D) **bookmarks** the page; the new
tab page lists the bookmarks and the pages visited lately, and **Ctrl+H**
shows the whole **history**, with a link to clear it. As you type in the
address bar, it **suggests** bookmarks and pages you've visited (pick one
with the arrow keys or the mouse). Bookmarks and history are kept in
`/data/Browser` on the GENESIS drive (encrypted with your other files, if
that's on).

## Forms, downloads and pictures

**Forms work**: type in a page's boxes and press Enter or its button (search
boxes, mostly; both kinds, GET and POST, are sent). Pages the server sends
compressed (gzip) are unpacked.

Files that aren't pages (a PDF, say) are **downloaded** to
`/data/Downloads` as they arrive, while you go on browsing; the **downloads
list** (Ctrl+Shift+Y, or `genesis://downloads`; Ctrl+J is the script
console) shows each one's progress, speed and time left, with a link to
stop it. A link to a picture shows the picture.

Pictures (PNG, JPEG, GIF, WebP and SVG) come in after the page, several at
once, while you read; the status bar counts them (Wikipedia's article on
cats: its 40-odd pictures in a few seconds).

## Cookies

**Cookies** work, so sites keep you signed in and remember your settings:
each site gets back only its own, and only with its pages (never with
pictures from other sites, which is how sites track people across the
web). Sites can't set them for domains they aren't in, and the SameSite and
Secure rules are kept. `genesis://cookies` lists the sites with cookies, to
remove one or all; those meant to last are kept in `/data/Browser`, the
rest go when Browser closes.

## Style sheets and layout

A page that marks its main content (Wikipedia's articles, say) shows just
that, without the site's menus.

**Style sheets count**: a page with them is drawn in its own colours on its
own background, as in Chrome (others keep Genesis's look). Browser reads
the page's `<style>`s and the sheets it links to (and `@import`s: up to 48
sheets and 8 MB of them), with
`@media` (the window's width, dark or light), CSS variables (`var()`), and
the cascade's rules (specificity, `!important`, the `style` attribute,
inheritance). What they decide: what's hidden (`display: none`,
`visibility`, text only for screen readers), what's a block and what runs
on in a line (a menu's items), bold, italic, sizes, colours, backgrounds,
centred or right-aligned text, underlines, capitals and list bullets.

And **pages are laid out as boxes**, as in Chrome: margins, padding,
borders and rounded backgrounds; widths, maximum widths and columns centred
by auto margins; flexbox rows and columns (growing, shrinking, wrapping,
gaps, `justify-content`, `align-items`); grids; tables, with columns as
wide as their contents need; inline boxes (tags, buttons); and pictures and
fields at their CSS sizes. **Floats** and **positioned boxes** (relative,
absolute, fixed and sticky) go where Chrome puts them, layered by
`z-index`, and boxes with `overflow` scroll on their own (the wheel scrolls
the box under the pointer first). Old pages' attributes count too (`bgcolor`,
`width`, `align`, `<center>`, `cellpadding`, `<font>`), so Hacker News
looks like itself.

**Text is Genesis's own** ([Text and fonts](text-and-fonts.md)): pages are
set in Noto at the sizes and weights their CSS asks for (italic and
monospace too), shaped and broken into lines by `text/`, so Hindi, Punjabi
and Arabic read as they should. Lines are as tall as Chrome makes them
(taller where Devanagari or Arabic needs the room), and `monospace` is
shrunk as Chrome does. **Right-to-left pages** (`dir="rtl"` or
`direction: rtl`, as Arabic Wikipedia's) run from the right: their lines
(with any left-to-right words in them kept in order), list bullets, flex
rows, grid columns and table columns. Tab titles and text boxes'
placeholders in other scripts are drawn in these fonts too. Browser reads
the fonts from the boot drive
(`/boot/genesis/fonts`, about 2.6 MB) the first time a page needs them, and
keeps the glyphs it has drawn (up to 4 MB) and the lines it has shaped.
Buttons the page styles look as it styles them (their background and
border, their words in its colour and font, as big as Chrome makes them);
others look like Genesis's own. A button shows only the words its page
shows: an icon button's label for screen readers isn't drawn.

The **Reader** button beside the address (or Alt+R) shows a page as a
reader view instead: just its main text, in one column; pages without style
sheets always show that way.

## Scripts

**Pages' scripts run**, on Genesis's own [JavaScript
engine](#the-javascript-engine): the page is read into a tree (a DOM) that
scripts change through `document` (`getElementById`, `querySelector`,
`createElement`, `textContent`, `innerHTML`, `classList`, `style`,
attributes and the rest). Clicks, buttons and forms go to the page's
scripts first (`addEventListener`, `onclick`, `preventDefault`), their
timers run while the page is shown, and what they change shows at once.
Scripts the page links to are fetched too, all at once (up to 32, of up to
1 MB each), and so are those its scripts add (`<script src>`).

Pages' scripts can **measure the page**: `getBoundingClientRect`,
`offsetWidth` and the rest, `getComputedStyle`, `matchMedia`, scrolling,
and `ResizeObserver` and `IntersectionObserver`.

Scripts **load data** the way they do in Chrome: `fetch` (with `Request`,
`Response`, `Headers`, `Blob`, `AbortController`), `XMLHttpRequest` (its
`progress`, `abort` and `timeout` too), `URL`, `URLSearchParams` and
`FormData`, answered later, through the page's event loop, while the page
goes on; bodies read as text, JSON or a `Blob` (an `ArrayBuffer` too, once
the engine has typed arrays). **WebSockets** work (`ws://` and `wss://`,
through Genesis's own TLS), text and binary. All under the same rules:
another site's answer only if it allows it (CORS, with preflights), cookies only to the page's own site unless the
script asks and the site allows, nothing from an HTTPS page to HTTP, and
nothing from a site on the internet to your local network.
`document.cookie` works, without the HttpOnly cookies sites keep from
scripts.

**Ctrl+J** shows what they logged, and their errors; the status bar says
when there were some. A page that's only put together by scripts, which
can't do it here, says so, instead of showing nothing.

## Video and sound

Pages' **`<video>` and `<audio>` play**: VP9 or AV1 pictures with Opus
sound, in WebM or fragmented MP4, from an address (`<video src>`, or the
first `<source>` of a type Browser plays) or fed by the page's scripts
through **Media Source Extensions** (`MediaSource` and `SourceBuffer`,
which is how YouTube and most big sites stream). A video is drawn in its
box, letterboxed, in the page's layers (what the page puts over it stays
over it); without a size from the page, it takes its picture's. Pictures
are decoded on threads of their own, a few ahead; sound goes to the sound
card a little ahead, and the picture follows the sound card's clock.

With `controls`, Browser draws its own controls along the bottom: play
and pause, the time, a bar (what's buffered, and where it is; click to go
there), mute, and full screen (for videos). Click the picture to play or
pause. **Full screen** fills the window with the video (the page's own
button can ask too: `requestFullscreen()`); Esc leaves it.

As in Chrome, media may start playing by itself (`autoplay`, or a script's
`play()`) only if it's muted, until you've clicked or typed on the page.

Scripts get the whole media element (`play()`, `pause()`, `currentTime`,
`buffered`, `seekable`, `playbackRate`, `volume`, the events in the order
the HTML spec gives, `getVideoPlaybackQuality()`), `MediaSource` and
`SourceBuffer` (appending, `remove`, `timestampOffset`, append windows,
`changeType`), `TimeRanges`, `MediaError`, `URL.createObjectURL` for a
MediaSource, and `MediaSource.isTypeSupported`, which answers only for what
Browser can play. [Video in web pages](media.md) says how it's built and
tested, and what's missing.

## YouTube in Browser

YouTube's pages are a script and data, so Browser reads the data: search
results, channels and playlists show as a list of videos with their
thumbnails, channel, views, age and length, and a video's page shows its
picture, figures, description (with its links) and what to watch next. Type
**yt** and some words in the address bar to search YouTube
(`yt lofi music`). **Alt+R** on a YouTube page loads it as served instead:
YouTube's own page and scripts, as Chrome runs them (and Alt+R again goes
back). [Video in web pages](media.md#youtube) says how far YouTube's own
player gets.

## Keys

| Keys | What they do |
|---|---|
| Ctrl+T, or **+** | New tab |
| Ctrl+W, or **×** | Close the tab |
| Ctrl+Tab | Next tab |
| Ctrl+click | Open a link in a new tab behind this one |
| ← and →, or Alt+Left and Alt+Right | Back and forward |
| Ctrl+L | The address bar |
| Ctrl+F | Find on the page |
| Ctrl+D, or the star | Bookmark the page |
| Ctrl+H | History |
| Alt+R, or **Reader** | Reader view (on YouTube: its own page as served) |
| Esc, or **Stop** | Stop loading the page (or leave a video's full screen) |
| Ctrl+Shift+Y | The downloads list |
| Ctrl+J | The script console: what the page's scripts logged, and their errors |
| Ctrl+Shift+P | How long Browser's own drawing took (in the status bar and the terminal) |

## The JavaScript engine

Browser runs pages' scripts with the same engine as the `js` command in the
terminal. It runs modern JavaScript: classes (fields, private names, static
blocks), generators, `async`/`await` (which suspends, as in browsers),
async generators and `for await`, destructuring, spread, `?.` and `??`,
tagged templates, labels, getters and setters, BigInt, Proxy and Reflect,
Symbol and iterators, Map, Set, WeakMap and WeakRef, typed arrays,
ArrayBuffer and DataView, regular expressions (lookarounds, named groups,
`\p{...}` Unicode properties), Date, JSON, Intl basics, promises and
timers. [How it's built](#how-its-built) says how it runs them.

## How it's built

Browser is `programs/browser` (its `player` decodes and draws pages'
videos and plays their sound). The crates for the web, each tested on the
build machine (see [Testing](testing.md#tests-on-the-build-machine)):

- **`web/`**: the Browser's hardware-free half: addresses, HTTP responses,
  cookies (keeping them, and which to send where), reading HTML into a tree
  (a DOM, built the way browsers build it, with CSS selectors), style sheets
  and each element's style (the cascade, `@media`, `var()`), laying the page
  out as boxes (`boxes`: block and inline layout, flexbox, grid, tables,
  measuring text through `measure`, which `text/` answers in Browser), the
  tree into a reader view's document (forms included), running the page's
  scripts (`document`, elements, events, `window`, timers) and their
  requests (`fetch`, `XMLHttpRequest`, `WebSocket`, under CORS; `network`:
  kept in flight and answered later, through the event loop), the HTTP
  cache's rules (`cache`: freshness, revalidation, `Vary`, size limits),
  WebSockets' handshake and frames (`websocket`), `<video>`, `<audio>`
  and Media Source Extensions for scripts (`media`, on
  [`genesis-media`](media.md)'s model), laying it out in lines,
  what a form sends and where, a JSON reader (without recursion, so deep
  nesting can't overflow a stack), and reading YouTube's pages from their
  data.
- **`http/`**: HTTP/1.1 for streaming downloads, hardware-free: a program's
  request checked (nothing in it can add headers) and written out, and an
  answer read as it arrives (its head, then its body framed by a length, by
  chunks or by the connection closing), and whether the connection may carry
  another request; and upgrading a connection to a WebSocket (101 Switching
  Protocols), after which its bytes pass both ways.
- **`js/`**: Genesis's JavaScript engine: scripts and modules are read into
  a syntax tree (with the language's early errors), their names resolved,
  compiled to bytecode and run by a register machine, with objects kept by
  shape and inline caches, and the built-in objects. JavaScript calls don't
  use the program's stack, so recursion can go 10,000 deep; reference
  counting plus a cycle collector frees memory. About 140 times faster than
  the tree-walking interpreter it replaced (`js/bench/RESULTS.md`), and it
  passes 91% of test262's language and built-in tests that it runs
  (`cargo run -p genesis-js --release --example test262`, driven by
  `js/tools/test262.py`).

HTTPS comes from Genesis's own TLS ([Networking](networking.md#https)), and
pictures from [`image/`](architecture.md#image).
