use super::*;

/// Classifies a DCS at the only edge where its intermediates and final are visible.
pub(super) fn hook(term: &mut TermState, intermediates: &[u8], ignore: bool, action: char) {
    // Cleared on open, not only on close. A program that opens a DCS and never
    // terminates it never reaches `unhook`, and its bytes would otherwise prepend
    // themselves onto the next well-formed request.
    term.dcs_payload.clear();
    term.dcs = Some(if ignore {
        Dcs::Ignored
    } else {
        match (intermediates, action) {
            (b"+", 'q') => Dcs::GetTcap,
            (b"$", 'q') => Dcs::Rqss,
            _ => Dcs::Ignored,
        }
    });
}

/// Accepts one payload byte for a DCS that this terminal answers.
pub(super) fn put(term: &mut TermState, byte: u8) {
    if !matches!(term.dcs, Some(Dcs::GetTcap | Dcs::Rqss)) {
        return;
    }
    if term.dcs_payload.len() >= DCS_PAYLOAD_LIMIT {
        // Past the ceiling the sequence is abandoned outright rather than truncated:
        // a truncated request is a different request. Sticky, so no later byte can
        // revive it.
        term.dcs = Some(Dcs::TooLong);
        term.dcs_payload.clear();
        return;
    }
    term.dcs_payload.push(byte);
}

pub(super) fn unhook(term: &mut TermState) {
    term.finish_dcs();
}
