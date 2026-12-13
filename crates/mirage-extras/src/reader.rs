//! Reader-mode extraction and single-file archiving.
//!
//! Extraction is Readability-style: noise elements are detached, candidate
//! nodes are scored by text length, comma count and link density, and the
//! score is propagated to ancestors. The winning subtree (plus qualifying
//! siblings) becomes the article, which is also converted to clean Markdown by
//! a DOM walker.
//!
//! The archiver serialises the DOM itself so it can replace `<link
//! rel=stylesheet>` nodes with inline `<style>` blocks and rewrite `<img src>`
//! to `data:` URIs using bytes supplied by the caller.

use crate::error::{ExtrasError, ExtrasResult};
use base64::Engine as _;
use ego_tree::{NodeId, NodeRef};
use scraper::{ElementRef, Html, Node, Selector};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Article {
    pub title: String,
    pub byline: Option<String>,
    pub content_html: String,
    pub text_content: String,
    pub markdown: String,
}

const CANDIDATE_TAGS: &[&str] = &[
    "p",
    "div",
    "article",
    "section",
    "main",
    "td",
    "pre",
    "blockquote",
];

const NOISE_SELECTOR: &str = "script, style, noscript, template, svg, iframe, form, nav, footer, aside, [role=\"navigation\"], [aria-hidden=\"true\"]";

/// Extract the main article from a full HTML document.
pub fn extract_article(html: &str) -> ExtrasResult<Article> {
    let mut document = Html::parse_document(html);

    let title = extract_title(&document);
    let byline = extract_byline(&document);

    // Detach noise before scoring so link farms in nav/footer cannot win.
    let noise = selector(NOISE_SELECTOR)?;
    let noise_ids: Vec<NodeId> = document.select(&noise).map(|el| el.id()).collect();
    for id in noise_ids {
        if let Some(mut node) = document.tree.get_mut(id) {
            node.detach();
        }
    }

    let candidate_sel = selector(&CANDIDATE_TAGS.join(", "))?;
    let anchor_sel = selector("a")?;

    let mut scores: HashMap<NodeId, f64> = HashMap::new();
    for el in document.select(&candidate_sel) {
        let text = normalized_text(&el);
        let len = text.chars().count();
        if len < 25 {
            continue;
        }
        let link_len: usize = el
            .select(&anchor_sel)
            .map(|a| normalized_text(&a).chars().count())
            .sum();
        let density = link_len as f64 / len as f64;
        if density > 0.5 {
            continue;
        }
        let commas = text.matches(',').count() as f64;
        let mut score = (1.0 + commas + (len as f64 / 100.0).min(3.0)) * (1.0 - density);
        match el.value().name() {
            "article" | "main" => score *= 1.5,
            "pre" => score *= 0.5,
            _ => {}
        }
        add_score(&mut scores, el.id(), score);
        if let Some(parent) = el.parent() {
            add_score(&mut scores, parent.id(), score * 0.5);
            if let Some(grandparent) = parent.parent() {
                add_score(&mut scores, grandparent.id(), score * 0.25);
            }
        }
    }

    let best = document
        .select(&candidate_sel)
        .filter_map(|el| scores.get(&el.id()).map(|s| (el, *s)))
        .max_by(|a, b| a.1.total_cmp(&b.1));

    let (selected, fallback_used) = match best {
        Some((el, best_score)) if best_score > 0.0 => {
            let mut selected = vec![el];
            if let Some(parent) = el.parent() {
                for sibling in parent.children().filter_map(ElementRef::wrap) {
                    if sibling.id() == el.id() {
                        continue;
                    }
                    if !CANDIDATE_TAGS.contains(&sibling.value().name()) {
                        continue;
                    }
                    if let Some(score) = scores.get(&sibling.id()) {
                        if *score >= best_score * 0.2 {
                            selected.push(sibling);
                        }
                    }
                }
            }
            (selected, false)
        }
        _ => {
            let body_sel = selector("body")?;
            let body = document
                .select(&body_sel)
                .next()
                .ok_or_else(|| ExtrasError::Reader("document has no body element".into()))?;
            (vec![body], true)
        }
    };

    let mut content_html = String::from("<div class=\"mirage-reader\">");
    let mut text_parts = Vec::new();
    for el in &selected {
        content_html.push_str(&el.html());
        let text = normalized_text(el);
        if !text.is_empty() {
            text_parts.push(text);
        }
    }
    content_html.push_str("</div>");

    let text_content = text_parts.join("\n\n");
    if text_content.trim().is_empty() {
        return Err(ExtrasError::Reader("no readable text found".into()));
    }
    if fallback_used && text_content.chars().count() < 25 {
        return Err(ExtrasError::Reader(
            "document is too short for reader mode".into(),
        ));
    }

    let markdown = html_to_markdown(&content_html)?;

    Ok(Article {
        title,
        byline,
        content_html,
        text_content,
        markdown,
    })
}

/// Convert an HTML fragment to Markdown.
pub fn html_to_markdown(html: &str) -> ExtrasResult<String> {
    let fragment = Html::parse_fragment(html);
    let mut out = String::new();
    for child in fragment.tree.root().children() {
        md_block(&child, &mut out);
    }
    Ok(tidy_markdown(&out))
}

/// Render Markdown back to HTML (used by reader-mode export and previews).
pub fn markdown_to_html(markdown: &str) -> String {
    use pulldown_cmark::{html, Options, Parser};
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let parser = Parser::new_ext(markdown, options);
    let mut out = String::new();
    html::push_html(&mut out, parser);
    out
}

/// Inline every stylesheet and image supplied by the callbacks.
///
/// `fetch_css` receives the raw `href`; `fetch_image` receives the raw `src`
/// and returns `(mime, bytes)`. Missing resources are left untouched.
pub fn archive_single_file(
    html: &str,
    fetch_css: &mut dyn FnMut(&str) -> Option<String>,
    fetch_image: &mut dyn FnMut(&str) -> Option<(String, Vec<u8>)>,
) -> ExtrasResult<String> {
    let document = Html::parse_document(html);
    let mut replacements: HashMap<NodeId, String> = HashMap::new();
    let mut attr_overrides: HashMap<NodeId, Vec<(String, String)>> = HashMap::new();

    let link_sel = selector("link[rel~=\"stylesheet\"][href]")?;
    for link in document.select(&link_sel) {
        let Some(href) = link.attr("href") else {
            continue;
        };
        if let Some(css) = fetch_css(href) {
            let safe = css.replace("</style", "<\\/style");
            replacements.insert(link.id(), format!("<style>{safe}</style>"));
        }
    }

    let img_sel = selector("img[src]")?;
    for img in document.select(&img_sel) {
        let Some(src) = img.attr("src") else {
            continue;
        };
        if let Some((mime, bytes)) = fetch_image(src) {
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            attr_overrides.insert(
                img.id(),
                vec![
                    ("src".into(), format!("data:{mime};base64,{encoded}")),
                    ("srcset".into(), String::new()),
                ],
            );
        }
    }

    let mut out = String::from("<!DOCTYPE html>\n");
    for child in document.tree.root().children() {
        serialize_node(&child, &mut out, &replacements, &attr_overrides);
    }
    Ok(out)
}

fn selector(css: &str) -> ExtrasResult<Selector> {
    Selector::parse(css).map_err(|e| ExtrasError::Reader(format!("bad selector {css}: {e:?}")))
}

fn add_score(scores: &mut HashMap<NodeId, f64>, id: NodeId, score: f64) {
    *scores.entry(id).or_insert(0.0) += score;
}

fn extract_title(document: &Html) -> String {
    for css in ["title", "meta[property=\"og:title\"]", "h1"] {
        let Ok(sel) = Selector::parse(css) else {
            continue;
        };
        if let Some(el) = document.select(&sel).next() {
            let text = if el.value().name() == "meta" {
                el.attr("content").unwrap_or("").trim().to_string()
            } else {
                normalized_text(&el)
            };
            if !text.is_empty() {
                return text;
            }
        }
    }
    "Untitled".to_string()
}

fn extract_byline(document: &Html) -> Option<String> {
    for (css, attr) in [
        ("meta[name=\"author\"]", Some("content")),
        ("meta[property=\"article:author\"]", Some("content")),
        ("[rel=\"author\"]", None),
        (".byline", None),
        (".author", None),
    ] {
        let Ok(sel) = Selector::parse(css) else {
            continue;
        };
        if let Some(el) = document.select(&sel).next() {
            let text = match attr {
                Some(name) => el.attr(name).unwrap_or("").trim().to_string(),
                None => normalized_text(&el),
            };
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

fn normalized_text(el: &ElementRef<'_>) -> String {
    collapse_ws(&el.text().collect::<String>())
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Collapse whitespace runs to one space but keep leading/trailing spaces, so
/// inline nodes do not run together ("Hello <b>bold</b> and").
fn collapse_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn tidy_markdown(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut blank_run = 0;
    for line in md.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        out.push_str(trimmed_end);
        out.push('\n');
    }
    out.trim().to_string()
}

fn md_block(node: &NodeRef<'_, Node>, out: &mut String) {
    match node.value() {
        Node::Text(text) => out.push_str(&collapse_text(&text.text)),
        Node::Element(el) => match el.name() {
            "script" | "style" | "noscript" | "template" | "svg" | "iframe" => {}
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = el.name()[1..].parse::<usize>().unwrap_or(1);
                out.push_str("\n\n");
                out.push_str(&"#".repeat(level));
                out.push(' ');
                md_inline_children(node, out);
                out.push_str("\n\n");
            }
            "p" => {
                out.push_str("\n\n");
                md_inline_children(node, out);
                out.push_str("\n\n");
            }
            "blockquote" => {
                let mut inner = String::new();
                md_inline_children(node, &mut inner);
                out.push_str("\n\n");
                for line in inner.trim().lines() {
                    out.push_str("> ");
                    out.push_str(line);
                    out.push('\n');
                }
                out.push('\n');
            }
            "pre" => {
                let raw: String = node
                    .children()
                    .filter_map(|c| match c.value() {
                        Node::Text(t) => Some(t.text.to_string()),
                        _ => None,
                    })
                    .collect();
                out.push_str("\n\n```\n");
                out.push_str(raw.trim_end());
                out.push_str("\n```\n\n");
            }
            "ul" | "ol" => {
                out.push_str("\n\n");
                let mut index = 1;
                for child in node.children().filter_map(ElementRef::wrap) {
                    if child.value().name() != "li" {
                        continue;
                    }
                    if el.name() == "ol" {
                        out.push_str(&format!("{index}. "));
                        index += 1;
                    } else {
                        out.push_str("- ");
                    }
                    md_inline_children(&child, out);
                    out.push('\n');
                }
                out.push('\n');
            }
            "hr" => out.push_str("\n\n---\n\n"),
            "table" => {
                out.push_str("\n\n");
                for row in node.children().filter_map(ElementRef::wrap) {
                    if row.value().name() != "tr" {
                        continue;
                    }
                    let cells: Vec<String> = row
                        .children()
                        .filter_map(ElementRef::wrap)
                        .map(|cell| collapse_ws(&cell.text().collect::<String>()))
                        .collect();
                    out.push_str(&cells.join(" | "));
                    out.push('\n');
                }
                out.push('\n');
            }
            "br" => out.push_str("  \n"),
            _ => {
                for child in node.children() {
                    md_block(&child, out);
                }
            }
        },
        _ => {
            for child in node.children() {
                md_block(&child, out);
            }
        }
    }
}

fn md_inline_children(node: &NodeRef<'_, Node>, out: &mut String) {
    for child in node.children() {
        md_inline(&child, out);
    }
}

fn md_inline(node: &NodeRef<'_, Node>, out: &mut String) {
    match node.value() {
        Node::Text(text) => out.push_str(&collapse_text(&text.text)),
        Node::Element(el) => match el.name() {
            "script" | "style" | "noscript" | "template" | "svg" | "iframe" => {}
            "br" => out.push_str("  \n"),
            "a" => {
                let href = el.attr("href").unwrap_or("");
                out.push('[');
                md_inline_children(node, out);
                out.push_str("](");
                out.push_str(href);
                out.push(')');
            }
            "img" => {
                let alt = el.attr("alt").unwrap_or("");
                let src = el.attr("src").unwrap_or("");
                out.push_str(&format!("![{alt}]({src})"));
            }
            "strong" | "b" => {
                out.push_str("**");
                md_inline_children(node, out);
                out.push_str("**");
            }
            "em" | "i" => {
                out.push('*');
                md_inline_children(node, out);
                out.push('*');
            }
            "code" => {
                out.push('`');
                let raw: String = node
                    .children()
                    .filter_map(|c| match c.value() {
                        Node::Text(t) => Some(t.text.to_string()),
                        _ => None,
                    })
                    .collect();
                out.push_str(&collapse_ws(&raw));
                out.push('`');
            }
            _ => md_inline_children(node, out),
        },
        _ => {}
    }
}

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

fn serialize_node(
    node: &NodeRef<'_, Node>,
    out: &mut String,
    replacements: &HashMap<NodeId, String>,
    attr_overrides: &HashMap<NodeId, Vec<(String, String)>>,
) {
    match node.value() {
        Node::Document | Node::Fragment => {
            for child in node.children() {
                serialize_node(&child, out, replacements, attr_overrides);
            }
        }
        Node::Doctype(dt) => {
            out.push_str("<!DOCTYPE ");
            out.push_str(&dt.name);
            out.push_str(">\n");
        }
        Node::Text(text) => escape_text(&text.text, out),
        Node::Comment(_) => {}
        Node::ProcessingInstruction(_) => {}
        Node::Element(el) => {
            if let Some(replacement) = replacements.get(&node.id()) {
                out.push_str(replacement);
                return;
            }
            let name = el.name();
            out.push('<');
            out.push_str(name);
            let mut attrs: Vec<(String, String)> = el
                .attrs()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            if let Some(overrides) = attr_overrides.get(&node.id()) {
                for (key, value) in overrides {
                    if let Some(slot) = attrs.iter_mut().find(|(k, _)| k == key) {
                        slot.1 = value.clone();
                    } else {
                        attrs.push((key.clone(), value.clone()));
                    }
                }
            }
            for (key, value) in attrs {
                out.push(' ');
                out.push_str(&key);
                out.push_str("=\"");
                escape_attr(&value, out);
                out.push('"');
            }
            out.push('>');
            if VOID_ELEMENTS.contains(&name) {
                return;
            }
            if name == "script" || name == "style" {
                for child in node.children() {
                    if let Node::Text(text) = child.value() {
                        out.push_str(&text.text);
                    }
                }
            } else {
                for child in node.children() {
                    serialize_node(&child, out, replacements, attr_overrides);
                }
            }
            out.push_str("</");
            out.push_str(name);
            out.push('>');
        }
    }
}

fn escape_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn escape_attr(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"<!DOCTYPE html>
<html><head>
<title>The Long Read</title>
<meta name="author" content="Ada Lovelace">
<style>body{color:red}</style>
<script>window.tracker = 1;</script>
</head><body>
<nav><a href="/a">Home</a><a href="/b">About</a><a href="/c">Contact</a></nav>
<header><h1>Site banner</h1></header>
<article>
  <h2>A real heading</h2>
  <p>This is the first paragraph of the article, and it has commas, clauses, and enough text to score well above the navigation links that surround it.</p>
  <p>Second paragraph with a <a href="https://example.com/source">source link</a> and more prose that continues for a while so the density stays low.</p>
  <ul><li>First point</li><li>Second point</li></ul>
  <pre><code>let x = 1;</code></pre>
</article>
<aside><a href="/x">ad</a><a href="/y">ad</a></aside>
<footer>Copyright notice</footer>
</body></html>"#;

    #[test]
    fn extracts_article_and_drops_noise() {
        let article = extract_article(FIXTURE).unwrap();
        assert_eq!(article.title, "The Long Read");
        assert_eq!(article.byline.as_deref(), Some("Ada Lovelace"));
        assert!(article.content_html.contains("first paragraph"));
        assert!(article.content_html.contains("A real heading"));
        assert!(!article.content_html.contains("window.tracker"));
        assert!(!article.content_html.contains("Copyright"));
        assert!(!article.content_html.contains("Home"));
        assert!(article.text_content.contains("Second paragraph"));
    }

    #[test]
    fn markdown_conversion_has_structure() {
        let article = extract_article(FIXTURE).unwrap();
        assert!(
            article.markdown.contains("## A real heading"),
            "{}",
            article.markdown
        );
        assert!(article
            .markdown
            .contains("[source link](https://example.com/source)"));
        assert!(article.markdown.contains("- First point"));
        assert!(article.markdown.contains("```"));
        assert!(!article.markdown.contains("<p>"));
    }

    #[test]
    fn link_density_penalises_link_farms() {
        let html = r#"<html><body>
        <div id="links"><a href="/1">one</a><a href="/2">two</a><a href="/3">three</a><a href="/4">four</a></div>
        <div id="prose"><p>Real content, with punctuation, that is long enough to be selected as the article body by the scorer because it has many words and very few links inside it.</p></div>
        </body></html>"#;
        let article = extract_article(html).unwrap();
        assert!(article.content_html.contains("Real content"));
        assert!(!article.content_html.contains("three"));
    }

    #[test]
    fn empty_document_is_an_error() {
        let err = extract_article("<html><body><script>x()</script></body></html>");
        assert!(matches!(err, Err(ExtrasError::Reader(_))));
    }

    #[test]
    fn archiver_inlines_css_and_images() {
        let html = r#"<html><head><link rel="stylesheet" href="a.css"></head>
        <body><img src="pic.png" alt="p"><p>hi</p></body></html>"#;
        let mut css = |href: &str| (href == "a.css").then(|| "body{color:red}".to_string());
        let mut img = |src: &str| {
            (src == "pic.png").then(|| ("image/png".to_string(), vec![0x89, 0x50, 0x4e, 0x47]))
        };
        let out = archive_single_file(html, &mut css, &mut img).unwrap();
        assert!(out.contains("<style>body{color:red}</style>"));
        assert!(out.contains("data:image/png;base64,"));
        assert!(!out.contains("href=\"a.css\""));
        assert!(out.contains("alt=\"p\""));
        assert!(out.starts_with("<!DOCTYPE html>"));
    }

    #[test]
    fn archiver_leaves_missing_resources_alone() {
        let html = r#"<html><head><link rel="stylesheet" href="missing.css"></head><body><img src="x.png"></body></html>"#;
        let mut css = |_: &str| None;
        let mut img = |_: &str| None;
        let out = archive_single_file(html, &mut css, &mut img).unwrap();
        assert!(out.contains("href=\"missing.css\""));
        assert!(out.contains("src=\"x.png\""));
    }

    #[test]
    fn markdown_escapes_and_handles_inline_formatting() {
        let md =
            html_to_markdown("<p>Hello <strong>bold</strong> and <em>italic</em> &amp; more</p>")
                .unwrap();
        assert_eq!(md, "Hello **bold** and *italic* & more");
    }

    #[test]
    fn markdown_renders_back_to_html() {
        let html = markdown_to_html("# Title\n\n- one\n- two\n\n**bold**");
        assert!(html.contains("<h1>Title</h1>"));
        assert!(html.contains("<li>one</li>"));
        assert!(html.contains("<strong>bold</strong>"));
    }
}
