//! Markdown to sanitised HTML, for the web page. The output is meant to be dropped into the page with `innerHTML`,
//! so the rules are strict:
//!
//! - Raw HTML in the Markdown (block or inline) is never passed through; it is escaped and shows up as text.
//! - Links get `rel="noopener noreferrer"` and `target="_blank"`. A link whose scheme is not http, https or mailto
//!   (for example `javascript:` or `data:`) loses its `href`; its text stays.
//! - An image with such a scheme loses its `src`.
//! - Maths (`$tex$`, `$$tex$$`) becomes MathML made here from the TeX (src/math.rs), never markup taken from it.
//!
//! Relative and fragment URLs are kept as they are.

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};

use crate::math;

/// Render `markdown` to an HTML fragment (no `<html>` or `<body>`).
pub fn markdown_to_html(markdown: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_MATH;
    // Marginalia links are never nested, so one flag tells the matching end tag what the start tag became.
    let mut link_is_anchor = true;
    let events: Vec<Event> = Parser::new_ext(markdown, options).collect();
    // "$200-$300" is a price range, not the formula "200-": as in Pandoc, a closing dollar sign right before a digit
    // closes nothing. Markdown written before maths was rendered has such dollar signs without a backslash.
    let prices: Vec<bool> = (0..events.len())
        .map(|i| matches!(&events[i], Event::InlineMath(_)) && matches!(events.get(i + 1), Some(Event::Text(next)) if next.starts_with(|c: char| c.is_ascii_digit())))
        .collect();
    let events = events.into_iter().zip(prices).map(move |(event, price)| match event {
        Event::InlineMath(tex) if price => Event::Text(CowStr::from(format!("${tex}$"))),
        Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
        Event::Start(Tag::Link { dest_url, title, .. }) => {
            link_is_anchor = is_safe_url(&dest_url);
            if link_is_anchor {
                let mut tag = format!("<a href=\"{}\"", escape_html(&dest_url));
                if !title.is_empty() {
                    tag.push_str(&format!(" title=\"{}\"", escape_html(&title)));
                }
                tag.push_str(" rel=\"noopener noreferrer\" target=\"_blank\">");
                Event::Html(CowStr::from(tag))
            } else {
                Event::Html(CowStr::from("<span>"))
            }
        }
        Event::End(TagEnd::Link) => Event::Html(CowStr::from(if link_is_anchor { "</a>" } else { "</span>" })),
        Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
            let dest_url = if is_safe_url(&dest_url) { dest_url } else { CowStr::from("") };
            Event::Start(Tag::Image { link_type, dest_url, title, id })
        }
        Event::InlineMath(tex) => Event::Html(CowStr::from(math_html(&tex, false))),
        Event::DisplayMath(tex) => Event::Html(CowStr::from(math_html(&tex, true))),
        other => other,
    });
    let mut out = String::with_capacity(markdown.len() * 3 / 2);
    html::push_html(&mut out, events);
    out
}

/// A formula as MathML. A display formula sits in a block that scrolls sideways when it is wider than the page.
/// TeX the converter cannot parse is shown as its source. The `<math>` element carries the TeX as `data-tex`: the
/// page reads it to store a highlight that crosses the formula as the Markdown's own text (`$tex$`), since the
/// browser's selection gives the formula's symbols one per line.
fn math_html(tex: &str, display: bool) -> String {
    let inner = match math::to_mathml(tex, display) {
        Some(mathml) => mathml.replacen("<math", &format!("<math data-tex=\"{}\"", escape_html(tex)), 1),
        None => format!("<code class=\"tex\">{}</code>", escape_html(tex)),
    };
    if display { format!("<span class=\"math-display\">{inner}</span>") } else { inner }
}

/// Escape text for HTML element content and quoted attribute values.
pub fn escape_html(text: &str) -> String {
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

/// Allow http, https and mailto, and URLs with no scheme at all (relative, `#fragment`, `//host`).
/// Browsers ignore ASCII whitespace and control characters inside a scheme (`java\tscript:`), so those are
/// stripped before looking.
fn is_safe_url(url: &str) -> bool {
    let compact: String = url.chars().filter(|c| !c.is_ascii_whitespace() && !c.is_control()).collect();
    match compact.find([':', '/', '?', '#']) {
        Some(i) if compact[i..].starts_with(':') => {
            let scheme = compact[..i].to_ascii_lowercase();
            matches!(scheme.as_str(), "http" | "https" | "mailto")
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_tags_are_escaped_block_and_inline() {
        let block = markdown_to_html("<script>alert(1)</script>\n\ntext");
        assert!(!block.contains("<script"), "{block}");
        assert!(block.contains("&lt;script&gt;alert(1)&lt;/script&gt;"), "{block}");

        let inline = markdown_to_html("hello <img src=x onerror=alert(1)> world");
        assert!(!inline.contains("<img"), "{inline}");
        assert!(inline.contains("&lt;img src=x onerror=alert(1)&gt;"), "{inline}");
    }

    #[test]
    fn javascript_links_lose_their_href() {
        for md in [
            "[x](javascript:alert(1))",
            "[x](JaVaScRiPt:alert(1))",
            "[x](  javascript:alert(1))",
            "[x](java&#9;script:alert(1))",
            "[x](&#106;avascript:alert(1))",
            "[x](data:text/html;base64,PHNjcmlwdD4=)",
            "[x](vbscript:msgbox)",
        ] {
            let out = markdown_to_html(md);
            assert!(!out.contains("href"), "{md} -> {out}");
            assert!(out.contains("<span>x</span>"), "{md} -> {out}");
        }
        let img = markdown_to_html("![alt](javascript:alert(1))");
        assert!(!img.contains("javascript"), "{img}");
    }

    #[test]
    fn safe_links_open_in_a_new_tab_without_opener() {
        let out = markdown_to_html("[a](https://example.com/?q=1&r=2 \"T\") [b](/rel) [c](#frag) [m](mailto:a@b.test)");
        assert!(out.contains("<a href=\"https://example.com/?q=1&amp;r=2\" title=\"T\" rel=\"noopener noreferrer\" target=\"_blank\">a</a>"), "{out}");
        assert_eq!(out.matches("rel=\"noopener noreferrer\" target=\"_blank\"").count(), 4, "{out}");
        assert!(out.contains("href=\"/rel\""), "{out}");
        assert!(out.contains("href=\"#frag\""), "{out}");
        assert!(out.contains("href=\"mailto:a@b.test\""), "{out}");
    }

    #[test]
    fn link_titles_cannot_break_out_of_the_attribute() {
        let out = markdown_to_html("[a](https://example.com \"x\\\" onmouseover=\\\"alert(1)\")");
        assert!(!out.contains("onmouseover=\"alert"), "{out}");
    }

    #[test]
    fn headings_and_lists_render() {
        let out = markdown_to_html("# Title\n\n## Sub\n\n- one\n- two\n\n1. first\n2. second\n\n**bold** and `code`");
        assert!(out.contains("<h1>Title</h1>"), "{out}");
        assert!(out.contains("<h2>Sub</h2>"), "{out}");
        assert!(out.contains("<ul>\n<li>one</li>\n<li>two</li>\n</ul>"), "{out}");
        assert!(out.contains("<ol>"), "{out}");
        assert!(out.contains("<strong>bold</strong>"), "{out}");
        assert!(out.contains("<code>code</code>"), "{out}");
    }

    #[test]
    fn maths_becomes_mathml() {
        let out = markdown_to_html("Start with $\\text{circumference} = 2 \\pi r$ and\n\n$$\\begin{aligned} a &= b \\\\ c &= d \\end{aligned}$$\n\n- item $x_1$ and *more*");
        assert!(out.contains("<p>Start with <math data-tex=\"\\text{circumference} = 2 \\pi r\" display=\"inline\">"), "{out}");
        assert!(out.contains("<span class=\"math-display\"><math data-tex=\"\\begin{aligned} a &amp;= b \\\\ c &amp;= d \\end{aligned}\" display=\"block\">"), "{out}");
        assert_eq!(out.matches("<math").count(), 3, "{out}");
        assert_eq!(out.matches("\\text").count(), 1, "the TeX is in data-tex only: {out}");
        assert!(!out.contains('$') && out.contains("<em>more</em>"), "{out}");
    }

    #[test]
    fn the_tex_kept_on_a_formula_cannot_leave_its_attribute() {
        let out = markdown_to_html("See $\\text{\"><img src=x onerror=alert(1)>}$ here");
        assert!(out.contains("data-tex=\"\\text{&quot;&gt;&lt;img src=x onerror=alert(1)&gt;}\""), "{out}");
        assert!(!out.contains("<img"), "{out}");
    }

    #[test]
    fn dollar_amounts_stay_text() {
        for md in ["From $5 to $10 a month.", "It costs \\$5 and \\$10.", "Use `$HOME` and $ alone.", "Paid $1,000 (was $2,000)."] {
            let out = markdown_to_html(md);
            assert!(!out.contains("<math") && !out.contains("class=\"tex\""), "{md} -> {out}");
        }
        assert!(markdown_to_html("It costs \\$5.").contains("It costs $5."));
        assert!(markdown_to_html("An ereader for $200-$300, or $5/$10 a month.").contains("for $200-$300, or $5/$10 a month."));
        assert!(markdown_to_html("With $n$ items and $2n$ pairs").contains("<math"), "a formula before a word is still maths");
    }

    #[test]
    fn maths_that_cannot_be_parsed_shows_its_escaped_source() {
        let out = markdown_to_html("Broken $\\nosuchcommand{<b>}$ here");
        assert!(out.contains("<code class=\"tex\">\\nosuchcommand{&lt;b&gt;}</code>"), "{out}");
    }

    #[test]
    fn escape_html_covers_attribute_characters() {
        assert_eq!(escape_html(r#"<a href="x">&'"#), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
    }
}
