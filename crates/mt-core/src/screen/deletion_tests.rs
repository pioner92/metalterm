use super::*;

const FG: u32 = 0xefec_e7ff;

/// A deletion names a row of the screen it is *read* on, not of the screen it happened
/// on — and a batch that erases and then scrolls is two different screens.
///
/// This is what ZLE does on every keystroke while a completion list is open: rewrite
/// the editor line, print candidates, let the screen scroll, all before the batch
/// closes. The renderer reads the row back to ask whether the dock owns it and where
/// to draw the fragments, so a row still pointing at the pre-scroll screen put a burst
/// of decay over the candidate list — visible, repeating on every keystroke, and for a
/// character the user had deleted somewhere else entirely.
#[test]
fn a_deletion_follows_the_screen_that_scrolls_under_it() {
    let mut s = Screen::new(80, 24, FG);
    s.write_row(1, "bbb", 1000);
    s.finish_batch();

    s.begin_batch();
    s.erase_cells(1, 0, 80, Blank::NONE);
    s.scroll_up(0, 23, 1, Blank::NONE);
    s.finish_batch();
    let deletions = s.deletions();
    assert!(!deletions.is_empty(), "the erase recorded no deletion");
    for deletion in deletions {
        assert_eq!(
            deletion.row, 0,
            "a deletion kept its pre-scroll row after the screen moved under it"
        );
    }

    // A character erased on a row that then leaves the screen has nowhere to land.
    let mut s = Screen::new(80, 24, FG);
    s.write_row(0, "aaa", 1000);
    s.finish_batch();

    s.begin_batch();
    s.erase_cells(0, 0, 80, Blank::NONE);
    s.scroll_up(0, 23, 1, Blank::NONE);
    s.finish_batch();
    assert!(
        s.deletions().is_empty(),
        "a deletion survived the row it was on leaving the screen"
    );
}

#[test]
fn a_character_becoming_a_space_is_a_deletion() {
    let mut s = Screen::new(20, 4, FG);
    s.write_row(0, "abc", 1000);
    s.finish_batch();

    s.begin_batch();
    s.put(2, 0, ' ', FG, 0, 0, 2000);
    s.finish_batch();
    assert_eq!(
        s.deletions(),
        &[Deletion {
            col: 2,
            row: 0,
            ch: 'c',
            fg: FG,
        }]
    );
}

#[test]
fn writing_a_character_is_not_a_deletion() {
    let mut s = Screen::new(20, 4, FG);
    s.begin_batch();
    s.write_row(0, "abc", 1000);
    assert!(
        s.deletions().is_empty(),
        "a first write reported a deletion"
    );

    s.finish_batch();
    s.begin_batch();
    s.put(0, 0, 'z', FG, 0, 0, 2000);
    assert!(
        s.deletions().is_empty(),
        "a replacement reported a deletion"
    );
}

#[test]
fn the_alternate_screen_does_not_spawn_decay() {
    // The design gates the application-clears case; a TUI would be a blizzard.
    let mut s = Screen::new(20, 4, FG);
    s.set_mode(ScreenMode::Alternate);
    s.write_row(0, "abc", 1000);
    s.finish_batch();
    s.begin_batch();
    s.put(0, 0, ' ', FG, 0, 0, 2000);
    s.finish_batch();
    assert!(s.deletions().is_empty());
}

#[test]
fn a_repaint_discards_its_deletions() {
    let mut s = Screen::new(20, 10, FG);
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for row in 0..10 {
        s.write_row(row, "", 2000);
    }
    assert!(s.finish_batch(), "clearing the grid should be a repaint");
    assert!(
        s.deletions().is_empty(),
        "a repaint kept {} deletions",
        s.deletions().len()
    );
}

#[test]
fn deletions_are_drained_each_update() {
    let mut s = Screen::new(20, 4, FG);
    s.write_row(0, "abc", 1000);
    s.finish_batch();
    s.begin_batch();
    s.put(0, 0, ' ', FG, 0, 0, 2000);
    s.finish_batch();
    assert_eq!(s.deletions().len(), 1);
    s.begin_batch();
    assert!(
        s.deletions().is_empty(),
        "deletions leaked into the next update"
    );
}

#[test]
fn erase_and_delete_commands_capture_the_removed_character_and_colour() {
    let red = 0xff00_00ff;
    let mut s = Screen::new(20, 4, FG);
    s.put(0, 0, 'a', red, 0, 0, 1000);
    s.put(1, 0, 'b', FG, 0, 0, 1000);
    s.finish_batch();

    s.begin_batch();
    s.erase_cells(0, 0, 1, Blank::NONE);
    s.delete_cells(0, 1, 1, Blank::NONE);
    s.finish_batch();

    assert!(s.deletions().contains(&Deletion {
        col: 0,
        row: 0,
        ch: 'a',
        fg: red,
    }));
    assert!(s.deletions().contains(&Deletion {
        col: 1,
        row: 0,
        ch: 'b',
        fg: FG,
    }));
}

#[test]
fn clearing_and_refilling_a_cell_in_one_batch_is_not_a_deletion() {
    let mut s = Screen::new(20, 4, FG);
    s.write_row(0, "a", 1000);
    s.finish_batch();

    s.begin_batch();
    s.erase_cells(0, 0, 1, Blank::NONE);
    s.put(0, 0, 'a', FG, 0, 0, 2000);
    s.finish_batch();
    assert!(s.deletions().is_empty());
}

#[test]
fn scrolling_does_not_turn_moved_text_into_decay() {
    let mut s = Screen::new(20, 4, FG);
    s.write_row(0, "one", 1000);
    s.write_row(1, "two", 1000);
    s.finish_batch();

    s.begin_batch();
    s.scroll_up(0, 3, 1, Blank::NONE);
    s.finish_batch();
    assert!(s.deletions().is_empty());
}

/// A batch is not bounded by a resize. A candidate recorded against the old grid is
/// still in the list when a smaller one arrives, carrying a row, a column and an index
/// from a geometry that no longer exists — and `finalize_deletions` indexes `cells`
/// with it unchecked. `normalize` is where such a candidate is disposed of.
///
/// Nothing guarded it. Deleting the bounds check left all 576 mt-core tests green, and
/// the fuzzer does not fail either — measured to 20 000 seeds (R1-05, `LEDGER.md:119`).
/// The fuzzer half belongs to R1-25/FZZ-03; this is the unit-level guard.
///
/// Every step is load-bearing. The erase must run inside a batch, because `begin_batch`
/// is what clears the candidate list. The resize must come after it and must shrink
/// past the candidate's row. And the ring must be turned before `normalize` is reached,
/// or it returns at its in-order early exit having dropped nothing — which is why the
/// scroll sits between the resize and the clear.
#[test]
fn a_deletion_candidate_from_a_larger_grid_does_not_outlive_the_resize() {
    let mut s = Screen::new(8, 6, FG);
    s.write_row(5, "xxxxxxx", 1000);
    s.finish_batch();

    s.begin_batch();
    // Row 5, column 6 — outside the 4×4 grid this screen is about to become.
    s.erase_cells(5, 6, 7, Blank::NONE);

    s.resize(4, 4);
    // A scroll leaves the row table turned, so the `normalize` below runs its body.
    s.scroll_up(0, 3, 1, Blank::NONE);
    assert!(!s.rows_are_in_order(), "the scroll did not turn the ring");
    s.clear();

    // Unchecked, the stale candidate reaches `self.cells[5 * 4 + 6]` on a grid of 16.
    s.finish_batch();
    assert!(
        s.deletions().is_empty(),
        "a candidate from the old geometry survived the resize: {:?}",
        s.deletions()
    );
}
