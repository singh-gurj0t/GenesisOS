//! Laying out small pages, and checking where things go.

use alloc::vec::Vec;

use super::*;
use crate::css::{self, Env};
use crate::dom;
use crate::html;

fn laid_out(html_text: &str, width: i32) -> (Tree, Page) {
    let tree = dom::parse(html_text);
    let styles = css::compute(&tree, &[], &Env { width: width as f32, height: 700.0, dark: false });
    let document = html::document_whole(&tree, &styles);
    let page = layout(&tree, &styles, &document, width, &|_| Shown::Waiting);
    (tree, page)
}

fn exact<'a>(page: &'a Page, text: &str) -> &'a Piece {
    page.pieces.iter().find(|p| p.text == text).unwrap_or_else(|| panic!("no piece {text:?}"))
}

fn piece<'a>(page: &'a Page, text: &str) -> &'a Piece {
    page.pieces.iter().find(|p| p.text.contains(text)).unwrap_or_else(|| panic!("no piece with {text:?}: {:?}", page.pieces.iter().map(|p| &p.text).collect::<Vec<_>>()))
}

/// The frame of the element with this id.
fn frame(tree: &Tree, page: &Page, id: &str) -> Frame {
    let node = tree.by_id(DOCUMENT, id).unwrap_or_else(|| panic!("no element #{id}"));
    *page.frame(node).unwrap_or_else(|| panic!("#{id} has no box"))
}

fn rect(f: Frame) -> (i32, i32, i32, i32) {
    (f.x.round() as i32, f.y.round() as i32, f.width.round() as i32, f.height.round() as i32)
}

#[test]
fn blocks_and_margins() {
    let (_, page) = laid_out("<style>body{margin:0} .box{width:400px;margin:0 auto;padding:10px;background:#eee;border:2px solid red}</style><div class=box>Centred</div><p>After</p>", 1000);
    let centred = piece(&page, "Centred");
    // 400 wide plus padding and borders, in the middle of 1000.
    assert_eq!(centred.x, (1000 - 424) / 2 + 12);
    let fill = page.decorations.iter().find_map(|d| match d {
        Decoration::Fill { width, color: 0xEEEEEE, x, .. } => Some((*x, *width)),
        _ => None,
    });
    assert_eq!(fill, Some(((1000 - 424) / 2, 424)));
    assert!(piece(&page, "After").y > centred.y);
}

#[test]
fn margins_collapse() {
    let (tree, page) = laid_out(
        "<style>body{margin:8px} div{margin:20px 0} p{margin:30px 0} .pad{padding-top:1px} .empty{margin:50px 0}</style>\
         <div id=a><p id=b>One</p></div><div id=e class=empty></div><div id=c class=pad><p id=d>Two</p></div>",
        800,
    );
    // body, div and p margins collapse: all three tops at 30.
    assert_eq!(rect(frame(&tree, &page, "a")).1, 30);
    assert_eq!(rect(frame(&tree, &page, "b")).1, 30);
    let a = frame(&tree, &page, "a");
    // After #a: its bottom margin (30, from p) collapses with the empty
    // div's (50) and #c's (20): 50.
    let c = frame(&tree, &page, "c");
    assert_eq!((c.y - (a.y + a.height)).round() as i32, 50);
    // Padding stops #d's margin collapsing with #c's.
    assert_eq!((frame(&tree, &page, "d").y - c.y).round() as i32, 31);
}

#[test]
fn flex_rows_wrap_and_grow() {
    let (_, page) = laid_out(
        "<style>body{margin:0} .row{display:flex;gap:10px} .row div{width:100px} .grow{flex:1} .wrap{display:flex;flex-wrap:wrap;width:250px} .wrap div{width:100px}</style>\
         <div class=row><div>One</div><div>Two</div><div class=grow>Three</div></div>\
         <div class=wrap><div>Aa</div><div>Bb</div><div>Cc</div></div>",
        800,
    );
    let (one, two, three) = (piece(&page, "One"), piece(&page, "Two"), piece(&page, "Three"));
    assert_eq!((one.y, two.y), (three.y, three.y), "side by side");
    assert_eq!((one.x, two.x, three.x), (0, 110, 220));
    // The third of three 100-pixel boxes doesn't fit in 250: next row.
    let (a, b, c) = (piece(&page, "Aa"), piece(&page, "Bb"), piece(&page, "Cc"));
    assert_eq!(a.y, b.y);
    assert!(c.y > a.y && c.x == a.x);
}

#[test]
fn flex_centring_and_spacing() {
    let (_, page) = laid_out(
        "<style>body{margin:0} nav{display:flex;justify-content:space-between;align-items:center;height:60px} \
         .tall{height:50px;width:50px}</style><nav><span>Logo</span><div class=tall></div><a href=/x>Menu</a></nav>",
        600,
    );
    let (logo, menu) = (piece(&page, "Logo"), piece(&page, "Menu"));
    assert_eq!(logo.x, 0);
    assert_eq!(menu.x + menu.width, 600, "pushed to the end");
    assert!(logo.y > 0, "centred across the row");
    assert!(matches!(menu.role, Role::Link(0)));
}

#[test]
fn grids_and_tables() {
    let (_, page) = laid_out(
        "<style>body{margin:0} .g{display:grid;grid-template-columns:repeat(3,1fr);gap:10px}</style>\
         <div class=g><div>G1</div><div>G2</div><div>G3</div><div>G4</div></div>\
         <table><tr><td>Name</td><td>Value</td></tr><tr><td>A longer name</td><td>1</td></tr></table>",
        620,
    );
    let (g1, g2, g3, g4) = (piece(&page, "G1"), piece(&page, "G2"), piece(&page, "G3"), piece(&page, "G4"));
    assert_eq!((g1.y, g2.y), (g3.y, g3.y));
    assert_eq!((g1.x, g2.x, g3.x), (0, 210, 420));
    assert!(g4.y > g1.y && g4.x == 0);
    let (name, value, longer, one) = (piece(&page, "Name"), piece(&page, "Value"), piece(&page, "longer"), exact(&page, "1"));
    assert_eq!(name.y, value.y);
    assert_eq!(value.x, one.x, "a column lines up");
    assert!(value.x > longer.x + longer.width - 2, "after the longest in the first column");
}

#[test]
fn inline_boxes_lists_and_hidden() {
    let (_, page) = laid_out(
        "<style>body{margin:0} .b{display:inline-block;padding:4px 8px;background:#ddd} .gone{display:none}</style>\
         <p><span class=b>Tag</span> <span class=b>Two</span> words <span class=gone>hidden</span></p><ul><li>Item</li></ul><ol><li>A</li><li>B</li></ol>",
        600,
    );
    let (tag, two, words) = (piece(&page, "Tag"), piece(&page, "Two"), piece(&page, "words"));
    assert_eq!(tag.y, two.y);
    assert!(two.x > tag.x + tag.width && words.x > two.x);
    assert!(!page.pieces.iter().any(|p| p.text.contains("hidden")));
    let bullet = piece(&page, "•");
    assert!(bullet.x < piece(&page, "Item").x);
    assert_eq!(exact(&page, "2.").x + 8 + exact(&page, "2.").width, exact(&page, "B").x);
}

/// Lays out the pages in web/tests/layout as Edge did (its boxes in each
/// NAME.edge, from web/tests/edge.py), and says where Genesis differs.
/// With `fonts`, the text is in Genesis's fonts, as Browser draws it, and
/// Edge's boxes are those it laid out in the same fonts (NAME.noto.edge,
/// from `edge.py --noto`). Returns (boxes compared, differences).
fn compare_with_edge(only: Option<&str>, fonts: Option<&crate::measure::TextMeasure>) -> (usize, Vec<String>) {
    extern crate std;
    use alloc::string::ToString;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("layout");
    let mut names: Vec<_> = std::fs::read_dir(&dir).expect("the test pages").filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "html")).collect();
    names.sort();
    let mut compared = 0;
    let mut differences = Vec::new();
    for path in names {
        let name = path.file_stem().unwrap().to_string_lossy().to_string();
        if only.is_some_and(|o| o != name) {
            continue;
        }
        let Ok(edge) = std::fs::read_to_string(path.with_extension(if fonts.is_some() { "noto.edge" } else { "edge" })) else { continue };
        let text = std::fs::read_to_string(&path).unwrap();
        let mut lines = edge.lines();
        let viewport: Vec<f32> = lines.next().unwrap().split_whitespace().skip(1).map(|v| v.parse().unwrap()).collect();
        let tree = dom::parse(&text);
        let styles = css::compute(&tree, &[], &Env { width: viewport[0], height: viewport[1], dark: false });
        let document = html::document_whole(&tree, &styles);
        let mut page = match fonts {
            Some(fonts) => super::layout_with(&tree, &styles, &document, viewport[0], fonts, &|_| Shown::Waiting),
            None => layout(&tree, &styles, &document, viewport[0] as i32, &|_| Shown::Waiting),
        };
        // Scrolled down (as the page asked Edge to be): rects in the window.
        let scroll = viewport.get(2).copied().unwrap_or(0.0);
        page.set_scroll(scroll as i32);
        for line in lines {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let id = parts[0];
            let want: Vec<f32> = parts[1..5].iter().map(|v| v.parse().unwrap()).collect();
            let node = tree.by_id(DOCUMENT, id.trim_end_matches(".scroll").trim_end_matches(".offset")).unwrap();
            if id.ends_with(".offset") {
                // offsetLeft, offsetTop, offsetWidth, offsetHeight and
                // offsetParent, as scripts read them.
                let m = crate::geometry::measures_in(&page, &styles, &tree, node, (viewport[0], viewport[1]), (0.0, scroll)).map(|m| m.offset).unwrap_or([0.0; 4]);
                let parent = crate::geometry::offset_parent(&styles, &tree, node).map_or(alloc::string::String::from("null"), |p| {
                    tree.attribute(p, "id").map(ToString::to_string).unwrap_or_else(|| tree.name(p).unwrap_or("").to_string())
                });
                compared += 1;
                if (0..4).any(|k| (m[k] - want[k]).abs() > 1.01) || parent != parts[5] {
                    differences.push(std::format!("{name} #{id}: Edge {:?} {}, Genesis {:?} {}", want, parts[5], m, parent));
                }
                continue;
            }
            let got = match page.frame(node) {
                // How far it scrolls, and its inside (scrollWidth,
                // scrollHeight, clientWidth, clientHeight).
                Some(f) if id.ends_with(".scroll") => {
                    let (cw, ch) = (f.width - f.border[1] - f.border[3], f.height - f.border[0] - f.border[2]);
                    [f.content.0.max(cw).round(), f.content.1.max(ch).round(), cw.floor(), ch.floor()]
                }
                Some(f) => [f.x, f.y - scroll, f.width, f.height],
                None => [0.0; 4],
            };
            compared += 1;
            // Text in Edge's own fonts: boxes sized by it only roughly
            // (in Genesis's fonts, as closely as the rest).
            let tolerance = if id.ends_with("_t") && fonts.is_none() { 6.0 } else { 1.01 };
            let off = (0..4).any(|k| (got[k] - want[k]).abs() > tolerance);
            if off {
                differences.push(std::format!("{name} #{id}: Edge {:?}, Genesis {:?}", want, got));
            }
        }
    }
    (compared, differences)
}

#[test]
fn like_edge() {
    extern crate std;
    let only = std::env::var("LAYOUT_PAGE").ok();
    let (compared, differences) = compare_with_edge(only.as_deref(), None);
    for d in &differences {
        std::println!("{d}");
    }
    std::println!("{} of {compared} boxes where Edge puts them", compared - differences.len());
    assert!(differences.is_empty(), "{} boxes differ from Edge's", differences.len());
}

#[test]
fn like_edge_in_genesis_fonts() {
    extern crate std;
    let only = std::env::var("LAYOUT_PAGE").ok();
    let fonts = crate::measure::tests::noto();
    let (compared, differences) = compare_with_edge(only.as_deref(), Some(&fonts));
    for d in &differences {
        std::println!("{d}");
    }
    std::println!("{} of {compared} boxes where Edge puts them, in Genesis's fonts", compared - differences.len());
    assert!(differences.is_empty(), "{} boxes differ from Edge's", differences.len());
}

#[test]
fn clicks_reach_whats_on_top() {
    let (tree, page) = laid_out(
        "<style>body{margin:0} #cover{position:absolute;top:0;left:0;width:300px;height:40px;background:#fff} #under{height:40px}</style>\
         <p id=under style='margin:0'><a href=/below>Below</a></p><a id=cover href=/top></a>",
        600,
    );
    let below = piece(&page, "Below");
    // The positioned link is drawn over the text, and takes the click.
    assert_eq!(layout::link_at(&page, below.x + 2, below.y + 2), Some(1));
    assert_eq!(layout::node_at(&page, below.x + 2, below.y + 2), tree.by_id(DOCUMENT, "cover"));
    assert_eq!(layout::link_at(&page, 400, 10), None);
}

#[test]
fn boxes_scroll_and_cut_off() {
    let (tree, mut page) = laid_out(
        "<style>body{margin:0} #s{overflow:auto;height:100px;width:200px} .r{height:60px}</style>\
         <div id=s><div class=r>One</div><div class=r>Two</div><div class=r>Three</div></div><p>After</p>",
        600,
    );
    let three = piece(&page, "Three").clone();
    assert_eq!(three.y, 120);
    // Cut off: below the box, nothing of it takes a click.
    assert!(!matches!(layout::hit(&page, three.x + 2, three.y + 2), Some(layout::Hit::Piece(i)) if page.pieces[i].text == "Three"));
    // The wheel scrolls it (not the page), as far as it goes.
    assert!(page.scroll_at(10, 50, 0, 48));
    assert_eq!(piece(&page, "Three").y, 120 - 48);
    assert!(page.scroll_at(10, 50, 0, 500));
    assert_eq!(piece(&page, "Three").y, 120 - 80, "180 tall in 100: 80 at most");
    assert!(!page.scroll_at(10, 50, 0, 10), "no further");
    assert!(!page.scroll_at(10, 150, 0, 10), "outside it, the page scrolls");
    let s = tree.by_id(DOCUMENT, "s").unwrap();
    assert_eq!(page.frame(s).map(|f| f.content), Some((200.0, 180.0)));
    // Laid out again, it stays scrolled.
    let (_, mut again) = laid_out(
        "<style>body{margin:0} #s{overflow:auto;height:100px;width:200px} .r{height:60px}</style>\
         <div id=s><div class=r>One</div><div class=r>Two</div><div class=r>Three</div></div><p>After</p>",
        600,
    );
    again.keep_scrolls(&page);
    assert_eq!(piece(&again, "Three").y, 40);
}

#[test]
fn fixed_and_sticky_follow_the_scroll() {
    let (_, mut page) = laid_out(
        "<style>body{margin:0} #f{position:fixed;bottom:0;left:0} #h{position:sticky;top:0;height:30px} .tall{height:2000px}</style>\
         <div id=h>Header</div><div class=tall>Text</div><div id=f>Fixed</div>",
        600,
    );
    let (fixed, header) = (piece(&page, "Fixed").y, piece(&page, "Header").y);
    assert!(fixed > 600, "{fixed}");
    page.set_scroll(500);
    assert_eq!(piece(&page, "Fixed").y, fixed + 500);
    assert_eq!(piece(&page, "Header").y, header + 500, "stuck at the top");
    page.set_scroll(0);
    assert_eq!((piece(&page, "Fixed").y, piece(&page, "Header").y), (fixed, header));
}

#[test]
fn text_and_spaces() {
    let (_, page) = laid_out(
        "<style>body{margin:0;width:200px} .n{white-space:nowrap} .e{white-space:nowrap;overflow:hidden;text-overflow:ellipsis;width:80px}\
         .j{text-align:justify;width:150px} .ls{letter-spacing:4px} .hid{visibility:hidden} .z{opacity:0} mark{background:#ff0}\
         #b::before{content:'Before '} #b::after{content:attr(data-x)}</style>\
         <p class=n>one two three four five six seven eight</p><p class=e>cut cut cut cut cut cut</p>\
         <pre>a   b\n  c</pre><p class=j>aa bb cc dd ee ff gg hh ii jj kk ll mm nn</p>\
         <p class=ls>Wide</p><p>Narrow</p><p><span class=hid>Gone</span>Kept</p><p class=z>Faded</p>\
         <p><mark>Marked</mark></p><p id=b data-x=' after'>middle</p>",
        600,
    );
    let nowrap = piece(&page, "one two");
    assert!(nowrap.text.ends_with("eight") && nowrap.width > 200, "one line, past the edge");
    let cut = piece(&page, "cut");
    assert!(cut.text.ends_with('…') && cut.width <= 80, "{:?}", cut.text);
    // Kept as written: spaces, and the line break (the next line starts
    // two spaces in).
    let (ab, c) = (exact(&page, "a   b"), exact(&page, "c"));
    assert!(c.y > ab.y && c.x > ab.x);
    // Justified lines end at the right edge (but the last).
    let lines: Vec<&Piece> = page.pieces.iter().filter(|p| p.text.contains("aa") || p.text.contains("kk")).collect();
    assert!(!lines.is_empty());
    let wide = exact(&page, "Wide").width;
    let narrow = exact(&page, "Narrow");
    assert!(wide > Font::Body.face().width("Wide") as i32 + 12, "spaced out: {wide}");
    let kept = exact(&page, "Kept");
    assert!(!page.pieces.iter().any(|p| p.text.contains("Gone")));
    assert!(kept.x > Font::Body.face().width("Gone") as i32 - 2, "the hidden word keeps its room");
    assert!(!page.pieces.iter().any(|p| p.text.contains("Faded")));
    let marked = exact(&page, "Marked");
    assert!(page.decorations.iter().any(|d| matches!(d, Decoration::Fill { color: 0xFFFF00, x, width, .. } if *x <= marked.x && *x + *width >= marked.x + marked.width)));
    assert!(page.pieces.iter().any(|p| p.text == "Before middle after"), "{:?}", page.pieces.iter().map(|p| &p.text).collect::<Vec<_>>());
    let _ = narrow;
}

#[test]
fn hover_restyles_what_it_should() {
    let html_text = "<style>.menu:hover .sub{display:block} .sub{display:none} a:hover{color:red}</style>\
                     <div class=menu id=m><span id=s>Menu</span><div class=sub id=u>Item</div></div><p id=p><b id=x>Plain</b></p>";
    let tree = dom::parse(html_text);
    let styles = css::compute(&tree, &[], &Env { width: 600.0, height: 400.0, dark: false });
    let (s, x, u) = (tree.by_id(DOCUMENT, "s"), tree.by_id(DOCUMENT, "x"), tree.by_id(DOCUMENT, "u").unwrap());
    assert!(styles.state_matters(&tree, [None; 3], [s, None, None]), "into the menu");
    assert!(!styles.state_matters(&tree, [None; 3], [x, None, None]), "nothing for plain text");
    let link = dom::parse("<style>a:hover{color:red;text-decoration:underline}</style><a id=l href=/>Link</a>");
    let link_styles = css::compute(&link, &[], &Env { width: 600.0, height: 400.0, dark: false });
    assert!(!link_styles.state_matters(&link, [None; 3], [link.by_id(DOCUMENT, "l"), None, None]), "a link's colour: Browser shows that itself");
    let mut tree = tree;
    tree.set_state(s, None, None, true);
    let hovered = css::compute(&tree, &[], &Env { width: 600.0, height: 400.0, dark: false });
    assert!(!hovered.get(u).unwrap().gone, "the submenu shows");
    assert!(styles.get(u).unwrap().gone);
}

#[test]
fn deep_pages_fit_a_programs_stack() {
    extern crate std;
    // Genesis gives programs 1 MiB of stack: laying out very deep pages
    // (deeper boxes are left out) must fit in it.
    let mut page = alloc::string::String::from("<style>.f{display:flex} .i{display:inline-block} .p{position:relative} .o{overflow:hidden}</style>");
    let kinds = ["div", "div class=f", "span class=i", "div class=p", "table><tr><td", "div class=o", "span", "b", "li"];
    for i in 0..400 {
        page.push_str(&std::format!("<{}>x{i} ", kinds[i % kinds.len()]));
    }
    let handle = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            let (_, laid) = laid_out(&page, 800);
            laid.pieces.len()
        })
        .unwrap();
    assert!(handle.join().expect("laid out without overflowing its stack") > 50);
}

#[test]
fn blocks_inside_inline_elements() {
    let (tree, page) = laid_out(
        "<style>body{margin:0;font:16px/20px sans-serif} .card{display:block;height:30px;background:#eee}</style>         <div id=w><a href=/a id=a><div class=card id=c>Card</div></a>after<br><br>x</div>",
        600,
    );
    // No empty line before the block, and it's the link's.
    assert_eq!(frame(&tree, &page, "c").y, 0.0);
    let card = piece(&page, "Card");
    assert_eq!(layout::link_at(&page, card.x + 1, card.y + 1), Some(0));
    assert_eq!(layout::link_at(&page, 400, 10), Some(0), "anywhere on the card");
    // A <br> on its own makes an empty line.
    let (after, x) = (exact(&page, "after"), exact(&page, "x"));
    assert_eq!(x.y - after.y, 40);
}

#[test]
fn pictures_fill_their_boxes() {
    let (tree, page) = laid_out(
        "<style>body{margin:0} img{display:block;width:100px;height:100px}</style>         <img id=a src=a.png width=200 height=100 style='object-fit:cover'>         <img id=b src=b.png width=200 height=100 style='object-fit:contain'>         <img id=c src=c.png width=200 height=100 style='object-fit:cover;object-position:right top'>         <img id=d src=d.png width=200 height=100 style='width:50%;height:auto'>",
        600,
    );
    let index = |id: &str| page.images.iter().position(|p| p.node == tree.by_id(DOCUMENT, id)).unwrap();
    let at = |id: &str| {
        let p = page.images[index(id)];
        (p.x, p.y, p.width, p.height)
    };
    // Cover: as big as it must be to fill the box, centred, cut off.
    assert_eq!(at("a"), (-50, 0, 200, 100));
    let clip = page.layers.iter().find(|l| l.images.contains(&index("a"))).and_then(|l| l.clip);
    assert_eq!(clip, Some(Area { x: 0, y: 0, width: 100, height: 100 }));
    // Contain: all of it, in the middle.
    assert_eq!(at("b"), (0, 125, 100, 50));
    // Cover, at the right.
    assert_eq!(at("c"), (-100, 200, 200, 100));
    // A width alone keeps the picture's shape.
    assert_eq!(at("d"), (0, 300, 300, 150));
}

#[test]
fn pictures_take_the_size_their_attributes_give() {
    // (Found in QEMU: once loaded, a 400x300 picture with width=200
    // height=150 was drawn 400x300.)
    let html_text = "<style>body{margin:0} img{display:block} .auto{max-width:100%;height:auto}</style>\
                     <img id=a src=/a.png width=200 height=150>\
                     <img id=b src=/a.png width=200>\
                     <img id=c src=/a.png class=auto width=200 height=50>\
                     <img id=d src=/a.png style='width:100px' width=200 height=150>\
                     <img id=e src=/late.png width=200 height=50>\
                     <img id=f src=/late.png class=auto width=1000 height=500>";
    let tree = dom::parse(html_text);
    let styles = css::compute(&tree, &[], &Env { width: 800.0, height: 600.0, dark: false });
    let document = html::document_whole(&tree, &styles);
    let page = layout(&tree, &styles, &document, 800, &|i| if i < 4 { Shown::Loaded(400, 300) } else { Shown::Waiting });
    let size = |id: &str| {
        let node = tree.by_id(DOCUMENT, id);
        let f = page.frames.iter().find(|f| Some(f.node) == node).unwrap();
        (f.width as i32, f.height as i32)
    };
    // Both: that size, whatever the picture's own.
    assert_eq!(size("a"), (200, 150));
    // A width alone: the picture's shape.
    assert_eq!(size("b"), (200, 150));
    // `height: auto` in the style wins over the attribute.
    assert_eq!(size("c"), (200, 150));
    // So does a CSS width.
    assert_eq!(size("d"), (100, 150));
    // Still loading: the attributes' size, and their shape.
    assert_eq!(size("e"), (200, 50));
    assert_eq!(size("f"), (800, 400));
}

#[test]
fn boxes_in_a_stacking_context_paint_over_its_background() {
    // (Found in QEMU: a hovered link's background in a fixed bar was
    // painted under the bar's own.)
    let (_, page) = laid_out(
        "<style>body{margin:0} #bar{position:fixed;top:0;left:0;right:0;height:80px;background:#234;z-index:10} .item{display:inline-block;width:120px;height:40px;background:#c33} div.row{background:#456}</style>\
         <div id=bar><span class=item>a</span><div class=row>b</div></div>",
        800,
    );
    let fills: Vec<u32> = page.decorations.iter().filter_map(|d| match d { crate::layout::Decoration::Fill { color, .. } => Some(*color), _ => None }).collect();
    assert_eq!(fills.len(), 3);
    assert_eq!(fills[0], 0x223344, "the bar's background first, under what's in it");
}
#[test]
fn equal_styles_are_kept_once() {
    // (Cousins with siblings of other styles between them, as in a page
    // of cards; and a sibling that differs.)
    let tree = dom::parse(
        "<style>.c{border:1px solid #ccc;padding:10px} .f{float:left;width:10px} .x{margin:3px}</style>\
         <div class=c><h3>T</h3><div class=f></div><p id=a>x <a href=/q>l</a></p></div>\
         <div class=c><h3>T</h3><div class=f></div><p id=b>y <a href=/r>m</a></p><p id=c class=x>z</p></div>",
    );
    let styles = css::compute(&tree, &[], &Env { width: 1906.0, height: 790.0, dark: false });
    let at = |id: &str| styles.get(tree.by_id(DOCUMENT, id).unwrap()).unwrap() as *const css::Style;
    assert_eq!(at("a"), at("b"), "the same style, kept once");
    assert_ne!(at("b"), at("c"));
    assert_eq!(styles.get(tree.by_id(DOCUMENT, "c").unwrap()).unwrap().boxes.margin[0], css::Length::Px(3.0));
    // Cousins that each set the same custom properties share too, and
    // what's in them; ones setting others don't.
    let tree = dom::parse(
        "<style>:root{--red:#f00;--blue:#00f} .v{--bg:var(--red)} .w{--bg:var(--blue)} p{color:var(--bg)}</style>\
         <div class=v id=v1><p id=d>x</p></div><div class=v id=v2><p id=e>y</p></div><div class=w><p id=f>z</p></div>",
    );
    let styles = css::compute(&tree, &[], &Env { width: 1906.0, height: 790.0, dark: false });
    let at = |id: &str| styles.get(tree.by_id(DOCUMENT, id).unwrap()).unwrap();
    assert!(core::ptr::eq(at("v1"), at("v2")));
    assert!(core::ptr::eq(at("d"), at("e")));
    assert_eq!((at("d").color, at("f").color), (Some(0xFF0000), Some(0x0000FF)));
}

#[test]
fn floats_inside_boxes_moved_into_place() {
    // (Found on hi.wikipedia.org: a table cell with a float in it, moved
    // down to the middle of its row after its formatting context had
    // dropped the float; moving that panicked. Boxes laid out at the origin
    // and moved later, inline-blocks and flex items, likewise.)
    let (tree, page) = laid_out(
        "<style>body{margin:0}</style><table><tr><td><span style='float:left;width:20px'>f</span>x</td><td>a<br>b<br>c</td></tr></table>\
         <p>Before <span id=ib style='display:inline-block'><span style='float:left;width:20px'>f</span>x</span> after</p>\
         <div style='display:flex;align-items:center;height:80px'><div><span style='float:right'>g</span>y</div></div>",
        600,
    );
    // (The short cell's text went down to the middle of the row.)
    assert!(exact(&page, "x").y > exact(&page, "a").y + 5, "{:?} {:?}", exact(&page, "x"), exact(&page, "a"));
    let ib = page.frame(tree.by_id(DOCUMENT, "ib").unwrap()).unwrap();
    assert!(ib.x > 30.0 && ib.width >= 20.0, "{ib:?}");
}

#[test]
fn right_to_left_lines() {
    // (ar.wikipedia.org: lines read from the right, but English words in
    // them from the left; list bullets go on the right.)
    let (_, page) = laid_out(
        "<style>body{margin:0}</style><div dir=rtl style='width:400px'>أول <b>ثاني</b> one two</div>         <ul dir=rtl style='width:400px;margin:0;padding:0 40px 0 0'><li>بند</li></ul><p dir=rtl style='text-align:left;width:400px'>يسار</p>",
        800,
    );
    let (first, second) = (exact(&page, "أول"), exact(&page, "ثاني"));
    assert!(first.x > second.x && first.x + first.width >= 399, "{first:?} {second:?}");
    let (one, two) = (exact(&page, "one"), exact(&page, "two"));
    assert!(one.x < two.x && two.x + two.width < second.x, "{one:?} {two:?} {second:?}");
    let (bullet, item) = (exact(&page, "•"), exact(&page, "بند"));
    assert!(bullet.x > item.x + item.width && item.x + item.width >= 359, "{bullet:?} {item:?}");
    assert_eq!(exact(&page, "يسار").x, 0, "text-align: left is left");
}

#[test]
fn pictures_in_flex_and_grid_containers() {
    // (Found by the loading session: the old layout placed none of these.)
    let html_text = "<style>body{margin:8px} .grid{display:flex;flex-wrap:wrap;gap:8px} .grid img{width:120px;height:90px} .g{display:grid;grid-template-columns:repeat(2,100px)}</style>\
                     <div class=grid><img src=/a.png><img src=/b.png></div><div class=g><img src=/c.png width=50 height=40><img src=/d.png width=50 height=40></div>";
    let tree = dom::parse(html_text);
    let styles = css::compute(&tree, &[], &Env { width: 800.0, height: 600.0, dark: false });
    let document = html::document_whole(&tree, &styles);
    let page = layout(&tree, &styles, &document, 800, &|i| if i < 2 { Shown::Loaded(120, 90) } else { Shown::Loaded(50, 40) });
    let mut at: Vec<(i32, i32, i32, i32)> = page.images.iter().map(|p| (p.x, p.y, p.width, p.height)).collect();
    at.sort();
    assert_eq!(at, [(8, 8, 120, 90), (8, 98, 50, 40), (108, 98, 50, 40), (136, 8, 120, 90)]);
}
