//! Glyph decay: a deleted character breaks into fragments and falls.
//!
//! **Deviation from the handoff.** The design calls for a compute kernel that
//! integrates the pool every frame and compacts the dead with an atomic counter. Under
//! constant gravity the trajectory is closed form, so a particle's position follows from
//! its birth, start position and start velocity — the same trick glyph morph uses. That
//! removes the compute pass entirely and, more importantly, keeps the architecture's
//! central property: the pool is written once per deletion, never per frame.
//!
//! Dead particles are compacted only when a new burst is spawned. No per-frame CPU or
//! compute work is needed, while the GPU draws only the live contiguous prefix.

use std::collections::VecDeque;

use crate::variants::Decay;

/// Fixed capacity. 1024 covers 68 simultaneous Shatter deletions — over five times the
/// live set produced by ordinary 17 Hz key repeat — while the three GPU buffers consume
/// only 144 KiB. Saturation drops old visual debris; it never drops terminal state.
pub const POOL: usize = 1024;
const INITIAL_POOL_CAPACITY: usize = 256;

/// The design's count: one ghost glyph plus fourteen fragments per deleted character.
pub const FRAGMENTS_PER_GLYPH: usize = 14;
const PER_DELETION: usize = FRAGMENTS_PER_GLYPH + 1;
const LIFE_RATE: f32 = 1.45;

/// Maximum time between a physical delete key and the matching PTY echo.
///
/// The renderer pumps the model at 20 Hz while hidden, so this leaves ample room for a
/// delayed shell response without letting an unrelated later clear borrow the permit.
const INPUT_RESPONSE_WINDOW: f64 = 0.400;
const MAX_INPUT_PERMITS: usize = 64;

/// Decay is input feedback, not a generic screen-erasure effect.
///
/// A permit is created only by a physical Backspace/Forward Delete key. Terminal output
/// may produce any number of erase operations, but only one observed deletion can consume
/// each unexpired permit. Keeping individual deadlines matters during key repeat: a new
/// Backspace must not extend the lifetime of older, unmatched permits.
#[derive(Debug, Default)]
pub(crate) struct InputDecayGate {
    deadlines: VecDeque<f64>,
}

impl InputDecayGate {
    pub(crate) fn arm(&mut self, now: f64) {
        self.discard_expired(now);
        if self.deadlines.len() == MAX_INPUT_PERMITS {
            self.deadlines.pop_front();
        }
        self.deadlines.push_back(now + INPUT_RESPONSE_WINDOW);
    }

    /// Returns how many of `available` terminal deletions may become decay bursts.
    pub(crate) fn take(&mut self, now: f64, available: usize) -> usize {
        self.discard_expired(now);
        let allowed = available.min(self.deadlines.len());
        self.deadlines.drain(..allowed);
        allowed
    }

    pub(crate) fn clear(&mut self) {
        self.deadlines.clear();
    }

    fn discard_expired(&mut self, now: f64) {
        while self
            .deadlines
            .front()
            .is_some_and(|deadline| *deadline <= now)
        {
            self.deadlines.pop_front();
        }
    }
}

/// Mirrors `Particle` in `decay.metal`. Kept at 48 bytes so the three in-flight GPU
/// buffers consume 144 KiB rather than 192 KiB. `effect` packs mode, piece and the one
/// per-instance scalar (seed or fragment size) without losing a shader attribute.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Particle {
    pub origin: [f32; 2],
    pub velocity: [f32; 2],
    pub birth_ms: u32,
    pub life: f32,
    /// Glyph-table index for the ghost; 0 marks an untextured fragment. The high bit is
    /// [`PINNED`] — read it through [`Particle::rides_feed`], never by hand.
    pub glyph: u32,
    /// Bits 0..7: [`Decay`] code; 8..15: piece; 16..31: seed or 8.8 fragment size.
    pub effect: u32,
    /// Original deleted-cell foreground, already converted to linear RGBA.
    pub colour: [f32; 4],
}

impl Particle {
    /// Whether this particle is translated by `DecayUniforms::feed_shift`.
    ///
    /// The one reader of the flag on this side, mirroring `decay_vertex`'s own two lines.
    /// Packing it into `glyph` is what made it losable: an untextured piece replaces the
    /// index with 0, and a flag folded into that index went with it.
    #[must_use]
    pub const fn rides_feed(&self) -> bool {
        self.glyph & PINNED == 0
    }

    /// The glyph-table index, with the flag masked off. 0 is the blank entry.
    #[must_use]
    pub const fn glyph_index(&self) -> u32 {
        self.glyph & !PINNED
    }
}

#[inline]
fn effect_with_seed(mode: Decay, piece: usize, seed: f32) -> u32 {
    let payload = (seed.clamp(0.0, 1.0) * u16::MAX as f32).round() as u32;
    mode.code() | ((piece as u32) << 8) | (payload << 16)
}

#[inline]
fn effect_with_size(mode: Decay, piece: usize, size: f32) -> u32 {
    let fixed_8_8 = (size.max(0.0) * 256.0).round().min(u16::MAX as f32) as u32;
    mode.code() | ((piece as u32) << 8) | (fixed_8_8 << 16)
}

#[cfg(test)]
fn effect_parameter(effect: u32) -> u16 {
    (effect >> 16) as u16
}

#[derive(Debug, Clone, Copy)]
pub struct DecayOrigins {
    pub glyph: [f32; 2],
    pub fragments: [f32; 2],
}

/// Immutable event data uploaded once when one glyph is removed.
#[derive(Debug, Clone, Copy)]
pub struct DecaySpawn {
    pub origins: DecayOrigins,
    pub cell: [f32; 2],
    pub display_scale: f32,
    pub glyph: u32,
    pub birth_ms: u32,
    pub colour: [f32; 4],
    pub motion_scale: f32,
    /// Where the feed's first line is drawn at this instant (`Renderer::feed_origin`).
    ///
    /// The origins above are in window space, and the feed moves under them: §2's lift
    /// answers the very redraw that produced the deletion, and it runs for another
    /// 200–500 ms of a ~700 ms burst. Handing it in lets the pool store the origins in the
    /// feed's own space, so one uniform puts every live particle back on its row.
    ///
    /// Ignored when `pinned`.
    pub feed_origin: f64,
    /// This burst belongs to chrome, not to the feed.
    ///
    /// The input dock is bottom-pinned: the feed sliding under it moves nothing the dock
    /// drew, so its fragments must not ride along. One pool serves both surfaces, so the
    /// distinction travels with the particle rather than with the pass.
    pub pinned: bool,
}

/// Set on `Particle::glyph` for a burst that does not ride the feed.
///
/// The high bit of the glyph index: the table is nowhere near 2³¹ entries — the atlas caps
/// far below it — and this costs no per-particle bytes, which is the whole reason
/// `Particle` is still 48.
pub const PINNED: u32 = 0x8000_0000;

/// Mirrors `DecayUniforms` in `decay.metal`.
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy, Default)]
pub struct DecayUniforms {
    pub viewport: [f32; 2],
    pub time_ms: u32,
    pub intensity: f32,
    pub enabled: u32,
    pub gravity: f32,
    /// How far the feed has moved since the pool's epoch, in device pixels.
    ///
    /// Particle origins are stored in the feed's own space, so this is what puts them back
    /// on the glass. It takes one of the two words the struct was already padding with, so
    /// nothing grows and `accent` keeps its 16-byte alignment.
    pub feed_shift: f32,
    pub _pad: u32,
    pub accent: [f32; 4],
    pub dim: [f32; 4],
}

impl DecayUniforms {
    pub fn new(
        viewport: [f32; 2],
        time_ms: u32,
        intensity: f32,
        enabled: bool,
        scale: f32,
        accent: [f32; 4],
        dim: [f32; 4],
    ) -> Self {
        Self {
            viewport,
            time_ms,
            intensity,
            enabled: u32::from(enabled),
            gravity: 52.0 * scale,
            feed_shift: 0.0,
            _pad: 0,
            accent,
            dim,
        }
    }

    /// Where the feed has got to since the pool's epoch — see [`DecayPool::feed_shift`].
    ///
    /// A builder rather than an eighth argument: the constructor was already at the count
    /// `clippy::too_many_arguments` allows, and a burst that legitimately has no feed to
    /// ride — the input dock's — leaves it at zero.
    #[must_use]
    pub fn with_feed_shift(mut self, feed_shift: f32) -> Self {
        self.feed_shift = feed_shift;
        self
    }
}

/// A tiny deterministic PRNG.
///
/// Deterministic on purpose: a decay burst is a visual regression surface, and a test
/// cannot assert anything about a burst seeded from the clock.
pub struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Self {
        Self(seed | 1)
    }

    fn next_u32(&mut self) -> u32 {
        // xorshift32
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }

    /// Uniform in 0…1.
    pub fn unit(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 / (1u32 << 24) as f32
    }
}

/// Compact live particles, oldest first.
pub struct DecayPool {
    particles: Vec<Particle>,
    generation: u64,
    /// Wall-clock instant the newest particle finishes, so the pacer can be told.
    pub live_until: f64,
    rng: Rng,
    last_spawn_ms: Option<u32>,
    /// The feed origin every live particle's `origin` is measured from.
    ///
    /// Rebased whenever the pool is empty, which keeps both the stored origins and the
    /// uniform small. Storing the absolute feed origin instead would be exact in `f64` and
    /// lossy by the time it reaches the shader: a session with 100k lines of history puts
    /// it past 5 000 000 px, where an `f32` step is a third of a pixel — visible as debris
    /// that quantises while the feed slides.
    origin_epoch: f64,
}

impl Default for DecayPool {
    fn default() -> Self {
        Self::new()
    }
}

impl DecayPool {
    pub fn new() -> Self {
        Self {
            // 256 covers the complete steady-state Shatter set at normal key-repeat
            // rates without eagerly reserving the exceptional 1024-record ceiling.
            particles: Vec::with_capacity(INITIAL_POOL_CAPACITY),
            generation: 0,
            live_until: 0.0,
            rng: Rng::new(0x9E37_79B9),
            last_spawn_ms: None,
            origin_epoch: 0.0,
        }
    }

    pub fn particles(&self) -> &[Particle] {
        &self.particles
    }

    /// What the shader must add to every stored origin to put it back on the glass.
    ///
    /// Two subtractions and a cast, asked once per frame and only while a burst is on
    /// screen — `encode_frame` builds the uniforms behind `decay_live`.
    pub fn feed_shift(&self, feed_origin: f64) -> f32 {
        (feed_origin - self.origin_epoch) as f32
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn clear(&mut self) {
        self.particles.clear();
        self.generation = self.generation.wrapping_add(1);
        self.live_until = 0.0;
        self.last_spawn_ms = None;
        self.origin_epoch = 0.0;
    }

    /// Spawns the burst for one deleted glyph.
    ///
    /// `glyph_origin` is the snapped pen/baseline used by the text shader;
    /// `fragment_origin` is the cell's actual top-left. Keeping them separate prevents
    /// the ghost from shifting by a subpixel bucket and fragments from starting above
    /// the deleted row.
    ///
    /// Returns the longest life spawned, in seconds.
    pub fn spawn(
        &mut self,
        origins: DecayOrigins,
        cell: [f32; 2],
        scale: f32,
        glyph: u32,
        birth_ms: u32,
        colour: [f32; 4],
    ) -> f32 {
        self.spawn_mode(
            DecaySpawn {
                origins,
                cell,
                display_scale: scale,
                glyph,
                birth_ms,
                colour,
                motion_scale: 1.0,
                feed_origin: 0.0,
                pinned: false,
            },
            Decay::Shatter,
        )
    }

    /// Spawns the selected DELETE PASS variant. `Auto` resolves to Iris for an isolated
    /// delete and Echo when key repeat produces another deletion within 170 ms.
    pub fn spawn_mode(&mut self, request: DecaySpawn, mode: Decay) -> f32 {
        let DecaySpawn {
            mut origins,
            cell,
            display_scale: scale,
            glyph,
            birth_ms,
            colour,
            motion_scale,
            feed_origin,
            pinned,
        } = request;
        let motion_scale = motion_scale.max(0.0);
        if motion_scale == 0.0 {
            return 0.0;
        }
        self.prune_expired(birth_ms);
        // An empty pool owes nothing to the old epoch, so this is the moment to rebase and
        // keep the numbers small. After the prune, not before: a burst arriving long after
        // the last one would otherwise inherit however far the feed had travelled between.
        if self.particles.is_empty() {
            self.origin_epoch = feed_origin;
        }
        // Into the feed's own space. Only y: the lift and the anchor translate the grid
        // vertically, and a burst that shifted horizontally with them would leave its
        // column.
        //
        // The flag is OR-ed in at each `push`, not folded into `glyph` here: an untextured
        // piece — Iris's second, Sublime's last eight, every Shatter fragment — replaces
        // the index with 0, which would drop the flag with it and leave one burst half
        // riding the feed and half not. That is not a subtle mismatch; it is the effect
        // coming apart into two groups the moment the feed moves.
        let pin = if pinned { PINNED } else { 0 };
        if !pinned {
            let shift = (feed_origin - self.origin_epoch) as f32;
            origins.glyph[1] -= shift;
            origins.fragments[1] -= shift;
        }
        let mode = if mode == Decay::Auto {
            if self
                .last_spawn_ms
                .is_some_and(|last| birth_ms.wrapping_sub(last) < 170)
            {
                Decay::Echo
            } else {
                Decay::Iris
            }
        } else {
            mode
        };
        self.last_spawn_ms = Some(birth_ms);

        if mode != Decay::Shatter {
            let pieces = mode.pieces();
            let overflow = self
                .particles
                .len()
                .saturating_add(pieces)
                .saturating_sub(POOL);
            if overflow > 0 {
                self.particles.drain(..overflow.min(self.particles.len()));
            }
            let duration = mode.duration_seconds() * motion_scale;
            for piece in 0..pieces {
                let untextured =
                    mode == Decay::Iris && piece == 1 || mode == Decay::Sublime && piece >= 7;
                let seed = self.rng.unit();
                self.push(Particle {
                    origin: origins.glyph,
                    // Non-ballistic variants reuse velocity for the cell dimensions.
                    velocity: cell,
                    birth_ms,
                    // The shader's shared clock drains life at LIFE_RATE.
                    life: duration * LIFE_RATE,
                    glyph: pin | if untextured { 0 } else { glyph },
                    effect: effect_with_seed(mode, piece, seed),
                    colour,
                });
            }
            self.generation = self.generation.wrapping_add(1);
            return duration;
        }

        let overflow = self
            .particles
            .len()
            .saturating_add(PER_DELETION)
            .saturating_sub(POOL);
        if overflow > 0 {
            self.particles.drain(..overflow.min(self.particles.len()));
        }
        let (cw, ch) = (cell[0], cell[1]);

        // The ghost: the glyph itself, drifting up.
        self.push(Particle {
            origin: origins.glyph,
            velocity: [0.0, -6.0 * scale],
            birth_ms,
            life: motion_scale,
            glyph: pin | glyph,
            effect: effect_with_size(Decay::Shatter, 0, 0.0),
            colour,
        });
        let mut longest = motion_scale;

        for _ in 0..FRAGMENTS_PER_GLYPH {
            let (r1, r2, r3, r4, r5) = (
                self.rng.unit(),
                self.rng.unit(),
                self.rng.unit(),
                self.rng.unit(),
                self.rng.unit(),
            );
            let life = (0.7 + r4 * 0.4) * motion_scale;
            longest = longest.max(life);
            self.push(Particle {
                origin: [
                    origins.fragments[0] + r1 * cw,
                    origins.fragments[1] + r2 * ch,
                ],
                velocity: [(r3 - 0.5) * 34.0 * scale, (-8.0 - r5 * 34.0) * scale],
                birth_ms,
                life,
                // 0 is the blank glyph-table entry, which the shader reads as
                // "untextured fragment".
                glyph: pin,
                effect: effect_with_size(Decay::Shatter, 0, (1.0 + r5 * 1.6) * scale),
                colour,
            });
        }

        self.generation = self.generation.wrapping_add(1);

        // Life drains at 1.45 per second by design, so a life of 1.0 lasts ~0.69 s.
        longest / LIFE_RATE
    }

    fn push(&mut self, p: Particle) {
        self.particles.push(p);
    }

    fn prune_expired(&mut self, now_ms: u32) {
        self.particles.retain(|particle| {
            let age = now_ms.wrapping_sub(particle.birth_ms) as f32 * 0.001;
            age < particle.life / LIFE_RATE
        });
    }

    /// How many deletions fit before the ring starts overwriting live particles.
    pub const fn capacity_in_glyphs() -> usize {
        POOL / PER_DELETION
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool() -> DecayPool {
        DecayPool::new()
    }

    /// Every mode a spawn can resolve to — `Auto` is resolved before it reaches the pool.
    /// Written out rather than derived: a mode added to the enum should fail to compile
    /// here rather than quietly stop being covered.
    const EVERY_SPAWNING_MODE: [Decay; 14] = [
        Decay::Iris,
        Decay::Undertow,
        Decay::Echo,
        Decay::Bleed,
        Decay::Unravel,
        Decay::Recede,
        Decay::Sublime,
        Decay::Reverse,
        Decay::Sweep,
        Decay::Drain,
        Decay::Dissolve,
        Decay::Shatter,
        Decay::Collapse,
        Decay::Gravity,
    ];

    fn origins(glyph: [f32; 2], fragments: [f32; 2]) -> DecayOrigins {
        DecayOrigins { glyph, fragments }
    }

    fn request(origins: DecayOrigins, birth_ms: u32) -> DecaySpawn {
        DecaySpawn {
            origins,
            cell: [18.0, 48.0],
            display_scale: 2.0,
            glyph: 7,
            birth_ms,
            colour: [1.0; 4],
            motion_scale: 1.0,
            feed_origin: 0.0,
            pinned: false,
        }
    }

    #[test]
    fn layout_matches_the_shader() {
        assert_eq!(size_of::<Particle>(), 48);
        assert_eq!(size_of::<DecayUniforms>(), 64);
        assert_eq!(size_of::<DecayUniforms>() % 8, 0);
        // `feedShift` took one of the two words the struct already padded with, so the
        // float4s that follow keep the 16-byte alignment Metal requires of them.
        assert_eq!(std::mem::offset_of!(DecayUniforms, feed_shift), 24);
        assert_eq!(std::mem::offset_of!(DecayUniforms, accent), 32);
    }

    /// The burst rides the feed: origin plus the frame's shift is where it was born,
    /// wherever the feed has moved to since.
    #[test]
    fn a_burst_is_stored_in_the_feeds_own_space() {
        let mut p = pool();
        let born_at = 200.0f32;
        p.spawn_mode(
            DecaySpawn {
                feed_origin: 1_000.0,
                ..request(origins([100.0, born_at], [100.0, born_at]), 1_000)
            },
            Decay::Shatter,
        );
        // Nothing was live when it landed, so the pool rebased onto this feed.
        assert_eq!(
            p.feed_shift(1_000.0),
            0.0,
            "the epoch is the birth's own feed"
        );
        assert_eq!(
            p.particles()[0].origin[1],
            born_at,
            "stored where it was drawn"
        );

        // §2's lift then slides the feed a row and a half.
        let moved = 1_000.0 + 78.0;
        assert_eq!(p.feed_shift(moved), 78.0);
        assert_eq!(
            p.particles()[0].origin[1] + p.feed_shift(moved),
            born_at + 78.0,
            "the burst did not follow the row it came from"
        );

        // A second burst, born after the feed moved, resolves to its own row.
        let second = 400.0f32;
        p.spawn_mode(
            DecaySpawn {
                feed_origin: moved,
                ..request(origins([100.0, second], [100.0, second]), 1_100)
            },
            Decay::Shatter,
        );
        // The ghost, not the last particle: Shatter's fragments carry their own scatter.
        let newest = p
            .particles()
            .iter()
            .rev()
            .find(|q| q.glyph != 0)
            .copied()
            .expect("a second ghost");
        assert_eq!(
            newest.origin[1] + p.feed_shift(moved),
            second,
            "the newer burst did not resolve to the row it was born on"
        );
    }

    /// The epoch is what keeps both the stored origin and the uniform small, and it can
    /// only be reclaimed when nothing is left that was measured against it.
    #[test]
    fn a_drained_pool_rebases_onto_the_feed_it_next_sees() {
        let mut p = pool();
        p.spawn_mode(
            DecaySpawn {
                feed_origin: 1_000.0,
                ..request(origins([100.0, 200.0], [100.0, 200.0]), 1_000)
            },
            Decay::Shatter,
        );
        // Far enough ahead that every particle of that burst has expired, and a feed that
        // has travelled a session's worth of history in the meantime.
        p.spawn_mode(
            DecaySpawn {
                feed_origin: 5_000_000.0,
                ..request(origins([100.0, 300.0], [100.0, 300.0]), 1_000 + 10_000)
            },
            Decay::Shatter,
        );
        assert_eq!(
            p.feed_shift(5_000_000.0),
            0.0,
            "the epoch was not reclaimed, so the shader is handed a number with no \
             precision left"
        );
        assert_eq!(p.particles()[0].origin[1], 300.0);
    }

    /// The dock is chrome: the feed sliding under it moves nothing it drew.
    #[test]
    fn a_pinned_burst_ignores_the_feed() {
        let mut p = pool();
        p.spawn_mode(
            DecaySpawn {
                feed_origin: 1_000.0,
                pinned: true,
                ..request(origins([100.0, 200.0], [100.0, 200.0]), 1_000)
            },
            Decay::Shatter,
        );
        let ghost = p
            .particles()
            .iter()
            .find(|q| q.glyph_index() != 0)
            .copied()
            .expect("a textured ghost");
        assert!(!ghost.rides_feed(), "the shader is never told to hold it");
        assert_eq!(ghost.glyph_index(), 7, "the glyph index survived the flag");
        assert_eq!(
            ghost.origin[1], 200.0,
            "a pinned origin is left in window space"
        );
    }

    /// **A burst is one body.** The feed moving must displace every particle of it by the
    /// same amount — all of them, or none.
    ///
    /// Stated as the displacement rather than as the flag on purpose: the first spelling of
    /// this — the flag folded into the glyph index — was lost by every untextured piece
    /// (Iris's second, Sublime's last eight, all fourteen Shatter fragments), because those
    /// replace the index with 0. The ghost stayed put while the fragments rode the feed, and
    /// a test that only read the ghost, or only read the bit, passed. This one fails however
    /// the flag is encoded.
    #[test]
    fn a_burst_moves_as_one_body_when_the_feed_slides() {
        for mode in EVERY_SPAWNING_MODE {
            for pinned in [false, true] {
                let mut p = pool();
                p.spawn_mode(
                    DecaySpawn {
                        feed_origin: 1_000.0,
                        pinned,
                        ..request(origins([100.0, 200.0], [100.0, 200.0]), 1_000)
                    },
                    mode,
                );
                assert!(!p.particles().is_empty(), "{mode:?} spawned nothing");

                // Where each particle is drawn before and after the feed slides 78 px.
                let shift = p.feed_shift(1_000.0 + 78.0);
                let expected = if pinned { 0.0 } else { 78.0 };
                assert_eq!(shift, 78.0, "the pool did not report the feed's own move");
                for (n, particle) in p.particles().iter().enumerate() {
                    let moved = if particle.rides_feed() { shift } else { 0.0 };
                    assert_eq!(
                        moved, expected,
                        "{mode:?} piece {n} (pinned {pinned}) moved {moved} while the rest \
                         of its burst moved {expected} — the effect comes apart"
                    );
                }
            }
        }
    }

    #[test]
    fn a_deletion_spawns_a_ghost_and_fourteen_fragments() {
        let mut p = pool();
        p.spawn(
            origins([100.0, 200.0], [100.0, 200.0]),
            [18.0, 48.0],
            2.0,
            7,
            1000,
            [1.0; 4],
        );
        let live: Vec<&Particle> = p.particles().iter().filter(|q| q.life > 0.0).collect();
        assert_eq!(live.len(), PER_DELETION, "expected 15 particles");
        assert_eq!(
            live.iter().filter(|q| q.glyph != 0).count(),
            1,
            "exactly one textured ghost"
        );
    }

    #[test]
    fn every_delete_mode_spawns_the_static_piece_count_its_shader_expects() {
        for mode in [
            Decay::Iris,
            Decay::Undertow,
            Decay::Echo,
            Decay::Bleed,
            Decay::Unravel,
            Decay::Recede,
            Decay::Sublime,
            Decay::Reverse,
            Decay::Sweep,
            Decay::Drain,
            Decay::Dissolve,
            Decay::Shatter,
            Decay::Collapse,
            Decay::Gravity,
        ] {
            let mut p = pool();
            p.spawn_mode(request(origins([100.0, 224.0], [100.0, 200.0]), 1000), mode);
            assert_eq!(p.particles().len(), mode.pieces(), "{mode:?}");
            assert!(
                p.particles()
                    .iter()
                    .all(|part| part.effect & 0xff == mode.code())
            );
        }
    }

    #[test]
    fn auto_uses_iris_once_and_echo_during_key_repeat() {
        let mut p = pool();
        let args = origins([100.0, 224.0], [100.0, 200.0]);
        p.spawn_mode(request(args, 1000), Decay::Auto);
        assert_eq!(p.particles().len(), Decay::Iris.pieces());
        assert!(
            p.particles()
                .iter()
                .all(|part| part.effect & 0xff == Decay::Iris.code())
        );

        p.spawn_mode(request(args, 1120), Decay::Auto);
        assert_eq!(
            p.particles()
                .iter()
                .filter(|part| part.effect & 0xff == Decay::Echo.code())
                .count(),
            Decay::Echo.pieces()
        );
    }

    #[test]
    fn zero_motion_scale_does_not_create_or_upload_instances() {
        let mut p = pool();
        let mut event = request(origins([100.0, 224.0], [100.0, 200.0]), 1000);
        event.motion_scale = 0.0;

        assert_eq!(p.spawn_mode(event, Decay::Shatter), 0.0);
        assert!(p.particles().is_empty());
        assert_eq!(p.generation(), 0);
    }

    #[test]
    fn the_ghost_drifts_upward() {
        let mut p = pool();
        p.spawn(
            origins([100.0, 200.0], [100.0, 200.0]),
            [18.0, 48.0],
            2.0,
            7,
            1000,
            [1.0; 4],
        );
        let ghost = p.particles().iter().find(|q| q.glyph != 0).unwrap();
        assert_eq!(ghost.origin, [100.0, 200.0]);
        assert!(ghost.velocity[1] < 0.0, "ghost should rise, y is down");
        assert_eq!(ghost.velocity[0], 0.0);
        assert_eq!(ghost.life, 1.0);
    }

    #[test]
    fn fragments_scatter_sideways_and_upward() {
        let mut p = pool();
        p.spawn(
            origins([100.0, 224.0], [100.0, 200.0]),
            [18.0, 48.0],
            2.0,
            7,
            1000,
            [1.0; 4],
        );
        let frags: Vec<&Particle> = p
            .particles()
            .iter()
            .filter(|q| q.life > 0.0 && q.glyph == 0)
            .collect();
        assert_eq!(frags.len(), FRAGMENTS_PER_GLYPH);

        assert!(
            frags.iter().any(|q| q.velocity[0] < 0.0) && frags.iter().any(|q| q.velocity[0] > 0.0),
            "fragments should go both ways"
        );
        for q in &frags {
            assert!(q.velocity[1] < 0.0, "every fragment starts moving up");
            assert!(
                (200.0..=248.0).contains(&q.origin[1]),
                "fragment started outside the cell at {}",
                q.origin[1]
            );
            // The design's ranges: life 0.7…1.1, size 1…2.6 pt.
            assert!(
                (0.7..=1.1).contains(&q.life),
                "life {} out of range",
                q.life
            );
            let size = f32::from(effect_parameter(q.effect)) / 256.0;
            assert!((2.0..=5.2).contains(&size), "size {size} out of range");
        }
    }

    #[test]
    fn scale_is_applied_to_velocity_and_size() {
        let mut a = pool();
        a.spawn(
            origins([0.0; 2], [0.0; 2]),
            [18.0, 48.0],
            1.0,
            7,
            0,
            [1.0; 4],
        );
        let one = a.particles()[0].velocity[1];

        let mut b = pool();
        b.spawn(
            origins([0.0; 2], [0.0; 2]),
            [18.0, 48.0],
            2.0,
            7,
            0,
            [1.0; 4],
        );
        let two = b.particles()[0].velocity[1];

        assert!(
            (two - one * 2.0).abs() < 1e-6,
            "ghost velocity ignores scale"
        );
    }

    #[test]
    fn the_ring_wraps_without_growing() {
        let mut p = pool();
        for i in 0..DecayPool::capacity_in_glyphs() + 20 {
            p.spawn(
                origins([0.0; 2], [0.0; 2]),
                [18.0, 48.0],
                2.0,
                1,
                i as u32,
                [1.0; 4],
            );
        }
        assert_eq!(p.particles().len(), POOL, "the pool grew");
    }

    #[test]
    fn spawning_advances_the_generation_once() {
        let mut p = pool();
        let before = p.generation();
        p.spawn(
            origins([0.0; 2], [0.0; 2]),
            [18.0, 48.0],
            2.0,
            1,
            0,
            [1.0; 4],
        );
        assert_eq!(p.generation(), before + 1);
    }

    #[test]
    fn the_reported_duration_covers_the_longest_particle() {
        let mut p = pool();
        let d = p.spawn(
            origins([0.0; 2], [0.0; 2]),
            [18.0, 48.0],
            2.0,
            1,
            0,
            [1.0; 4],
        );
        let longest = p
            .particles()
            .iter()
            .filter(|q| q.life > 0.0)
            .map(|q| q.life / LIFE_RATE)
            .fold(0.0f32, f32::max);
        assert!(
            d >= longest - 1e-6,
            "reported {d} but a particle lives {longest}"
        );
    }

    #[test]
    fn the_rng_is_deterministic() {
        let a: Vec<f32> = (0..8).map(|_| Rng::new(1).unit()).collect();
        let b: Vec<f32> = (0..8).map(|_| Rng::new(1).unit()).collect();
        assert_eq!(a, b);
        let mut r = Rng::new(1);
        for _ in 0..1000 {
            let v = r.unit();
            assert!((0.0..1.0).contains(&v), "{v} outside 0..1");
        }
    }

    #[test]
    fn expired_particles_are_compacted_before_a_new_burst() {
        let mut p = pool();
        p.spawn(
            origins([0.0; 2], [0.0; 2]),
            [18.0, 48.0],
            1.0,
            1,
            0,
            [1.0; 4],
        );
        assert_eq!(p.particles().len(), PER_DELETION);
        p.spawn(
            origins([0.0; 2], [0.0; 2]),
            [18.0, 48.0],
            1.0,
            1,
            2000,
            [1.0; 4],
        );
        assert_eq!(p.particles().len(), PER_DELETION);
    }

    #[test]
    fn screen_erases_without_a_delete_key_get_no_decay() {
        let mut gate = InputDecayGate::default();
        assert_eq!(gate.take(10.0, 500), 0);
    }

    #[test]
    fn each_delete_key_allows_exactly_one_decay() {
        let mut gate = InputDecayGate::default();
        gate.arm(10.0);
        gate.arm(10.01);
        assert_eq!(gate.take(10.02, 20), 2);
        assert_eq!(gate.take(10.03, 20), 0, "permits were reused");
    }

    #[test]
    fn a_late_screen_clear_cannot_borrow_an_old_input_permit() {
        let mut gate = InputDecayGate::default();
        gate.arm(10.0);
        assert_eq!(gate.take(10.0 + INPUT_RESPONSE_WINDOW, 1), 0);
    }

    #[test]
    fn clearing_the_gate_drops_pending_input() {
        let mut gate = InputDecayGate::default();
        gate.arm(10.0);
        gate.clear();
        assert_eq!(gate.take(10.01, 1), 0);
    }
}
