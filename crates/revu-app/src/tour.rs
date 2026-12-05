//! Native Markdown and Mermaid content for the tour panel. No HTML or remote assets run.
use crate::theme;
use gpui::{AnyElement, Div, FontStyle, FontWeight, HighlightStyle, Image, ImageFormat, StyledText, div, img, prelude::*, px};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::{ops::Range, sync::Arc};

pub struct Markdown {
    blocks: Vec<Block>,
}

#[derive(Default)]
struct Block {
    text: String,
    heading: bool,
    code: bool,
    mermaid: bool,
    image: Option<Arc<Image>>,
    error: Option<String>,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
}

impl Markdown {
    pub fn parse(source: &str) -> Self {
        let mut blocks = Vec::new();
        let mut block = Block::default();
        let mut styles = Vec::new();
        let mut lists: Vec<Option<u64>> = Vec::new();
        let flush = |block: &mut Block, blocks: &mut Vec<Block>| {
            if !block.text.is_empty() {
                if block.mermaid {
                    match mermaid_rs_renderer::render(&block.text) {
                        Ok(svg) => block.image = Some(Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))),
                        Err(e) => block.error = Some(format!("Couldn't render Mermaid: {e}")),
                    }
                }
                blocks.push(std::mem::take(block));
            }
        };
        for event in Parser::new_ext(source, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS) {
            match event {
                Event::Start(Tag::Heading { .. }) => {
                    flush(&mut block, &mut blocks);
                    block.heading = true;
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    flush(&mut block, &mut blocks);
                    block.code = true;
                    block.mermaid = matches!(kind, CodeBlockKind::Fenced(ref s) if s.trim() == "mermaid");
                }
                Event::Start(Tag::List(start)) => lists.push(start),
                Event::End(TagEnd::List(_)) => {
                    flush(&mut block, &mut blocks);
                    lists.pop();
                }
                Event::Start(Tag::Item) => {
                    flush(&mut block, &mut blocks);
                    block.text.push_str(&"  ".repeat(lists.len().saturating_sub(1)));
                    if let Some(Some(n)) = lists.last_mut() {
                        block.text.push_str(&format!("{n}. "));
                        *n += 1;
                    } else {
                        block.text.push_str("• ");
                    }
                }
                Event::Start(Tag::BlockQuote(_)) => block.text.push_str("│ "),
                Event::Start(Tag::Strong) => {
                    styles.push((block.text.len(), HighlightStyle { font_weight: Some(FontWeight::BOLD), ..Default::default() }))
                }
                Event::Start(Tag::Emphasis) => {
                    styles.push((block.text.len(), HighlightStyle { font_style: Some(FontStyle::Italic), ..Default::default() }))
                }
                Event::End(TagEnd::Strong | TagEnd::Emphasis) => {
                    if let Some((start, style)) = styles.pop() {
                        block.highlights.push((start..block.text.len(), style));
                    }
                }
                Event::End(TagEnd::Link) => {}
                Event::Start(Tag::Link { dest_url, .. }) => {
                    // Keep destinations visible without opening untrusted links automatically.
                    if !dest_url.is_empty() {
                        block.text.push_str(&format!("({dest_url}) "));
                    }
                }
                Event::Code(text) => {
                    let start = block.text.len();
                    block.text.push_str(&text);
                    block
                        .highlights
                        .push((start..block.text.len(), HighlightStyle { font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() }));
                }
                Event::Text(text) => block.text.push_str(&text),
                Event::SoftBreak => block.text.push(' '),
                Event::HardBreak => block.text.push('\n'),
                Event::TaskListMarker(checked) => block.text.push_str(if checked { "☑ " } else { "☐ " }),
                Event::End(TagEnd::TableCell) => block.text.push_str("    │    "),
                Event::End(
                    TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::CodeBlock | TagEnd::Item | TagEnd::TableRow | TagEnd::TableHead,
                ) => flush(&mut block, &mut blocks),
                Event::Rule => {
                    flush(&mut block, &mut blocks);
                    block.text.push_str("────────────");
                    flush(&mut block, &mut blocks);
                }
                // HTML and image URLs are inert; image alt text still arrives as Text events.
                _ => {}
            }
        }
        flush(&mut block, &mut blocks);
        Self { blocks }
    }

    pub fn render(&self) -> Div {
        div().flex().flex_col().gap(px(12.)).children(self.blocks.iter().map(|b| -> AnyElement {
            if let Some(image) = &b.image {
                return div()
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(gpui::rgb(0xffffff))
                    .child(img(image.clone()).w(px(350.)).h_auto())
                    .into_any_element();
            }
            let highlights = gpui::combine_highlights(b.highlights.clone(), Vec::new()).collect::<Vec<_>>();
            div()
                .flex_none()
                .text_size(px(if b.heading { 17. } else { 13. }))
                .when(b.heading, |d| d.font_weight(FontWeight::BOLD))
                .when(b.code, |d| d.font_family(theme::MONO).text_size(px(11.)).p(px(10.)).rounded(px(6.)).bg(theme::bg()))
                .children(b.error.as_ref().map(|e| div().text_color(theme::rem_fg()).child(e.clone())))
                .child(StyledText::new(b.text.clone()).with_highlights(highlights))
                .into_any_element()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renders_markdown_and_mermaid_without_active_html() {
        let md = Markdown::parse(
            "# Overview\n\nA **bold** reason.\n\n- One\n- Two\n\n```mermaid\nflowchart LR\n A --> B\n```\n\n<script>bad()</script>",
        );
        assert!(md.blocks[0].heading);
        assert!(!md.blocks[1].highlights.is_empty());
        let image = md.blocks.iter().find_map(|b| b.image.as_ref()).unwrap();
        assert!(String::from_utf8_lossy(&image.bytes).contains("<svg"));
        assert!(!md.blocks.iter().any(|b| b.text.contains("bad()")));
        let invalid = Markdown::parse("```mermaid\nnot a diagram\n```");
        assert!(invalid.blocks[0].error.is_some());
        assert!(invalid.blocks[0].text.contains("not a diagram"));
    }
}
