use reader_core::{Document, DocumentPart, DocumentPositionMapping, ReadingPosition};
use std::ops::Range;
use worldrunner::glam::Vec2;
use worldrunner::simulation::ui::{FontBook, FontId, TextRun, VerticalAlign};

pub(crate) struct ReadingPage {
    pub(crate) part: DocumentPart,
    pub(crate) content: String,
    pub(crate) source_range: Range<usize>,
    pub(crate) position: Option<ReadingPosition>,
}

struct DisplaySource {
    text: String,
    source_offsets: Vec<usize>,
}

impl DisplaySource {
    fn from_markdown(source: &str) -> Self {
        let mut text = String::with_capacity(source.len());
        let mut source_offsets = vec![0];
        let mut source_start = 0;

        for line in source.split_inclusive('\n') {
            let content = line.strip_suffix('\n').unwrap_or(line);
            let plain = plain_heading(content);
            let prefix_len = content.len() - plain.len();
            *source_offsets
                .last_mut()
                .expect("display source has an initial offset") = source_start + prefix_len;
            append_mapped(
                &mut text,
                &mut source_offsets,
                plain,
                source_start + prefix_len,
            );
            if line.ends_with('\n') {
                append_mapped(
                    &mut text,
                    &mut source_offsets,
                    "\n",
                    source_start + line.len() - 1,
                );
            }
            source_start += line.len();
        }
        Self {
            text,
            source_offsets,
        }
    }

    fn original_offset(&self, display_offset: usize) -> usize {
        self.source_offsets[display_offset]
    }
}

fn append_mapped(text: &mut String, offsets: &mut Vec<usize>, value: &str, source_start: usize) {
    for (byte_offset, character) in value.char_indices() {
        text.push(character);
        for byte in 1..=character.len_utf8() {
            offsets.push(source_start + byte_offset + byte);
        }
    }
}

pub(crate) fn plain_heading(line: &str) -> &str {
    let heading = line.trim_start();
    let marker_count = heading
        .chars()
        .take_while(|character| *character == '#')
        .count();
    if (1..=6).contains(&marker_count)
        && heading
            .as_bytes()
            .get(marker_count)
            .is_some_and(u8::is_ascii_whitespace)
    {
        heading[marker_count..].trim_start()
    } else {
        line
    }
}

pub(crate) fn plain_markdown_headings(text: &str) -> String {
    DisplaySource::from_markdown(text).text
}

pub(crate) fn pages_for(
    document: &Document,
    part: DocumentPart,
    fonts: &FontBook,
    font: FontId,
    font_size: f32,
    size: Vec2,
) -> Result<Vec<ReadingPage>, String> {
    let source = match part {
        DocumentPart::Summary => document.summary(),
        DocumentPart::More => document.more(),
    };
    let display = DisplaySource::from_markdown(source);
    let mut run = TextRun::new(font);
    run.text.clone_from(&display.text);
    run.font_size = font_size;
    run.vertical = VerticalAlign::Middle;
    run.rich_text = false;
    let metrics = fonts
        .measure(&run, size)
        .map_err(|error| error.to_string())?;

    if metrics.lines.is_empty() {
        return Ok(vec![ReadingPage {
            part,
            content: display.text,
            source_range: 0..source.len(),
            position: None,
        }]);
    }

    let mut pages = Vec::new();
    let mut first_line = 0;
    while first_line < metrics.lines.len() {
        let display_start = if first_line == 0 {
            0
        } else {
            metrics.lines[first_line].source_range.start
        };
        let mut lower = first_line + 1;
        let mut upper = metrics.lines.len();
        let mut fitting_end = first_line;
        while lower <= upper {
            let middle = lower + (upper - lower) / 2;
            let display_end = metrics.lines[middle - 1].next_byte;
            let candidate = display
                .text
                .get(display_start..display_end)
                .ok_or_else(|| "RD text metrics returned an invalid UTF-8 range".to_owned())?;
            run.text.clear();
            run.text.push_str(candidate);
            let candidate_metrics = fonts
                .measure(&run, size)
                .map_err(|error| error.to_string())?;
            if candidate_metrics.height <= size.y {
                fitting_end = middle;
                lower = middle + 1;
            } else {
                upper = middle - 1;
            }
        }
        if fitting_end == first_line {
            fitting_end = first_line + 1;
        }

        let display_end = metrics.lines[fitting_end - 1].next_byte;
        let content = display
            .text
            .get(display_start..display_end)
            .ok_or_else(|| "RD text metrics returned an invalid UTF-8 range".to_owned())?
            .to_owned();
        let source_start = display.original_offset(display_start);
        let source_end = display.original_offset(display_end);
        pages.push(ReadingPage {
            part,
            content,
            source_range: source_start..source_end,
            position: anchor_at(document, part, source_start),
        });
        first_line = fitting_end;
    }
    Ok(pages)
}

fn anchor_at(
    document: &Document,
    part: DocumentPart,
    source_offset: usize,
) -> Option<ReadingPosition> {
    let blocks = document.blocks().iter().filter(|block| block.part == part);
    let block = blocks
        .clone()
        .find(|block| block.range.start <= source_offset && source_offset <= block.range.end)
        .or_else(|| {
            document
                .blocks()
                .iter()
                .find(|block| block.part == part && block.range.start >= source_offset)
        })
        .or_else(|| {
            document
                .blocks()
                .iter()
                .rev()
                .find(|block| block.part == part && block.range.end <= source_offset)
        })?;
    let mut offset = source_offset
        .saturating_sub(block.range.start)
        .min(block.text.len());
    while !block.text.is_char_boundary(offset) {
        offset -= 1;
    }
    Some(ReadingPosition {
        occurrence_id: document.occurrence_id().to_owned(),
        revision: document.revision(),
        section_id: block.section_id.clone(),
        block_id: block.id.clone(),
        utf8_offset: u64::try_from(offset).ok()?,
    })
}

pub(crate) fn mapped_location(
    document: &Document,
    position: &ReadingPosition,
) -> Result<(DocumentPart, usize), String> {
    match document
        .map_position(position)
        .map_err(|error| error.to_string())?
    {
        DocumentPositionMapping::Exact { part, byte_offset }
        | DocumentPositionMapping::HeadingFallback {
            part, byte_offset, ..
        } => Ok((part, byte_offset)),
    }
}

pub(crate) fn page_for_location(
    pages: &[ReadingPage],
    part: DocumentPart,
    byte_offset: usize,
) -> Option<usize> {
    pages.iter().position(|page| {
        page.part == part
            && page.source_range.start <= byte_offset
            && (byte_offset < page.source_range.end
                || (page.source_range.start == page.source_range.end
                    && byte_offset == page.source_range.start))
    })
}

pub(crate) fn position_for_page(pages: &[ReadingPage], index: usize) -> Option<&ReadingPosition> {
    pages.get(index).and_then(|page| page.position.as_ref())
}

#[cfg(test)]
mod tests {
    use super::{page_for_location, pages_for};
    use reader_core::{Document, DocumentPart, DocumentPositionMapping};
    use std::error::Error;
    use worldrunner::{
        glam::Vec2,
        simulation::ui::{FontBook, UiLimits},
    };

    #[test]
    fn unicode_paragraphs_paginate_on_rd_line_ranges_and_make_byte_anchors(
    ) -> Result<(), Box<dyn Error>> {
        let paragraph = "A café résumé paragraph with Unicode words that should wrap cleanly across several pages. ";
        let summary = paragraph.repeat(30);
        let document = Document::parse(
            "occurrence-1",
            7,
            summary.clone(),
            "## More\nA continuation.",
        );
        let mut fonts = FontBook::new(UiLimits::default())?;
        let font =
            fonts.register(include_bytes!("../../../assets/fonts/Lora_400Regular.ttf").to_vec())?;

        let pages = pages_for(
            &document,
            DocumentPart::Summary,
            &fonts,
            font,
            17.0,
            Vec2::new(250.0, 82.0),
        )?;

        assert!(pages.len() > 1, "long content must have navigable pages");
        for page in &pages {
            assert!(summary.is_char_boundary(page.source_range.start));
            assert!(summary.is_char_boundary(page.source_range.end));
            if let Some(position) = &page.position {
                assert_eq!(position.occurrence_id, "occurrence-1");
                assert_eq!(position.revision, 7);
                assert!(matches!(
                    document.map_position(position)?,
                    DocumentPositionMapping::Exact {
                        part: DocumentPart::Summary,
                        byte_offset,
                    } if byte_offset == page.source_range.start
                ));
            }
        }
        let resumed = pages[1]
            .position
            .as_ref()
            .expect("paragraph page has an anchor");
        assert!(resumed.utf8_offset > 0);
        assert_eq!(
            page_for_location(&pages, DocumentPart::Summary, pages[1].source_range.start),
            Some(1)
        );
        Ok(())
    }
}
