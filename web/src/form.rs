//! Sending a form: its fields' answers, encoded the way forms are
//! (`name=value&...`), and where they go.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::html::{Control, Document};
use crate::url::{Url, encode_query};

/// Where form `form` sends its answers and, for a POST, what it sends (a
/// GET's answers go in the address). `typed` gives what's in each box now
/// (by field), `button` is the button that sent it, if one did, and `page`
/// is where the page's links are relative to.
pub fn submit(document: &Document, form: usize, typed: &dyn Fn(usize) -> Option<String>, button: Option<usize>, page: Option<&Url>) -> Option<(Url, Option<String>)> {
    let mut answers = Vec::new();
    for (i, field) in document.fields.iter().enumerate() {
        if field.form != form || field.name.is_empty() {
            continue;
        }
        let value = match field.control {
            Control::Submit if button == Some(i) => field.value.clone(),
            Control::Submit | Control::Button => continue,
            Control::Check if !field.checked => continue,
            Control::Text { .. } => typed(i).unwrap_or_else(|| field.value.clone()),
            _ => field.value.clone(),
        };
        answers.push(format!("{}={}", encode_query(&field.name), encode_query(&value)));
    }
    let answers = answers.join("&");
    let form = document.forms.get(form)?;
    let action = form.action.trim();
    let mut target = match page {
        Some(page) => page.join(action)?,
        None => Url::parse(action)?,
    };
    if form.post {
        return Some((target, Some(answers)));
    }
    let path = target.path.split('?').next().unwrap_or("/").to_string();
    target.path = format!("{path}?{answers}");
    Some((target, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::parse;

    #[test]
    fn sends_answers() {
        let document = parse(
            r#"<form action="/search?old=1"><input type=hidden name=t value=h><input name=q value=cats><select name=lang><option value=en>English</select>
            <input type=checkbox name=a checked><input type=checkbox name=b><input type=submit name=go value="Go"><input type=submit name=lucky value="Lucky"></form>
            <form method=post action="https://example.com/login"><input name=user><input type=password name=pw></form>"#,
        );
        let page = Url::parse("https://example.com/dir/page").unwrap();
        // What was typed replaces what the box held; the button pressed is sent.
        let typed = |field: usize| (field == 1).then(|| String::from("big dogs & cats"));
        let (url, body) = submit(&document, 0, &typed, Some(5), Some(&page)).unwrap();
        assert_eq!(url.to_string(), "https://example.com/search?t=h&q=big+dogs+%26+cats&lang=en&a=on&go=Go");
        assert_eq!(body, None);
        // Enter in a box: no button.
        let (url, _) = submit(&document, 0, &|_| None, None, Some(&page)).unwrap();
        assert_eq!(url.to_string(), "https://example.com/search?t=h&q=cats&lang=en&a=on");
        // A POST sends its answers rather than putting them in the address.
        let typed = |field: usize| Some(String::from(if field == 7 { "me" } else { "x y" }));
        let (url, body) = submit(&document, 1, &typed, None, Some(&page)).unwrap();
        assert_eq!((url.to_string().as_str(), body.as_deref()), ("https://example.com/login", Some("user=me&pw=x+y")));
        // From a page with no address (the start page), only full addresses.
        let start = parse("<form action='https://lite.duckduckgo.com/lite/'><input name=q></form><form action='/x'><input name=q></form>");
        let typed = |_| Some(String::from("rust"));
        assert_eq!(submit(&start, 0, &typed, None, None).unwrap().0.to_string(), "https://lite.duckduckgo.com/lite/?q=rust");
        assert_eq!(submit(&start, 1, &typed, None, None), None);
    }
}