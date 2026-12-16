use crate::StoreError;
use std::collections::HashMap;

pub(crate) struct ParsedEdition {
    pub(crate) id: String,
    pub(crate) series: String,
    pub(crate) number: i64,
    pub(crate) entries: Vec<ParsedEntry>,
}

pub(crate) struct ParsedEntry {
    pub(crate) id: String,
    pub(crate) work_id: String,
    pub(crate) ordinal: i64,
    pub(crate) title: String,
    pub(crate) summary: String,
    pub(crate) more: String,
}

#[derive(Clone)]
struct Heading {
    line: usize,
    ordinal: i64,
    title: String,
}

pub(crate) fn parse_edition(bytes: &[u8]) -> Result<ParsedEdition, StoreError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|error| StoreError::InvalidEdition(format!("input is not UTF-8: {error}")))?;
    let lines = text.lines().collect::<Vec<_>>();
    let header = lines
        .iter()
        .map(|line| line.trim().trim_start_matches('\u{feff}'))
        .find(|line| !line.is_empty())
        .ok_or_else(|| StoreError::InvalidEdition("edition is empty".to_owned()))?;
    let (series, number) = parse_edition_header(header)?;
    validate_markdown(&lines)?;

    let mut headings = Vec::new();
    let mut in_fence = false;
    let mut fence_marker = "";
    for (line_index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some(marker) = fence_start(trimmed) {
            if !in_fence {
                in_fence = true;
                fence_marker = marker;
            } else if trimmed.starts_with(fence_marker) {
                in_fence = false;
                fence_marker = "";
            }
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(heading) = parse_work_heading(trimmed, line_index)? {
            headings.push(heading);
        }
    }

    if headings.is_empty() {
        return Err(StoreError::InvalidEdition(
            "no numbered level-two work headings were found".to_owned(),
        ));
    }
    let mut ordinals = headings
        .iter()
        .map(|heading| heading.ordinal)
        .collect::<Vec<_>>();
    ordinals.sort_unstable();
    for (index, ordinal) in ordinals.iter().enumerate() {
        let expected = i64::try_from(index)
            .ok()
            .and_then(|index| index.checked_add(1))
            .ok_or_else(|| StoreError::InvalidEdition("too many work headings".to_owned()))?;
        if *ordinal != expected {
            return Err(StoreError::InvalidEdition(format!(
                "work headings must be numbered contiguously from 1; expected {expected}, found {ordinal}"
            )));
        }
    }

    let mut first_title_counts = HashMap::<String, usize>::new();
    let mut parsed_entries = Vec::with_capacity(headings.len());
    for (position, heading) in headings.iter().enumerate() {
        let next_work_line = headings
            .get(position + 1)
            .map_or(lines.len(), |next| next.line);
        let end = if position + 1 == headings.len() {
            (heading.line + 1..lines.len())
                .find(|index| is_unnumbered_level_two(lines[*index]))
                .unwrap_or(lines.len())
        } else {
            next_work_line
        };
        let body = &lines[heading.line + 1..end];
        let (summary, more) = extract_card_text(body);
        let work_title = title_identity(&heading.title);
        let base_slug = slug(&work_title);
        let base_slug = if base_slug.is_empty() {
            format!("work-{}", heading.ordinal)
        } else {
            base_slug
        };
        let duplicate = first_title_counts.entry(base_slug.clone()).or_insert(0);
        *duplicate += 1;
        let title_slug = if *duplicate == 1 {
            base_slug
        } else {
            format!("{base_slug}-{}", *duplicate)
        };
        let edition_id = format!("{series}:{number}");
        parsed_entries.push(ParsedEntry {
            id: format!("{edition_id}/{title_slug}"),
            work_id: format!("work/{title_slug}"),
            ordinal: heading.ordinal,
            title: heading.title.clone(),
            summary,
            more,
        });
    }
    parsed_entries.sort_by_key(|entry| entry.ordinal);
    let id = format!("{series}:{number}");
    Ok(ParsedEdition {
        id,
        series,
        number,
        entries: parsed_entries,
    })
}

fn parse_edition_header(header: &str) -> Result<(String, i64), StoreError> {
    let title = header
        .strip_prefix('#')
        .ok_or_else(|| {
            StoreError::InvalidEdition("first non-empty line must be a title heading".to_owned())
        })?
        .trim_start_matches('#')
        .trim();
    if title.is_empty() {
        return Err(StoreError::InvalidEdition(
            "edition title is empty".to_owned(),
        ));
    }
    let number_start = title
        .char_indices()
        .rev()
        .take_while(|(_, character)| character.is_ascii_digit())
        .last()
        .map(|(index, _)| index)
        .ok_or_else(|| {
            StoreError::InvalidEdition("edition title must end in an edition number".to_owned())
        })?;
    let number_text = title[number_start..].trim_start_matches('#');
    let number = number_text
        .parse::<i64>()
        .map_err(|_| StoreError::InvalidEdition("edition number is invalid".to_owned()))?;
    if number <= 0 {
        return Err(StoreError::InvalidEdition(
            "edition number must be positive".to_owned(),
        ));
    }
    let mut series_label = title[..number_start].trim();
    series_label = series_label.trim_end_matches(|character: char| {
        character.is_whitespace() || matches!(character, '#' | '·' | ':' | '-' | '—' | '–')
    });
    let lower = series_label.to_ascii_lowercase();
    if lower.ends_with("edition") {
        series_label = series_label[..series_label.len() - "edition".len()].trim_end();
    }
    let series = slug(series_label);
    if series.is_empty() {
        return Err(StoreError::InvalidEdition(
            "edition series is empty".to_owned(),
        ));
    }
    Ok((series, number))
}

fn parse_work_heading(line: &str, line_index: usize) -> Result<Option<Heading>, StoreError> {
    let Some(title) = line.strip_prefix("##") else {
        return Ok(None);
    };
    if title.starts_with('#') || !title.starts_with(char::is_whitespace) {
        return Ok(None);
    }
    let title = title.trim();
    let digit_count = title.chars().take_while(char::is_ascii_digit).count();
    if digit_count == 0 {
        return Ok(None);
    }
    let (number, rest) = title.split_at(digit_count);
    let separator = rest.chars().next();
    if !matches!(separator, Some('.' | ')' | '-' | ':' | ' ' | '\t')) {
        return Err(StoreError::InvalidEdition(format!(
            "numbered work heading is malformed on line {}",
            line_index + 1
        )));
    }
    let ordinal = number.parse::<i64>().map_err(|_| {
        StoreError::InvalidEdition(format!("invalid heading number on line {}", line_index + 1))
    })?;
    if ordinal <= 0 {
        return Err(StoreError::InvalidEdition(format!(
            "heading number must be positive on line {}",
            line_index + 1
        )));
    }
    let work_title = rest
        .trim_start_matches(|character: char| {
            character.is_whitespace() || matches!(character, '.' | ')' | '-' | ':')
        })
        .trim()
        .trim_end_matches('#')
        .trim();
    if work_title.is_empty() {
        return Err(StoreError::InvalidEdition(format!(
            "work title is empty on line {}",
            line_index + 1
        )));
    }
    Ok(Some(Heading {
        line: line_index,
        ordinal,
        title: work_title.to_owned(),
    }))
}

fn is_unnumbered_level_two(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix("##")
        .is_some_and(|rest| !rest.starts_with('#') && !rest.trim().is_empty())
        && parse_work_heading(trimmed, 0).ok().flatten().is_none()
}

fn extract_card_text(body: &[&str]) -> (String, String) {
    let first = body.iter().position(|line| !line.trim().is_empty());
    let Some(first) = first else {
        return (String::new(), String::new());
    };
    let summary_end = (first..body.len())
        .find(|index| body[*index].trim().is_empty())
        .unwrap_or(body.len());
    let summary = body[first..summary_end]
        .iter()
        .map(|line| line.trim())
        .collect::<Vec<_>>()
        .join("\n");
    let more_start = (summary_end..body.len()).find(|index| !body[*index].trim().is_empty());
    let more = more_start.map_or_else(String::new, |start| {
        body[start..].join("\n").trim().to_owned()
    });
    (summary, more)
}

fn title_identity(title: &str) -> String {
    for separator in [" — ", " – ", " - "] {
        if let Some((work_title, _)) = title.split_once(separator) {
            if !work_title.trim().is_empty() {
                return work_title.trim().to_owned();
            }
        }
    }
    title.to_owned()
}

fn slug(value: &str) -> String {
    let mut result = String::new();
    let mut separator = false;
    for character in value.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            if separator && !result.is_empty() {
                result.push('-');
            }
            result.push(character);
            separator = false;
        } else {
            separator = true;
        }
    }
    result
}

fn validate_markdown(lines: &[&str]) -> Result<(), StoreError> {
    let mut in_fence = false;
    let mut fence_marker = "";
    for (line_index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some(marker) = fence_start(trimmed) {
            if !in_fence {
                in_fence = true;
                fence_marker = marker;
            } else if trimmed.starts_with(fence_marker) {
                in_fence = false;
                fence_marker = "";
            }
            continue;
        }
        if in_fence {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if [
            "<script",
            "<iframe",
            "<object",
            "<embed",
            "<form",
            "<input",
            "<button",
            "<textarea",
            "<select",
            "<option",
            "<style",
            "<link",
            "<meta",
            "<base",
            "<svg",
            "<audio",
            "<video",
            "<source",
            "<track",
        ]
        .iter()
        .any(|tag| lower.contains(tag))
            || contains_event_handler_attribute(&lower)
            || lower.contains("style=")
            || lower.contains("style =")
        {
            return Err(StoreError::InvalidEdition(format!(
                "active HTML is not supported on line {}",
                line_index + 1
            )));
        }
        validate_link_schemes(line, line_index + 1)?;
        validate_html_url_attributes(line, line_index + 1)?;
    }
    Ok(())
}

fn contains_event_handler_attribute(line: &str) -> bool {
    let bytes = line.as_bytes();
    (0..bytes.len()).any(|start| {
        if bytes[start] != b'o' || start + 2 >= bytes.len() || bytes[start + 1] != b'n' {
            return false;
        }
        let mut end = start + 2;
        while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
        end > start + 2
            && bytes[end..]
                .iter()
                .position(|byte| !byte.is_ascii_whitespace())
                .is_some_and(|offset| bytes[end + offset] == b'=')
    })
}

fn validate_link_schemes(line: &str, line_number: usize) -> Result<(), StoreError> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let destination_start = if bytes[index] == b']' && bytes.get(index + 1) == Some(&b'(') {
            Some(index + 2)
        } else if bytes[index] == b'<' {
            Some(index + 1)
        } else if bytes[index] == b']' && bytes.get(index + 1) == Some(&b':') {
            Some(index + 2)
        } else {
            None
        };
        if let Some(start) = destination_start {
            let start = (start..bytes.len())
                .find(|index| !bytes[*index].is_ascii_whitespace())
                .unwrap_or(bytes.len());
            let mut end = start;
            while end < bytes.len() && !matches!(bytes[end], b')' | b'>' | b' ' | b'\t') {
                end += 1;
            }
            if end > start {
                let destination = &line[start..end];
                validate_uri_scheme(destination, line_number)?;
            }
        }
        index += 1;
    }
    Ok(())
}
fn validate_html_url_attributes(line: &str, line_number: usize) -> Result<(), StoreError> {
    let lower = line.to_ascii_lowercase();
    for attribute in ["href", "src"] {
        let mut search_from = 0;
        while let Some(relative_start) = lower[search_from..].find(attribute) {
            let start = search_from + relative_start;
            let after_name = start + attribute.len();
            let assignment = lower[after_name..].trim_start();
            if let Some(value_start) = assignment.strip_prefix('=') {
                let value = value_start.trim_start();
                let quote = value
                    .chars()
                    .next()
                    .filter(|character| matches!(character, '\'' | '"'));
                let unquoted = if quote.is_some() { &value[1..] } else { value };
                let end = unquoted
                    .find(|character: char| {
                        quote.map_or_else(
                            || character.is_whitespace() || character == '>',
                            |quote| character == quote,
                        )
                    })
                    .unwrap_or(unquoted.len());
                validate_uri_scheme(&unquoted[..end], line_number)?;
            }
            search_from = after_name;
        }
    }
    Ok(())
}

fn validate_uri_scheme(destination: &str, line_number: usize) -> Result<(), StoreError> {
    let destination = destination.trim_start_matches('<');
    let Some((scheme, _)) = destination.split_once(':') else {
        return Ok(());
    };
    if scheme.is_empty()
        || !scheme.chars().enumerate().all(|(index, character)| {
            character.is_ascii_alphabetic()
                || (index > 0
                    && (character.is_ascii_digit() || matches!(character, '+' | '.' | '-')))
        })
    {
        return Ok(());
    }
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "mailto"
    ) {
        return Err(StoreError::InvalidEdition(format!(
            "unsupported link scheme '{scheme}' on line {line_number}"
        )));
    }
    Ok(())
}

fn fence_start(line: &str) -> Option<&'static str> {
    if line.starts_with("```") {
        Some("```")
    } else if line.starts_with("~~~") {
        Some("~~~")
    } else {
        None
    }
}
