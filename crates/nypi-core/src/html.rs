//! HTML, both ways. From text, HTML that cannot carry script: escaping, and Markdown with raw
//! HTML shown as text and only safe link targets, for the HTML export (decision D53); the board
//! page applies the same rules. And from a web page, the text a reader sees (`web_fetch`).

use std::sync::OnceLock;

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag};
use regex::Regex;

/// Markdown as HTML that cannot carry script: raw HTML in the text is shown as text, and links
/// and images keep only web, mail, and in-page targets.
pub fn markdown(text: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let events = Parser::new_ext(text, options).map(|event| match event {
        Event::Html(html) | Event::InlineHtml(html) => Event::Text(html),
        Event::Start(Tag::Link { link_type, dest_url, title, id }) => {
            Event::Start(Tag::Link { link_type, dest_url: safe_url(dest_url), title, id })
        }
        Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
            Event::Start(Tag::Image { link_type, dest_url: safe_url(dest_url), title, id })
        }
        other => other,
    });
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events);
    html
}

fn safe_url(url: CowStr<'_>) -> CowStr<'_> {
    let lower = url.trim().to_ascii_lowercase();
    let allowed = ["http://", "https://", "mailto:", "#"].iter().any(|p| lower.starts_with(p));
    if allowed { url } else { CowStr::Borrowed("#") }
}

pub fn is_image_type(mime: &str) -> bool {
    mime.strip_prefix("image/").is_some_and(|sub| {
        !sub.is_empty() && sub.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
    })
}

pub fn is_base64(data: &str) -> bool {
    data.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// HTML as the text a reader sees: scripts, styles, and comments dropped, blocks on lines of
/// their own, tags removed, entities decoded, and whitespace collapsed. A page cut off where its
/// reader stopped reading may end inside a script, a style, a comment, or a tag: what is left of
/// it is dropped too (decision D134), never shown as the page's text.
pub(crate) fn html_to_text(html: &str) -> String {
    struct Patterns {
        hidden: Regex,
        block: Regex,
        cell: Regex,
        tag: Regex,
        entity: Regex,
    }
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| Patterns {
        // One pattern, so whichever begins first in the text wins: a `<script>` in a comment is
        // the comment's, a `<!--` in a script the script's. A self-closed tag hides nothing.
        hidden: Regex::new(
            &["script", "style", "noscript", "template", "svg"].iter().fold(
                r"(?is)<!--.*?(?:-->|\z)".to_string(),
                |pattern, tag| {
                    // Only the first two hide what follows to the end, as they do in a browser.
                    let end = if matches!(*tag, "script" | "style") { r"|\z" } else { "" };
                    format!(r"{pattern}|<{tag}\b(?:[^>]*[^>/])?>.*?(?:</{tag}\s*>{end})")
                },
            ),
        )
        .expect("pattern compiles"),
        block: Regex::new(
            r"(?i)</?(?:p|div|br|hr|li|tr|h[1-6]|section|article|header|footer|nav|main|aside|table|thead|tbody|ul|ol|dl|dt|dd|pre|blockquote|title|form|figure|figcaption)\b[^>]*>",
        )
        .expect("pattern compiles"),
        cell: Regex::new(r"(?i)</?(?:td|th)\b[^>]*>").expect("pattern compiles"),
        tag: Regex::new(r"</?[a-zA-Z!?][^>]*(?:>|\z)").expect("pattern compiles"),
        entity: Regex::new(r"&(#[xX][0-9a-fA-F]{1,6}|#[0-9]{1,7}|[a-zA-Z][a-zA-Z0-9]{1,31});").expect("pattern compiles"),
    });
    let text = patterns.hidden.replace_all(html, " ");
    let text = patterns.block.replace_all(&text, "\n");
    let text = patterns.cell.replace_all(&text, " ");
    let text = patterns.tag.replace_all(&text, "");
    // Decoded after the tags are gone, in one pass, so `&lt;b&gt;` stays text and `&amp;lt;`
    // stays `&lt;`.
    let text = patterns.entity.replace_all(&text, |found: &regex::Captures| {
        decode_entity(&found[1]).map(String::from).unwrap_or_else(|| found[0].to_string())
    });
    let lines: Vec<String> = text
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    lines.join("\n")
}

/// The character an entity's name (without `&` and `;`) stands for; None for one not known.
fn decode_entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        return char::from_u32(code).filter(|c| *c != '\0');
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "middot" => '·',
        "bull" => '•',
        "deg" => '°',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "times" => '×',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_decode_once_and_unknown_ones_stay() {
        assert_eq!(html_to_text("a &amp;amp; b &unknown; &#0; c"), "a &amp; b &unknown; &#0; c");
        assert_eq!(html_to_text("x < y and y > z"), "x < y and y > z", "a bare < is text, not a tag");
        assert_eq!(html_to_text("<td>1</td><td>2</td>"), "1 2");
    }

    #[test]
    fn a_page_cut_off_shows_nothing_of_what_it_was_cut_in() {
        for cut in [
            "<script>var key = 'half of",
            "<SCRIPT type=\"module\">import x",
            "<style media=all>body { color",
            "<!-- a note that never",
            "<a href=\"https://example.com/half",
            "<script src=\"half",
        ] {
            assert_eq!(html_to_text(&format!("<p>Seen</p><script>a</script>{cut}")), "Seen", "{cut}");
        }
        assert_eq!(html_to_text("<svg viewBox=\"0 0 1 1\"/><p>After</p>"), "After", "a self-closed tag hides nothing");
        assert_eq!(html_to_text("<!-- <script> --><p>After</p>"), "After", "a comment's script is the comment's");
        assert_eq!(html_to_text("<script>let a = '<!--';</script><p>After</p>"), "After");
    }
}
