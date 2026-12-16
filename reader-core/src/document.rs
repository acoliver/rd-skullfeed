use crate::ReadingPosition;
use std::collections::HashMap;
use std::convert::TryFrom;
use std::fmt;
use std::ops::Range;

/// The source field containing a document block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DocumentPart {
    Summary,
    More,
}

impl DocumentPart {
    const fn id_prefix(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::More => "more",
        }
    }
}

/// The structural role detected for a Markdown block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentBlockKind {
    Paragraph,
    Heading { level: u8 },
    List,
    Table,
    Formula,
}

impl DocumentBlockKind {
    fn id_tag(&self) -> String {
        match self {
            Self::Paragraph => "paragraph".to_owned(),
            Self::Heading { level } => format!("heading-{level}"),
            Self::List => "list".to_owned(),
            Self::Table => "table".to_owned(),
            Self::Formula => "formula".to_owned(),
        }
    }
}

/// A Markdown link found within a block, with a UTF-8 byte range in its source part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentLink {
    pub label: String,
    pub target: String,
    pub range: Range<usize>,
}

/// A block and its source range. The range addresses bytes in `part`'s original string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentBlock {
    pub id: String,
    /// Heading anchor for this block, or the source-part anchor before the first heading.
    pub section_id: String,
    pub part: DocumentPart,
    pub kind: DocumentBlockKind,
    pub range: Range<usize>,
    pub text: String,
    pub links: Vec<DocumentLink>,
}

/// A parsed summary and continuation for one immutable occurrence revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    occurrence_id: String,
    revision: i64,
    summary: String,
    more: String,
    blocks: Vec<DocumentBlock>,
}

/// The resulting byte location for a saved reading position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentPositionMapping {
    Exact {
        part: DocumentPart,
        byte_offset: usize,
    },
    HeadingFallback {
        part: DocumentPart,
        byte_offset: usize,
        notice: DocumentPositionNotice,
    },
}

/// Explicit information shown when a saved position belongs to older content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentPositionNotice {
    RevisionChanged {
        saved_revision: i64,
        current_revision: i64,
    },
}

/// A reading position cannot be mapped to this document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentPositionError {
    WrongOccurrence { expected: String, found: String },
    MissingBlock(String),
    InvalidOffset { block_id: String, offset: u64 },
    NoHeadingFallback,
}

impl fmt::Display for DocumentPositionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongOccurrence { expected, found } => {
                write!(f, "position belongs to {found}, not {expected}")
            }
            Self::MissingBlock(id) => write!(f, "block {id} is not present in this revision"),
            Self::InvalidOffset { block_id, offset } => {
                write!(f, "byte offset {offset} is invalid for block {block_id}")
            }
            Self::NoHeadingFallback => write!(f, "document has no heading for position fallback"),
        }
    }
}

impl std::error::Error for DocumentPositionError {}

impl Document {
    /// Parses summary and more as separate Markdown sources for one occurrence revision.
    pub fn parse(
        occurrence_id: impl Into<String>,
        revision: i64,
        summary: impl Into<String>,
        more: impl Into<String>,
    ) -> Self {
        let summary = summary.into();
        let more = more.into();
        let mut blocks = Vec::new();
        parse_part(DocumentPart::Summary, &summary, &mut blocks);
        parse_part(DocumentPart::More, &more, &mut blocks);
        Self {
            occurrence_id: occurrence_id.into(),
            revision,
            summary,
            more,
            blocks,
        }
    }

    pub fn occurrence_id(&self) -> &str {
        &self.occurrence_id
    }

    pub const fn revision(&self) -> i64 {
        self.revision
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn more(&self) -> &str {
        &self.more
    }

    pub fn blocks(&self) -> &[DocumentBlock] {
        &self.blocks
    }

    /// Maps exact positions by their block-relative UTF-8 offset. Older revisions
    /// fall back to their matching heading, then the first available heading.
    pub fn map_position(
        &self,
        position: &ReadingPosition,
    ) -> Result<DocumentPositionMapping, DocumentPositionError> {
        if position.occurrence_id != self.occurrence_id {
            return Err(DocumentPositionError::WrongOccurrence {
                expected: self.occurrence_id.clone(),
                found: position.occurrence_id.clone(),
            });
        }

        if position.revision == self.revision {
            let block = self
                .blocks
                .iter()
                .find(|block| block.id == position.block_id)
                .ok_or_else(|| DocumentPositionError::MissingBlock(position.block_id.clone()))?;
            let offset = usize::try_from(position.utf8_offset).map_err(|_| {
                DocumentPositionError::InvalidOffset {
                    block_id: block.id.clone(),
                    offset: position.utf8_offset,
                }
            })?;
            if offset > block.text.len() || !block.text.is_char_boundary(offset) {
                return Err(DocumentPositionError::InvalidOffset {
                    block_id: block.id.clone(),
                    offset: position.utf8_offset,
                });
            }
            return Ok(DocumentPositionMapping::Exact {
                part: block.part,
                byte_offset: block.range.start + offset,
            });
        }

        let heading = self
            .blocks
            .iter()
            .find(|block| {
                matches!(block.kind, DocumentBlockKind::Heading { .. })
                    && block.id == position.section_id
            })
            .or_else(|| {
                self.blocks
                    .iter()
                    .find(|block| matches!(block.kind, DocumentBlockKind::Heading { .. }))
            })
            .ok_or(DocumentPositionError::NoHeadingFallback)?;
        Ok(DocumentPositionMapping::HeadingFallback {
            part: heading.part,
            byte_offset: heading.range.start,
            notice: DocumentPositionNotice::RevisionChanged {
                saved_revision: position.revision,
                current_revision: self.revision,
            },
        })
    }
}

#[derive(Clone, Debug)]
struct Candidate {
    range: Range<usize>,
    kind: DocumentBlockKind,
}

#[derive(Clone, Copy)]
struct Line<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

fn parse_part(part: DocumentPart, source: &str, blocks: &mut Vec<DocumentBlock>) {
    let candidates = block_candidates(source);
    let mut section_id = format!("section-{}", part.id_prefix());
    let mut duplicate_ids = HashMap::<String, usize>::new();

    for candidate in candidates {
        let text = source[candidate.range.clone()].to_owned();
        let base_id = block_base_id(part, &candidate.kind, &text);
        let duplicate = duplicate_ids.entry(base_id.clone()).or_insert(0);
        let id = if *duplicate == 0 {
            base_id
        } else {
            format!("{base_id}-{}", *duplicate)
        };
        *duplicate += 1;

        if matches!(candidate.kind, DocumentBlockKind::Heading { .. }) {
            section_id.clone_from(&id);
        }
        let links = find_links(&text, candidate.range.start);
        blocks.push(DocumentBlock {
            id,
            section_id: section_id.clone(),
            part,
            kind: candidate.kind,
            range: candidate.range,
            text,
            links,
        });
    }
}

fn block_base_id(part: DocumentPart, kind: &DocumentBlockKind, text: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in kind.id_tag().bytes().chain([0]).chain(text.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("block-{}-{hash:016x}", part.id_prefix())
}

fn block_candidates(source: &str) -> Vec<Candidate> {
    let lines = source_lines(source);
    let mut candidates = Vec::new();
    let mut index = 0;

    while index < lines.len() {
        if lines[index].text.trim().is_empty() {
            index += 1;
            continue;
        }

        let line = lines[index];
        if let Some(level) = heading_level(line.text) {
            candidates.push(Candidate {
                range: line.start..line.end,
                kind: DocumentBlockKind::Heading { level },
            });
            index += 1;
        } else if is_formula_start(line.text) {
            let end_index = formula_end(&lines, index);
            candidates.push(Candidate {
                range: line.start..lines[end_index].end,
                kind: DocumentBlockKind::Formula,
            });
            index = end_index + 1;
        } else if is_table_header(&lines, index) {
            let start = index;
            index += 2;
            while index < lines.len()
                && !lines[index].text.trim().is_empty()
                && lines[index].text.contains('|')
            {
                index += 1;
            }
            candidates.push(Candidate {
                range: lines[start].start..lines[index - 1].end,
                kind: DocumentBlockKind::Table,
            });
        } else if is_list_item(line.text) {
            let start = index;
            index += 1;
            while index < lines.len()
                && !lines[index].text.trim().is_empty()
                && is_list_item(lines[index].text)
            {
                index += 1;
            }
            candidates.push(Candidate {
                range: lines[start].start..lines[index - 1].end,
                kind: DocumentBlockKind::List,
            });
        } else {
            let start = index;
            index += 1;
            while index < lines.len()
                && !lines[index].text.trim().is_empty()
                && !starts_block(&lines, index)
            {
                index += 1;
            }
            candidates.push(Candidate {
                range: lines[start].start..lines[index - 1].end,
                kind: DocumentBlockKind::Paragraph,
            });
        }
    }
    candidates
}

fn source_lines(source: &str) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for chunk in source.split_inclusive('\n') {
        let mut end = start + chunk.len();
        if chunk.ends_with('\n') {
            end -= 1;
        }
        if end > start && source.as_bytes()[end - 1] == b'\r' {
            end -= 1;
        }
        lines.push(Line {
            start,
            end,
            text: &source[start..end],
        });
        start += chunk.len();
    }
    if start < source.len() {
        lines.push(Line {
            start,
            end: source.len(),
            text: &source[start..],
        });
    }
    lines
}

fn heading_level(line: &str) -> Option<u8> {
    let trimmed = line.trim_start();
    let level = trimmed.bytes().take_while(|byte| *byte == b'#').count();
    if (1..=6).contains(&level) && trimmed.as_bytes().get(level) == Some(&b' ') {
        u8::try_from(level).ok()
    } else {
        None
    }
}

fn is_list_item(line: &str) -> bool {
    let trimmed = line.trim_start();
    let bytes = trimmed.as_bytes();
    matches!(bytes.first(), Some(b'-' | b'+' | b'*'))
        && bytes.get(1).is_some_and(u8::is_ascii_whitespace)
        || trimmed.find('.').is_some_and(|dot| {
            dot > 0
                && trimmed[..dot].bytes().all(|byte| byte.is_ascii_digit())
                && trimmed
                    .as_bytes()
                    .get(dot + 1)
                    .is_some_and(u8::is_ascii_whitespace)
        })
}

fn is_table_header(lines: &[Line<'_>], index: usize) -> bool {
    if index + 1 >= lines.len() || !lines[index].text.contains('|') {
        return false;
    }
    let separator = lines[index + 1].text.trim();
    separator.contains('|')
        && separator
            .split('|')
            .filter(|cell| !cell.trim().is_empty())
            .all(|cell| {
                let cell = cell.trim().trim_matches(':');
                !cell.is_empty() && cell.bytes().all(|byte| byte == b'-')
            })
}

fn is_formula_start(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with("$$") || trimmed.starts_with("\\[")
}

fn formula_end(lines: &[Line<'_>], start: usize) -> usize {
    let delimiter = if lines[start].text.trim().starts_with("$$") {
        "$$"
    } else {
        "\\]"
    };
    for (index, line) in lines.iter().enumerate().skip(start) {
        let trimmed = line.text.trim();
        let closing = if index == start {
            trimmed.strip_prefix(if delimiter == "$$" { "$$" } else { "\\[" })
        } else {
            Some(trimmed)
        };
        if closing.is_some_and(|remaining| remaining.contains(delimiter)) {
            return index;
        }
    }
    lines.len() - 1
}

fn starts_block(lines: &[Line<'_>], index: usize) -> bool {
    heading_level(lines[index].text).is_some()
        || is_formula_start(lines[index].text)
        || is_list_item(lines[index].text)
        || is_table_header(lines, index)
}

fn find_links(text: &str, base_offset: usize) -> Vec<DocumentLink> {
    let mut links = Vec::new();
    let mut search_from = 0;
    while let Some(open_relative) = text[search_from..].find('[') {
        let open = search_from + open_relative;
        let Some(label_end_relative) = text[open + 1..].find("](") else {
            search_from = open + 1;
            continue;
        };
        let label_end = open + 1 + label_end_relative;
        let target_start = label_end + 2;
        let Some(close_relative) = text[target_start..].find(')') else {
            search_from = open + 1;
            continue;
        };
        let close = target_start + close_relative;
        links.push(DocumentLink {
            label: text[open + 1..label_end].to_owned(),
            target: text[target_start..close].to_owned(),
            range: base_offset + open..base_offset + close + 1,
        });
        search_from = close + 1;
    }
    links
}
