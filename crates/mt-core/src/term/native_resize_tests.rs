use super::*;

fn prompt() -> Term {
    let mut t = Term::new(80, 24);
    t.advance(b"\x1b]133;A;click_events=1\x07nu> \x1b]133;B\x07", 0);
    t
}

#[test]
fn native_resize_boundary_preserves_every_split_and_the_new_grid_suffix() {
    let prefix = "Привет\x1b[24;1Hold-grid\x1b[6n";
    let suffix = b"\x1b[2;1Hnew-grid\x1b[6n";
    let wire = [prefix.as_bytes(), suffix].concat();
    for split in 0..=wire.len() {
        let mut t = prompt();
        let mut applied = false;
        for chunk in [&wire[..split], &wire[split..]] {
            if applied {
                t.advance(chunk, 100);
                continue;
            }
            let (used, boundary) = t.advance_until_resize_boundary(chunk, 100);
            if let Some(boundary) = boundary {
                assert_eq!(boundary, ResizeBoundary::CursorReport);
                assert_eq!(t.cursor(), (8, 23), "old coordinates at split {split}");
                t.resize(40, 12);
                let (col, row) = t.cursor();
                t.refresh_cursor_report();
                assert_eq!(
                    t.state.reply,
                    format!("\x1b[{};{}R", row + 1, col + 1).as_bytes()
                );
                t.state.reply.clear();
                applied = true;
                t.advance(&chunk[used..], 100);
            } else {
                assert_eq!(used, chunk.len());
            }
        }
        assert!(applied);
        assert_eq!(t.cursor(), (8, 1));
        assert_eq!(t.state.reply, b"\x1b[2;9R");
        assert_eq!(t.state.screen.cell(0, 1).unwrap().ch, 'n');
    }
}

#[test]
fn native_resize_boundary_distinguishes_queued_replies_and_preserves_their_order() {
    for query in [b"\x1b[6n".as_slice(), b"\x1b[?6n"] {
        let mut t = prompt();
        t.state.reply.extend_from_slice(b"\x1b[23;80R");
        let (used, boundary) = t.advance_until_resize_boundary(b"abc", 0);
        assert_eq!(
            (used, boundary),
            (3, None),
            "old CPR is not an acknowledgement"
        );
        let mut wire = b"\x1b[5n".to_vec();
        wire.extend_from_slice(query);
        wire.extend_from_slice(b"tail");
        let (used, boundary) = t.advance_until_resize_boundary(&wire, 0);
        assert_eq!(boundary, Some(ResizeBoundary::CursorReport));
        assert_eq!(&wire[used..], b"tail");
        t.resize(4, 12);
        t.refresh_cursor_report();
        let (col, row) = t.cursor();
        let new_reply = if query == b"\x1b[6n" {
            format!("\x1b[{};{}R", row + 1, col + 1)
        } else {
            format!("\x1b[?{};{};1R", row + 1, col + 1)
        };
        assert_eq!(
            t.state.reply,
            [b"\x1b[23;80R\x1b[0n".as_slice(), new_reply.as_bytes()].concat()
        );
    }
}

#[test]
fn native_resize_boundary_stops_before_command_tui_or_reset_output() {
    for edge in [b"\x1b]133;C\x07".as_slice(), b"\x1b[?1049h", b"\x1bc"] {
        let mut t = prompt();
        let wire = [edge, b"tail"].concat();
        let (used, boundary) = t.advance_until_resize_boundary(&wire, 0);
        assert_eq!(boundary, Some(ResizeBoundary::PromptExit));
        assert_eq!(&wire[used..], b"tail");
        t.resize(40, 12);
        t.advance(&wire[used..], 0);
        assert!(t.cursor().0 >= 4);
    }
}

#[test]
fn ordinary_parser_never_stops_at_a_native_resize_boundary() {
    let mut t = prompt();
    t.advance(b"\x1b[6n\x1b]133;C\x07\x1b[?1049htail", 0);
    assert!(t.is_alternate_screen());
    assert_eq!(t.cursor(), (4, 0));
}

#[test]
fn native_resize_inside_a_batch_retires_old_deletion_coordinates() {
    for alternate in [false, true] {
        let mut t = prompt();
        if alternate {
            t.advance(b"\x1b[?1049h", 0);
        }
        t.advance(b"\x1b[24;70Hold", 0);
        t.state.screen.begin_batch();
        t.advance(b"\x1b[24;70H\x1b[K", 0);
        t.resize(20, 8);
        t.state.screen.finish_batch();
        assert!(t.state.screen.deletions().is_empty());
        // New-size deletions still work in the same update.
        t.advance(b"\x1b[2;1Hnew", 0);
        t.advance(b"\x1b[2;1H\x1b[K", 0);
        t.state.screen.finish_batch();
        assert_eq!(
            t.state.screen.deletions().len(),
            if alternate { 0 } else { 3 }
        );
    }
}
