//! Maths (LaTeX) in articles. In stored Markdown a formula is `$tex$` (inline) or `$$tex$$` (display), with the TeX
//! exactly as the author wrote it. Two halves:
//!
//! - Extraction. [`lift`] finds the formulas of a fetched page and swaps each for a placeholder before Readability and
//!   the Markdown converter run, because the converter escapes every backslash and underscore it meets and would
//!   keep an equation image as a picture. [`restore`] puts the formulas back into the Markdown. A page carries its
//!   maths in one of these forms:
//!   - raw TeX in the text for MathJax or KaTeX to typeset in the browser: `$..$`, `\(..\)`, `$$..$$`, `\[..\]` and
//!     bare `\begin{align}..\end{align}`. Only looked for on a page that loads MathJax or KaTeX;
//!   - an image of the formula with the TeX in its `alt` (WordPress LaTeX plugins);
//!   - `<math>` with a TeX annotation (KaTeX rendered on the server, Wikipedia);
//!   - `<script type="math/tex">` (MathJax 2).
//! - Rendering. [`to_mathml`] turns one formula into MathML for the web page (src/render.rs).

use dom_query::Document;
use pulldown_latex::{Parser, RenderConfig, Storage, config::DisplayMode, push_mathml};

// Private-use characters, which neither Readability nor the Markdown converter touches. A formula is OPEN, its
// index in `Lifted::formulas`, CLOSE. DOLLAR is a literal dollar sign of the text, so that "$5" is never read as maths.
const OPEN: char = '\u{E000}';
const CLOSE: char = '\u{E001}';
const DOLLAR: char = '\u{E002}';

/// A formula is skipped (left as text) beyond this many bytes: a `$` that never closes must not swallow the page.
const MAX_TEX: usize = 4000;

/// Environments MathJax typesets without surrounding delimiters.
const ENVIRONMENTS: [&str; 10] =
    ["equation", "equation*", "align", "align*", "aligned", "gather", "gather*", "multline", "multline*", "eqnarray"];

#[derive(Debug, Clone, PartialEq)]
pub struct Formula {
    pub tex: String,
    pub display: bool,
}

/// The formulas [`lift`] took out of a page, in placeholder order.
#[derive(Debug, Default)]
pub struct Lifted {
    formulas: Vec<Formula>,
}

impl Lifted {
    fn push(&mut self, tex: &str, display: bool) -> String {
        self.formulas.push(Formula { tex: tidy(tex), display });
        format!("{OPEN}{}{CLOSE}", self.formulas.len() - 1)
    }
}

/// One line, no comments, no outer blank space: a formula must fit inside a Markdown paragraph or list item.
fn tidy(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    for line in tex.lines() {
        let line = match find_unescaped(line, "%") {
            Some(at) => &line[..at],
            None => line,
        };
        for word in line.split_whitespace() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
    }
    out
}

/// First `needle` in `text` that is not right after a backslash.
fn find_unescaped(text: &str, needle: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = text[from..].find(needle) {
        let at = from + i;
        let backslashes = text[..at].bytes().rev().take_while(|b| *b == b'\\').count();
        if backslashes % 2 == 0 {
            return Some(at);
        }
        from = at + needle.len();
    }
    None
}

/// Replace every formula in `doc` with a placeholder, and every other dollar sign with a marker. Call before
/// Readability, which strips the scripts and class names this relies on.
pub fn lift(doc: &Document, html: &str) -> Lifted {
    let mut lifted = Lifted::default();

    // <math> with its TeX source. KaTeX and Wikipedia wrap it together with a second, visual copy of the formula.
    for math in doc.select("math").nodes() {
        let annotation = math.find(&["semantics", "annotation"]).into_iter().find(|a| a.attr_or("encoding", "").contains("tex"));
        let tex = annotation.map(|a| a.text().to_string()).or_else(|| math.attr("alttext").map(|t| t.to_string()));
        let Some(tex) = tex.filter(|t| !t.trim().is_empty()) else { continue };
        let wrapper = math.ancestors_it(Some(4)).filter(|a| ["katex-display", "katex", "mwe-math-element"].iter().any(|c| a.has_class(c))).last();
        let display = math.attr_or("display", "").as_ref() == "block" || wrapper.as_ref().is_some_and(|w| w.has_class("katex-display"));
        let placeholder = lifted.push(strip_displaystyle(&tex), display);
        wrapper.unwrap_or_else(|| math.clone()).replace_with_html(placeholder);
    }

    for script in doc.select("script[type^='math/tex']").nodes() {
        let display = script.attr_or("type", "").contains("display");
        let tex = script.text().to_string();
        if !tex.trim().is_empty() {
            script.replace_with_html(lifted.push(&tex, display));
        }
    }

    for img in doc.select("img[alt]").nodes() {
        let alt = img.attr_or("alt", "").to_string();
        let class = img.attr_or("class", "").to_ascii_lowercase();
        let src = img.attr_or("src", "").to_ascii_lowercase();
        let is_formula = class.split_whitespace().any(|c| matches!(c, "tex" | "latex" | "math"))
            || ["latex", "codecogs.com", "mathurl.com"].iter().any(|s| src.contains(s));
        if !is_formula || alt.trim().is_empty() {
            continue;
        }
        let alone = img.parent().is_some_and(|p| p.text().trim().is_empty() && p.element_children().len() == 1);
        let display = alone || alt.contains("\\displaystyle") || alt.contains("\\begin{");
        img.replace_with_html(lifted.push(&alt, display));
    }

    // Raw TeX is only maths on a page that asks MathJax or KaTeX to typeset it.
    let lower = html.to_ascii_lowercase();
    let typeset = lower.contains("mathjax") || lower.contains("katex");
    if typeset {
        // A <span> without attributes means nothing, yet it cuts the text, and a formula written across it, in pieces.
        for span in doc.select("span").nodes() {
            if span.attrs().iter().all(|a| a.value.trim().is_empty()) {
                match span.first_child() {
                    Some(child) => child.unwrap_node(),
                    None => span.remove_from_parent(),
                }
            }
        }
        doc.root().normalize();
    }
    for node in doc.root().descendants() {
        if !node.is_text() || node.ancestors_it(None).any(|a| ["script", "style", "pre", "code", "textarea", "math", "svg"].iter().any(|n| a.has_name(n))) {
            continue;
        }
        let text = node.text();
        if !text.contains(['$', '\\']) {
            continue;
        }
        let scanned = scan(&text, typeset, &mut lifted);
        if scanned != text.as_ref() {
            node.update(|n| {
                if let dom_query::NodeData::Text { contents } = &mut n.data {
                    *contents = scanned.into();
                }
            });
        }
    }
    lifted
}

/// Wikipedia writes every formula, inline ones too, as `{\displaystyle ...}`.
fn strip_displaystyle(tex: &str) -> &str {
    let t = tex.trim();
    t.strip_prefix("{\\displaystyle").and_then(|rest| rest.strip_suffix('}')).filter(|inner| balanced(inner)).unwrap_or(t)
}

fn balanced(tex: &str) -> bool {
    let mut depth = 0i32;
    let mut escaped = false;
    for c in tex.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    depth == 0
}

/// One text node: formulas become placeholders (when `typeset`), other dollar signs become DOLLAR.
fn scan(text: &str, typeset: bool, lifted: &mut Lifted) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['$', '\\']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // (opening delimiter, closing delimiter, display?, keep the delimiters as part of the TeX?)
        let mut candidates: Vec<(String, String, bool, bool)> = Vec::new();
        if typeset {
            if rest.starts_with("$$") {
                candidates.push(("$$".into(), "$$".into(), true, false));
            } else if rest.starts_with('$') {
                candidates.push(("$".into(), "$".into(), false, false));
            } else if rest.starts_with("\\[") {
                candidates.push(("\\[".into(), "\\]".into(), true, false));
            } else if rest.starts_with("\\(") {
                candidates.push(("\\(".into(), "\\)".into(), false, false));
            } else if let Some(name) = rest.strip_prefix("\\begin{").and_then(|r| r.split_once('}')).map(|(name, _)| name) {
                if ENVIRONMENTS.contains(&name) {
                    candidates.push((format!("\\begin{{{name}}}"), format!("\\end{{{name}}}"), true, true));
                }
            }
        }
        let formula = candidates.into_iter().find_map(|(open, close, display, keep)| {
            let body = &rest[open.len()..];
            let end = if close.starts_with('$') { find_unescaped(body, &close)? } else { body.find(&close)? };
            let tex = &body[..end];
            let after = &body[end + close.len()..];
            let fits = !tex.trim().is_empty() && tex.len() <= MAX_TEX;
            // Single dollars: "$5 and $10" stays text (a space before the closing dollar but none after the opening
            // one, or a digit right after), while both `$x$` and `$ x $` are maths.
            let inline_dollar_ok = open != "$"
                || (tex.starts_with(char::is_whitespace) == tex.ends_with(char::is_whitespace) && !after.starts_with(|c: char| c.is_ascii_digit()));
            (fits && inline_dollar_ok).then(|| {
                let consumed = open.len() + end + close.len();
                let tex = if keep { &rest[..consumed] } else { tex };
                (lifted.push(tex, display), consumed)
            })
        });
        match formula {
            Some((placeholder, consumed)) => {
                out.push_str(&placeholder);
                rest = &rest[consumed..];
            }
            None if rest.starts_with('$') => {
                out.push(DOLLAR);
                rest = &rest[1..];
            }
            // `\$` is how a MathJax page writes a dollar sign.
            None if typeset && rest.starts_with("\\$") => {
                out.push(DOLLAR);
                rest = &rest[2..];
            }
            None => {
                out.push('\\');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Put the formulas back into the converted Markdown: `$tex$`, `$$tex$$`, and `\$` for a literal dollar sign.
pub fn restore(markdown: &str, lifted: &Lifted) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut rest = markdown;
    while let Some(at) = rest.find([OPEN, DOLLAR]) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix(DOLLAR) {
            out.push_str("\\$");
            rest = after;
            continue;
        }
        let after = &rest[OPEN.len_utf8()..];
        let formula = after.find(CLOSE).and_then(|end| Some((lifted.formulas.get(after[..end].parse::<usize>().ok()?)?, end)));
        match formula {
            Some((formula, end)) => {
                let fence = if formula.display { "$$" } else { "$" };
                out.push_str(fence);
                // In a table row a bar would end the cell, so the formula names its bars instead.
                let in_table = out.rsplit('\n').next().is_some_and(|line| line.trim_start().starts_with('|'));
                if in_table && formula.tex.contains('|') {
                    out.push_str(&formula.tex.replace("\\|", "\\Vert{}").replace('|', "\\vert{}"));
                } else {
                    out.push_str(&formula.tex);
                }
                out.push_str(fence);
                rest = &after[end + CLOSE.len_utf8()..];
            }
            None => rest = after, // a stray private-use character of the page itself
        }
    }
    out.push_str(rest);
    out
}

/// Text-size switches. MathJax accepts them inside maths, the converter does not, and a reader has its own text size.
const SIZES: [&str; 10] = ["tiny", "scriptsize", "footnotesize", "small", "normalsize", "large", "Large", "LARGE", "huge", "Huge"];

fn without_sizes(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    let mut rest = tex;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let name_len = after.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(after.len());
        if name_len == 0 {
            // A control symbol such as `\\` or `\{`: keep both characters, so its second one is not read as a start.
            let len = after.chars().next().map_or(0, char::len_utf8);
            out.push_str(&rest[at..at + 1 + len]);
            rest = &after[len..];
        } else {
            if !SIZES.contains(&&after[..name_len]) {
                out.push_str(&rest[at..at + 1 + name_len]);
            }
            rest = &after[name_len..];
        }
    }
    out.push_str(rest);
    out
}

/// One formula as a MathML `<math>` element, or `None` if the TeX cannot be parsed (the caller then shows the source).
/// Everything in the output is generated or escaped by the converter; no markup from `tex` passes through.
pub fn to_mathml(tex: &str, display: bool) -> Option<String> {
    let tex = without_sizes(tex);
    let storage = Storage::new();
    let events: Vec<_> = Parser::new(&tex, &storage).collect::<Result<_, _>>().ok()?;
    let config = RenderConfig { display_mode: if display { DisplayMode::Block } else { DisplayMode::Inline }, ..RenderConfig::default() };
    let mut out = String::new();
    push_mathml(&mut out, events.into_iter().map(Ok::<_, pulldown_latex::parser::error::ParserError>), config).ok()?;
    // The parser hands the spaces `\ ` and `~` to the renderer as the text "&nbsp;", which the renderer then escapes.
    Some(out.replace("&amp;nbsp;", "&nbsp;"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lifted(html: &str) -> (String, Vec<Formula>) {
        let doc = Document::from(html);
        let lifted = lift(&doc, html);
        (restore(&doc.select("body").text(), &lifted), lifted.formulas)
    }

    #[test]
    fn raw_tex_is_lifted_only_on_a_page_that_typesets_it() {
        let body = r"<p>Start with $\text{circumference} = 2 \pi r$ and \(x_1\).</p><p>\[f(x) = \frac{1}{1 + e^{-x}}\]</p><div>$$ a \\ b $$</div>";
        let (text, formulas) = lifted(&format!("<html><head><script src='/mathjax/tex-svg.js'></script></head><body>{body}</body></html>"));
        assert_eq!(text, r"Start with $\text{circumference} = 2 \pi r$ and $x_1$.$$f(x) = \frac{1}{1 + e^{-x}}$$$$a \\ b$$");
        assert_eq!(formulas.iter().map(|f| f.display).collect::<Vec<_>>(), [false, false, true, true]);

        let (text, formulas) = lifted(&format!("<html><body>{body}</body></html>"));
        assert!(formulas.is_empty(), "{formulas:?}");
        assert!(text.contains(r"\$\text{circumference} = 2 \pi r\$"), "{text}");
    }

    #[test]
    fn dollar_amounts_and_code_are_not_maths() {
        let (text, formulas) = lifted("<html><head><script src='katex.js'></script></head><body><p>From $5 to $10, or $20.</p><pre>echo $HOME $PATH</pre><p>Escaped \\$7 and $x$.</p></body></html>");
        assert_eq!(formulas, [Formula { tex: "x".into(), display: false }]);
        assert_eq!(text, "From \\$5 to \\$10, or \\$20.echo $HOME $PATHEscaped \\$7 and $x$.");

        let (text, _) = lifted("<html><head><script src='mathjax.js'></script></head><body><p>Defined as $ y = mx + b $, where $ y $ is $3.</p></body></html>");
        assert_eq!(text, "Defined as $y = mx + b$, where $y$ is \\$3.");

        // WordPress wraps single letters in empty spans, right through a formula.
        let (text, _) = lifted("<html><head><script src='mathjax.js'></script></head><body><p>Rate: $[f(x + d<span class=\"\">x</span>) - f(x)] / d<span class=\"\">x</span>$ and <span class=\"k\">$5</span></p></body></html>");
        assert_eq!(text, "Rate: $[f(x + dx) - f(x)] / dx$ and \\$5");
    }

    #[test]
    fn a_formula_in_a_table_row_names_its_bars() {
        let lifted = Lifted { formulas: vec![Formula { tex: r"\sum | a - b | + \|v\|".into(), display: false }] };
        let placeholder = format!("{OPEN}0{CLOSE}");
        assert_eq!(restore(&format!("| MAE | {placeholder} |"), &lifted), r"| MAE | $\sum \vert{} a - b \vert{} + \Vert{}v\Vert{}$ |");
        assert_eq!(restore(&format!("MAE is {placeholder}"), &lifted), r"MAE is $\sum | a - b | + \|v\|$");
    }

    #[test]
    fn formula_images_scripts_and_mathml_are_lifted() {
        let (text, formulas) = lifted(concat!(
            "<html><body>",
            "<p>The derivative: <img class='tex' src='/pictures/1.png' alt='\\displaystyle{ f&#039;(x) =\\lim_{dx\\to 0} \\frac{f(x+dx)-f(x)}{dx}}'></p>",
            "<p><img class='tex' alt='&#10;\\begin{aligned}&#10;F(ax) &amp;= a \\cdot F(x) \\\\&#10;F(x + y) &amp;= F(x) + F(y)&#10;\\end{aligned}&#10;' src='/2.png'></p>",
            "<p>Inline <img src='https://s0.wp.com/latex.php?latex=x%5E2' alt='x^2' class='latex'> here, <img src='/cat.png' alt='a cat'></p>",
            "<p><script type='math/tex; mode=display'>E = mc^2</script> and <script type='math/tex'>a_i</script></p>",
            "<p><span class='katex'><span class='katex-mathml'><math><semantics><mrow><mi>c</mi></mrow><annotation encoding='application/x-tex'>c = \\pm\\sqrt{a}</annotation></semantics></math></span><span class='katex-html'>c=±a</span></span></p>",
            "<p><span class='mwe-math-element'><math alttext='{\\displaystyle \\alpha }'><semantics><mi>α</mi><annotation encoding='application/x-tex'>{\\displaystyle \\alpha }</annotation></semantics></math><img class='mwe-math-fallback-image-inline' alt='{\\displaystyle \\alpha }' src='/a.svg'></span></p>",
            "</body></html>"
        ));
        let tex: Vec<(&str, bool)> = formulas.iter().map(|f| (f.tex.as_str(), f.display)).collect();
        assert_eq!(
            tex,
            [
                ("c = \\pm\\sqrt{a}", false),
                ("\\alpha", false),
                ("E = mc^2", true),
                ("a_i", false),
                ("\\displaystyle{ f'(x) =\\lim_{dx\\to 0} \\frac{f(x+dx)-f(x)}{dx}}", true),
                ("\\begin{aligned} F(ax) &= a \\cdot F(x) \\\\ F(x + y) &= F(x) + F(y) \\end{aligned}", true),
                ("x^2", false),
            ]
        );
        assert!(text.contains("Inline $x^2$ here"), "{text}");
        assert!(!text.contains("c=±a") && !text.contains('α'), "the visual copy is gone: {text}");
    }

    #[test]
    fn to_mathml_renders_and_escapes() {
        let inline = to_mathml(r"\text{circumference} = 2 \pi r", false).unwrap();
        assert!(inline.starts_with("<math") && inline.contains("circumference") && inline.contains('π'), "{inline}");
        assert!(to_mathml(r"\begin{aligned} a &= b \\ c &= d \end{aligned}", true).unwrap().contains("display=\"block\""));
        assert!(to_mathml(r"\small{Weight:\ 0}", true).is_some(), "text sizes are dropped, not an error");
        assert!(to_mathml(r"\frac{1}{", false).is_none());
        let spaced = to_mathml(r"Weight:\ 0~kg", false).unwrap();
        assert!(spaced.contains("<mtext>&nbsp;</mtext><mn>0</mn><mtext>&nbsp;</mtext>"), "{spaced}");
        let hostile = to_mathml(r#"\text{<img src=x onerror=alert(1)>&}"#, false).unwrap();
        assert!(hostile.contains("&lt;img src=x onerror=alert(1)&gt;&amp;") && !hostile.contains("<img"), "{hostile}");
        for tex in [r#"\color{red" onclick="alert(1)}x"#, r#"\textcolor{#fff" onclick="alert(1)}{x}"#, r#"\href{javascript:alert(1)}{x}"#, r#"\htmlClass{a" onclick="alert(1)}{x}"#] {
            let out = to_mathml(tex, false).unwrap_or_default();
            assert!(!out.contains("onclick=\"") && !out.contains("href"), "{tex} -> {out}");
        }
    }
}
