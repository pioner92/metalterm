//! Opt-in end-to-end input latency tracing.
//!
//! `MT_INPUT_LATENCY_SAMPLES=N` arms a single-terminal probe. It intentionally accepts
//! only one input at a time: a new event is ignored until the previous drawable has both
//! completed on the GPU and reported its actual presentation time. That makes the first
//! PTY read after a write an unambiguous shell echo instead of guessing across overlapping
//! keystrokes. The production path when the variable is absent is one cached `Option`
//! branch at each stage and owns no recorder or sample storage.

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub type SessionId = u32;

/// A sample which cannot reach both asynchronous callbacks must not prevent every later
/// sample from starting forever. Ordinary 60 Hz presentation is two orders of magnitude
/// below this; crossing it means the observation is no longer representative anyway.
const SAMPLE_TIMEOUT_SECONDS: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PtyWritePath {
    Direct,
    Queued,
    /// The immediate non-blocking attempt made partial/no progress and the writer thread
    /// completed the same bytes. Kept distinct so backpressure cannot inflate `direct`.
    Fallback,
}

#[derive(Clone, Default)]
struct Sample {
    id: u64,
    session_id: SessionId,
    event: f64,
    handler: f64,
    handler_host: f64,
    pty_path: Option<PtyWritePath>,
    pty_start: Option<f64>,
    pty_end: Option<f64>,
    echo_read: Option<f64>,
    parse_dirty: Option<f64>,
    frame_scheduled: Option<f64>,
    update_target: Option<f64>,
    target_present: Option<f64>,
    frame_interval: Option<f64>,
    commit_start: Option<f64>,
    commit_end: Option<f64>,
    gpu_start: Option<f64>,
    gpu_end: Option<f64>,
    gpu_callback: Option<f64>,
    presented: Option<f64>,
    presented_host: Option<f64>,
    frames_before_dirty: u32,
    frame_submissions: u32,
}

struct State {
    next_id: u64,
    current: Option<Sample>,
    completed: Vec<Sample>,
    warmup_completed: usize,
    overlapping_events: u64,
    contended_writes: u64,
    timed_out_samples: u64,
    dropped_presentations: u64,
    invalid_presentation_timestamps: u64,
    invalid_gpu_timestamps: u64,
    reported: bool,
}

struct Probe {
    started: Instant,
    wanted: usize,
    warmup: usize,
    state: Mutex<State>,
}

static PROBE: OnceLock<Option<Probe>> = OnceLock::new();

fn probe() -> Option<&'static Probe> {
    PROBE
        .get_or_init(|| {
            let wanted = std::env::var("MT_INPUT_LATENCY_SAMPLES")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|&value| value > 0)?;
            let warmup = std::env::var("MT_INPUT_LATENCY_WARMUP")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(10);
            eprintln!("input-latency: armed for {wanted} samples after {warmup} warm-up samples");
            Some(Probe {
                started: Instant::now(),
                wanted,
                warmup,
                state: Mutex::new(State {
                    next_id: 1,
                    current: None,
                    completed: Vec::with_capacity(wanted),
                    warmup_completed: 0,
                    overlapping_events: 0,
                    contended_writes: 0,
                    timed_out_samples: 0,
                    dropped_presentations: 0,
                    invalid_presentation_timestamps: 0,
                    invalid_gpu_timestamps: 0,
                    reported: false,
                }),
            })
        })
        .as_ref()
}

fn now(probe: &Probe) -> f64 {
    probe.started.elapsed().as_secs_f64()
}

/// Whether the opt-in probe exists. Callers use this to avoid diagnostic-only borrows or
/// thread-local writes on production frame and input paths.
pub fn enabled() -> bool {
    probe().is_some()
}

/// Lets the synthetic key driver stop as soon as the requested valid sample count lands.
pub fn report_complete() -> bool {
    let Some(probe) = probe() else { return false };
    probe.state.lock().is_ok_and(|state| state.reported)
}

/// Prints why a bounded harness ended before collecting its requested valid population.
/// A silent partial run is unusable evidence, especially when the missing stage is an
/// asynchronous driver callback rather than a Rust error.
pub fn report_incomplete() {
    let Some(probe) = probe() else { return };
    let Ok(state) = probe.state.lock() else {
        return;
    };
    if state.reported {
        return;
    }
    let stage = state.current.as_ref().map_or("none", |sample| {
        if sample.presented.is_some() {
            "presented"
        } else if sample.gpu_end.is_some() {
            "gpu-complete"
        } else if sample.commit_end.is_some() {
            "committed"
        } else if sample.frame_scheduled.is_some() {
            "frame-scheduled"
        } else if sample.parse_dirty.is_some() {
            "parse-dirty"
        } else if sample.echo_read.is_some() {
            "echo-read"
        } else if sample.pty_end.is_some() {
            "pty-written"
        } else if sample.pty_start.is_some() {
            "pty-started"
        } else if sample.pty_path.is_some() {
            "pty-path"
        } else {
            "handler"
        }
    });
    eprintln!(
        "input-latency: incomplete valid={}/{} warmup={}/{} current_stage={} \
         overlapping_dropped={} contended_dropped={} timed_out={} presentation_dropped={} \
         invalid_presentation={} invalid_gpu={}",
        state.completed.len(),
        probe.wanted,
        state.warmup_completed,
        probe.warmup,
        stage,
        state.overlapping_events,
        state.contended_writes,
        state.timed_out_samples,
        state.dropped_presentations,
        state.invalid_presentation_timestamps,
        state.invalid_gpu_timestamps,
    );
}

/// Starts one sample at the application input boundary.
///
/// `event_host` is `NSEvent.timestamp`; `handler_host` is `CACurrentMediaTime` sampled
/// when the encoded terminal bytes are ready. Both are host-uptime seconds, so their
/// difference maps the hardware event onto this module's `Instant` epoch.
pub fn begin(session_id: SessionId, event_host: f64, handler_host: f64) {
    let Some(probe) = probe() else { return };
    let at = now(probe);
    let Ok(mut state) = probe.state.lock() else {
        return;
    };
    if state.reported || state.completed.len() >= probe.wanted {
        return;
    }
    if let Some(current) = &state.current {
        if at - current.handler <= SAMPLE_TIMEOUT_SECONDS {
            state.overlapping_events += 1;
            return;
        }
        // A missing Metal callback or an input that never produced drawable damage must
        // not poison the rest of a long run. It is counted, never included in percentiles.
        state.timed_out_samples += 1;
        state.current = None;
    }
    let event_age = (handler_host - event_host).clamp(0.0, 1.0);
    let id = state.next_id;
    state.next_id += 1;
    state.current = Some(Sample {
        id,
        session_id,
        event: at - event_age,
        handler: at,
        handler_host,
        ..Sample::default()
    });
}

pub fn cancel_unwritten(session_id: SessionId) {
    let Some(probe) = probe() else { return };
    if let Ok(mut state) = probe.state.lock()
        && state
            .current
            .as_ref()
            .is_some_and(|sample| sample.session_id == session_id)
    {
        state.current = None;
    }
}

/// Rejects a write-latency sample when older bytes from the same session are already in
/// flight. Without per-byte PTY acknowledgements, attributing their syscall or echo to the
/// new key would produce a precise-looking but false result.
pub fn cancel_contended(session_id: SessionId) {
    let Some(probe) = probe() else { return };
    if let Ok(mut state) = probe.state.lock()
        && state
            .current
            .as_ref()
            .is_some_and(|sample| sample.session_id == session_id)
    {
        state.contended_writes += 1;
        state.current = None;
    }
}

pub fn mark_pty_path(session_id: SessionId, path: PtyWritePath) {
    let Some(probe) = probe() else { return };
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.session_id == session_id
        && sample.pty_path.is_none()
    {
        sample.pty_path = Some(path);
    }
}

pub fn mark_pty_fallback(session_id: SessionId) {
    let Some(probe) = probe() else { return };
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.session_id == session_id
        && sample.pty_path == Some(PtyWritePath::Direct)
    {
        sample.pty_path = Some(PtyWritePath::Fallback);
    }
}

pub fn mark_pty_write_started(session_id: SessionId) {
    let Some(probe) = probe() else { return };
    let at = now(probe);
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.session_id == session_id
        && sample.pty_path.is_some()
        && sample.pty_start.is_none()
    {
        sample.pty_start = Some(at);
    }
}

pub fn mark_pty_write_finished(session_id: SessionId) {
    let Some(probe) = probe() else { return };
    let at = now(probe);
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.session_id == session_id
        && sample.pty_start.is_some()
        && sample.pty_end.is_none()
    {
        sample.pty_end = Some(at);
    }
}

pub fn mark_shell_echo_read(session_id: SessionId) {
    let Some(probe) = probe() else { return };
    let at = now(probe);
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.session_id == session_id
        && sample.pty_end.is_some()
        && sample.echo_read.is_none()
    {
        sample.echo_read = Some(at);
    }
}

pub fn mark_parse_dirty(session_id: SessionId) {
    let Some(probe) = probe() else { return };
    let at = now(probe);
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.session_id == session_id
        && sample.echo_read.is_some()
        && sample.parse_dirty.is_none()
    {
        sample.parse_dirty = Some(at);
    }
}

/// Counts display-link frames which arrived before the echo had become drawable damage.
pub fn mark_frame_tick(session_id: Option<SessionId>) {
    let Some(session_id) = session_id else { return };
    let Some(probe) = probe() else { return };
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.session_id == session_id
        && sample.parse_dirty.is_none()
    {
        sample.frames_before_dirty += 1;
    }
}

/// Records the first frame that consumes the dirty row, plus any redundant submissions
/// before its drawable actually reaches the display.
pub fn mark_frame_scheduled(
    session_id: Option<SessionId>,
    update_target_host: f64,
    target_present_host: f64,
    handler_host_now: f64,
    frame_interval: f64,
) {
    let Some(session_id) = session_id else { return };
    let Some(probe) = probe() else { return };
    let callback = now(probe);
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.session_id == session_id
        && sample.parse_dirty.is_some()
    {
        sample.frame_submissions += 1;
        if sample.frame_scheduled.is_none() {
            let scheduled = host_to_probe(sample, handler_host_now).unwrap_or(callback);
            sample.frame_scheduled = Some(scheduled);
            sample.update_target = Some(scheduled + update_target_host - handler_host_now);
            sample.target_present = Some(scheduled + target_present_host - handler_host_now);
            sample.frame_interval = Some(frame_interval);
        }
    }
}

/// Returns the current sample id so asynchronous Metal callbacks cannot update a later
/// sample if a malformed run overlaps work.
pub fn current_frame_id(session_id: Option<SessionId>) -> Option<u64> {
    let session_id = session_id?;
    let probe = probe()?;
    let state = probe.state.lock().ok()?;
    let sample = state.current.as_ref()?;
    if sample.session_id != session_id {
        return None;
    }
    if sample.frame_scheduled.is_none() || sample.commit_start.is_some() {
        return None;
    }
    Some(sample.id)
}

pub fn mark_commit_started(id: u64) {
    let Some(probe) = probe() else { return };
    let at = now(probe);
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.id == id
        && sample.commit_start.is_none()
    {
        sample.commit_start = Some(at);
    }
}

pub fn mark_commit_finished(id: u64) {
    let Some(probe) = probe() else { return };
    let at = now(probe);
    if let Ok(mut state) = probe.state.lock()
        && let Some(sample) = &mut state.current
        && sample.id == id
        && sample.commit_end.is_none()
    {
        sample.commit_end = Some(at);
    }
}

/// `gpu_start_host` and `gpu_end_host` are Metal's exact GPU execution timestamps;
/// callback delivery is retained separately so driver callback latency does not inflate
/// either queueing or execution.
pub fn mark_gpu_completed(id: u64, gpu_start_host: f64, gpu_end_host: f64) {
    let Some(probe) = probe() else { return };
    let callback = now(probe);
    let mut report = false;
    if let Ok(mut state) = probe.state.lock()
        && state.current.as_ref().is_some_and(|sample| sample.id == id)
    {
        let mapped_interval = state
            .current
            .as_ref()
            .and_then(|sample| gpu_interval_to_probe(sample, gpu_start_host, gpu_end_host));
        if let Some((mapped_start, mapped_end)) = mapped_interval {
            let sample = state.current.as_mut().expect("matched above");
            sample.gpu_start = Some(mapped_start);
            sample.gpu_end = Some(mapped_end);
            sample.gpu_callback = Some(callback);
            report = finalize_if_complete(probe, &mut state);
        } else {
            state.invalid_gpu_timestamps += 1;
            state.current = None;
        }
    }
    if report {
        report_results(probe);
    }
}

pub fn mark_presented(id: u64, presented_host: f64) {
    let Some(probe) = probe() else { return };
    let mut report = false;
    if let Ok(mut state) = probe.state.lock()
        && state.current.as_ref().is_some_and(|sample| sample.id == id)
    {
        let mapped = state
            .current
            .as_ref()
            .and_then(|sample| host_to_probe(sample, presented_host));
        if let Some(mapped) = mapped {
            let sample = state.current.as_mut().expect("matched above");
            sample.presented_host = Some(presented_host);
            sample.presented = Some(mapped);
            report = finalize_if_complete(probe, &mut state);
        } else {
            // Metal specifies zero for a drawable that was dropped or never presented.
            // Callback delivery time is not a substitute for presentation and must not
            // enter the latency distribution. A positive but unmappable host timestamp
            // is kept separate so a clock-domain defect cannot masquerade as a GPU drop.
            if presented_host.is_finite() && presented_host <= 0.0 {
                state.dropped_presentations += 1;
            } else {
                state.invalid_presentation_timestamps += 1;
            }
            state.current = None;
        }
    }
    if report {
        report_results(probe);
    }
}

fn host_to_probe(sample: &Sample, host: f64) -> Option<f64> {
    if !host.is_finite() || host <= 0.0 {
        return None;
    }
    let mapped = sample.handler + host - sample.handler_host;
    if mapped.is_finite() && mapped >= sample.event - 0.001 {
        Some(mapped)
    } else {
        None
    }
}

fn gpu_interval_to_probe(sample: &Sample, start_host: f64, end_host: f64) -> Option<(f64, f64)> {
    let start = host_to_probe(sample, start_host)?;
    let end = host_to_probe(sample, end_host)?;
    (end >= start).then_some((start, end))
}

fn finalize_if_complete(probe: &Probe, state: &mut State) -> bool {
    let complete = state.current.as_ref().is_some_and(|sample| {
        sample.presented.is_some()
            && sample.gpu_start.is_some()
            && sample.gpu_end.is_some()
            && sample.commit_end.is_some()
            && sample.parse_dirty.is_some()
    });
    if !complete {
        return false;
    }
    let sample = state.current.take().expect("checked above");
    if state.warmup_completed < probe.warmup {
        state.warmup_completed += 1;
    } else if state.completed.len() < probe.wanted {
        state.completed.push(sample);
    }
    state.completed.len() == probe.wanted && !state.reported
}

fn percentile(mut values: Vec<f64>, p: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    let index = ((p * values.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(values.len().saturating_sub(1));
    values[index] * 1_000.0
}

fn print_stage(
    name: &str,
    samples: &[Sample],
    start: impl Fn(&Sample) -> Option<f64>,
    end: impl Fn(&Sample) -> Option<f64>,
) {
    print_stage_inner(name, samples, start, end, false);
}

/// Deadlines are deltas rather than durations: a negative value is evidence that work
/// was already late (or presentation arrived earlier than the estimate), not a malformed
/// sample to hide from the distribution.
fn print_signed_stage(
    name: &str,
    samples: &[Sample],
    start: impl Fn(&Sample) -> Option<f64>,
    end: impl Fn(&Sample) -> Option<f64>,
) {
    print_stage_inner(name, samples, start, end, true);
}

fn print_stage_inner(
    name: &str,
    samples: &[Sample],
    start: impl Fn(&Sample) -> Option<f64>,
    end: impl Fn(&Sample) -> Option<f64>,
    signed: bool,
) {
    let values: Vec<f64> = samples
        .iter()
        .filter_map(|sample| Some(end(sample)? - start(sample)?))
        .filter(|value| value.is_finite() && (signed || *value >= 0.0))
        .collect();
    if values.is_empty() {
        eprintln!("input-latency: {name:<30} no samples");
        return;
    }
    let count = values.len();
    eprintln!(
        "input-latency: {name:<30} p50={:7.3} ms p95={:7.3} ms p99={:7.3} ms n={}",
        percentile(values.clone(), 0.50),
        percentile(values.clone(), 0.95),
        percentile(values, 0.99),
        count
    );
}

fn report_results(probe: &Probe) {
    let Ok(mut state) = probe.state.lock() else {
        return;
    };
    if state.reported || state.completed.len() != probe.wanted {
        return;
    }
    state.reported = true;
    let samples = &state.completed;
    let direct = samples
        .iter()
        .filter(|sample| sample.pty_path == Some(PtyWritePath::Direct))
        .count();
    let queued = samples
        .iter()
        .filter(|sample| sample.pty_path == Some(PtyWritePath::Queued))
        .count();
    let fallback = samples
        .iter()
        .filter(|sample| sample.pty_path == Some(PtyWritePath::Fallback))
        .count();
    let pre_dirty_frames: u32 = samples
        .iter()
        .map(|sample| sample.frames_before_dirty)
        .sum();
    let redundant_frames: u32 = samples
        .iter()
        .map(|sample| sample.frame_submissions.saturating_sub(1))
        .sum();
    let commits_after_update_target = samples
        .iter()
        .filter(|sample| {
            matches!((sample.commit_end, sample.update_target), (Some(commit), Some(target)) if commit > target)
        })
        .count();
    let missed_vsync = samples
        .iter()
        .filter(|sample| {
            matches!(
                (sample.presented, sample.target_present, sample.frame_interval),
                (Some(actual), Some(target), Some(interval)) if actual - target > interval * 0.5
            )
        })
        .count();

    eprintln!(
        "input-latency: results samples={} direct={} queued={} fallback={} overlapping_dropped={} \
         contended_dropped={} timed_out={} presentation_dropped={} invalid_presentation={} \
         invalid_gpu={} \
         pre_dirty_frames={} redundant_frames={} commits_after_update_target={} missed_vsync={}",
        samples.len(),
        direct,
        queued,
        fallback,
        state.overlapping_events,
        state.contended_writes,
        state.timed_out_samples,
        state.dropped_presentations,
        state.invalid_presentation_timestamps,
        state.invalid_gpu_timestamps,
        pre_dirty_frames,
        redundant_frames,
        commits_after_update_target,
        missed_vsync
    );
    print_stage(
        "NSEvent -> handler",
        samples,
        |s| Some(s.event),
        |s| Some(s.handler),
    );
    print_stage(
        "handler -> PTY start",
        samples,
        |s| Some(s.handler),
        |s| s.pty_start,
    );
    print_stage(
        "PTY write completion",
        samples,
        |s| s.pty_start,
        |s| s.pty_end,
    );
    print_stage(
        "PTY written -> echo read",
        samples,
        |s| s.pty_end,
        |s| s.echo_read,
    );
    print_stage(
        "echo read -> parse dirty",
        samples,
        |s| s.echo_read,
        |s| s.parse_dirty,
    );
    print_stage(
        "event -> dirty row",
        samples,
        |s| Some(s.event),
        |s| s.parse_dirty,
    );
    print_stage(
        "dirty -> frame scheduled",
        samples,
        |s| s.parse_dirty,
        |s| s.frame_scheduled,
    );
    print_signed_stage(
        "dirty -> target present",
        samples,
        |s| s.parse_dirty,
        |s| s.target_present,
    );
    print_signed_stage(
        "scheduled -> update target",
        samples,
        |s| s.frame_scheduled,
        |s| s.update_target,
    );
    print_signed_stage(
        "update -> target present",
        samples,
        |s| s.update_target,
        |s| s.target_present,
    );
    print_stage(
        "scheduled -> commit",
        samples,
        |s| s.frame_scheduled,
        |s| s.commit_end,
    );
    print_stage(
        "command buffer commit",
        samples,
        |s| s.commit_start,
        |s| s.commit_end,
    );
    // Metal can begin executing before `commit()` returns, so a negative value is valid
    // evidence rather than a sample to discard.
    print_signed_stage(
        "commit -> GPU start",
        samples,
        |s| s.commit_end,
        |s| s.gpu_start,
    );
    print_stage("GPU execution", samples, |s| s.gpu_start, |s| s.gpu_end);
    // Like GPU start, completion may precede the return from `commit()` for a very short
    // command buffer. Preserve that signed diagnostic; execution itself stays a duration.
    print_signed_stage(
        "commit -> GPU complete",
        samples,
        |s| s.commit_end,
        |s| s.gpu_end,
    );
    print_stage(
        "GPU callback delivery",
        samples,
        |s| s.gpu_end,
        |s| s.gpu_callback,
    );
    let mut gpu_tail: Vec<&Sample> = samples
        .iter()
        .filter(|sample| sample.commit_end.is_some() && sample.gpu_end.is_some())
        .collect();
    gpu_tail.sort_by(|a, b| {
        let duration = |sample: &Sample| {
            sample.gpu_end.expect("filtered") - sample.commit_end.expect("filtered")
        };
        duration(b).total_cmp(&duration(a))
    });
    for sample in gpu_tail.into_iter().take(5) {
        let ms = |value: f64| value * 1_000.0;
        let queue = sample
            .gpu_start
            .zip(sample.commit_end)
            .map_or(f64::NAN, |(end, start)| ms(end - start));
        let execution = sample
            .gpu_end
            .zip(sample.gpu_start)
            .map_or(f64::NAN, |(end, start)| ms(end - start));
        let callback = sample
            .gpu_callback
            .zip(sample.gpu_end)
            .map_or(f64::NAN, |(end, start)| ms(end - start));
        eprintln!(
            "input-latency: GPU tail id={} commit_to_end={:.3} ms queue={:.3} ms execution={:.3} ms callback={:.3} ms submissions={}",
            sample.id,
            ms(sample.gpu_end.expect("filtered") - sample.commit_end.expect("filtered")),
            queue,
            execution,
            callback,
            sample.frame_submissions,
        );
    }
    print_stage(
        "GPU complete -> presented",
        samples,
        |s| s.gpu_end,
        |s| s.presented,
    );
    print_signed_stage(
        "target -> actual present",
        samples,
        |s| s.target_present,
        |s| s.presented,
    );
    print_stage(
        "dirty row -> presented",
        samples,
        |s| s.parse_dirty,
        |s| s.presented,
    );
    print_stage(
        "NSEvent -> presented",
        samples,
        |s| Some(s.event),
        |s| s.presented,
    );
}

#[cfg(test)]
mod tests {
    use super::{Sample, gpu_interval_to_probe, host_to_probe, percentile};

    #[test]
    fn percentile_uses_nearest_rank_for_tail_samples() {
        let values: Vec<f64> = (1..=100).map(|value| f64::from(value) / 1_000.0).collect();
        assert_eq!(percentile(values.clone(), 0.50), 50.0);
        assert_eq!(percentile(values.clone(), 0.95), 95.0);
        assert_eq!(percentile(values, 0.99), 99.0);
    }

    #[test]
    fn invalid_driver_timestamps_are_never_replaced_by_callback_time() {
        let sample = Sample {
            event: 1.0,
            handler: 2.0,
            handler_host: 10.0,
            ..Sample::default()
        };
        assert_eq!(host_to_probe(&sample, 9.0), Some(1.0));
        assert_eq!(host_to_probe(&sample, 0.0), None);
        assert_eq!(host_to_probe(&sample, f64::NAN), None);
        assert_eq!(host_to_probe(&sample, 8.0), None);
    }

    #[test]
    fn gpu_execution_requires_two_ordered_driver_timestamps() {
        let sample = Sample {
            event: 1.0,
            handler: 2.0,
            handler_host: 10.0,
            ..Sample::default()
        };
        let (start, end) = gpu_interval_to_probe(&sample, 10.1, 10.2).expect("valid interval");
        assert!((start - 2.1).abs() < 1e-9);
        assert!((end - 2.2).abs() < 1e-9);
        assert_eq!(gpu_interval_to_probe(&sample, 0.0, 10.2), None);
        assert_eq!(gpu_interval_to_probe(&sample, f64::NAN, 10.2), None);
        assert_eq!(gpu_interval_to_probe(&sample, 10.2, 10.1), None);
    }
}
