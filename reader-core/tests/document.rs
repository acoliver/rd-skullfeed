use reader_core::{
    Document, DocumentPart, DocumentPositionMapping, DocumentPositionNotice, ReadingPosition,
};

fn position(revision: i64, section_id: &str, block_id: &str, utf8_offset: u64) -> ReadingPosition {
    ReadingPosition {
        occurrence_id: "entry-1".to_owned(),
        revision,
        section_id: section_id.to_owned(),
        block_id: block_id.to_owned(),
        utf8_offset,
    }
}

#[test]
fn parses_summary_and_more_into_typed_blocks_with_utf8_ranges_and_links() {
    let summary = "Résumé paragraph with [a link](https://example.test).";
    let more =
        "# Details\n\n- first item\n- second item\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n$$x^2$$";
    let document = Document::parse("entry-1", 1, summary, more);

    let summary_block = document
        .blocks()
        .iter()
        .find(|block| block.part == DocumentPart::Summary)
        .expect("summary block");
    assert_eq!(&summary[summary_block.range.clone()], summary_block.text);
    assert_eq!(summary_block.range.start, 0);
    assert_eq!(summary_block.links.len(), 1);
    assert_eq!(summary_block.links[0].label, "a link");
    assert_eq!(summary_block.links[0].target, "https://example.test");
    assert_eq!(
        &summary[summary_block.links[0].range.clone()],
        "[a link](https://example.test)"
    );

    let kinds: Vec<_> = document.blocks().iter().map(|block| &block.kind).collect();
    assert!(kinds
        .iter()
        .any(|kind| matches!(kind, reader_core::DocumentBlockKind::Heading { level: 1 })));
    assert!(kinds
        .iter()
        .any(|kind| matches!(kind, reader_core::DocumentBlockKind::List)));
    assert!(kinds
        .iter()
        .any(|kind| matches!(kind, reader_core::DocumentBlockKind::Table)));
    assert!(kinds
        .iter()
        .any(|kind| matches!(kind, reader_core::DocumentBlockKind::Formula)));
}

#[test]
fn block_ids_remain_stable_when_other_blocks_are_inserted() {
    let original = Document::parse(
        "entry-1",
        1,
        "A stable paragraph.",
        "## Chapter\n\nKeep this block.",
    );
    let revised = Document::parse(
        "entry-1",
        2,
        "A stable paragraph.",
        "An inserted paragraph.\n\n## Chapter\n\nKeep this block.",
    );

    let original_id = original
        .blocks()
        .iter()
        .find(|block| block.text == "Keep this block.")
        .expect("original block")
        .id
        .clone();
    let revised_id = revised
        .blocks()
        .iter()
        .find(|block| block.text == "Keep this block.")
        .expect("revised block")
        .id
        .clone();
    assert_eq!(original_id, revised_id);
}

#[test]
fn maps_same_revision_position_to_utf8_byte_offset() {
    let document = Document::parse("entry-1", 7, "", "## Chapter\n\nAéB");
    let block = document
        .blocks()
        .iter()
        .find(|block| block.text == "AéB")
        .expect("paragraph");
    let mapped = document
        .map_position(&position(7, &block.section_id, &block.id, 3))
        .expect("map position");

    assert_eq!(
        mapped,
        DocumentPositionMapping::Exact {
            part: DocumentPart::More,
            byte_offset: block.range.start + 3,
        }
    );
}

#[test]
fn changed_revision_falls_back_to_the_saved_heading_with_notice() {
    let original = Document::parse("entry-1", 1, "", "## Chapter\n\nOld paragraph.");
    let old_block = original
        .blocks()
        .iter()
        .find(|block| block.text == "Old paragraph.")
        .expect("old paragraph");
    let revised = Document::parse("entry-1", 2, "", "## Chapter\n\nCompletely revised text.");
    let heading = revised
        .blocks()
        .iter()
        .find(|block| matches!(block.kind, reader_core::DocumentBlockKind::Heading { .. }))
        .expect("heading");

    let mapped = revised
        .map_position(&position(1, &old_block.section_id, &old_block.id, 5))
        .expect("map changed position");
    assert_eq!(
        mapped,
        DocumentPositionMapping::HeadingFallback {
            part: DocumentPart::More,
            byte_offset: heading.range.start,
            notice: DocumentPositionNotice::RevisionChanged {
                saved_revision: 1,
                current_revision: 2,
            },
        }
    );
}
