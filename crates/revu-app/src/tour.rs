//! Native Markdown and Mermaid content for tour cells. No HTML or remote assets run.
use crate::{edit, theme};
use gpui::{AnyElement, Div, FontStyle, FontWeight, HighlightStyle, Image, ImageFormat, Pixels, Point, StyledText, TextLayout, canvas, div, img, prelude::*, px};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::{cell::RefCell, collections::BTreeMap, ops::Range, rc::Rc, sync::Arc};

/// Which run of text (title, paragraph, code block…) of which row of the diff. Keys sort in
/// reading order, and unlike a count of runs they mean the same thing after the list scrolls.
pub type Key = (usize, usize);

/// A place in the tour's text: a run and the byte in it.
pub type Spot = (Key, usize);

/// What the reviewer has dragged across: from `anchor` to `head`, in either order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Spot,
    pub head: Spot,
}

impl Selection {
    fn ordered(&self) -> (Spot, Spot) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// The part of run `key`, `len` bytes long, that's selected.
    fn within(&self, key: Key, len: usize) -> Option<Range<usize>> {
        let ((first, from), (last, to)) = self.ordered();
        if key < first || key > last {
            return None;
        }
        let start = if key == first { from } else { 0 };
        let end = if key == last { to } else { len };
        (start < end).then(|| start..end.min(len))
    }
}

/// One run of text on screen and where it was laid out, so the pointer can be turned back into
/// a position in it. GPUI draws text but has no selectable text, so the tour keeps its own.
struct Run {
    layout: TextLayout,
    text: String,
}

/// Every run of tour text drawn last frame. The diff list builds rows lazily and sometimes more
/// than once, so a run is only recorded when it is actually painted (which is also when its
/// position becomes known), and the list clears the lot as it starts painting.
#[derive(Clone, Default)]
pub struct Runs(Rc<RefCell<BTreeMap<Key, Run>>>);

impl Runs {
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    fn position_in(run: &Run, at: Point<Pixels>) -> usize {
        let ix = run.layout.index_for_position(at).unwrap_or_else(|nearest| nearest);
        let mut ix = ix.min(run.text.len());
        while !run.text.is_char_boundary(ix) {
            ix -= 1;
        }
        ix
    }

    #[cfg(test)]
    pub fn bounds(&self, key: Key) -> Option<gpui::Bounds<Pixels>> {
        self.0.borrow().get(&key).map(|r| r.layout.bounds())
    }

    /// The text under `at`, if there is any.
    pub fn hit(&self, at: Point<Pixels>) -> Option<Spot> {
        let runs = self.0.borrow();
        runs.iter().find(|(_, r)| r.layout.bounds().contains(&at)).map(|(k, r)| (*k, Self::position_in(r, at)))
    }

    /// Where a drag that has reached `at` ends up. Off the text it still lands somewhere sensible:
    /// above everything is the very start, below is the very end, and in a gap the next run's start.
    pub fn drag_to(&self, at: Point<Pixels>) -> Option<Spot> {
        let runs = self.0.borrow();
        let ((first_key, first), (last_key, last)) = (runs.first_key_value()?, runs.last_key_value()?);
        if at.y < first.layout.bounds().top() {
            return Some((*first_key, 0));
        }
        if at.y > last.layout.bounds().bottom() {
            return Some((*last_key, last.text.len()));
        }
        for (key, run) in runs.iter() {
            let bounds = run.layout.bounds();
            if at.y <= bounds.bottom() {
                return Some(if at.y < bounds.top() { (*key, 0) } else { (*key, Self::position_in(run, at)) });
            }
        }
        None
    }

    /// The whole run at `spot` (a triple click), or the word at `spot` in it (a double click).
    pub fn extent(&self, spot: Spot, whole: bool) -> Selection {
        let runs = self.0.borrow();
        let Some(run) = runs.get(&spot.0) else { return Selection { anchor: spot, head: spot } };
        let range = if whole { 0..run.text.len() } else { edit::word_at(&run.text, spot.1) };
        Selection { anchor: (spot.0, range.start), head: (spot.0, range.end) }
    }

    /// The selected text, with a blank line between runs, for the clipboard. Runs scrolled off
    /// screen aren't kept, so a selection that spans them copies what is showing.
    pub fn text(&self, sel: &Selection) -> String {
        let runs = self.0.borrow();
        let parts: Vec<&str> = runs.iter().filter_map(|(k, r)| sel.within(*k, r.text.len()).map(|range| &r.text[range])).collect();
        parts.join("\n\n")
    }

    /// A run of text, with the selected part highlighted. It remembers where it was drawn so it
    /// can be selected.
    pub fn run(&self, key: Key, text: &str, mut highlights: Vec<(Range<usize>, HighlightStyle)>, sel: Option<&Selection>) -> AnyElement {
        highlights.sort_by_key(|(range, _)| range.start);
        let selected: Vec<_> = sel
            .and_then(|s| s.within(key, text.len()))
            .map(|range| (range, HighlightStyle { background_color: Some(theme::accent().opacity(0.35)), ..Default::default() }))
            .into_iter()
            .collect();
        let styled = StyledText::new(text.to_string()).with_highlights(gpui::combine_highlights(highlights, selected).collect::<Vec<_>>());
        let (runs, layout, text) = (self.clone(), styled.layout().clone(), text.to_string());
        // The probe paints after the text, when the layout knows where it is.
        let probe = canvas(|_, _, _| {}, move |_, _, _, _| {
            runs.0.borrow_mut().insert(key, Run { layout, text });
        });
        div().relative().child(styled).child(probe.absolute().size_full()).into_any_element()
    }
}

/// How wide a Mermaid diagram is drawn.
const IMAGE_WIDTH: f32 = 520.;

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

    /// Draw the blocks for row `row` of the diff. Their text runs are keyed from `(row, first)` on.
    pub fn render(&self, runs: &Runs, sel: Option<&Selection>, (row, first): Key) -> Div {
        div().flex().flex_col().gap(px(12.)).children(self.blocks.iter().enumerate().map(|(i, b)| -> AnyElement {
            if let Some(image) = &b.image {
                return div()
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(gpui::rgb(0xffffff))
                    .child(img(image.clone()).w(px(IMAGE_WIDTH)).h_auto())
                    .into_any_element();
            }
            div()
                .flex_none()
                .cursor_text()
                .text_size(px(if b.heading { 17. } else { 13. }))
                .when(b.heading, |d| d.font_weight(FontWeight::BOLD))
                .when(b.code, |d| d.font_family(theme::MONO).text_size(px(11.)).p(px(10.)).rounded(px(6.)).bg(theme::bg()))
                .children(b.error.as_ref().map(|e| div().text_color(theme::rem_fg()).child(e.clone())))
                .child(runs.run((row, first + i), &b.text, b.highlights.clone(), sel))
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
