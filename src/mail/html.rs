//! Streaming tokenization avoids a recursive DOM walk on untrusted HTML.
use crate::error::{Error, Result};
use html5gum::{HtmlString, State, Token, Tokenizer};

pub fn clean(value: &str) -> String {
    let mut output = String::new();
    let mut empty = false;
    for line in value.lines() {
        // Drop invisible padding used in preview text and bidirectional controls.
        let line: String = line
            .chars()
            .filter(|ch| {
                !matches!(u32::from(*ch),
                    0xad | 0x34f | 0x61c | 0x115f | 0x1160 | 0x17b4 | 0x17b5 | 0x180e |
                    0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f | 0xfeff
                )
            })
            .collect();
        let line = line.trim_end();
        if line.is_empty() && empty {
            continue;
        }
        empty = line.is_empty();
        output.push_str(line);
        output.push('\n');
    }
    output.trim().replace('\u{a0}', " ")
}

/// How an inline style affects the text inside an element.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Unchanged,
    /// Nothing inside can become visible again.
    Hidden,
    /// Zero font size. Newsletters set it on layout wrappers to remove gaps and
    /// restore the size on the text inside.
    Collapsed,
    /// A font size of its own, which ends an inherited zero.
    Sized,
}
impl Style {
    fn parse(style: &str) -> Self {
        let mut result = Self::Unchanged;
        for (name, value) in style.split(';').filter_map(|d| d.split_once(':')) {
            let value = value.to_ascii_lowercase();
            let value = value.trim().trim_end_matches("!important").trim_end();
            match name.trim().to_ascii_lowercase().as_str() {
                "display" if value == "none" => return Self::Hidden,
                "visibility" if value == "hidden" => return Self::Hidden,
                "max-height" | "opacity" if zero(value) => return Self::Hidden,
                "font-size" => result = Self::size(value),
                // The size is the first length, optionally joined to a line height.
                "font" => {
                    if let Some(size) = value
                        .split_ascii_whitespace()
                        .filter_map(|v| v.split('/').next())
                        .find(|v| {
                            zero(v) || v.ends_with(char::is_alphabetic) && number(v).is_some()
                        })
                    {
                        result = Self::size(size);
                    }
                }
                _ => {}
            }
        }
        result
    }
    fn size(value: &str) -> Self {
        let relative = value.ends_with('%') || value.ends_with("em") && !value.ends_with("rem");
        if zero(value) {
            Self::Collapsed
        } else if relative || matches!(value, "inherit" | "unset" | "smaller" | "larger") {
            Self::Unchanged
        } else {
            Self::Sized
        }
    }
}
fn number(value: &str) -> Option<f64> {
    value
        .trim_end_matches(|c: char| c == '%' || c.is_ascii_alphabetic())
        .parse()
        .ok()
}
fn zero(value: &str) -> bool {
    number(value) == Some(0.0)
}
fn marker(tag: &str) -> &'static str {
    match tag {
        "b" | "strong" => "**",
        "i" | "em" => "*",
        "s" | "del" | "strike" => "~~",
        "code" => "\x60",
        "pre" => "\n\x60\x60\x60\n",
        _ => "",
    }
}

fn closes_paragraph(tag: &str) -> bool {
    const BLOCKS: &[&str] = &[
        "address",
        "article",
        "aside",
        "blockquote",
        "dd",
        "details",
        "dialog",
        "div",
        "dl",
        "dt",
        "fieldset",
        "figcaption",
        "figure",
        "footer",
        "form",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hgroup",
        "hr",
        "li",
        "main",
        "menu",
        "nav",
        "ol",
        "p",
        "pre",
        "search",
        "section",
        "table",
        "ul",
    ];
    BLOCKS.contains(&tag)
}

/// Content that is never part of the visible text, with the tokenizer state its
/// start tag selects. Tag-like text inside scripts and styles is data.
fn inert(tag: &str) -> Option<State> {
    match tag {
        "title" => Some(State::RcData),
        "script" => Some(State::ScriptData),
        "style" | "iframe" | "noembed" | "noframes" => Some(State::RawText),
        "noscript" | "template" => Some(State::Data),
        _ => None,
    }
}

fn void_element(tag: &str) -> bool {
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source",
        "track", "wbr",
    ];
    VOID.contains(&tag)
}

/// An element to drop up to its end tag. Counting descendants of the same name
/// finds that tag in constant space, however deep the markup is nested.
struct Skipped {
    name: HtmlString,
    depth: usize,
}
impl Skipped {
    fn new(name: HtmlString) -> Self {
        Self { name, depth: 1 }
    }
    fn open(&mut self, name: &HtmlString) {
        if self.name == *name {
            self.depth = self.depth.saturating_add(1);
        }
    }
    /// Reports whether this end tag closes the skipped element.
    fn close(&mut self, name: &HtmlString) -> bool {
        if self.name == *name {
            self.depth = self.depth.saturating_sub(1);
        }
        self.depth == 0
    }
    /// HTML lets `</p>` be omitted. Without it the rest of the message would
    /// stay hidden.
    fn ends_before(&self, tag: &str) -> bool {
        self.name.as_slice() == b"p" && closes_paragraph(tag)
    }
}

pub fn markdown(html: &str) -> Result<String> {
    convert(html, true)
}

/// Convert without link targets, which would crowd out the text of an excerpt.
pub fn excerpt(html: &str) -> Result<String> {
    convert(html, false)
}

fn convert(html: &str, links: bool) -> Result<String> {
    if html.len() > 4 * 1024 * 1024 {
        return Err(Error::Limit);
    }
    let mut out = String::new();
    // Track inert content apart from hidden elements, so a paragraph inside a
    // template cannot end a hidden one outside it. Hiding only tidies the text.
    // When malformed markup is ambiguous, prefer showing it.
    let mut inside_inert: Option<Skipped> = None;
    let mut inside_hidden: Option<Skipped> = None;
    // Any descendant with a size of its own ends this state for good. Text that
    // follows it directly in the wrapper is rare and better shown than lost.
    let mut inside_collapsed: Option<Skipped> = None;
    let mut link = None;
    let mut tokens = Tokenizer::new(html);
    while let Some(Ok(token)) = tokens.next() {
        if out.len() > 8 * 1024 * 1024 {
            return Err(Error::Limit);
        }
        match token {
            Token::StartTag(t) => {
                let tag = String::from_utf8_lossy(&t.name);
                if let Some(element) = &mut inside_inert {
                    element.open(&t.name);
                    continue;
                }
                if let Some(state) = inert(&tag) {
                    // XHTML and SVG write empty elements such as <title/>.
                    if !t.self_closing {
                        tokens.set_state(state);
                        inside_inert = Some(Skipped::new(t.name));
                    }
                    continue;
                }
                if let Some(element) = &mut inside_hidden {
                    if !element.ends_before(&tag) {
                        element.open(&t.name);
                        continue;
                    }
                    inside_hidden = None;
                }
                let attr = |name: &str| {
                    t.attributes
                        .get(name.as_bytes())
                        .map(|v| String::from_utf8_lossy(v).into_owned())
                        .unwrap_or_default()
                };
                let style = Style::parse(&attr("style"));
                let container = !t.self_closing && !void_element(&tag);
                if t.attributes.contains_key(b"hidden".as_slice()) || style == Style::Hidden {
                    if container {
                        inside_hidden = Some(Skipped::new(t.name));
                    }
                    continue;
                }
                if let Some(element) = &mut inside_collapsed {
                    if style == Style::Sized || element.ends_before(&tag) {
                        inside_collapsed = None;
                    } else {
                        element.open(&t.name);
                    }
                }
                if style == Style::Collapsed && container && inside_collapsed.is_none() {
                    inside_collapsed = Some(Skipped::new(t.name.clone()));
                }
                match &*tag {
                    "img" => out.push_str(attr("alt").trim()),
                    "p" | "div" | "tr" | "section" => out.push_str("\n\n"),
                    "br" => out.push('\n'),
                    "li" => out.push_str("\n- "),
                    "blockquote" => out.push_str("\n> "),
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        out.push_str("\n\n");
                        out.push_str(
                            &"#".repeat(
                                tag.strip_prefix('h')
                                    .and_then(|n| n.parse().ok())
                                    .unwrap_or(1),
                            ),
                        );
                        out.push(' ');
                    }
                    "a" => {
                        let mut href = attr("href");
                        if href.len() > 100
                            && let Some(n) = href.find(['?', '#'])
                        {
                            href.truncate(n);
                        }
                        if links
                            && (href.starts_with("https://") || href.starts_with("http://"))
                            && !href.contains(['\n', '\r'])
                        {
                            link = Some((out.len(), href));
                        }
                    }
                    name => out.push_str(marker(name)),
                }
            }
            Token::EndTag(t) => {
                let tag = String::from_utf8_lossy(&t.name);
                if let Some(element) = &mut inside_inert {
                    if element.close(&t.name) {
                        inside_inert = None;
                    }
                    continue;
                }
                if let Some(element) = &mut inside_hidden {
                    if element.close(&t.name) || element.ends_before(&tag) {
                        inside_hidden = None;
                    }
                    continue;
                }
                if let Some(element) = &mut inside_collapsed
                    && (element.close(&t.name) || element.ends_before(&tag))
                {
                    inside_collapsed = None;
                }
                match &*tag {
                    "p" | "div" | "td" | "th" | "tr" | "section" | "h1" | "h2" | "h3" | "h4"
                    | "h5" | "h6" => out.push_str("\n\n"),
                    "a" => {
                        if let Some((start, url)) = link.take()
                            && let Some(text) = out.get(start..)
                            && !text.trim().is_empty()
                            && text != url
                        {
                            out.insert(start, '[');
                            out.push_str("](");
                            out.push_str(&url);
                            out.push(')');
                        }
                    }
                    name => out.push_str(marker(name)),
                }
            }
            Token::String(s)
                if inside_inert.is_none()
                    && inside_hidden.is_none()
                    && inside_collapsed.is_none() =>
            {
                out.push_str(&String::from_utf8_lossy(&s));
            }
            _ => {}
        }
    }
    Ok(clean(&out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn omitted_end_tags_never_hide_the_rest_of_the_message() {
        for html in [
            "<head><title>title</title><body><p>shown",
            "<p style='display:none'>preheader<p>shown</p>",
            "<head><title>title</title><p>shown",
            "<p hidden>hide<div>shown</div>",
            "<p hidden>hide<table><tr><td>shown</td></tr></table>",
            "<div><p hidden>hide</div>shown",
            "<embed hidden src=x><p>shown</p>",
            "<div hidden><div>nested</div><p>hidden<p>hidden</div>shown",
        ] {
            assert_eq!(markdown(html).unwrap(), "shown", "{html}");
        }
    }

    #[test]
    fn nested_markup_cannot_end_outer_element() {
        for html in [
            "<p hidden>hide<template><p>inert</p></template></p><div>shown</div>",
            "<head><template><body>inert</body></template></head><body>shown</body>",
            "<p hidden><template><template></template><p>inert</template>hide<p>shown",
            "<p hidden><script>let x = '</p><p>inert';</script>hide<div>shown</div>",
            "<head><style>p:after { content: '<body>inert' }</style><p>shown",
            "<div hidden><p hidden>hide</div>shown",
            "<template><p hidden>hide</template>shown",
            "<div hidden><span hidden>hide</div>shown",
            "<p hidden><noscript><p>inert</p></noscript>hide<p>shown",
            "<div hidden>hide<div class=spacer />hide</div>hide</div><p>shown",
            "<div hidden><html><head><meta x></div><p>shown",
        ] {
            assert_eq!(markdown(html).unwrap(), "shown", "{html}");
        }
    }

    #[test]
    fn inert_elements_hide_only_their_own_content() {
        for html in [
            "<head><title/></head><body><p>shown</p></body>",
            "<svg viewBox='0 0 1 1'><title/><path/></svg><p>shown</p>",
            "<iframe src=x><p style='display:none'>inert</p></iframe><p>shown",
            "<noembed><b>inert</b></noembed><p>shown",
            "<script>if(a<b)c()</script><p>shown",
            "<span hidden /><p>shown",
        ] {
            assert_eq!(markdown(html).unwrap(), "shown", "{html}");
        }
    }

    #[test]
    fn zero_font_size_on_a_wrapper_hides_only_unsized_text() {
        for html in [
            "<td style='font-size:0px;padding:9px'><div style='font-size:13px'>shown</div></td>",
            "<div style='FONT-SIZE: 0 !important'>hide<table><tr><td style='font-size:0px'>hide\
             <p style='font:italic 400 14px/20px Arial'>shown</p></table></div>",
            "<td style='font-size:0'><div style='display:none'><p style='font-size:9px'>hide</p>\
             </div><b style='font-size:1rem'></b>shown</td>",
            "<td style='line-height:0'>shown</td>",
            "<span style='font-size:0'>hide<i style='font-size:100%'>hide</i></span>shown",
            "<span style='font:0/0 a'>hide</span><span style='font:inherit'>shown</span>",
            "<p style='font-size:0'>hide<p>shown",
            "<span style='font-size:0.0em'>hide</span><span style='opacity:0.9'>shown</span>",
            "<div style='max-height:0px;overflow:hidden'><p style='font-size:9px'>hide</p></div>shown",
        ] {
            let text = markdown(html).unwrap().replace('*', "");
            assert_eq!(text, "shown", "{html}");
        }
    }

    #[test]
    fn excerpts_omit_link_targets() {
        let html = "<p>See <a href='https://a.test/?utm_source=x'>your booking</a></p>";
        assert_eq!(excerpt(html).unwrap(), "See your booking");
    }

    #[test]
    fn deep_nesting_does_not_fail_conversion() {
        for name in ["div", "template"] {
            let (open, close) = (format!("<{name}>"), format!("</{name}>"));
            let html = format!(
                "<div hidden>{}{}</div><p>shown",
                open.repeat(50_000),
                close.repeat(50_000)
            );
            assert_eq!(markdown(&html).unwrap(), "shown", "{name}");
        }
    }
}
