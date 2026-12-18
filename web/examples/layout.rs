//! Lays a saved page out as Browser would, and prints where its text and
//! boxes go: for finding out why a site looks wrong.
//!
//!   cargo run -p genesis-web --example layout -- page.html [sheet.css] [width]
//!
//! The style sheet stands in for every `<link rel=stylesheet>` on the page.

use genesis_web::css::{self, Env};
use genesis_web::layout::{Decoration, Shown};
use genesis_web::{boxes, dom, html};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let page = std::fs::read(&args[1]).expect("the page");
    let sheet = args.get(2).filter(|a| a.ends_with(".css")).map(|path| std::fs::read_to_string(path).expect("the sheet"));
    let width: i32 = args.iter().skip(2).find_map(|a| a.parse().ok()).unwrap_or(1088);
    let tree = dom::parse(&String::from_utf8_lossy(&page));
    let env = Env { width: width as f32, height: 640.0, dark: false };
    let linked: Vec<_> = match &sheet {
        Some(text) => css::links(&tree, &env).into_iter().map(|(node, _)| (node, css::parse(text))).collect(),
        None => Vec::new(),
    };
    let start = std::time::Instant::now();
    let styles = css::compute(&tree, &linked, &env);
    eprintln!("styles: {:?}", start.elapsed());
    let document = html::document_whole(&tree, &styles);
    eprintln!("document: {:?}", start.elapsed());
    if std::env::var("STYLES").is_ok() {
        for node in tree.descendants(dom::DOCUMENT) {
            if let (Some(name), Some(style)) = (tree.name(node), styles.get(node)) {
                eprintln!("{node:4} {name:8} {:?} {:?} width {:?}", style.boxes.kind, style.align, style.boxes.width);
            }
        }
    }
    let laid = boxes::layout(&tree, &styles, &document, width, &|_| Shown::Waiting);
    eprintln!("{} nodes, {} pieces, laid out in {:?}, {} high", tree.nodes.len(), laid.pieces.len(), start.elapsed(), laid.height);
    for decoration in &laid.decorations {
        if let Decoration::Fill { x, y, width, height, color, .. } = decoration {
            println!("fill   {x:5} {y:5} {width:5}x{height:<5} #{color:06x}");
        }
    }
    for piece in &laid.pieces {
        println!("text   {:5} {:5} {:5}  {}", piece.x, piece.y, piece.width, piece.text);
    }
}
