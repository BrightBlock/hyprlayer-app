use std::sync::LazyLock;

use gpui::{App, IntoElement, Window};
use gpui_base::markdown_ast::Node;
use gpui_base::{
    InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
    MarkdownPlugin,
};

const NAME: &str = "written-tag";

const VOID: [&str; 6] = ["br", "col", "hr", "img", "source", "wbr"];

// WHY: gpui-base's HTML renderer keeps the words inside these. Any other tag vanishes from it.
const RENDERED: [&str; 62] = [
    "a",
    "abbr",
    "address",
    "article",
    "aside",
    "b",
    "big",
    "blockquote",
    "center",
    "cite",
    "code",
    "colgroup",
    "dd",
    "del",
    "details",
    "dfn",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "font",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "i",
    "ins",
    "kbd",
    "li",
    "main",
    "mark",
    "nav",
    "ol",
    "p",
    "picture",
    "pre",
    "q",
    "s",
    "samp",
    "section",
    "small",
    "span",
    "strike",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "th",
    "thead",
    "tr",
    "tt",
    "u",
    "ul",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hides {
    Html,
    Nothing,
}

static PROSE: LazyLock<MarkdownExtensions> = LazyLock::new(|| extensions(Hides::Html, 1));
static EVERY_WORD: LazyLock<MarkdownExtensions> = LazyLock::new(|| extensions(Hides::Nothing, 2));

pub(super) fn prose() -> MarkdownExtensions {
    PROSE.clone()
}

pub fn every_word() -> MarkdownExtensions {
    EVERY_WORD.clone()
}

fn extensions(hides: Hides, revision: u64) -> MarkdownExtensions {
    MarkdownExtensions::default()
        .plugin(Written(hides))
        .block_parser(move |node, _| match node {
            Node::Html(html) if block_loses_words(&html.value, hides) => Some(written(&html.value)),
            _ => None,
        })
        .parser_revision(revision)
}

fn written(source: &str) -> MarkdownNode {
    MarkdownNode::new(NAME, ())
        .text(source.to_string())
        .markdown(source.to_string())
}

struct Written(Hides);

impl MarkdownPlugin for Written {
    fn name(&self) -> &str {
        NAME
    }

    fn parse(&self, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::Html(html) = node else {
            return None;
        };
        let at = node.position()?;
        let before = cx.source().get(..at.start.offset)?;
        let after = cx.source().get(at.end.offset..)?;
        inline_loses_words(&html.value, before, after, self.0).then(|| written(&html.value))
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, _: &mut App) -> impl IntoElement {
        node.as_text().to_string()
    }

    // WHY: `None` is gpui-base's own text run, which paints the selection and the line's style.
    fn render_inline(
        &self,
        _: &MarkdownNode,
        _: &InlineRenderContext,
        _: &mut Window,
        _: &mut App,
    ) -> Option<InlineElement> {
        None
    }
}

struct Tag<'a> {
    name: String,
    closes: bool,
    alone: bool,
    source: &'a str,
    after: &'a str,
}

impl Tag<'_> {
    fn rendered(&self) -> bool {
        match self.name.as_str() {
            "img" => self.source.to_ascii_lowercase().contains("src"),
            name => VOID.contains(&name) || RENDERED.contains(&name),
        }
    }

    fn closed_in(&self, text: &str) -> bool {
        self.alone || names(text, "</", &self.name)
    }
}

fn names(text: &str, opening: &str, name: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.match_indices(&format!("{opening}{name}"))
        .any(|(at, found)| {
            !text[at + found.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-')
        })
}

fn tag(source: &str) -> Option<Tag<'_>> {
    let body = source.strip_prefix('<')?;
    let name = body.strip_prefix('/').unwrap_or(body);
    let len = name
        .find(|c: char| c.is_whitespace() || matches!(c, '/' | '>'))
        .unwrap_or(name.len());
    let name = name[..len].to_ascii_lowercase();
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        .then_some(())?;
    let mut quote = None;
    let end = source.char_indices().find_map(|(at, c)| {
        match quote {
            Some(open) if open == c => quote = None,
            None if matches!(c, '"' | '\'') => quote = Some(c),
            _ => {}
        }
        (c == '>' && quote.is_none()).then_some(at + 1)
    })?;
    let (source, after) = source.split_at(end);
    Some(Tag {
        closes: body.starts_with('/'),
        alone: source.ends_with("/>") || VOID.contains(&name.as_str()),
        name,
        source,
        after,
    })
}

fn tags(html: &str) -> impl Iterator<Item = Tag<'_>> {
    let mut rest = html;
    std::iter::from_fn(move || {
        loop {
            rest = &rest[rest.find('<')?..];
            if rest.starts_with("<!--") {
                rest = rest.find("-->").map_or("", |end| &rest[end + 3..]);
            } else if let Some(tag) = tag(rest) {
                rest = tag.after;
                return Some(tag);
            } else {
                rest = &rest[1..];
            }
        }
    })
}

fn block_loses_words(html: &str, hides: Hides) -> bool {
    let start = html.trim_start();
    if start.starts_with("<!--") && hides == Hides::Html {
        return tags(html).any(|tag| !tag.rendered());
    }
    if start.starts_with("<!") || start.starts_with("<?") {
        return true;
    }
    if tags(html).any(|tag| !tag.rendered()) {
        return true;
    }
    match hides {
        Hides::Html => tag(start).is_some_and(|first| {
            let line = first.after.lines().next().unwrap_or_default().trim();
            let text = !line.is_empty() && !line.starts_with('<');
            text && !first.closes && !first.closed_in(first.after)
        }),
        Hides::Nothing => {
            tag(start).is_none()
                || html.contains("<!--")
                || tags(html).any(|tag| !tag.closes && !tag.closed_in(tag.after))
                || tags(html).any(|tag| tag.closes && !names(html, "<", &tag.name))
        }
    }
}

fn inline_loses_words(html: &str, before: &str, after: &str, hides: Hides) -> bool {
    if html.starts_with("<!--") {
        return hides == Hides::Nothing;
    }
    let Some(tag) = tag(html).filter(Tag::rendered) else {
        return true;
    };
    if matches!(tag.name.as_str(), "br" | "img") {
        return false;
    }
    let before = before.rsplit("\n\n").next().unwrap_or_default();
    let after = after.split("\n\n").next().unwrap_or_default();
    let paired = match tag.closes {
        true => names(before, "<", &tag.name),
        false => tag.name != "hr" && tag.closed_in(after),
    };
    hides == Hides::Nothing || !paired
}
