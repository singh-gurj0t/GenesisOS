//! The page's elements' states: the one the pointer is over (`:hover`),
//! the one clicked last that takes the focus (`:focus`); and the page
//! styled and drawn again when that changes how it looks.

use genesis_web::dom::Tree;

use crate::{Tab, render, with_sheets};

/// Whether an element takes the focus when clicked.
fn focusable(tree: &Tree, node: usize) -> bool {
    match tree.name(node) {
        Some("input" | "textarea" | "select" | "button" | "summary" | "iframe") => true,
        Some("a" | "area") => tree.attribute(node, "href").is_some(),
        Some(_) => tree.attribute(node, "tabindex").is_some() || tree.attribute(node, "contenteditable").is_some(),
        None => false,
    }
}

impl Tab {
    /// The pointer is over `node` now (`None`: off the page).
    pub(crate) fn hover(&mut self, node: Option<usize>) {
        self.change_state(|_, [_, focus, active]| [node, focus, active]);
    }

    /// The pointer pressed on `node`: the element there that takes the
    /// focus (if any) has it now.
    pub(crate) fn press(&mut self, node: Option<usize>) {
        self.change_state(|tree, [hover, _, _]| {
            let mut focus = node;
            while let Some(n) = focus {
                if focusable(tree, n) {
                    break;
                }
                focus = tree.parent(n);
            }
            [hover, focus, None]
        });
    }

    /// Sets the states, and styles the page again if that shows.
    fn change_state(&mut self, wanted: impl FnOnce(&Tree, [Option<usize>; 3]) -> [Option<usize>; 3]) {
        let rendered = {
            let mut borrowed;
            let tree: &mut Tree = match (&self.scripts, &mut self.tree) {
                (Some(scripts), _) => {
                    borrowed = scripts.page.borrow_mut();
                    &mut borrowed.tree
                }
                (None, Some(tree)) => tree,
                (None, None) => return,
            };
            let before = [tree.hover, tree.focus, tree.active];
            let after = wanted(tree, before);
            if after == before {
                return;
            }
            let matters = self.styles.as_ref().is_some_and(|styles| styles.state_matters(tree, before, after));
            tree.set_state(after[0], after[1], after[2], matters);
            if !matters {
                None
            } else if let Some(load) = self.load.as_mut().filter(|load| load.committed) {
                // A page still coming in: its style sheets are with its
                // loading until it's all in.
                Some(with_sheets(load, tree, &self.env, |sheets| render(tree, sheets, &self.env, self.reader)))
            } else {
                Some(render(tree, &self.sheets, &self.env, self.reader))
            }
        };
        if let Some((document, styles)) = rendered {
            let hovered = self.hovered;
            self.styles = styles;
            self.replace_document(document);
            self.hovered = hovered;
        }
    }
}
