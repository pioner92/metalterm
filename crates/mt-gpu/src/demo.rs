//! A scripted screen for S3, standing in for the terminal until S4.
//!
//! It exists to exercise the three motion behaviours that are hard to judge statically:
//! text appearing (morph with column stagger), a line rewritten in place where only some
//! characters change (morph-short + diff flash on exactly those cells), and a caret that
//! moves between cells.
//!
//! Deleted at S4, when a real PTY provides all three for free.

use mt_core::Screen;

use crate::grid::rgba8;

const FG: u32 = rgba8(0xef, 0xec, 0xe7, 0xff);
const DIM: u32 = rgba8(0x6b, 0x69, 0x62, 0xff);
const OK: u32 = rgba8(0x9a, 0xa3, 0x9c, 0xff);

/// Rows the live-updating block occupies.
const STAT_ROW: u16 = 9;
const BAR_ROW: u16 = 10;
const CLOCK_ROW: u16 = 11;

pub struct Demo {
    /// Index of the next intro line to reveal.
    revealed: usize,
    next_reveal_at: f64,
    next_tick_at: f64,
    tick: u32,
    started: bool,
}

const INTRO: [&str; 7] = [
    "metalterm — S3 motion",
    "",
    "  glyph morph resolves each new character out of a scramble,",
    "  staggered 8 ms per column (EFFECTS §1).",
    "",
    "  the rows below rewrite in place: only the characters that",
    "  actually change re-animate and flash (EFFECTS §1a, §3).",
];

impl Default for Demo {
    fn default() -> Self {
        Self::new()
    }
}

impl Demo {
    pub fn new() -> Self {
        Self {
            revealed: 0,
            next_reveal_at: 0.0,
            next_tick_at: 0.0,
            tick: 0,
            started: false,
        }
    }

    /// Advances the script. Returns the longest animation enqueued this call, so the
    /// pacer knows how long to stay awake.
    pub fn update(&mut self, screen: &mut Screen, now: f64, time_ms: u32) -> f64 {
        if !self.started {
            self.started = true;
            self.next_reveal_at = now + 0.3;
            self.next_tick_at = now + 2.0;
        }

        let mut longest: f64 = 0.0;

        // Reveal the intro one line at a time, so the column stagger is visible.
        if self.revealed < INTRO.len() && now >= self.next_reveal_at {
            screen.write_row(self.revealed as u16, INTRO[self.revealed], time_ms);
            self.revealed += 1;
            self.next_reveal_at = now + 0.28;
            // 150 ms curve plus the stagger across the widest line.
            longest = longest.max(0.15 + 60.0 * 0.008);
        }

        // Once the intro is up, rewrite three rows on a timer. Most of each row is
        // identical between ticks, which is the point: only the digits should move.
        if self.revealed == INTRO.len() && now >= self.next_tick_at {
            self.next_tick_at = now + 0.7;
            self.tick += 1;
            let t = self.tick;

            let cpu = 12 + (t * 7) % 80;
            let mem = 340 + (t * 13) % 120;
            screen.write_row_styled(
                STAT_ROW,
                &format!("  cpu {cpu:3}%   mem {mem:4} MB   proc  metalterm"),
                FG,
                0,
                time_ms,
            );

            let filled = ((cpu as usize) * 40) / 100;
            let bar: String = (0..40)
                .map(|i| if i < filled { '█' } else { '·' })
                .collect();
            screen.write_row_styled(BAR_ROW, &format!("  [{bar}]"), OK, 0, time_ms);

            let secs = t * 7 % 60;
            screen.write_row_styled(
                CLOCK_ROW,
                &format!("  elapsed 00:{secs:02}   tick {t:04}   this text never changes"),
                DIM,
                0,
                time_ms,
            );

            // 130 ms curve plus the 620 ms flash.
            longest = longest.max(0.62);
        }

        longest
    }

    /// Where the caret should sit: trailing the last thing written.
    pub fn cursor_cell(&self) -> (u16, u16) {
        if self.revealed < INTRO.len() {
            let row = self.revealed.saturating_sub(1) as u16;
            (INTRO[self.revealed.saturating_sub(1)].chars().count() as u16, row)
        } else {
            // Park it after the tick counter, and nudge it so the ease is visible.
            let col = if self.tick.is_multiple_of(2) { 2 } else { 30 };
            (col, CLOCK_ROW + 2)
        }
    }

    pub fn is_animating(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::{GridSource, flags};

    fn screen() -> Screen {
        Screen::new(80, 24, FG)
    }

    #[test]
    fn the_intro_reveals_one_line_at_a_time() {
        let mut d = Demo::new();
        let mut s = screen();
        d.update(&mut s, 0.0, 0);
        // Nothing before the first reveal instant.
        assert_eq!(s.cell(0, 0), None);
        d.update(&mut s, 0.4, 400);
        assert!(s.cell(0, 0).is_some(), "first line did not appear");
        assert_eq!(s.cell(0, 2), None, "third line appeared too early");
    }

    #[test]
    fn a_first_reveal_uses_the_staggered_morph() {
        let mut d = Demo::new();
        let mut s = screen();
        d.update(&mut s, 0.0, 0);
        d.update(&mut s, 0.4, 400);
        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.flags & flags::MORPH, flags::MORPH);
    }

    /// The behaviour the whole demo exists to show: in a live-updating row, the static
    /// text must not re-animate.
    #[test]
    fn only_the_changing_characters_re_animate_on_a_tick() {
        let mut d = Demo::new();
        let mut s = screen();
        // Run the intro out.
        let mut now = 0.0;
        for _ in 0..40 {
            d.update(&mut s, now, (now * 1000.0) as u32);
            now += 0.3;
        }
        // First tick.
        d.update(&mut s, now, (now * 1000.0) as u32);
        let first_birth = s.cell(2, CLOCK_ROW).map(|c| c.birth_ms);
        assert!(first_birth.is_some(), "clock row was never written");

        // Second tick, well after.
        now += 1.0;
        d.update(&mut s, now, (now * 1000.0) as u32);

        // "elapsed 00:" is identical between ticks and must keep its birth.
        let stable = s.cell(2, CLOCK_ROW).unwrap();
        assert_eq!(
            Some(stable.birth_ms),
            first_birth,
            "static text in the clock row re-animated"
        );

        // The tail of that row is the literal "this text never changes" — also stable.
        let tail_col = 40u16;
        if let Some(c) = s.cell(tail_col, CLOCK_ROW) {
            assert_eq!(Some(c.birth_ms), first_birth, "tail text re-animated");
        }
    }

    #[test]
    fn a_tick_marks_the_changed_digits_for_flash() {
        let mut d = Demo::new();
        let mut s = screen();
        let mut now = 0.0;
        for _ in 0..40 {
            d.update(&mut s, now, (now * 1000.0) as u32);
            now += 0.3;
        }
        d.update(&mut s, now, (now * 1000.0) as u32);
        now += 1.0;
        d.update(&mut s, now, (now * 1000.0) as u32);

        // Somewhere in the stat row a digit changed and must carry FLASH.
        let flashed = (0..80)
            .filter_map(|c| s.cell(c, STAT_ROW))
            .any(|c| c.flags & flags::FLASH != 0);
        assert!(flashed, "no cell in the stat row was marked for flash");
    }

    #[test]
    fn the_cursor_stays_inside_the_screen() {
        let mut d = Demo::new();
        let mut s = screen();
        let mut now = 0.0;
        for _ in 0..40 {
            d.update(&mut s, now, (now * 1000.0) as u32);
            let (col, row) = d.cursor_cell();
            assert!(col < 80, "cursor column {col} outside the screen");
            assert!(row < 24, "cursor row {row} outside the screen");
            now += 0.3;
        }
    }
}
