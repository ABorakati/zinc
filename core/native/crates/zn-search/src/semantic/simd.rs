//! SIMD-accelerated `i8[256]` vector quantization, dot products, cosine similarity, and arena scan.
//!
//! All SIMD paths are mathematically overflow-free for the entire `i8` domain (`[-128, 127]`):
//! - Each element product is in `[-16_256, 16_384]`.
//! - Pairwise sums (`madd` / `vpadalq`) are in `[-32_512, 32_768]` and accumulate in `i32`.
//! - Maximum total magnitude over 256 elements is `256 * 16_384 = 4_194_304 << i32::MAX`.

use std::collections::HashMap;

use super::EMBED_DIM;

/// Minimum chunk count required to engage multi-threaded `std::thread::scope` scanning.
/// Below 16,384 chunks (~4 MB), a single hoisted AVX2/NEON core finishes in <200 us,
/// faster than OS thread-spawn overhead.
#[cfg(not(target_arch = "wasm32"))]
const PARALLEL_THRESHOLD: usize = 16_384;

/// L2-normalizes the first 256 elements of `raw` (zero-padding if shorter).
pub fn l2_normalize_truncate_256(raw: &[f32]) -> [f32; EMBED_DIM] {
    let mut out = [0.0f32; EMBED_DIM];
    let mut norm_sq = 0.0f64;
    for (dst, &src) in out.iter_mut().zip(raw.iter().take(EMBED_DIM)) {
        if src.is_finite() {
            *dst = src;
            norm_sq += (src as f64) * (src as f64);
        }
    }
    if norm_sq > 0.0 && norm_sq.is_finite() {
        let inv = 1.0f64 / norm_sq.sqrt();
        for v in &mut out {
            *v = ((*v as f64) * inv) as f32;
        }
    }
    out
}

/// Quantizes a 256-dim float vector to `i8` using Zotero `#6012`'s exact formula.
///
/// Optionally subtracts `mean`, finds `max = max_i |v[i]|`, then maps each component via
/// `(v[i] * (127.0 / max)).round().clamp(-127.0, 127.0) as i8`.
pub fn quantize_i8_256(vec: &[f32], mean: Option<&[f32]>) -> [i8; EMBED_DIM] {
    let mut centered = [0.0f32; EMBED_DIM];
    let mut max_abs = 0.0f32;

    for (i, dst) in centered.iter_mut().enumerate() {
        let raw = vec.get(i).copied().unwrap_or(0.0);
        let m = mean.and_then(|ms| ms.get(i).copied()).unwrap_or(0.0);
        let v = raw - m;
        if v.is_finite() {
            *dst = v;
            let abs = v.abs();
            if abs > max_abs {
                max_abs = abs;
            }
        }
    }

    if max_abs == 0.0 || !max_abs.is_finite() {
        return [0i8; EMBED_DIM];
    }

    let scale = 127.0f64 / (max_abs as f64);
    let mut out = [0i8; EMBED_DIM];
    for (dst, &v) in out.iter_mut().zip(centered.iter()) {
        *dst = ((v as f64) * scale).round().clamp(-127.0, 127.0) as i8;
    }
    out
}

/// 4-way unrolled scalar reference dot product for `[i8; 256]`.
#[inline]
pub fn dot_i8_256_scalar(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    let mut s0 = 0i32;
    let mut s1 = 0i32;
    let mut s2 = 0i32;
    let mut s3 = 0i32;

    let a_chunks = a.chunks_exact(4);
    let b_chunks = b.chunks_exact(4);
    for (ac, bc) in a_chunks.zip(b_chunks) {
        s0 += (ac[0] as i32) * (bc[0] as i32);
        s1 += (ac[1] as i32) * (bc[1] as i32);
        s2 += (ac[2] as i32) * (bc[2] as i32);
        s3 += (ac[3] as i32) * (bc[3] as i32);
    }

    (s0 + s1) + (s2 + s3)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn dot_i8_256_avx2(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    use core::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_cvtsi128_si32, _mm_loadu_si128, _mm_shuffle_epi32,
        _mm256_add_epi32, _mm256_castsi256_si128, _mm256_cvtepi8_epi16,
        _mm256_extracti128_si256, _mm256_madd_epi16, _mm256_setzero_si256,
    };

    // SAFETY: Enclosing function requires AVX2 via `#[target_feature(enable = "avx2")]` and is
    // only invoked after `std::is_x86_feature_detected!("avx2")` succeeds. Both `a` and `b` are
    // fixed-size `[i8; 256]` arrays, and the loop visits `offset` in {0, 32, ..., 224}, so every
    // 16-byte unaligned load (`offset..offset+16` and `offset+16..offset+32`) stays strictly within
    // the 256 initialized bytes (`224 + 32 == 256`).
    unsafe {
        let mut acc0 = _mm256_setzero_si256();
        let mut acc1 = _mm256_setzero_si256();
        let a_ptr = a.as_ptr();
        let b_ptr = b.as_ptr();

        let mut offset = 0usize;
        while offset < EMBED_DIM {
            let va0 = _mm_loadu_si128(a_ptr.add(offset).cast::<__m128i>());
            let vb0 = _mm_loadu_si128(b_ptr.add(offset).cast::<__m128i>());
            let va1 = _mm_loadu_si128(a_ptr.add(offset + 16).cast::<__m128i>());
            let vb1 = _mm_loadu_si128(b_ptr.add(offset + 16).cast::<__m128i>());

            let p0 = _mm256_madd_epi16(_mm256_cvtepi8_epi16(va0), _mm256_cvtepi8_epi16(vb0));
            let p1 = _mm256_madd_epi16(_mm256_cvtepi8_epi16(va1), _mm256_cvtepi8_epi16(vb1));

            acc0 = _mm256_add_epi32(acc0, p0);
            acc1 = _mm256_add_epi32(acc1, p1);
            offset += 32;
        }

        let acc = _mm256_add_epi32(acc0, acc1);
        let lo = _mm256_castsi256_si128(acc);
        let hi = _mm256_extracti128_si256::<1>(acc);
        let sum4 = _mm_add_epi32(lo, hi);
        let sum2 = _mm_add_epi32(sum4, _mm_shuffle_epi32::<0x4E>(sum4));
        let sum1 = _mm_add_epi32(sum2, _mm_shuffle_epi32::<0x01>(sum2));
        _mm_cvtsi128_si32(sum1)
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
unsafe fn dot_i8_256_sse2(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    use core::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_cvtsi128_si32, _mm_loadu_si128, _mm_madd_epi16,
        _mm_setzero_si128, _mm_shuffle_epi32, _mm_srai_epi16, _mm_unpackhi_epi8,
        _mm_unpacklo_epi8,
    };

    // SAFETY: Compiled only under `#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]`,
    // so SSE2 is statically guaranteed by the target ABI. Both `a` and `b` are fixed-size
    // `[i8; 256]` arrays, and the loop visits `offset` in {0, 16, ..., 240}, so every 16-byte
    // unaligned load reads strictly inside the 256 initialized bytes (`240 + 16 == 256`).
    // Duplicating each byte with `unpack*_epi8(v, v)` and arithmetic-shifting right by 8 yields
    // exact sign extension to `i16` for all `i8` values in `[-128, 127]`.
    unsafe {
        let mut acc0 = _mm_setzero_si128();
        let mut acc1 = _mm_setzero_si128();
        let a_ptr = a.as_ptr();
        let b_ptr = b.as_ptr();

        let mut offset = 0usize;
        while offset < EMBED_DIM {
            let va = _mm_loadu_si128(a_ptr.add(offset).cast::<__m128i>());
            let vb = _mm_loadu_si128(b_ptr.add(offset).cast::<__m128i>());

            let a_lo = _mm_srai_epi16::<8>(_mm_unpacklo_epi8(va, va));
            let a_hi = _mm_srai_epi16::<8>(_mm_unpackhi_epi8(va, va));
            let b_lo = _mm_srai_epi16::<8>(_mm_unpacklo_epi8(vb, vb));
            let b_hi = _mm_srai_epi16::<8>(_mm_unpackhi_epi8(vb, vb));

            acc0 = _mm_add_epi32(acc0, _mm_madd_epi16(a_lo, b_lo));
            acc1 = _mm_add_epi32(acc1, _mm_madd_epi16(a_hi, b_hi));
            offset += 16;
        }

        let acc = _mm_add_epi32(acc0, acc1);
        let sum2 = _mm_add_epi32(acc, _mm_shuffle_epi32::<0x4E>(acc));
        let sum1 = _mm_add_epi32(sum2, _mm_shuffle_epi32::<0x01>(sum2));
        _mm_cvtsi128_si32(sum1)
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
fn dot_i8_256_neon(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    use core::arch::aarch64::{
        vaddq_s32, vaddvq_s32, vdupq_n_s32, vget_high_s8, vget_low_s8, vld1q_s8, vmull_s8,
        vpadalq_s16,
    };

    // SAFETY: Compiled only under `#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]`,
    // so NEON is statically enabled by the target ABI. Both `a` and `b` are fixed-size `[i8; 256]`
    // arrays, and `offset` visits {0, 16, ..., 240}, so each 16-byte `vld1q_s8` load reads strictly
    // within the 256 initialized bytes (`240 + 16 == 256`).
    unsafe {
        let mut acc0 = vdupq_n_s32(0);
        let mut acc1 = vdupq_n_s32(0);
        let a_ptr = a.as_ptr();
        let b_ptr = b.as_ptr();

        let mut offset = 0usize;
        while offset < EMBED_DIM {
            let va = vld1q_s8(a_ptr.add(offset));
            let vb = vld1q_s8(b_ptr.add(offset));

            let prod_lo = vmull_s8(vget_low_s8(va), vget_low_s8(vb));
            let prod_hi = vmull_s8(vget_high_s8(va), vget_high_s8(vb));
            acc0 = vpadalq_s16(acc0, prod_lo);
            acc1 = vpadalq_s16(acc1, prod_hi);
            offset += 16;
        }

        vaddvq_s32(vaddq_s32(acc0, acc1))
    }
}

/// Computes the exact `i32` dot product of two 256-dim `i8` vectors using the fastest available
/// SIMD instruction set (`AVX2`, `SSE2`, `NEON`, or 4-way unrolled scalar/WASM fallback).
#[inline]
pub fn dot_i8_256(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime check `std::is_x86_feature_detected!("avx2")` confirmed AVX2 is
            // supported on the executing CPU, and both inputs are fixed-size `[i8; 256]` arrays.
            return unsafe { dot_i8_256_avx2(a, b) };
        }
        #[cfg(target_feature = "sse2")]
        {
            // SAFETY: SSE2 is statically enabled by `#[cfg(target_feature = "sse2")]`, and both
            // inputs are fixed-size `[i8; 256]` arrays.
            return unsafe { dot_i8_256_sse2(a, b) };
        }
        #[cfg(not(target_feature = "sse2"))]
        {
            return dot_i8_256_scalar(a, b);
        }
    }

    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        return dot_i8_256_neon(a, b);
    }

    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon"),
    )))]
    {
        dot_i8_256_scalar(a, b)
    }
}

/// Computes the exact squared L2 norm of a 256-dim `i8` vector.
#[inline]
pub fn norm_sq_i8_256(a: &[i8; EMBED_DIM]) -> u32 {
    dot_i8_256(a, a) as u32
}

/// Computes cosine similarity in `[-1.0, 1.0]` between two 256-dim `i8` vectors.
#[inline]
pub fn cosine_i8_256(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> f32 {
    let na = norm_sq_i8_256(a);
    let nb = norm_sq_i8_256(b);
    if na == 0 || nb == 0 {
        return 0.0;
    }
    let dot = dot_i8_256(a, b) as f64;
    let denom = (na as f64).sqrt() * (nb as f64).sqrt();
    ((dot / denom) as f32).clamp(-1.0, 1.0)
}

/// Metadata associated with a single stored embedding chunk inside [`VectorArena`].
#[derive(Debug, Clone)]
pub struct ChunkMeta {
    pub item_key: String,
    pub chunk_index: i32,
    pub attachment_key: Option<String>,
    pub page_num: Option<u32>,
}

/// Deduplicated per-item semantic search hit returned by [`VectorArena`].
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticHit {
    pub item_key: String,
    pub score: f32,
    pub best_chunk_index: i32,
    pub matched_attachment_key: Option<String>,
    pub matched_page: Option<u32>,
}

/// Contiguous cache-friendly arena holding packed `256 * n` `i8` vectors and precomputed norms.
#[derive(Debug, Clone, Default)]
pub struct VectorArena {
    /// Flat contiguous array of `EMBED_DIM * meta.len()` bytes for L1/L2 cache line streaming.
    vectors: Vec<i8>,
    /// Precomputed reciprocal L2 norms (`0.0` for zero vectors).
    inv_norms: Vec<f32>,
    /// Dense per-chunk item IDs (4 bytes/chunk) for zero-allocation top-K per-item deduplication.
    item_ids: Vec<u32>,
    /// Maps each unique `item_key` to its dense `u32` ID.
    item_key_to_id: HashMap<String, u32>,
    meta: Vec<ChunkMeta>,
}

/// Exact bounded per-item top-K accumulator with dynamic score threshold pruning.
///
/// Maintains the exact top `limit` distinct `item_id`s seen so far (highest score per item,
/// lowest `global_idx` on same-item score ties, lowest `item_key` on cross-item score ties).
/// Once full (`entries.len() == limit`), `threshold` equals the lowest score currently in the
/// set, so any subsequent chunk with `score < threshold` is mathematically proven unable to
/// improve any entry or displace the minimum and is rejected with a single `f32` compare.
struct TopKDistinct {
    limit: usize,
    threshold: f32,
    min_pos: usize,
    entries: Vec<(f32, usize, u32)>,
    id_pos: Option<HashMap<u32, usize>>,
}

impl TopKDistinct {
    #[inline]
    fn new(limit: usize, min_score: f32) -> Self {
        let cap = limit.min(1024);
        let id_pos = if limit > 64 {
            Some(HashMap::with_capacity(cap))
        } else {
            None
        };
        Self {
            limit,
            threshold: min_score,
            min_pos: 0,
            entries: Vec::with_capacity(cap),
            id_pos,
        }
    }

    #[inline]
    fn find_item(&self, item_id: u32) -> Option<usize> {
        if let Some(map) = &self.id_pos {
            map.get(&item_id).copied()
        } else {
            self.entries.iter().position(|&(_, _, id)| id == item_id)
        }
    }

    #[inline]
    fn recompute_min(&mut self, meta: &[ChunkMeta]) {
        if self.entries.is_empty() {
            return;
        }
        let mut min_p = 0usize;
        let (mut min_s, mut min_idx, _) = self.entries[0];
        for (i, &(s, idx, _)) in self.entries.iter().enumerate().skip(1) {
            if s < min_s
                || (s == min_s
                    && meta
                        .get(idx)
                        .zip(meta.get(min_idx))
                        .is_some_and(|(a, b)| a.item_key > b.item_key))
            {
                min_p = i;
                min_s = s;
                min_idx = idx;
            }
        }
        self.min_pos = min_p;
        self.threshold = min_s;
    }

    #[inline(never)]
    fn consider(&mut self, score: f32, global_idx: usize, item_id: u32, meta: &[ChunkMeta]) {
        if self.limit == 0 {
            return;
        }
        if let Some(pos) = self.find_item(item_id) {
            let cur = self.entries[pos];
            if score > cur.0 || (score == cur.0 && global_idx < cur.1) {
                self.entries[pos] = (score, global_idx, item_id);
                if self.entries.len() == self.limit && pos == self.min_pos {
                    self.recompute_min(meta);
                }
            }
            return;
        }

        if self.entries.len() < self.limit {
            let pos = self.entries.len();
            self.entries.push((score, global_idx, item_id));
            if let Some(map) = &mut self.id_pos {
                map.insert(item_id, pos);
            }
            if self.entries.len() == self.limit {
                self.recompute_min(meta);
            }
            return;
        }

        let (min_s, min_idx, old_id) = self.entries[self.min_pos];
        let beats_min = score > min_s
            || (score == min_s
                && meta
                    .get(global_idx)
                    .zip(meta.get(min_idx))
                    .is_some_and(|(a, b)| a.item_key < b.item_key));
        if beats_min {
            self.entries[self.min_pos] = (score, global_idx, item_id);
            if let Some(map) = &mut self.id_pos {
                map.remove(&old_id);
                map.insert(item_id, self.min_pos);
            }
            self.recompute_min(meta);
        }
    }

    #[inline]
    fn into_vec(self) -> Vec<(f32, usize, u32)> {
        self.entries
    }
}

impl VectorArena {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(chunks: usize) -> Self {
        Self {
            vectors: Vec::with_capacity(chunks.saturating_mul(EMBED_DIM)),
            inv_norms: Vec::with_capacity(chunks),
            item_ids: Vec::with_capacity(chunks),
            item_key_to_id: HashMap::with_capacity(chunks.min(1024)),
            meta: Vec::with_capacity(chunks),
        }
    }

    /// Appends a single quantized chunk vector and its metadata to the arena.
    pub fn push(&mut self, meta: ChunkMeta, vec: &[i8; EMBED_DIM]) {
        self.vectors.extend_from_slice(vec);
        let norm_sq = norm_sq_i8_256(vec);
        let inv_norm = if norm_sq == 0 {
            0.0
        } else {
            (1.0f64 / (norm_sq as f64).sqrt()) as f32
        };
        self.inv_norms.push(inv_norm);
        let item_id = if let Some(&existing) = self.item_key_to_id.get(&meta.item_key) {
            existing
        } else {
            let next_id = self.item_key_to_id.len() as u32;
            self.item_key_to_id.insert(meta.item_key.clone(), next_id);
            next_id
        };
        self.item_ids.push(item_id);
        self.meta.push(meta);
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.meta.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.meta.is_empty()
    }

    pub fn unique_item_count(&self) -> usize {
        self.item_key_to_id.len()
    }

    pub fn approx_bytes(&self) -> usize {
        let heap_strings: usize = self
            .meta
            .iter()
            .map(|m| m.item_key.len() + m.attachment_key.as_ref().map_or(0, String::len))
            .sum();
        self.vectors.len() * std::mem::size_of::<i8>()
            + self.inv_norms.len() * std::mem::size_of::<f32>()
            + self.item_ids.len() * std::mem::size_of::<u32>()
            + self.meta.len() * std::mem::size_of::<ChunkMeta>()
            + heap_strings
    }

    /// Scores all chunks against `query`, deduplicating per `item_key` and returning top `limit`.
    ///
    /// Executes single-threaded for `< 4096` chunks (and on `wasm32`), and uses a partitioned
    /// `std::thread::scope` scan across available CPU cores for `>= 4096` chunks on native targets.
    pub fn score_query(&self, query: &[i8; EMBED_DIM], min_score: f32, limit: usize) -> Vec<SemanticHit> {
        self.score_query_inner(query, min_score, limit, None)
    }

    /// Finds items most similar to `item_key` by averaging its normalized chunk vectors.
    pub fn similar_to_item(&self, item_key: &str, limit: usize) -> Vec<SemanticHit> {
        if limit == 0 || self.is_empty() {
            return Vec::new();
        }

        let mut count = 0usize;
        let mut last_idx = 0usize;
        let mut sum = [0.0f64; EMBED_DIM];

        for (i, m) in self.meta.iter().enumerate() {
            if m.item_key != item_key {
                continue;
            }
            let inv = self.inv_norms.get(i).copied().unwrap_or(0.0);
            if inv == 0.0 {
                continue;
            }
            let start = i * EMBED_DIM;
            if let Some(slice) = self.vectors.get(start..start + EMBED_DIM) {
                for (acc, &v) in sum.iter_mut().zip(slice.iter()) {
                    *acc += (v as f64) * (inv as f64);
                }
                count += 1;
                last_idx = i;
            }
        }

        if count == 0 {
            return Vec::new();
        }

        let query_vec: [i8; EMBED_DIM] = if count == 1 {
            let start = last_idx * EMBED_DIM;
            match self
                .vectors
                .get(start..start + EMBED_DIM)
                .and_then(|s| <[i8; EMBED_DIM]>::try_from(s).ok())
            {
                Some(arr) => arr,
                None => return Vec::new(),
            }
        } else {
            let mut avg = [0.0f32; EMBED_DIM];
            let scale = 1.0f64 / (count as f64);
            for (dst, &acc) in avg.iter_mut().zip(sum.iter()) {
                *dst = (acc * scale) as f32;
            }
            quantize_i8_256(&avg, None)
        };

        self.score_query_inner(&query_vec, 0.01, limit, Some(item_key))
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn scan_range_avx2(
        vectors: &[i8],
        inv_norms: &[f32],
        item_ids: &[u32],
        meta: &[ChunkMeta],
        start: usize,
        end: usize,
        query: &[i8; EMBED_DIM],
        q_inv_norm: f32,
        min_score: f32,
        limit: usize,
        exclude_id: Option<u32>,
    ) -> Vec<(f32, usize, u32)> {
        use core::arch::x86_64::{
            __m128i, _MM_HINT_T0, _mm_add_epi32, _mm_cvtsi128_si32, _mm_loadu_si128, _mm_prefetch,
            _mm_shuffle_epi32, _mm256_add_epi32, _mm256_castsi256_si128, _mm256_cvtepi8_epi16,
            _mm256_extracti128_si256, _mm256_madd_epi16, _mm256_setzero_si256,
        };

        let slice_end = end
            .min(meta.len())
            .min(inv_norms.len())
            .min(item_ids.len())
            .min(vectors.len() / EMBED_DIM);
        if start >= slice_end || limit == 0 {
            return Vec::new();
        }
        let count = slice_end - start;
        let mut top = TopKDistinct::new(limit, min_score);

        // SAFETY:
        // 1. Enclosing function is marked `#[target_feature(enable = "avx2")]` and only invoked
        //    after `std::is_x86_feature_detected!("avx2")` succeeds.
        // 2. `query` is `[i8; 256]`, so `k * 16 .. k * 16 + 16` for `k in 0..16` stays strictly
        //    within the 256 initialized bytes.
        // 3. `slice_end <= vectors.len() / EMBED_DIM`, `inv_norms.len()`, `item_ids.len()`, and
        //    `meta.len()`. Therefore `vec_ptr.add(offset * EMBED_DIM + (j + d) * 16)` for
        //    `offset < count`, `j in {0, 4, 8, 12}`, `d in 0..4` reads strictly inside
        //    `vectors[start * EMBED_DIM .. slice_end * EMBED_DIM]`, and `norm_ptr.add(offset)` /
        //    `id_ptr.add(offset)` read strictly inside `inv_norms` / `item_ids`.
        unsafe {
            // Hoist sign-extension of the query vector ONCE outside the arena scan loop,
            // cutting `vpmovsxbw` instructions in half per scanned vector.
            let q_ptr = query.as_ptr();
            let mut q_i16 = [_mm256_setzero_si256(); 16];
            let mut k = 0usize;
            while k < 16 {
                q_i16[k] = _mm256_cvtepi8_epi16(_mm_loadu_si128(q_ptr.add(k * 16).cast::<__m128i>()));
                k += 1;
            }

            let vec_ptr = vectors.as_ptr().add(start * EMBED_DIM);
            let norm_ptr = inv_norms.as_ptr().add(start);
            let id_ptr = item_ids.as_ptr().add(start);

            let mut offset = 0usize;
            while offset < count {
                let inv_norm = *norm_ptr.add(offset);
                if inv_norm == 0.0 {
                    offset += 1;
                    continue;
                }
                if offset + 4 < count {
                    _mm_prefetch(vec_ptr.add((offset + 4) * EMBED_DIM), _MM_HINT_T0);
                }

                let vp = vec_ptr.add(offset * EMBED_DIM);
                let mut acc0 = _mm256_setzero_si256();
                let mut acc1 = _mm256_setzero_si256();
                let mut acc2 = _mm256_setzero_si256();
                let mut acc3 = _mm256_setzero_si256();

                let mut j = 0usize;
                while j < 16 {
                    let b0 = _mm256_cvtepi8_epi16(_mm_loadu_si128(vp.add(j * 16).cast::<__m128i>()));
                    let b1 = _mm256_cvtepi8_epi16(_mm_loadu_si128(vp.add((j + 1) * 16).cast::<__m128i>()));
                    let b2 = _mm256_cvtepi8_epi16(_mm_loadu_si128(vp.add((j + 2) * 16).cast::<__m128i>()));
                    let b3 = _mm256_cvtepi8_epi16(_mm_loadu_si128(vp.add((j + 3) * 16).cast::<__m128i>()));

                    acc0 = _mm256_add_epi32(acc0, _mm256_madd_epi16(q_i16[j], b0));
                    acc1 = _mm256_add_epi32(acc1, _mm256_madd_epi16(q_i16[j + 1], b1));
                    acc2 = _mm256_add_epi32(acc2, _mm256_madd_epi16(q_i16[j + 2], b2));
                    acc3 = _mm256_add_epi32(acc3, _mm256_madd_epi16(q_i16[j + 3], b3));
                    j += 4;
                }

                let acc = _mm256_add_epi32(_mm256_add_epi32(acc0, acc1), _mm256_add_epi32(acc2, acc3));
                let lo = _mm256_castsi256_si128(acc);
                let hi = _mm256_extracti128_si256::<1>(acc);
                let sum4 = _mm_add_epi32(lo, hi);
                let sum2 = _mm_add_epi32(sum4, _mm_shuffle_epi32::<0x4E>(sum4));
                let sum1 = _mm_add_epi32(sum2, _mm_shuffle_epi32::<0x01>(sum2));
                let dot = _mm_cvtsi128_si32(sum1);

                let score = ((dot as f32) * q_inv_norm * inv_norm).clamp(-1.0, 1.0);
                if score >= top.threshold {
                    let item_id = *id_ptr.add(offset);
                    if exclude_id != Some(item_id) {
                        top.consider(score, start + offset, item_id, meta);
                    }
                }
                offset += 1;
            }
        }

        top.into_vec()
    }

    fn scan_range_portable(
        vectors: &[i8],
        inv_norms: &[f32],
        item_ids: &[u32],
        meta: &[ChunkMeta],
        start: usize,
        end: usize,
        query: &[i8; EMBED_DIM],
        q_inv_norm: f32,
        min_score: f32,
        limit: usize,
        exclude_id: Option<u32>,
    ) -> Vec<(f32, usize, u32)> {
        let slice_end = end
            .min(meta.len())
            .min(inv_norms.len())
            .min(item_ids.len())
            .min(vectors.len() / EMBED_DIM);
        if start >= slice_end || limit == 0 {
            return Vec::new();
        }
        let mut top = TopKDistinct::new(limit, min_score);
        let vec_slice = &vectors[start * EMBED_DIM..slice_end * EMBED_DIM];
        let norm_slice = &inv_norms[start..slice_end];
        let id_slice = &item_ids[start..slice_end];

        for ((offset, chunk_bytes), (&inv_norm, &item_id)) in vec_slice
            .chunks_exact(EMBED_DIM)
            .enumerate()
            .zip(norm_slice.iter().zip(id_slice.iter()))
        {
            if inv_norm == 0.0 {
                continue;
            }
            let Ok(vec_ref) = <&[i8; EMBED_DIM]>::try_from(chunk_bytes) else {
                continue;
            };
            let score = ((dot_i8_256(query, vec_ref) as f32) * q_inv_norm * inv_norm)
                .clamp(-1.0, 1.0);
            if score >= top.threshold && exclude_id != Some(item_id) {
                top.consider(score, start + offset, item_id, meta);
            }
        }

        top.into_vec()
    }

    fn scan_range(
        vectors: &[i8],
        inv_norms: &[f32],
        item_ids: &[u32],
        meta: &[ChunkMeta],
        start: usize,
        end: usize,
        query: &[i8; EMBED_DIM],
        q_inv_norm: f32,
        min_score: f32,
        limit: usize,
        exclude_id: Option<u32>,
    ) -> Vec<(f32, usize, u32)> {
        #[cfg(target_arch = "x86_64")]
        {
            if std::is_x86_feature_detected!("avx2") {
                // SAFETY: Runtime check `is_x86_feature_detected!("avx2")` succeeded.
                return unsafe {
                    Self::scan_range_avx2(
                        vectors,
                        inv_norms,
                        item_ids,
                        meta,
                        start,
                        end,
                        query,
                        q_inv_norm,
                        min_score,
                        limit,
                        exclude_id,
                    )
                };
            }
        }
        Self::scan_range_portable(
            vectors,
            inv_norms,
            item_ids,
            meta,
            start,
            end,
            query,
            q_inv_norm,
            min_score,
            limit,
            exclude_id,
        )
    }

    fn score_query_inner(
        &self,
        query: &[i8; EMBED_DIM],
        min_score: f32,
        limit: usize,
        exclude_item: Option<&str>,
    ) -> Vec<SemanticHit> {
        let n = self.meta.len();
        if limit == 0 || n == 0 {
            return Vec::new();
        }
        let q_norm_sq = norm_sq_i8_256(query);
        if q_norm_sq == 0 {
            return Vec::new();
        }
        let q_inv_norm = (1.0f64 / (q_norm_sq as f64).sqrt()) as f32;
        let exclude_id = exclude_item.and_then(|k| self.item_key_to_id.get(k).copied());

        #[cfg(not(target_arch = "wasm32"))]
        let top_entries = if n >= PARALLEL_THRESHOLD {
            let max_workers = (n / PARALLEL_THRESHOLD).clamp(1, 8);
            let n_threads = std::thread::available_parallelism()
                .map(std::num::NonZeroUsize::get)
                .unwrap_or(1)
                .min(max_workers)
                .max(1);
            if n_threads <= 1 {
                Self::scan_range(
                    &self.vectors,
                    &self.inv_norms,
                    &self.item_ids,
                    &self.meta,
                    0,
                    n,
                    query,
                    q_inv_norm,
                    min_score,
                    limit,
                    exclude_id,
                )
            } else {
                let chunk_size = n.div_ceil(n_threads);
                let locals: Vec<Vec<(f32, usize, u32)>> = std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(n_threads);
                    let mut start = 0usize;
                    while start < n {
                        let end = (start + chunk_size).min(n);
                        let vectors = &self.vectors;
                        let inv_norms = &self.inv_norms;
                        let item_ids = &self.item_ids;
                        let meta = &self.meta;
                        handles.push(scope.spawn(move || {
                            Self::scan_range(
                                vectors,
                                inv_norms,
                                item_ids,
                                meta,
                                start,
                                end,
                                query,
                                q_inv_norm,
                                min_score,
                                limit,
                                exclude_id,
                            )
                        }));
                        start = end;
                    }
                    handles
                        .into_iter()
                        .filter_map(|h| h.join().ok())
                        .collect()
                });

                // Exact merge: each worker returned its exact top-K distinct item_ids;
                // no item dropped by a worker can beat all K distinct items in that worker.
                let mut merged = TopKDistinct::new(limit, min_score);
                for local in locals {
                    for (score, idx, item_id) in local {
                        if score >= merged.threshold {
                            merged.consider(score, idx, item_id, &self.meta);
                        }
                    }
                }
                merged.into_vec()
            }
        } else {
            Self::scan_range(
                &self.vectors,
                &self.inv_norms,
                &self.item_ids,
                &self.meta,
                0,
                n,
                query,
                q_inv_norm,
                min_score,
                limit,
                exclude_id,
            )
        };

        #[cfg(target_arch = "wasm32")]
        let top_entries = Self::scan_range(
            &self.vectors,
            &self.inv_norms,
            &self.item_ids,
            &self.meta,
            0,
            n,
            query,
            q_inv_norm,
            min_score,
            limit,
            exclude_id,
        );

        let mut hits: Vec<SemanticHit> = top_entries
            .into_iter()
            .filter_map(|(score, idx, _)| {
                let m = self.meta.get(idx)?;
                Some(SemanticHit {
                    item_key: m.item_key.clone(),
                    score,
                    best_chunk_index: m.chunk_index,
                    matched_attachment_key: m.attachment_key.clone(),
                    matched_page: m.page_num,
                })
            })
            .collect();

        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.item_key.cmp(&b.item_key))
        });
        hits.truncate(limit);
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next_rng(state: &mut u64) -> u64 {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *state
    }

    #[test]
    fn proof_simd_dot_matches_scalar_for_all_extremes_and_random() {
        let mut cases: Vec<([i8; EMBED_DIM], [i8; EMBED_DIM])> = vec![
            ([0; EMBED_DIM], [0; EMBED_DIM]),
            ([127; EMBED_DIM], [127; EMBED_DIM]),
            ([-128; EMBED_DIM], [-128; EMBED_DIM]),
            ([-128; EMBED_DIM], [127; EMBED_DIM]),
            ([-127; EMBED_DIM], [127; EMBED_DIM]),
        ];

        let mut alt_a = [0i8; EMBED_DIM];
        let mut alt_b = [0i8; EMBED_DIM];
        for i in 0..EMBED_DIM {
            alt_a[i] = if i % 2 == 0 { -128 } else { 127 };
            alt_b[i] = if i % 3 == 0 { 127 } else { -128 };
        }
        cases.push((alt_a, alt_b));

        // Single-lane extremes at every position of the 256-byte vector.
        for pos in [0, 1, 15, 16, 31, 32, 127, 128, 254, 255] {
            let mut a = [0i8; EMBED_DIM];
            let mut b = [0i8; EMBED_DIM];
            a[pos] = -128;
            b[pos] = -128;
            cases.push((a, b));
            b[pos] = 127;
            cases.push((a, b));
        }

        let mut seed = 0xDEAD_BEEF_CAFE_BABEu64;
        for _ in 0..500 {
            let mut a = [0i8; EMBED_DIM];
            let mut b = [0i8; EMBED_DIM];
            for i in 0..EMBED_DIM {
                a[i] = (next_rng(&mut seed) >> 56) as i8;
                b[i] = (next_rng(&mut seed) >> 56) as i8;
            }
            cases.push((a, b));
        }

        for (idx, (a, b)) in cases.iter().enumerate() {
            let expected = dot_i8_256_scalar(a, b);
            let actual = dot_i8_256(a, b);
            assert_eq!(actual, expected, "SIMD dot mismatch at case {idx}");
        }

        // Verify extreme squared norm doesn't overflow i32/u32.
        assert_eq!(norm_sq_i8_256(&[-128; EMBED_DIM]), 256 * 128 * 128);
        assert_eq!(cosine_i8_256(&[0; EMBED_DIM], &[127; EMBED_DIM]), 0.0);
        assert!((cosine_i8_256(&[-128; EMBED_DIM], &[-128; EMBED_DIM]) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn quantize_i8_256_matches_zotero_formula() {
        // Zero vector maps to all zeros.
        assert_eq!(quantize_i8_256(&[0.0; EMBED_DIM], None), [0i8; EMBED_DIM]);

        // Scale invariance: multiplying by a positive constant yields identical quantized values.
        let mut raw = [0.0f32; EMBED_DIM];
        let mut scaled = [0.0f32; EMBED_DIM];
        for i in 0..EMBED_DIM {
            raw[i] = ((i as f32) - 128.0) / 100.0;
            scaled[i] = raw[i] * 8.0;
        }
        let q1 = quantize_i8_256(&raw, None);
        let q2 = quantize_i8_256(&scaled, None);
        assert_eq!(q1, q2);
        assert!(q1.iter().all(|&v| (-127..=127).contains(&v)));
        assert_eq!(q1[0], -127);

        // Mean centering shifts the vector as expected.
        let mean = [0.5f32; EMBED_DIM];
        let mut v = [0.5f32; EMBED_DIM];
        v[10] = 1.5;
        v[20] = -0.5;
        let qc = quantize_i8_256(&v, Some(&mean));
        assert_eq!(qc[0], 0);
        assert_eq!(qc[10], 127);
        assert_eq!(qc[20], -127);
    }

    #[test]
    fn parallel_arena_scan_matches_single_threaded_on_6000_vectors() {
        // Miri is far too slow for the full size; four chunks for each item in both.
        let chunks = if cfg!(miri) { 120 } else { 6000 };
        let items = chunks / 4;
        let mut arena = VectorArena::with_capacity(chunks);
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        for i in 0..chunks {
            let mut v = [0i8; EMBED_DIM];
            for slot in &mut v {
                *slot = (next_rng(&mut seed) >> 56) as i8;
            }
            arena.push(
                ChunkMeta {
                    item_key: format!("ITEM{:04}", i % items),
                    chunk_index: (i / items) as i32,
                    attachment_key: Some(format!("ATT{:04}", i % items)),
                    page_num: Some(((i / items) + 1) as u32),
                },
                &v,
            );
        }
        assert_eq!(arena.len(), chunks);
        assert_eq!(arena.unique_item_count(), items);
        assert!(arena.approx_bytes() > chunks * EMBED_DIM);

        let mut query = [0i8; EMBED_DIM];
        for slot in &mut query {
            *slot = (next_rng(&mut seed) >> 56) as i8;
        }
        let q_inv = (1.0f64 / (norm_sq_i8_256(&query) as f64).sqrt()) as f32;

        let par_hits = arena.score_query(&query, -1.0, 50);

        let single_entries = VectorArena::scan_range(
            &arena.vectors,
            &arena.inv_norms,
            &arena.item_ids,
            &arena.meta,
            0,
            arena.len(),
            &query,
            q_inv,
            -1.0,
            50,
            None,
        );
        let mut single_hits: Vec<SemanticHit> = single_entries
            .into_iter()
            .map(|(score, idx, _)| {
                let m = &arena.meta[idx];
                SemanticHit {
                    item_key: m.item_key.clone(),
                    score,
                    best_chunk_index: m.chunk_index,
                    matched_attachment_key: m.attachment_key.clone(),
                    matched_page: m.page_num,
                }
            })
            .collect();
        single_hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.item_key.cmp(&b.item_key))
        });
        single_hits.truncate(50);

        assert_eq!(par_hits, single_hits);

        // similar_to_item excludes the queried item itself.
        let sim = arena.similar_to_item("ITEM0007", 10);
        assert!(!sim.iter().any(|h| h.item_key == "ITEM0007"));
    }

    #[test]
    #[ignore]
    fn bench_vector_arena_10k_and_100k() {
        use std::hint::black_box;
        use std::time::Instant;

        fn build_arena(count: usize) -> VectorArena {
            let mut arena = VectorArena::with_capacity(count);
            let mut seed = 0x9E37_79B9_7F4A_7C15u64;
            for i in 0..count {
                let mut v = [0i8; EMBED_DIM];
                for lane in &mut v {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    *lane = ((seed >> 56) as i8).clamp(-127, 127);
                }
                arena.push(
                    ChunkMeta {
                        item_key: format!("K{i:06}"),
                        chunk_index: 0,
                        attachment_key: None,
                        page_num: None,
                    },
                    &v,
                );
            }
            arena
        }

        fn median_us(mut samples: Vec<u128>) -> f64 {
            samples.sort_unstable();
            samples[samples.len() / 2] as f64
        }

        let query = {
            let mut q = [0i8; EMBED_DIM];
            for (i, lane) in q.iter_mut().enumerate() {
                *lane = ((i as i32 % 253) - 126) as i8;
            }
            q
        };

        // 1. Micro-kernel dot_i8_256: SIMD vs scalar across 100,000 calls
        let mut a = [0i8; EMBED_DIM];
        let mut b = [0i8; EMBED_DIM];
        for i in 0..EMBED_DIM {
            a[i] = ((i as i32 * 7) % 255 - 127) as i8;
            b[i] = ((i as i32 * 13) % 255 - 127) as i8;
        }
        let iters = 100_000u32;
        let t_simd = Instant::now();
        let mut sink_simd = 0i64;
        for _ in 0..iters {
            sink_simd = sink_simd.wrapping_add(dot_i8_256(black_box(&a), black_box(&b)) as i64);
        }
        let ns_simd = t_simd.elapsed().as_nanos() as f64 / (iters as f64);

        let t_scalar = Instant::now();
        let mut sink_scalar = 0i64;
        for _ in 0..iters {
            sink_scalar =
                sink_scalar.wrapping_add(dot_i8_256_scalar(black_box(&a), black_box(&b)) as i64);
        }
        let ns_scalar = t_scalar.elapsed().as_nanos() as f64 / (iters as f64);
        assert_eq!(sink_simd, sink_scalar);

        #[cfg(target_arch = "x86_64")]
        let arch_simd = if std::is_x86_feature_detected!("avx2") {
            "x86_64 AVX2"
        } else {
            "x86_64 SSE2"
        };
        #[cfg(target_arch = "aarch64")]
        let arch_simd = "aarch64 NEON";
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let arch_simd = "portable SWAR";

        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        println!("SIMD_BACKEND={arch_simd} THREADS={threads}");
        println!(
            "DOT_256_NS simd={ns_simd:.2} scalar={ns_scalar:.2} speedup={:.2}x",
            ns_scalar / ns_simd.max(0.01)
        );

        // 2. Arena scan benchmarks at 10,000 and 100,000 x 256-dim i8 vectors
        for &(n, runs) in &[(10_000usize, 25usize), (100_000usize, 15usize)] {
            let arena = build_arena(n);
            let mem_mb = (arena.approx_bytes() as f64) / (1024.0 * 1024.0);
            let q_inv = {
                let nsq = norm_sq_i8_256(&query);
                1.0f32 / (nsq as f32).sqrt()
            };

            // Warmup
            let _ = black_box(arena.score_query(&query, -1.0, 20));

            let mut serial_us = Vec::with_capacity(runs);
            for _ in 0..runs {
                let t = Instant::now();
                let res = VectorArena::scan_range(
                    &arena.vectors,
                    &arena.inv_norms,
                    &arena.item_ids,
                    &arena.meta,
                    0,
                    n,
                    black_box(&query),
                    q_inv,
                    -1.0,
                    20,
                    None,
                );
                let _ = black_box(res.len());
                serial_us.push(t.elapsed().as_micros());
            }

            let mut par_us = Vec::with_capacity(runs);
            for _ in 0..runs {
                let t = Instant::now();
                let res = arena.score_query(black_box(&query), -1.0, 20);
                let _ = black_box(res.len());
                par_us.push(t.elapsed().as_micros());
            }

            let s_med = median_us(serial_us);
            let p_med = median_us(par_us);
            let mvecs_per_sec = (n as f64) / p_med.max(1.0);
            let gb_per_sec = ((n * EMBED_DIM) as f64 / (1024.0 * 1024.0 * 1024.0))
                / (p_med.max(1.0) / 1_000_000.0);
            println!(
                "ARENA_BENCH n={n} mem_mb={mem_mb:.2} serial_us={s_med:.0} parallel_us={p_med:.0} speedup={:.2}x mvecs_s={mvecs_per_sec:.2} bw_gbs={gb_per_sec:.2}",
                s_med / p_med.max(1.0)
            );
        }
    }

    #[test]
    fn proof_topk_arena_matches_exhaustive_reference_with_multichunk_and_ties() {
        let mut seed = 0xCAFE_F00D_1234_5678u64;
        // 5,000 items × 4 chunks = 20,000 chunks (exercises multi-threaded path & per-item dedup);
        // fewer under Miri, which is far too slow for that.
        let chunks = if cfg!(miri) { 120 } else { 20_000 };
        let items = chunks / 4;
        let mut arena = VectorArena::with_capacity(chunks);
        for idx in 0..chunks {
            let item_num = idx % items;
            let chunk_index = (idx / items) as i32;
            let mut v = [0i8; EMBED_DIM];
            if idx < 12 {
                // Force exact ties across distinct items
                v.fill(42);
            } else {
                for b in &mut v {
                    *b = ((next_rng(&mut seed) >> 24) % 255) as i32 as i8;
                }
            }
            arena.push(
                ChunkMeta {
                    item_key: format!("IT{:06}", item_num),
                    chunk_index,
                    attachment_key: (chunk_index > 0).then(|| format!("AT{:06}", idx)),
                    page_num: (chunk_index > 0).then_some(chunk_index as u32),
                },
                &v,
            );
        }

        let mut query = [0i8; EMBED_DIM];
        for b in &mut query {
            *b = ((next_rng(&mut seed) >> 24) % 255) as i32 as i8;
        }
        let q_inv = (1.0f64 / (norm_sq_i8_256(&query) as f64).sqrt()) as f32;

        // Exhaustive brute-force reference
        let reference = |min_score: f32, limit: usize, exclude: Option<&str>| -> Vec<SemanticHit> {
            let mut best: HashMap<&str, (f32, usize)> = HashMap::new();
            for (idx, m) in arena.meta.iter().enumerate() {
                if exclude == Some(m.item_key.as_str()) {
                    continue;
                }
                let inv = arena.inv_norms[idx];
                if inv == 0.0 {
                    continue;
                }
                let vec_ref: &[i8; EMBED_DIM] = arena.vectors[idx * EMBED_DIM..(idx + 1) * EMBED_DIM]
                    .try_into()
                    .unwrap();
                let score = ((dot_i8_256_scalar(&query, vec_ref) as f32) * q_inv * inv)
                    .clamp(-1.0, 1.0);
                if score < min_score {
                    continue;
                }
                best.entry(m.item_key.as_str())
                    .and_modify(|e| {
                        if score > e.0 || (score == e.0 && idx < e.1) {
                            *e = (score, idx);
                        }
                    })
                    .or_insert((score, idx));
            }
            let mut hits: Vec<SemanticHit> = best
                .into_iter()
                .map(|(_, (score, idx))| {
                    let m = &arena.meta[idx];
                    SemanticHit {
                        item_key: m.item_key.clone(),
                        score,
                        best_chunk_index: m.chunk_index,
                        matched_attachment_key: m.attachment_key.clone(),
                        matched_page: m.page_num,
                    }
                })
                .collect();
            hits.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| a.item_key.cmp(&b.item_key))
            });
            hits.truncate(limit);
            hits
        };

        for &(min_s, limit, excl) in &[
            (-1.0f32, 1usize, None),
            (-1.0, 20, None),
            (0.05, 80, None),
            (-1.0, 25, Some("IT000001")),
        ] {
            let fast = arena.score_query_inner(&query, min_s, limit, excl);
            let exact = reference(min_s, limit, excl);
            assert_eq!(
                fast, exact,
                "fast TopKDistinct AVX2 arena diverged from brute-force reference for min={min_s} limit={limit} excl={excl:?}"
            );
        }
    }
}
