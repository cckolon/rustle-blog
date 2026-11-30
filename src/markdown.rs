//! Markdown rendering: CommonMark plus tables, footnotes, LaTeX math
//! (rendered to MathML), syntax-highlighted code blocks, heading ids and
//! `{.class #id key=value}` attribute lists on images and paragraphs.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow};
use math_core::{LatexToMathML, MathCoreConfig, MathDisplay};
use pulldown_cmark::{
    CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd, TextMergeStream, html,
};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::html::{IncludeBackground, styled_line_to_highlighted_html};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use crate::config::Config;

pub struct Markdown {
    options: Options,
    heading_ids: bool,
    syntaxes: SyntaxSet,
    theme: Theme,
    math: Mutex<LatexToMathML>,
    warnings: Mutex<Vec<String>>,
}

impl Markdown {
    pub fn new(config: &Config, source: &Path) -> Result<Markdown> {
        let mut options = Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_MATH
            | Options::ENABLE_HEADING_ATTRIBUTES;
        if config.markdown.smart_punctuation {
            options |= Options::ENABLE_SMART_PUNCTUATION;
        }
        let math = LatexToMathML::new(MathCoreConfig::default(), Vec::new())
            .map_err(|e| anyhow!("initialising math renderer: {:?}", e.0))?;
        Ok(Markdown {
            options,
            heading_ids: config.markdown.heading_ids,
            syntaxes: two_face::syntax::extra_newlines(),
            theme: load_theme(&config.highlight.theme, source)?,
            math: Mutex::new(math),
            warnings: Mutex::new(Vec::new()),
        })
    }

    /// Warnings (e.g. LaTeX that failed to parse) collected since the last call.
    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut self.warnings.lock().unwrap())
    }

    /// Renders a Markdown document to HTML.
    pub fn render(&self, source: &str) -> String {
        let events: Vec<Event> =
            TextMergeStream::new(Parser::new_ext(source, self.options)).collect();
        let events = self.transform(events);
        let mut out = String::with_capacity(source.len() * 2);
        html::push_html(&mut out, events.into_iter());
        out
    }

    /// Renders Markdown and strips the wrapping `<p>` when the result is a
    /// single paragraph. Used by the `markdown` template filter.
    pub fn render_inline(&self, source: &str) -> String {
        let html = self.render(source);
        let trimmed = html.trim();
        if let Some(inner) = trimmed
            .strip_prefix("<p>")
            .and_then(|s| s.strip_suffix("</p>"))
            && !inner.contains("<p>")
        {
            return inner.to_string();
        }
        trimmed.to_string()
    }

    fn transform<'a>(&self, events: Vec<Event<'a>>) -> Vec<Event<'a>> {
        // Footnote definitions are pulled out and appended at the end,
        // numbered in order of first reference.
        let mut footnote_order: Vec<String> = Vec::new();
        let mut footnote_defs: HashMap<String, Vec<Event<'a>>> = HashMap::new();
        let mut used_ids: HashSet<String> = HashSet::new();

        let mut out: Vec<Event<'a>> = Vec::with_capacity(events.len());
        let mut iter = events.into_iter().peekable();

        while let Some(event) = iter.next() {
            match event {
                Event::Start(Tag::FootnoteDefinition(name)) => {
                    let mut body = Vec::new();
                    let mut depth = 0;
                    for ev in iter.by_ref() {
                        match &ev {
                            Event::Start(Tag::FootnoteDefinition(_)) => depth += 1,
                            Event::End(TagEnd::FootnoteDefinition) => {
                                if depth == 0 {
                                    break;
                                }
                                depth -= 1;
                            }
                            _ => {}
                        }
                        body.push(ev);
                    }
                    let body = self.transform(body);
                    footnote_defs.insert(name.to_string(), body);
                }
                Event::FootnoteReference(name) => {
                    let name = name.to_string();
                    let (number, first) = match footnote_order.iter().position(|n| *n == name) {
                        Some(i) => (i + 1, false),
                        None => {
                            footnote_order.push(name.clone());
                            (footnote_order.len(), true)
                        }
                    };
                    let id = escape_attr(&name);
                    let id_attr = if first {
                        format!(" id=\"fnref:{id}\"")
                    } else {
                        String::new()
                    };
                    out.push(Event::InlineHtml(
                        format!(
                            "<sup{id_attr}><a href=\"#fn:{id}\" class=\"footnote\" \
                             rel=\"footnote\">{number}</a></sup>"
                        )
                        .into(),
                    ));
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    let lang = match &kind {
                        CodeBlockKind::Fenced(info) => {
                            info.split_whitespace().next().unwrap_or("").to_string()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    let mut code = String::new();
                    for ev in iter.by_ref() {
                        match ev {
                            Event::End(TagEnd::CodeBlock) => break,
                            Event::Text(t) => code.push_str(&t),
                            _ => {}
                        }
                    }
                    out.push(Event::Html(self.highlight(&code, &lang).into()));
                }
                Event::InlineMath(tex) => {
                    out.push(Event::InlineHtml(
                        self.math(&tex, MathDisplay::Inline).into(),
                    ));
                }
                Event::DisplayMath(tex) => {
                    out.push(Event::InlineHtml(
                        self.math(&tex, MathDisplay::Block).into(),
                    ));
                }
                Event::Start(Tag::Heading {
                    level,
                    id,
                    classes,
                    attrs,
                }) => {
                    let mut inner = Vec::new();
                    for ev in iter.by_ref() {
                        if matches!(ev, Event::End(TagEnd::Heading(_))) {
                            break;
                        }
                        inner.push(ev);
                    }
                    let id = match id {
                        Some(id) => Some(id),
                        None if self.heading_ids => {
                            let base = slugify(&plain_text(&inner));
                            let base = if base.is_empty() {
                                "section".into()
                            } else {
                                base
                            };
                            let mut candidate = base.clone();
                            let mut n = 1;
                            while !used_ids.insert(candidate.clone()) {
                                n += 1;
                                candidate = format!("{base}-{n}");
                            }
                            Some(CowStr::from(candidate))
                        }
                        None => None,
                    };
                    out.push(Event::Start(Tag::Heading {
                        level,
                        id,
                        classes,
                        attrs,
                    }));
                    out.extend(self.transform(inner));
                    out.push(Event::End(TagEnd::Heading(level)));
                }
                Event::Start(Tag::Image {
                    dest_url, title, ..
                }) => {
                    let mut inner = Vec::new();
                    let mut depth = 0;
                    for ev in iter.by_ref() {
                        match &ev {
                            Event::Start(Tag::Image { .. }) => depth += 1,
                            Event::End(TagEnd::Image) => {
                                if depth == 0 {
                                    break;
                                }
                                depth -= 1;
                            }
                            _ => {}
                        }
                        inner.push(ev);
                    }
                    let mut tag = format!(
                        "<img src=\"{}\" alt=\"{}\"",
                        escape_attr(&dest_url),
                        escape_attr(&plain_text(&inner))
                    );
                    if !title.is_empty() {
                        tag.push_str(&format!(" title=\"{}\"", escape_attr(&title)));
                    }
                    // `![alt](src){width=300 .wide}`
                    if let Some(Event::Text(next)) = iter.peek()
                        && let Some((attrs, rest)) = split_leading_attrs(next)
                    {
                        tag.push_str(&attrs);
                        let rest = rest.to_string();
                        iter.next();
                        out.push(Event::InlineHtml(format!("{tag}>").into()));
                        if !rest.is_empty() {
                            out.push(Event::Text(rest.into()));
                        }
                        continue;
                    }
                    out.push(Event::InlineHtml(format!("{tag}>").into()));
                }
                Event::End(TagEnd::Paragraph) => {
                    // A paragraph whose last line is `{.class}` gets those
                    // attributes on its `<p>` tag.
                    if let Some(attrs) = take_trailing_attrs(&mut out) {
                        if let Some(start) = out
                            .iter()
                            .rposition(|e| matches!(e, Event::Start(Tag::Paragraph)))
                        {
                            if start + 1 == out.len() {
                                // Nothing but the attribute list: drop the paragraph.
                                out.pop();
                                continue;
                            }
                            out[start] = Event::Html(format!("<p{attrs}>").into());
                            out.push(Event::Html("</p>\n".into()));
                            continue;
                        }
                    }
                    out.push(Event::End(TagEnd::Paragraph));
                }
                other => out.push(other),
            }
        }

        if !footnote_order.is_empty() {
            out.push(Event::Html(
                "<div class=\"footnotes\" role=\"doc-endnotes\">\n<ol>\n".into(),
            ));
            for name in &footnote_order {
                let id = escape_attr(name);
                out.push(Event::Html(
                    format!("<li id=\"fn:{id}\" role=\"doc-endnote\">\n").into(),
                ));
                let backlink = format!(
                    " <a href=\"#fnref:{id}\" class=\"reversefootnote\" \
                     role=\"doc-backlink\">&#8617;</a>"
                );
                let mut body = footnote_defs.remove(name).unwrap_or_default();
                // Put the backlink inside the final paragraph when there is one.
                match body.last() {
                    Some(Event::End(TagEnd::Paragraph)) => {
                        let end = body.pop().unwrap();
                        body.push(Event::InlineHtml(backlink.into()));
                        body.push(end);
                    }
                    _ => body.push(Event::Html(format!("<p>{backlink}</p>\n").into())),
                }
                out.extend(body);
                out.push(Event::Html("</li>\n".into()));
            }
            out.push(Event::Html("</ol>\n</div>\n".into()));
        }
        out
    }

    fn math(&self, tex: &str, display: MathDisplay) -> String {
        let result = self
            .math
            .lock()
            .unwrap()
            .convert_with_local_state(tex, display);
        match result {
            Ok(result) => result.mathml,
            Err(err) => {
                self.warnings
                    .lock()
                    .unwrap()
                    .push(format!("could not render LaTeX `{tex}`: {err:?}"));
                format!("<code class=\"math-error\">{}</code>", escape_text(tex))
            }
        }
    }

    /// Renders a code block with inline-styled syntax highlighting.
    pub fn highlight(&self, code: &str, lang: &str) -> String {
        let syntax = self.find_syntax(lang);
        let mut body = String::new();
        match syntax {
            Some(syntax) => {
                let mut highlighter = HighlightLines::new(syntax, &self.theme);
                for line in LinesWithEndings::from(code) {
                    let rendered = highlighter
                        .highlight_line(line, &self.syntaxes)
                        .ok()
                        .and_then(|regions| {
                            styled_line_to_highlighted_html(&regions, IncludeBackground::No).ok()
                        });
                    match rendered {
                        Some(html) => body.push_str(&html),
                        None => body.push_str(&escape_text(line)),
                    }
                }
            }
            None => body.push_str(&escape_text(code)),
        }
        let class = if lang.is_empty() {
            String::new()
        } else {
            format!(" class=\"language-{}\"", escape_attr(lang))
        };
        format!(
            "<div class=\"highlight\"><pre class=\"highlight\"><code{class}>{body}</code></pre></div>\n"
        )
    }

    fn find_syntax(&self, lang: &str) -> Option<&SyntaxReference> {
        let lang = lang.to_ascii_lowercase();
        let token = match lang.as_str() {
            "" | "none" | "text" | "plain" | "plaintext" => return None,
            "c#" | "csharp" => "cs",
            "shell" | "console" | "zsh" => "sh",
            "docker" => "dockerfile",
            "jinja" | "liquid" => "html",
            other => other,
        };
        self.syntaxes
            .find_syntax_by_token(token)
            .or_else(|| self.syntaxes.find_syntax_by_name(token))
    }
}

fn load_theme(name: &str, source: &Path) -> Result<Theme> {
    let mut themes = ThemeSet::load_defaults().themes;
    if let Some(theme) = themes.remove(name) {
        return Ok(theme);
    }
    let path = source.join(name);
    if path.is_file() {
        return ThemeSet::get_theme(&path)
            .with_context(|| format!("loading highlight theme {}", path.display()));
    }
    Err(anyhow!(
        "unknown highlight theme `{name}`; built-in themes: {}",
        builtin_themes().join(", ")
    ))
}

pub fn builtin_themes() -> Vec<String> {
    ThemeSet::load_defaults().themes.into_keys().collect()
}

/// Concatenates the text content of a run of events.
fn plain_text(events: &[Event]) -> String {
    let mut s = String::new();
    for ev in events {
        match ev {
            Event::Text(t) | Event::Code(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                s.push_str(t)
            }
            Event::SoftBreak | Event::HardBreak => s.push(' '),
            _ => {}
        }
    }
    s
}

/// Lowercases, keeps letters/digits, and joins words with hyphens.
pub fn slugify(text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            slug.extend(c.to_lowercase());
        } else if (c.is_whitespace() || c == '-' || c == '_') && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

pub fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn escape_attr(s: &str) -> String {
    escape_text(s).replace('"', "&quot;")
}

/// Parses the inside of an attribute list (`.class #id key="value"`, with an
/// optional leading `:` as in kramdown) into an HTML attribute string with a
/// leading space. Returns `None` if the text is not an attribute list.
fn parse_attrs(inner: &str) -> Option<String> {
    // Smart punctuation may have curled the quotes.
    let inner: String = inner
        .chars()
        .map(|c| match c {
            '\u{201c}' | '\u{201d}' => '"',
            '\u{2018}' | '\u{2019}' => '\'',
            c => c,
        })
        .collect();
    let mut rest = inner.trim();
    rest = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    let mut classes: Vec<String> = Vec::new();
    let mut attrs = String::new();
    let is_name = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let (kind, body) = match rest.chars().next()? {
            '.' => ('.', &rest[1..]),
            '#' => ('#', &rest[1..]),
            _ => ('k', rest),
        };
        let name_len = body.find(|c| !is_name(c)).unwrap_or(body.len());
        if name_len == 0 {
            return None;
        }
        let name = &body[..name_len];
        let mut after = &body[name_len..];
        match kind {
            '.' => classes.push(name.to_string()),
            '#' => attrs.push_str(&format!(" id=\"{}\"", escape_attr(name))),
            _ => {
                after = after.strip_prefix('=')?;
                let value;
                if let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') {
                    let end = after[1..].find(quote)?;
                    value = &after[1..1 + end];
                    after = &after[end + 2..];
                } else {
                    let end = after.find(char::is_whitespace).unwrap_or(after.len());
                    if end == 0 {
                        return None;
                    }
                    value = &after[..end];
                    after = &after[end..];
                }
                attrs.push_str(&format!(" {}=\"{}\"", name, escape_attr(value)));
            }
        }
        if !after.is_empty() && !after.starts_with(char::is_whitespace) {
            return None;
        }
        rest = after.trim_start();
    }
    if !classes.is_empty() {
        attrs.insert_str(
            0,
            &format!(" class=\"{}\"", escape_attr(&classes.join(" "))),
        );
    }
    Some(attrs)
}

/// If `text` starts with `{...}` holding an attribute list, returns the
/// rendered attributes and the remaining text.
fn split_leading_attrs(text: &str) -> Option<(String, &str)> {
    let body = text.strip_prefix('{')?;
    let end = body.find('}')?;
    let attrs = parse_attrs(&body[..end])?;
    Some((attrs, &body[end + 1..]))
}

/// If the events of the currently open paragraph end with a line holding only
/// an attribute list, removes that line and returns the attributes.
fn take_trailing_attrs(out: &mut Vec<Event>) -> Option<String> {
    let Some(Event::Text(text)) = out.last() else {
        return None;
    };
    let text = text.trim();
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;
    if inner.contains('}') {
        return None;
    }
    // Must be on its own line: preceded by a line break or the paragraph start.
    let n = out.len();
    let own_line = n < 2
        || matches!(
            out[n - 2],
            Event::SoftBreak | Event::HardBreak | Event::Start(Tag::Paragraph)
        );
    if !own_line {
        return None;
    }
    let attrs = parse_attrs(inner)?;
    out.pop();
    if matches!(out.last(), Some(Event::SoftBreak | Event::HardBreak)) {
        out.pop();
    }
    Some(attrs)
}

/// Wraps fenced code blocks in `{% raw %}` so that template syntax inside
/// code samples is left alone when the Markdown source is rendered as a
/// template. Fences already inside a raw block are not touched.
pub fn protect_code_fences(source: &str) -> String {
    let mut out = String::with_capacity(source.len() + 64);
    let mut in_raw = false;
    let mut fence: Option<(char, usize)> = None;
    let mut wrapped = false;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~');
        let run = marker.map_or(0, |m| trimmed.chars().take_while(|c| *c == m).count());
        match fence {
            None => {
                if run >= 3 && !(marker == Some('`') && trimmed[run..].contains('`')) {
                    fence = marker.map(|m| (m, run));
                    wrapped = !in_raw;
                    if wrapped {
                        // The tag sits on the fence line's info string side so
                        // that no extra line is added to the document.
                        out.push_str(line.trim_end_matches(['\n', '\r']));
                        out.push_str("{% raw %}\n");
                        continue;
                    }
                } else {
                    update_raw_state(line, &mut in_raw);
                }
                out.push_str(line);
            }
            Some((m, len)) => {
                let closes = marker == Some(m) && run >= len && trimmed[run..].trim().is_empty();
                if closes {
                    fence = None;
                    if wrapped {
                        out.push_str("{% endraw %}");
                    }
                } else if wrapped && line.contains("endraw") {
                    // Keep a literal `{% endraw %}` in the sample from closing our block.
                    out.push_str(&split_endraw(line));
                    continue;
                }
                out.push_str(line);
            }
        }
    }
    if fence.is_some() && wrapped {
        out.push_str("{% endraw %}");
    }
    out
}

fn update_raw_state(line: &str, in_raw: &mut bool) {
    let mut rest = line;
    while let Some(start) = rest.find("{%") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("%}") else { break };
        let tag = after[..end].trim_matches(|c: char| c == '-' || c.is_whitespace());
        match tag {
            "raw" => *in_raw = true,
            "endraw" => *in_raw = false,
            _ => {}
        }
        rest = &after[end + 2..];
    }
}

/// Rewrites `{% endraw %}` inside a raw block as an expression that prints it.
fn split_endraw(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(start) = rest.find("{%") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("%}") else { break };
        let tag = &after[..end];
        if tag.trim_matches(|c: char| c == '-' || c.is_whitespace()) == "endraw" {
            out.push_str(&rest[..start]);
            out.push_str("{% endraw %}{{ \"{%");
            out.push_str(tag);
            out.push_str("%}\" }}{% raw %}");
        } else {
            out.push_str(&rest[..start + 2 + end + 2]);
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md() -> Markdown {
        Markdown::new(&Config::default(), Path::new(".")).unwrap()
    }

    #[test]
    fn attribute_lists() {
        assert_eq!(parse_attrs(".a .b").unwrap(), " class=\"a b\"");
        assert_eq!(
            parse_attrs(": width=\"10\" height=20 #x").unwrap(),
            " width=\"10\" height=\"20\" id=\"x\""
        );
        assert!(parse_attrs("not attrs").is_none());
        assert!(parse_attrs("").is_none());
    }

    #[test]
    fn paragraph_and_image_attributes() {
        let html = md().render("![alt text](/a.png){width=\"10\"}\nA caption.\n{.img-caption}\n");
        assert_eq!(
            html.trim(),
            "<p class=\"img-caption\"><img src=\"/a.png\" alt=\"alt text\" width=\"10\">\nA caption.</p>"
        );
        let html = md().render("Set literal: {1, 2}\n");
        assert_eq!(html.trim(), "<p>Set literal: {1, 2}</p>");
    }

    #[test]
    fn math_is_mathml() {
        let html = md().render("Inline $x^2$ and\n\n$$\\frac{a}{b}$$\n");
        assert!(html.contains("<math"), "{html}");
        assert!(html.contains("display=\"block\""), "{html}");
        assert!(!html.contains('$'), "{html}");
    }

    #[test]
    fn headings_get_unique_ids() {
        let html = md().render("## Hello, World!\n\n## Hello World\n\n## Custom {#mine}\n");
        assert!(html.contains("<h2 id=\"hello-world\">"), "{html}");
        assert!(html.contains("<h2 id=\"hello-world-2\">"), "{html}");
        assert!(html.contains("<h2 id=\"mine\">"), "{html}");
    }

    #[test]
    fn footnotes_collected_at_end() {
        let html = md().render("One[^a].\n\n[^a]: The note.\n\nLast paragraph.\n");
        let note = html.find("The note.").unwrap();
        assert!(note > html.find("Last paragraph.").unwrap(), "{html}");
        assert!(
            html.contains("<sup id=\"fnref:a\"><a href=\"#fn:a\""),
            "{html}"
        );
        assert!(
            html.contains("href=\"#fnref:a\" class=\"reversefootnote\""),
            "{html}"
        );
    }

    #[test]
    fn code_is_highlighted() {
        let html = md().render("```python\ndef f():\n    return 1 < 2\n```\n");
        assert!(html.contains("<code class=\"language-python\">"), "{html}");
        assert!(html.contains("<span style="), "{html}");
        assert!(html.contains("&lt;"), "{html}");
        let plain = md().render("```\n<b>\n```\n");
        assert!(plain.contains("&lt;b&gt;"), "{plain}");
    }

    #[test]
    fn inline_html_passes_through() {
        let html = md()
            .render("<div class=\"x\">\n  <img src=\"/a.png\">\n</div>\n\nText <span>ok</span>.\n");
        assert!(
            html.contains("<div class=\"x\">\n  <img src=\"/a.png\">\n</div>"),
            "{html}"
        );
        assert!(html.contains("<span>ok</span>"), "{html}");
    }

    #[test]
    fn fences_are_protected_from_templating() {
        let src = "a {{ x }}\n```html\n{{ y }}\n{% endraw %}\n```\nb\n";
        let out = protect_code_fences(src);
        assert!(
            out.starts_with("a {{ x }}\n```html{% raw %}\n{{ y }}\n"),
            "{out}"
        );
        assert!(out.ends_with("{% endraw %}```\nb\n"), "{out}");
        // Already-raw regions are left alone.
        let src = "{% raw %}\n```\n{{ y }}\n```\n{% endraw %}\n";
        assert_eq!(protect_code_fences(src), src);
    }
}
