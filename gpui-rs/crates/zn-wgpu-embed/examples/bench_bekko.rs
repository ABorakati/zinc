//! Benchmark & cross-backend parity harness for `zn-wgpu-embed`.
//!
//! Usage:
//!   cargo run --manifest-path gpui-rs/Cargo.toml -p zn-wgpu-embed --example bench_bekko -- <model_dir> [--cpu-only]

use std::path::PathBuf;
use std::time::Instant;

use zn_wgpu_embed::{BEKKO_EMBED_DIM, WgpuEmbedderConfig, WgpuTextEmbedder};

fn cosine_f32(a: &[f32; BEKKO_EMBED_DIM], b: &[f32; BEKKO_EMBED_DIM]) -> f64 {
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += f64::from(x) * f64::from(y);
        na += f64::from(x) * f64::from(x);
        nb += f64::from(y) * f64::from(y);
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

fn make_batch(batch: usize, seq_len: usize) -> (Vec<Vec<i64>>, Vec<Vec<i64>>) {
    let mut ids = Vec::with_capacity(batch);
    let mut mask = Vec::with_capacity(batch);
    for b in 0..batch {
        let mut row = Vec::with_capacity(seq_len);
        row.push(2); // BOS
        for s in 1..seq_len.saturating_sub(1) {
            row.push(100 + ((b * 97 + s * 31) % 50_000) as i64);
        }
        if seq_len > 1 {
            row.push(1); // EOS
        }
        ids.push(row);
        mask.push(vec![1i64; seq_len]);
    }
    (ids, mask)
}

fn bench_case(
    embedder: &mut WgpuTextEmbedder,
    label: &str,
    batch: usize,
    seq_len: usize,
    iters: usize,
) -> (f64, f64, [f32; BEKKO_EMBED_DIM]) {
    let (ids, mask) = make_batch(batch, seq_len);
    // Warmup (also sizes grow-only scratch buffers)
    let first = embedder
        .embed_tokens_batch_f32(&ids, &mask)
        .expect("warmup forward");

    let mut samples_ms = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let _ = embedder
            .embed_tokens_batch_f32(&ids, &mask)
            .expect("bench forward");
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let median = samples_ms[samples_ms.len() / 2];
    let p95 = samples_ms[(samples_ms.len() * 95 / 100).min(samples_ms.len() - 1)];
    let docs_per_sec = (batch as f64) / (median / 1000.0);
    println!(
        "  {label:<18} batch={batch:<2} seq={seq_len:<3} median={median:7.2} ms  p95={p95:7.2} ms  throughput={docs_per_sec:7.1} docs/s"
    );
    (median, p95, first[0])
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("zinc-bekko-wgpu-cache"));
    let cpu_only = args.iter().any(|a| a == "--cpu-only");
    let gpu_only = args.iter().any(|a| a == "--gpu-only");
    let dump_ref_path = args
        .windows(2)
        .find(|w| w[0] == "--dump-i8")
        .map(|w| PathBuf::from(&w[1]));

    let weights = dir.join("model.safetensors");
    let config = dir.join("config.json");
    assert!(
        weights.is_file(),
        "missing model.safetensors in {}",
        dir.display()
    );

    let cfg_path = config
        .is_file()
        .then(|| config.to_string_lossy().into_owned());

    let mut gpu_vec = None;
    if !cpu_only {
        let t0 = Instant::now();
        let mut gpu = WgpuTextEmbedder::load(&WgpuEmbedderConfig {
            model_path: weights.to_string_lossy().into_owned(),
            config_path: cfg_path.clone(),
            dims: BEKKO_EMBED_DIM,
            use_gpu: true,
        })
        .expect("load GPU embedder");
        let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "=== GPU: {} (is_gpu={}, load={load_ms:.1} ms) ===",
            gpu.provider(),
            gpu.is_gpu()
        );
        let (_, _, v0) = bench_case(&mut gpu, "single_query_16", 1, 16, 20);
        bench_case(&mut gpu, "single_query_64", 1, 64, 20);
        bench_case(&mut gpu, "batch16_seq64", 16, 64, 10);
        bench_case(&mut gpu, "batch16_seq128", 16, 128, 10);
        if let Some(ref dump_path) = dump_ref_path {
            let (ids, mask) = make_batch(1, 16);
            let i8_vec = gpu
                .embed_tokens_batch(&ids, &mask)
                .expect("i8 embed")[0];
            let json = serde_json::json!({
                "f32": v0.to_vec(),
                "i8": i8_vec.to_vec(),
            });
            std::fs::write(dump_path, serde_json::to_vec(&json).unwrap()).unwrap();
        }
        gpu_vec = Some(v0);
    }

    if !gpu_only {
        let t0 = Instant::now();
        let mut cpu = WgpuTextEmbedder::load(&WgpuEmbedderConfig {
            model_path: weights.to_string_lossy().into_owned(),
            config_path: cfg_path,
            dims: BEKKO_EMBED_DIM,
            use_gpu: false,
        })
        .expect("load CPU embedder");
        let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!("=== CPU: {} (load={load_ms:.1} ms) ===", cpu.provider());
        bench_case(&mut cpu, "single_query_12", 1, 12, 20);
        let (_, _, cpu_v0) = bench_case(&mut cpu, "single_query_16", 1, 16, 10);
        bench_case(&mut cpu, "single_query_64", 1, 64, 5);
        bench_case(&mut cpu, "batch16_seq64", 16, 64, 3);
        bench_case(&mut cpu, "batch16_seq128", 16, 128, 2);

        // 200 abstracts in app-sized batches of 16 (12x16 + 8), realistic ~160-token academic abstracts.
        for &seq in &[128usize, 160usize] {
            let (b16_ids, b16_mask) = make_batch(16, seq);
            let (b8_ids, b8_mask) = make_batch(8, seq);
            let t_200 = Instant::now();
            for _ in 0..12 {
                let _ = cpu
                    .embed_tokens_batch(&b16_ids, &b16_mask)
                    .expect("batch16 forward");
            }
            let _ = cpu
                .embed_tokens_batch(&b8_ids, &b8_mask)
                .expect("batch8 forward");
            let total_s = t_200.elapsed().as_secs_f64();
            let ms_per_doc = (total_s * 1000.0) / 200.0;
            println!(
                "  200_abstracts_s{seq:<3} total={total_s:6.2}s  ms_per_abstract={ms_per_doc:6.2} ms  (12k est={:.1} min)",
                ms_per_doc * 12_000.0 / 60_000.0
            );
        }

        if let Some(gv) = gpu_vec {
            println!("PARITY_GPU_VS_CPU_COSINE={:.7}", cosine_f32(&gv, &cpu_v0));
        }
    }
}
