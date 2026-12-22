//! Deterministic PRNG (`xorshift64*`) and replayable property harness, without fuzzing crates.
//!
//! - `ZN_FUZZ_RUNS`: cases per target (default 200; the nightly fuzz workflow uses 5000+)
//! - `ZN_FUZZ_SEED`: `u64`, decimal or `0x...` hex, or `random`. Unset or empty: a fixed seed.
//! - `ZN_FUZZ_CASE`: replay one case index

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_FUZZ_SEED: u64 = 0x5A49_4E43_2026_0001;
const DEFAULT_FUZZ_RUNS: usize = 200;

pub struct Rng64(u64);

impl Rng64 {
    pub fn new(seed: u64) -> Self {
        // SplitMix64 finalizer guarantees a well-mixed, non-zero initial xorshift state.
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
    pub fn gen_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    #[inline]
    pub fn gen_u8(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }

    #[inline]
    pub fn choose<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        &slice[self.gen_usize(slice.len())]
    }

    pub fn gen_bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.gen_usize(max_len + 1);
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.gen_u8());
        }
        out
    }

    pub fn mutate_bytes(&mut self, seed: &[u8], max_len: usize) -> Vec<u8> {
        let mut buf = seed.to_vec();
        if buf.len() > max_len {
            buf.truncate(max_len);
        }
        let ops = self.gen_range_usize(1, 6);
        for _ in 0..ops {
            match self.gen_usize(6) {
                // Truncate
                0 => {
                    if !buf.is_empty() {
                        let cut = self.gen_usize(buf.len());
                        buf.truncate(cut);
                    }
                }
                // Flip random byte / bit
                1 => {
                    if !buf.is_empty() {
                        let idx = self.gen_usize(buf.len());
                        let bit = 1u8 << self.gen_usize(8);
                        buf[idx] ^= bit;
                    }
                }
                // Overwrite byte
                2 => {
                    if !buf.is_empty() {
                        let idx = self.gen_usize(buf.len());
                        buf[idx] = self.gen_u8();
                    }
                }
                // Insert random chunk
                3 => {
                    if buf.len() < max_len {
                        let pos = self.gen_usize(buf.len() + 1);
                        let n = self.gen_range_usize(1, 16).min(max_len - buf.len());
                        for _ in 0..n {
                            let b = self.gen_u8();
                            buf.insert(pos, b);
                        }
                    }
                }
                // Delete slice
                4 => {
                    if buf.len() > 1 {
                        let start = self.gen_usize(buf.len());
                        let end = (start + self.gen_range_usize(1, 32)).min(buf.len());
                        buf.drain(start..end);
                    }
                }
                // Duplicate slice
                _ => {
                    if !buf.is_empty() && buf.len() < max_len {
                        let start = self.gen_usize(buf.len());
                        let len = self
                            .gen_range_usize(1, 24)
                            .min(buf.len() - start)
                            .min(max_len - buf.len());
                        let chunk = buf[start..start + len].to_vec();
                        let pos = self.gen_usize(buf.len() + 1);
                        buf.splice(pos..pos, chunk);
                    }
                }
            }
        }
        buf
    }

    pub fn gen_mixed_utf8(&mut self, max_tokens: usize) -> String {
        const TOKENS: &[&str] = &[
            "a",
            "Z",
            "0",
            "9",
            " ",
            "\t",
            "\n",
            "\r",
            "\0",
            "-",
            "_",
            ".",
            ",",
            ";",
            ":",
            "/",
            "\\",
            "<",
            ">",
            "&",
            "\"",
            "'",
            "{",
            "}",
            "[",
            "]",
            "(",
            ")",
            "=",
            "?",
            "#",
            "@",
            "%",
            "Müller",
            "Łukasz",
            "Østergaard",
            "García",
            "العربية",
            "الذكاء",
            "الاصطناعي",
            "شלום",
            "מחקר",
            "קליני",
            "پژوهش",
            "اردو",
            "中文",
            "日本語",
            "한국어",
            "👩‍🔬",
            "🧬",
            "😀",
            "\u{0301}",
            "\u{064B}",
            "\u{05B0}",
            "\u{200E}",
            "\u{200F}",
            "\u{202A}",
            "\u{202B}",
            "\u{202E}",
            "\u{2066}",
            "\u{2067}",
            "\u{2069}",
            "\u{FEFF}",
        ];
        let count = self.gen_usize(max_tokens + 1);
        let mut out = String::new();
        for _ in 0..count {
            out.push_str(self.choose(TOKENS));
        }
        out
    }

    pub fn mutate_utf8(&mut self, seed: &str, max_chars: usize) -> String {
        let mut chars: Vec<char> = seed.chars().take(max_chars).collect();
        let ops = self.gen_range_usize(1, 6);
        for _ in 0..ops {
            match self.gen_usize(5) {
                // Truncate
                0 => {
                    if !chars.is_empty() {
                        let cut = self.gen_usize(chars.len());
                        chars.truncate(cut);
                    }
                }
                // Delete span
                1 => {
                    if !chars.is_empty() {
                        let start = self.gen_usize(chars.len());
                        let end = (start + self.gen_range_usize(1, 12)).min(chars.len());
                        chars.drain(start..end);
                    }
                }
                // Insert mixed tokens
                2 => {
                    let extra = self.gen_mixed_utf8(4);
                    let pos = self.gen_usize(chars.len() + 1);
                    let remaining = max_chars.saturating_sub(chars.len());
                    let ins: Vec<char> = extra.chars().take(remaining).collect();
                    chars.splice(pos..pos, ins);
                }
                // Replace char with punctuation/control/RTL
                3 => {
                    if !chars.is_empty() {
                        const SPECIAL: &[char] = &[
                            '\0', '<', '>', '&', '"', '\'', '{', '}', '[', ']', '\\', '\n', '\r',
                            '=', ';', ':', 'ع', 'א', 'é', '🧬', '\u{2067}', '\u{2069}',
                        ];
                        let idx = self.gen_usize(chars.len());
                        chars[idx] = *self.choose(SPECIAL);
                    }
                }
                // Duplicate slice
                _ => {
                    if !chars.is_empty() && chars.len() < max_chars {
                        let start = self.gen_usize(chars.len());
                        let len = self
                            .gen_range_usize(1, 16)
                            .min(chars.len() - start)
                            .min(max_chars - chars.len());
                        let slice = chars[start..start + len].to_vec();
                        let pos = self.gen_usize(chars.len() + 1);
                        chars.splice(pos..pos, slice);
                    }
                }
            }
        }
        chars.into_iter().collect()
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

fn parse_seed_str(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u64::from_str_radix(hex, 16).ok();
    }
    trimmed
        .parse::<u64>()
        .ok()
        .or_else(|| trimmed.parse::<i64>().ok().map(|v| v as u64))
}

fn resolve_fuzz_seed() -> u64 {
    let raw = std::env::var("ZN_FUZZ_SEED").unwrap_or_default();
    if raw.trim().eq_ignore_ascii_case("random") {
        // Nightly fuzzing explores new inputs on every run; its failures are uploaded as replay lines.
        return SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64 ^ (u64::from(std::process::id()) << 32))
            .unwrap_or(DEFAULT_FUZZ_SEED);
    }
    parse_seed_str(&raw).unwrap_or(DEFAULT_FUZZ_SEED)
}

fn resolve_fuzz_runs() -> usize {
    std::env::var("ZN_FUZZ_RUNS")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_FUZZ_RUNS)
}

fn resolve_fuzz_case() -> Option<usize> {
    std::env::var("ZN_FUZZ_CASE")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
}

fn derive_case_seed(base_seed: u64, target_hash: u64, case_idx: usize) -> u64 {
    base_seed ^ target_hash.rotate_left(17) ^ (case_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// Wall-clock limit for one fuzz case. A case that runs longer is a hang: the watchdog prints the
/// replay line and ends the process (a stuck parser cannot be interrupted any other way).
/// `ZN_FUZZ_CASE_SECS` overrides the default of 60 s (debug builds are slow).
fn resolve_case_limit() -> Duration {
    let secs = std::env::var("ZN_FUZZ_CASE_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(60);
    Duration::from_secs(secs)
}

/// Runs `body` for `ZN_FUZZ_RUNS` seeded cases. `test_args` are the `cargo test` arguments that
/// select the calling test program, for the replay line a failure prints.
pub fn run_fuzz_target<F>(test_args: &str, target: &str, mut body: F)
where
    F: FnMut(&mut Rng64, usize),
{
    let seed = resolve_fuzz_seed();
    let runs = resolve_fuzz_runs();
    let single_case = resolve_fuzz_case();
    let target_hash = fnv1a_64(target.as_bytes());
    let limit = resolve_case_limit();

    let (start, end) = match single_case {
        Some(idx) => (idx, idx.saturating_add(1)),
        None => (0, runs),
    };

    for case_idx in start..end {
        let case_seed = derive_case_seed(seed, target_hash, case_idx);
        let mut rng = Rng64::new(case_seed);
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let watchdog_target = target.to_owned();
        let watchdog_args = test_args.to_owned();
        let watchdog = std::thread::spawn(move || {
            if matches!(
                done_rx.recv_timeout(limit),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                eprintln!(
                    "[fuzz] FAILED {watchdog_target}\n  hang: case {case_idx} ran longer than {limit:?}\n  replay: ZN_FUZZ_SEED={seed} ZN_FUZZ_CASE={case_idx} cargo test --offline --manifest-path gpui-rs/Cargo.toml --target-dir gpui-rs/target {watchdog_args} {watchdog_target} -- --exact --nocapture"
                );
                std::process::exit(101);
            }
        });
        let res = catch_unwind(AssertUnwindSafe(|| {
            body(&mut rng, case_idx);
        }));
        let _ = done_tx.send(());
        let _ = watchdog.join();
        if let Err(payload) = res {
            eprintln!(
                "[fuzz] FAILED {target}\n  replay: ZN_FUZZ_SEED={seed} ZN_FUZZ_CASE={case_idx} cargo test --offline --manifest-path gpui-rs/Cargo.toml --target-dir gpui-rs/target {test_args} {target} -- --exact --nocapture"
            );
            resume_unwind(payload);
        }
    }

    eprintln!("[fuzz] OK {target} ({} cases, seed={seed})", end - start);
}
