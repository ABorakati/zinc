//! Pure-Rust property-based testing & automatic shrinking harness (`ddmin` + element shrinking).
//!
//! Zero external dependencies (works 100% `--offline` and composes cleanly with `#[gpui::test]`
//! `TestAppContext` / `VisualTestContext`).
//!
//! # Features
//! - Deterministic `xorshift64*` PRNG ([`PropRng`]) with SplitMix64 seeding and env-var overrides.
//! - [`Shrinkable`] trait for simplifying individual actions or values.
//! - [`shrink_sequence`]: Zeller's delta-debugging (`ddmin`) subsequence minimizer followed by
//!   per-element argument shrinking, iterated to a fixpoint within a configurable evaluation budget.
//! - [`shrink_value`]: greedy value minimizer for non-sequence property tests.
//! - [`format_shrunk_failure`]: standardized failure banner with minimal reproducer & replay command.

use std::fmt::Debug;
use std::time::{SystemTime, UNIX_EPOCH};

/// Deterministic `xorshift64*` PRNG seeded via SplitMix64.
#[derive(Debug, Clone)]
pub struct PropRng(u64);

impl PropRng {
    /// Construct a new PRNG from an arbitrary 64-bit seed (including 0).
    pub fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let state = z ^ (z >> 31);
        Self(if state == 0 {
            0xD1B5_4A32_D192_ED03
        } else {
            state
        })
    }

    /// Derive an independent child PRNG for a specific case index.
    pub fn for_case(base_seed: u64, case_idx: usize) -> Self {
        let mixed = base_seed ^ (case_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        Self::new(mixed)
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[inline]
    pub fn gen_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    #[inline]
    pub fn gen_usize(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper_exclusive
    }

    #[inline]
    pub fn gen_range_usize(&mut self, lo: usize, hi_inclusive: usize) -> usize {
        if hi_inclusive <= lo {
            return lo;
        }
        lo + self.gen_usize(hi_inclusive - lo + 1)
    }

    #[inline]
    pub fn gen_range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        let frac = ((self.next_u64() >> 40) as f32) / ((1u64 << 24) as f32);
        lo + frac * (hi - lo)
    }

    #[inline]
    pub fn choose<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        &slice[self.gen_usize(slice.len())]
    }
}

/// Resolve a deterministic seed from an environment variable (`decimal`, `0xHEX`, or `random`),
/// falling back to `default_seed` when unset or empty.
pub fn resolve_seed(env_var: &str, default_seed: u64) -> u64 {
    match std::env::var(env_var) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                default_seed
            } else if trimmed.eq_ignore_ascii_case("random") {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(default_seed)
            } else if let Some(hex) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                u64::from_str_radix(hex, 16).unwrap_or(default_seed)
            } else {
                trimmed.parse::<u64>().unwrap_or(default_seed)
            }
        }
        Err(_) => default_seed,
    }
}

/// Resolve an iteration count from an environment variable, clamped to `>= 1`.
pub fn resolve_runs(env_var: &str, default_runs: usize) -> usize {
    std::env::var(env_var)
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default_runs)
}

/// Resolve an optional single case index to replay directly.
pub fn resolve_case(env_var: &str) -> Option<usize> {
    std::env::var(env_var)
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
}

/// Values that can produce simpler candidate values during automatic shrinking.
///
/// Candidates should be ordered from simplest (most aggressively reduced) to least simple so the
/// shrinker converges quickly.
pub trait Shrinkable: Clone {
    fn shrink(&self) -> Vec<Self> {
        Vec::new()
    }
}

impl Shrinkable for bool {
    fn shrink(&self) -> Vec<Self> {
        if *self { vec![false] } else { Vec::new() }
    }
}

impl Shrinkable for usize {
    fn shrink(&self) -> Vec<Self> {
        let n = *self;
        if n == 0 {
            return Vec::new();
        }
        let mut out = vec![0];
        let mut step = n / 2;
        while step > 0 {
            let cand = n - step;
            if cand != 0 && cand != n && !out.contains(&cand) {
                out.push(cand);
            }
            step /= 2;
        }
        if n > 1 && !out.contains(&(n - 1)) {
            out.push(n - 1);
        }
        out
    }
}

impl Shrinkable for i64 {
    fn shrink(&self) -> Vec<Self> {
        let n = *self;
        if n == 0 {
            return Vec::new();
        }
        let mut out = vec![0];
        if n < 0 {
            if let Some(pos) = n.checked_neg() {
                out.push(pos);
            }
        }
        let half = n / 2;
        if half != 0 && half != n && !out.contains(&half) {
            out.push(half);
        }
        let toward_zero = if n > 0 { n - 1 } else { n + 1 };
        if toward_zero != 0 && !out.contains(&toward_zero) {
            out.push(toward_zero);
        }
        out
    }
}

impl Shrinkable for String {
    fn shrink(&self) -> Vec<Self> {
        if self.is_empty() {
            return Vec::new();
        }
        let chars: Vec<char> = self.chars().collect();
        let mut out = vec![String::new()];
        if chars.len() > 1 {
            out.push(chars[..chars.len() / 2].iter().collect());
            out.push(chars[chars.len() / 2..].iter().collect());
            out.push(chars[..chars.len() - 1].iter().collect());
        }
        // Simplify non-ASCII / complex strings to a single plain ASCII char if not already "a".
        if self != "a" {
            out.push("a".to_owned());
        }
        out.dedup();
        out.retain(|s| s != self);
        out
    }
}

impl<T: Shrinkable> Shrinkable for Option<T> {
    fn shrink(&self) -> Vec<Self> {
        match self {
            None => Vec::new(),
            Some(inner) => {
                let mut out = vec![None];
                out.extend(inner.shrink().into_iter().map(Some));
                out
            }
        }
    }
}

/// Configuration for automatic shrinking.
#[derive(Debug, Clone, Copy)]
pub struct ShrinkConfig {
    /// Maximum number of predicate evaluations before stopping shrinking.
    pub max_evals: usize,
    /// Maximum fixpoint outer passes (each pass runs ddmin + element shrinking).
    pub max_passes: usize,
}

impl Default for ShrinkConfig {
    fn default() -> Self {
        Self {
            max_evals: 200,
            max_passes: 8,
        }
    }
}

/// Summary of an automatic sequence shrink run.
#[derive(Debug, Clone)]
pub struct ShrinkReport<T> {
    pub original_len: usize,
    pub minimal: Vec<T>,
    pub failure_reason: String,
    pub evals: usize,
    pub steps_removed: usize,
    pub element_shrinks: usize,
    pub hit_budget: bool,
}

/// Shrink a failing action sequence `failing` to a minimal subsequence (via Zeller's `ddmin`
/// delta-debugging) and simplify individual actions via [`Shrinkable::shrink`].
///
/// `check` must return `Err(reason)` when the sequence still triggers a failure, and `Ok(())` when
/// the sequence passes.
pub fn shrink_sequence<T: Shrinkable>(
    failing: &[T],
    initial_reason: String,
    config: ShrinkConfig,
    mut check: impl FnMut(&[T]) -> Result<(), String>,
) -> ShrinkReport<T> {
    let original_len = failing.len();
    let mut current: Vec<T> = failing.to_vec();
    let mut reason = initial_reason;
    let mut evals = 0usize;
    let mut element_shrinks = 0usize;
    let mut hit_budget = false;

    let mut try_candidate = |cand: &[T],
                             evals: &mut usize,
                             hit_budget: &mut bool|
     -> Option<String> {
        if *evals >= config.max_evals {
            *hit_budget = true;
            return None;
        }
        *evals += 1;
        check(cand).err()
    };

    // Fast path: check empty sequence first (catches setup/initial-state bugs immediately).
    if !current.is_empty() {
        if let Some(err) = try_candidate(&[], &mut evals, &mut hit_budget) {
            return ShrinkReport {
                original_len,
                minimal: Vec::new(),
                failure_reason: err,
                evals,
                steps_removed: original_len,
                element_shrinks: 0,
                hit_budget,
            };
        }
    }

    for _pass in 0..config.max_passes {
        if hit_budget {
            break;
        }
        let mut improved_in_pass = false;

        // Phase 1: Delta-debugging (ddmin) subsequence reduction.
        let mut n = 2usize;
        while current.len() >= 2 && !hit_budget {
            let len = current.len();
            let chunks = n.min(len);
            let mut reduced = false;

            // 1a. Try each chunk alone (aggressively jumps from N -> N/chunks).
            if chunks > 1 {
                for i in 0..chunks {
                    let start = i * len / chunks;
                    let end = (i + 1) * len / chunks;
                    if start >= end || (end - start) == len {
                        continue;
                    }
                    let slice = &current[start..end];
                    if let Some(err) = try_candidate(slice, &mut evals, &mut hit_budget) {
                        current = slice.to_vec();
                        reason = err;
                        n = 2;
                        reduced = true;
                        improved_in_pass = true;
                        break;
                    }
                    if hit_budget {
                        break;
                    }
                }
            }
            if reduced || hit_budget {
                continue;
            }

            // 1b. Try removing each chunk (complement).
            for i in 0..chunks {
                let start = i * len / chunks;
                let end = (i + 1) * len / chunks;
                if start >= end {
                    continue;
                }
                let mut complement = Vec::with_capacity(len - (end - start));
                complement.extend_from_slice(&current[..start]);
                complement.extend_from_slice(&current[end..]);
                if let Some(err) = try_candidate(&complement, &mut evals, &mut hit_budget) {
                    current = complement;
                    reason = err;
                    n = (chunks - 1).max(2);
                    reduced = true;
                    improved_in_pass = true;
                    break;
                }
                if hit_budget {
                    break;
                }
            }
            if reduced || hit_budget {
                continue;
            }

            if chunks >= len {
                break;
            }
            n = (chunks * 2).min(len);
        }

        // Phase 2: Element-level argument shrinking on each surviving step.
        let mut idx = 0usize;
        while idx < current.len() && !hit_budget {
            let candidates = current[idx].shrink();
            let mut shrunk_here = false;
            for cand_elem in candidates {
                let mut trial = current.clone();
                trial[idx] = cand_elem;
                if let Some(err) = try_candidate(&trial, &mut evals, &mut hit_budget) {
                    current = trial;
                    reason = err;
                    element_shrinks += 1;
                    improved_in_pass = true;
                    shrunk_here = true;
                    break;
                }
                if hit_budget {
                    break;
                }
            }
            if !shrunk_here {
                idx += 1;
            }
        }

        if !improved_in_pass {
            break;
        }
    }

    let steps_removed = original_len.saturating_sub(current.len());
    ShrinkReport {
        original_len,
        minimal: current,
        failure_reason: reason,
        evals,
        steps_removed,
        element_shrinks,
        hit_budget,
    }
}

/// Shrink a single failing value greedily via [`Shrinkable::shrink`] within `config.max_evals`.
pub fn shrink_value<T: Shrinkable>(
    failing: &T,
    initial_reason: String,
    config: ShrinkConfig,
    mut check: impl FnMut(&T) -> Result<(), String>,
) -> (T, String, usize) {
    let mut current = failing.clone();
    let mut reason = initial_reason;
    let mut evals = 0usize;

    loop {
        if evals >= config.max_evals {
            break;
        }
        let mut improved = false;
        for cand in current.shrink() {
            if evals >= config.max_evals {
                break;
            }
            evals += 1;
            if let Err(err) = check(&cand) {
                current = cand;
                reason = err;
                improved = true;
                break;
            }
        }
        if !improved {
            break;
        }
    }
    (current, reason, evals)
}

/// Format a shrunk stateful failure report with replay instructions and minimal action list.
pub fn format_shrunk_failure<T: Debug>(
    target: &str,
    seed: u64,
    case_idx: usize,
    seed_env: &str,
    case_env: &str,
    report: &ShrinkReport<T>,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "[prop-ui] FAILED {target}\n  replay: {seed_env}=0x{seed:016x} {case_env}={case_idx}\n"
    ));
    out.push_str(&format!(
        "  shrunk: {} -> {} steps (removed {}, element shrinks: {}, evals: {}{})\n",
        report.original_len,
        report.minimal.len(),
        report.steps_removed,
        report.element_shrinks,
        report.evals,
        if report.hit_budget {
            ", budget reached"
        } else {
            ""
        }
    ));
    out.push_str(&format!("  reason: {}\n", report.failure_reason));
    out.push_str("  minimal sequence:\n");
    for (i, step) in report.minimal.iter().enumerate() {
        out.push_str(&format!("    [{i}] {step:?}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum ToyAction {
        Noop,
        Add(usize),
        SetText(String),
        Trigger,
    }

    impl Shrinkable for ToyAction {
        fn shrink(&self) -> Vec<Self> {
            match self {
                Self::Noop | Self::Trigger => Vec::new(),
                Self::Add(n) => n.shrink().into_iter().map(Self::Add).collect(),
                Self::SetText(s) => s.shrink().into_iter().map(Self::SetText).collect(),
            }
        }
    }

    #[test]
    fn ddmin_shrinks_long_sequence_with_two_step_bug_to_exact_two_steps() {
        // Hidden bug: any sequence where sum of `Add(n)` >= 10 followed by `Trigger` fails.
        let mut seq = Vec::new();
        for i in 0..40 {
            if i == 11 {
                seq.push(ToyAction::Add(37));
            } else if i == 29 {
                seq.push(ToyAction::Trigger);
            } else {
                seq.push(ToyAction::Noop);
            }
        }

        let check = |actions: &[ToyAction]| -> Result<(), String> {
            let mut sum = 0usize;
            for a in actions {
                match a {
                    ToyAction::Add(n) => sum += *n,
                    ToyAction::Trigger if sum >= 10 => {
                        return Err(format!("triggered at sum={sum}"));
                    }
                    _ => {}
                }
            }
            Ok(())
        };

        let initial_err = check(&seq).unwrap_err();
        let report = shrink_sequence(&seq, initial_err, ShrinkConfig::default(), check);
        assert_eq!(report.minimal, vec![ToyAction::Add(10), ToyAction::Trigger]);
        assert_eq!(report.original_len, 40);
        assert_eq!(report.steps_removed, 38);
        assert!(report.element_shrinks > 0);
        assert!(!report.hit_budget);
    }

    #[test]
    fn shrink_sequence_reduces_string_arguments_and_respects_budget() {
        let seq = vec![
            ToyAction::Noop,
            ToyAction::SetText("hello world this fails on x!".to_owned()),
            ToyAction::Noop,
        ];
        let check = |actions: &[ToyAction]| -> Result<(), String> {
            for a in actions {
                if let ToyAction::SetText(s) = a {
                    if s.contains('x') {
                        return Err("contains x".to_owned());
                    }
                }
            }
            Ok(())
        };
        let report = shrink_sequence(&seq, "contains x".into(), ShrinkConfig::default(), check);
        assert_eq!(report.minimal.len(), 1);
        match &report.minimal[0] {
            ToyAction::SetText(s) => assert!(
                s.len() < "hello world this fails on x!".len() && s.contains('x'),
                "expected shrunk string containing 'x', got {s:?}"
            ),
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn shrink_value_reduces_integer_to_threshold() {
        let (min_val, reason, evals) = shrink_value(
            &1000usize,
            "too large".into(),
            ShrinkConfig::default(),
            |&n| if n >= 42 { Err(format!("n={n}")) } else { Ok(()) },
        );
        assert_eq!(min_val, 42);
        assert_eq!(reason, "n=42");
        assert!(evals < 50);
    }
}
