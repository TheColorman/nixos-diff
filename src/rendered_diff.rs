use std::io::{self, Write};

use anstyle::{AnsiColor, Style};
use anyhow::{Context, Result};
use html2text::render::{RichAnnotation, TextDecorator};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd, html};
use similar::{
    ChangeTag,
    algorithms::{Capture, Compact, Replace, myers},
    group_diff_ops,
};

type RenderedLine = Vec<(String, Vec<RichAnnotation>)>;

// html2text uses the prefix's byte length for list indentation. Lay out a
// one-byte marker, then substitute the visible one-column bullet.
const BULLET_MARKER: char = '\x1f';
const HEADING_MARKER: char = '\x1e';
const TOP_LEVEL_BULLET: char = '•';
const NESTED_BULLET: char = '◦';

struct TerminalDecorator;

impl TextDecorator for TerminalDecorator {
    type Annotation = RichAnnotation;

    fn decorate_link_start(&mut self, url: &str) -> (String, RichAnnotation) {
        (String::new(), RichAnnotation::Link(url.to_owned()))
    }

    fn decorate_link_end(&mut self) -> String {
        String::new()
    }

    fn decorate_em_start(&self) -> (String, RichAnnotation) {
        (String::new(), RichAnnotation::Emphasis)
    }

    fn decorate_em_end(&self) -> String {
        String::new()
    }

    fn decorate_strong_start(&self) -> (String, RichAnnotation) {
        (String::new(), RichAnnotation::Strong)
    }

    fn decorate_strong_end(&self) -> String {
        String::new()
    }

    fn decorate_strikeout_start(&self) -> (String, RichAnnotation) {
        (String::new(), RichAnnotation::Strikeout)
    }

    fn decorate_strikeout_end(&self) -> String {
        String::new()
    }

    fn decorate_code_start(&self) -> (String, RichAnnotation) {
        (String::new(), RichAnnotation::Code)
    }

    fn decorate_code_end(&self) -> String {
        String::new()
    }

    fn decorate_preformat_first(&self) -> RichAnnotation {
        RichAnnotation::Preformat(false)
    }

    fn decorate_preformat_cont(&self) -> RichAnnotation {
        RichAnnotation::Preformat(true)
    }

    fn decorate_image(&mut self, src: &str, title: &str) -> (String, RichAnnotation) {
        (title.to_owned(), RichAnnotation::Image(src.to_owned()))
    }

    fn header_prefix(&self, level: usize) -> String {
        format!("{HEADING_MARKER}{}", "  ".repeat(level.saturating_sub(1)))
    }

    fn quote_prefix(&self) -> String {
        "> ".to_owned()
    }

    fn unordered_item_prefix(&self) -> String {
        format!("{BULLET_MARKER} ")
    }

    fn ordered_item_prefix(&self, index: i64) -> String {
        format!("{index}. ")
    }

    fn make_subblock_decorator(&self) -> Self {
        Self
    }
}

pub fn write(out: &mut impl Write, path: &str, old: &str, new: &str) -> Result<()> {
    // Render each full document before comparing lines so list and code block context is retained.
    let old = render_lines(old).with_context(|| format!("could not render old {path}"))?;
    let new = render_lines(new).with_context(|| format!("could not render new {path}"))?;
    let mut diff = Compact::new(Replace::new(Capture::new()), &old, &new);
    myers::diff(&mut diff, &old, 0..old.len(), &new, 0..new.len())
        .expect("capturing diff operations is infallible");
    let hunks = group_diff_ops(diff.into_inner().into_inner().into_ops(), 3);
    if hunks.is_empty() {
        return Ok(());
    }

    let style = Style::new().bold();
    writeln!(out, "\n{style}{path}{style:#}")?;
    for (index, hunk) in hunks.iter().enumerate() {
        if index > 0 {
            writeln!(out, "…")?;
        }
        for (tag, lines) in hunk.iter().flat_map(|op| op.iter_slices(&old, &new)) {
            for line in lines {
                write_line(out, tag, line)?;
            }
        }
    }
    Ok(())
}

fn write_line(out: &mut impl Write, tag: ChangeTag, line: &RenderedLine) -> io::Result<()> {
    let color = match tag {
        ChangeTag::Delete => Some(AnsiColor::Red.into()),
        ChangeTag::Insert => Some(AnsiColor::Green.into()),
        ChangeTag::Equal => None,
    };
    let line_style = Style::new().fg_color(color);
    let heading = line.iter().any(|(text, _)| text.contains(HEADING_MARKER));
    // Ignore quote borders: only list indentation should change a bullet's shape.
    let mut prefix = line.iter().flat_map(|(text, _)| text.chars()).peekable();
    while prefix.next_if_eq(&'>').is_some() {
        prefix.next_if_eq(&' ');
    }
    let mut bullet = if prefix.next_if_eq(&BULLET_MARKER).is_some() {
        TOP_LEVEL_BULLET
    } else {
        NESTED_BULLET
    };
    for (text, annotations) in line {
        let base_style = if heading && !text.trim_matches(HEADING_MARKER).trim().is_empty() {
            line_style.bold().underline()
        } else {
            line_style
        };
        let style = annotations
            .iter()
            .fold(base_style, |style, annotation| match annotation {
                RichAnnotation::Strong => style.bold(),
                RichAnnotation::Emphasis => style.italic(),
                RichAnnotation::Strikeout => style.strikethrough(),
                RichAnnotation::Link(_) | RichAnnotation::Image(_) => style.underline(),
                RichAnnotation::Code | RichAnnotation::Preformat(_) => {
                    style.bg_color(Some(AnsiColor::Black.into()))
                }
                _ => style,
            });
        write!(out, "{style}")?;
        write_terminal_text(out, text, &mut bullet)?;
        write!(out, "{style:#}")?;
    }
    writeln!(out)
}

fn render_lines(markdown: &str) -> Result<Vec<RenderedLine>> {
    let options = Options::ENABLE_GFM
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_HEADING_ATTRIBUTES;
    let mut destinations = Vec::new();
    let mut events = Vec::new();
    let mut comment_block = None;
    let mut in_code_block = false;
    for event in Parser::new_ext(markdown, options) {
        match &event {
            Event::Start(Tag::HtmlBlock) => comment_block = None,
            Event::Html(fragment) => {
                if *comment_block.get_or_insert_with(|| fragment.trim_start().starts_with("<!--")) {
                    if let Some((_, after_comment)) = fragment.split_once("-->") {
                        comment_block = Some(false);
                        events.push(Event::Html(after_comment.to_owned().into()));
                    }
                    continue;
                }
            }
            Event::InlineHtml(fragment) if fragment.starts_with("<!--") => continue,
            Event::Start(Tag::Heading { .. }) => {
                events.push(event);
                events.push(Event::Start(Tag::Strong));
                continue;
            }
            Event::End(TagEnd::Heading(_)) => events.push(Event::End(TagEnd::Strong)),
            Event::Start(Tag::CodeBlock(kind)) => {
                in_code_block = true;
                if let CodeBlockKind::Fenced(language) = kind
                    && !language.is_empty()
                {
                    events.push(Event::Start(Tag::Paragraph));
                    events.push(Event::Code(language.clone()));
                    events.push(Event::End(TagEnd::Paragraph));
                }
            }
            Event::End(TagEnd::CodeBlock) => in_code_block = false,
            Event::Text(text) if in_code_block && text.contains('\t') => {
                // Show tabs in examples before HTML layout can expand them to spaces.
                events.push(Event::Text(text.replace('\t', "⇥").into()));
                continue;
            }
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                destinations.push(dest_url.clone());
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                events.push(event);
                if let Some(destination) = destinations.pop() {
                    events.push(Event::Text(format!(" ({destination})").into()));
                }
                continue;
            }
            _ => {}
        }
        events.push(event);
    }

    let mut rendered_html = String::new();
    html::push_html(&mut rendered_html, events.into_iter());
    // Keep ordinary paragraphs on logical lines for diffing; the terminal wraps them to its width.
    let lines = html2text::config::with_decorator(TerminalDecorator)
        .lines_from_read(rendered_html.as_bytes(), 4096)?;
    Ok(lines
        .iter()
        .map(|line| {
            line.tagged_strings()
                .map(|span| (span.s.clone(), span.tag.clone()))
                .collect()
        })
        .collect())
}

fn write_terminal_text(out: &mut impl Write, text: &str, bullet: &mut char) -> io::Result<()> {
    let is_control = |ch: char| ch.is_control() && ch != '\t';
    if !text.contains(is_control) {
        return out.write_all(text.as_bytes());
    }
    for ch in text.chars() {
        match ch {
            HEADING_MARKER => {}
            BULLET_MARKER => {
                write!(out, "{bullet}")?;
                *bullet = NESTED_BULLET;
            }
            ch if is_control(ch) => write!(out, "{}", ch.escape_default())?,
            ch => write!(out, "{ch}")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_are_hidden_without_reparsing_text_or_dropping_code() {
        let markdown = "<!-- Hidden\ncomment -->\n\n&am<!-- hidden -->p;\n\n`<!-- visible -->`";
        let text: Vec<String> = render_lines(markdown)
            .unwrap()
            .into_iter()
            .map(|line| line.into_iter().map(|(text, _)| text).collect())
            .collect();
        assert_eq!(text, ["&amp;", "", "<!-- visible -->"]);
    }

    #[test]
    fn soft_wraps_do_not_create_a_rendered_diff() {
        let mut output = Vec::new();
        write(
            &mut output,
            "notes.md",
            "**First second\nthird**",
            "**First\nsecond third**",
        )
        .unwrap();
        assert!(output.is_empty());
    }

    #[test]
    fn comments_do_not_change_table_layout() {
        let old = "| Package |\n| --- |\n| curl <!-- old --> |\n";
        let new = "| Package |\n| --- |\n| curl <!-- a longer comment --> |\n";
        assert_eq!(render_lines(old).unwrap(), render_lines(new).unwrap());
    }

    #[test]
    fn an_unclosed_comment_does_not_hide_later_blocks() {
        let markdown = concat!(
            "> <!-- Unclosed\n\n",
            "<details>\n<!-- Hidden -->\n<summary>Still visible</summary>\n</details>\n\n",
            "<!-- Hidden --><p>Upgrade steps</p>",
        );
        let lines = render_lines(markdown).unwrap();
        for expected in ["Still visible", "Upgrade steps"] {
            assert!(
                lines
                    .iter()
                    .flatten()
                    .any(|(text, _)| text.contains(expected))
            );
        }
    }

    #[test]
    fn colors_changes_to_heading_level_and_fence_language() {
        let mut output = Vec::new();
        let old = "## Updates\n\n```sh\ncommand\n```";
        let new = "### Updates\n\n```nix\ncommand\n```";
        write(&mut output, "notes.md", old, new).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(
            output
                .lines()
                .any(|line| line.contains("\x1b[31m") && line.contains("sh"))
        );
        assert!(
            output
                .lines()
                .any(|line| line.contains("\x1b[32m") && line.contains("nix"))
        );
        let plain = anstream::adapter::strip_str(&output).to_string();
        let display: Vec<&str> = plain.lines().collect();
        assert!(display.contains(&"  Updates"));
        assert!(display.contains(&"    Updates"));
        assert!(display.contains(&"sh"));
        assert!(display.contains(&"nix"));
    }

    #[test]
    fn renders_headings_and_lists_without_markdown_markers() {
        let markdown =
            "# Upgrades\n\n* **Important**: *read this*.\n  * Nested\n\n`# literal * + -`";
        let lines = render_lines(markdown).unwrap();
        let mut output = Vec::new();
        for line in &lines {
            write_line(&mut output, ChangeTag::Equal, line).unwrap();
        }
        let output = String::from_utf8(output).unwrap();
        let plain = anstream::adapter::strip_str(&output).to_string();
        let display: Vec<&str> = plain.lines().collect();
        assert_eq!(
            display,
            [
                "Upgrades",
                "• Important: read this.",
                "  ◦ Nested",
                "",
                "# literal * + -",
            ]
        );
        assert!(
            lines
                .iter()
                .flatten()
                .any(|(text, tags)| text == "Upgrades" && tags.contains(&RichAnnotation::Strong))
        );
    }

    #[test]
    fn distinguishes_nested_bullets_in_quotes_and_ordered_lists() {
        let markdown = "> * Quoted\n>   * Nested\n\n1. Ordered\n   * Nested";
        let mut output = Vec::new();
        write(&mut output, "notes.md", "", markdown).unwrap();
        let output = String::from_utf8(output).unwrap();
        let plain = anstream::adapter::strip_str(&output).to_string();
        let display: Vec<&str> = plain.lines().collect();
        assert!(display.contains(&"> • Quoted"));
        assert!(display.contains(&">   ◦ Nested"));
        assert!(display.contains(&"1. Ordered"));
        assert!(display.contains(&"   ◦ Nested"));
    }

    #[test]
    fn headings_and_list_items_remain_distinct_from_plain_paragraphs() {
        for (markdown, paragraph) in [("# Updates", "**Updates**"), ("* item", "• item")] {
            assert_ne!(
                render_lines(markdown).unwrap(),
                render_lines(paragraph).unwrap()
            );
        }
    }

    #[test]
    fn shows_image_destination_and_code_indentation_changes() {
        let mut output = Vec::new();
        let old = "![Diagram](old.svg)\n\n```makefile\nall:\n\techo hi\n```";
        let new = "![Diagram](new.svg)\n\n```makefile\nall:\n        echo hi\n```";
        write(&mut output, "notes.md", old, new).unwrap();
        let output = String::from_utf8(output).unwrap();
        let plain = anstream::adapter::strip_str(&output).to_string();
        let display: Vec<&str> = plain.lines().collect();
        assert!(display.contains(&"Diagram (old.svg)"));
        assert!(display.contains(&"Diagram (new.svg)"));
        assert!(display.contains(&"⇥echo hi"));
        assert!(display.contains(&"        echo hi"));
    }

    #[test]
    fn markdown_cannot_emit_terminal_control_sequences() {
        let mut output = Vec::new();
        write(&mut output, "notes.md", "", "malicious \x1b[2J content").unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(!output.contains("\x1b[2J"));
        assert!(output.contains("content"));
    }
}
