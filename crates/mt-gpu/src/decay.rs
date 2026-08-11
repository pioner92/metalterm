//! Glyph decay: a deleted character breaks into fragments and falls (EFFECTS §7).
//!
//! **Deviation from the handoff.** RENDERER/EFFECTS §7 calls for a compute kernel that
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

/// EFFECTS §7: one ghost glyph plus fourteen fragments per deleted character.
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
    /// Glyph-table index for the ghost; 0 marks an untextured fragment.
    pub glyph: u32,
    /// Bits 0..7: [`Decay`] code; 8..15: piece; 16..31: seed or 8.8 fragment size.
    pub effect: u32,
    /// Original deleted-cell foreground, already converted to linear RGBA.
    pub colour: [f32; 4],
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
}

/// Mirrors `DecayUniforms` in `decay.metal`.
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy, Default)]
pub struct DecayUniforms {
    pub viewport: [f32; 2],
    pub time_ms: u32,
    pub intensity: f32,
    pub enabled: u32,
    pub gravity: f32,
    pub _pad: [u32; 2],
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
            _pad: [0; 2],
            accent,
            dim,
        }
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
        }
    }

    pub fn particles(&self) -> &[Particle] {
        &self.particles
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn clear(&mut self) {
        self.particles.clear();
        self.generation = self.generation.wrapping_add(1);
        self.live_until = 0.0;
        self.last_spawn_ms = None;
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
            },
            Decay::Shatter,
        )
    }

    /// Spawns the selected DELETE PASS variant. `Auto` resolves to Iris for an isolated
    /// delete and Echo when key repeat produces another deletion within 170 ms.
    pub fn spawn_mode(
        &mut self,
        request: DecaySpawn,
        mode: Decay,
    ) -> f32 {
        let DecaySpawn {
            origins,
            cell,
            display_scale: scale,
            glyph,
            birth_ms,
            colour,
            motion_scale,
        } = request;
        let motion_scale = motion_scale.max(0.0);
        if motion_scale == 0.0 {
            return 0.0;
        }
        self.prune_expired(birth_ms);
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
                let untextured = mode == Decay::Iris && piece == 1
                    || mode == Decay::Sublime && piece >= 7;
                let seed = self.rng.unit();
                self.push(Particle {
                    origin: origins.glyph,
                    // Non-ballistic variants reuse velocity for the cell dimensions.
                    velocity: cell,
                    birth_ms,
                    // The shader's shared clock drains life at LIFE_RATE.
                    life: duration * LIFE_RATE,
                    glyph: if untextured { 0 } else { glyph },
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
            glyph,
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
                glyph: 0,
                effect: effect_with_size(
                    Decay::Shatter,
                    0,
                    (1.0 + r5 * 1.6) * scale,
                ),
                colour,
            });
        }

        self.generation = self.generation.wrapping_add(1);

        // Life drains at 1.45 per second (EFFECTS §7), so a life of 1.0 lasts ~0.69 s.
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
        }
    }

    #[test]
    fn layout_matches_the_shader() {
        assert_eq!(size_of::<Particle>(), 48);
        assert_eq!(size_of::<DecayUniforms>(), 64);
        assert_eq!(size_of::<DecayUniforms>() % 8, 0);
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
            assert!(p.particles().iter().all(|part| part.effect & 0xff == mode.code()));
        }
    }

    #[test]
    fn auto_uses_iris_once_and_echo_during_key_repeat() {
        let mut p = pool();
        let args = origins([100.0, 224.0], [100.0, 200.0]);
        p.spawn_mode(request(args, 1000), Decay::Auto);
        assert_eq!(p.particles().len(), Decay::Iris.pieces());
        assert!(p.particles().iter().all(|part| part.effect & 0xff == Decay::Iris.code()));

        p.spawn_mode(request(args, 1120), Decay::Auto);
        assert_eq!(
            p.particles().iter().filter(|part| part.effect & 0xff == Decay::Echo.code()).count(),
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
            // EFFECTS §7: life 0.7…1.1, size 1…2.6 pt.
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
