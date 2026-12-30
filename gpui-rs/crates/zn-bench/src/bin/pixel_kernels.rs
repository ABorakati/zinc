//! Standalone microbenchmark comparing baseline scalar implementations vs the current
//! optimized/SIMD `recolor_rgba_to_bgra` and `crop_figure_from_bgra` kernels. It also draws the
//! demo article on the processor and on the graphics card.
//!
//! Run with:
//!   `cargo run --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-pixel-bench`

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zn_ui_reader::gpu_render::{
    allow_pdf_gpu, gpu_adapter_summary, is_pdf_gpu_ready, prewarm_pdf_gpu_renderer,
    set_pdf_gpu_enabled,
};
use zn_ui_reader::pdf_engine::{
    NormalizedRect, PageAppearance, crop_figure_from_bgra, rasterize_page_bgra,
    recolor_rgba_to_bgra,
};

fn baseline_recolor_rgba_to_bgra(buf: &mut [u8], appearance: PageAppearance) {
    match appearance {
        PageAppearance::Normal => {
            for px in buf.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }
        }
        PageAppearance::Dark => {
            const INV_AMOUNT: f32 = 0.92;
            for px in buf.chunks_exact_mut(4) {
                let r0 = px[0] as f32 / 255.0;
                let g0 = px[1] as f32 / 255.0;
                let b0 = px[2] as f32 / 255.0;
                let r = INV_AMOUNT * (1.0 - r0) + (1.0 - INV_AMOUNT) * r0;
                let g = INV_AMOUNT * (1.0 - g0) + (1.0 - INV_AMOUNT) * g0;
                let b = INV_AMOUNT * (1.0 - b0) + (1.0 - INV_AMOUNT) * b0;
                let or = (-0.574 * r + 1.430 * g + 0.144 * b).clamp(0.0, 1.0);
                let og = (0.426 * r + 0.430 * g + 0.144 * b).clamp(0.0, 1.0);
                let ob = (0.426 * r + 1.430 * g - 0.856 * b).clamp(0.0, 1.0);
                px[0] = (ob * 255.0 + 0.5) as u8;
                px[1] = (og * 255.0 + 0.5) as u8;
                px[2] = (or * 255.0 + 0.5) as u8;
                px[3] = 255;
            }
        }
        PageAppearance::Sepia => {
            const SR: f32 = 244.0 / 255.0;
            const SG: f32 = 236.0 / 255.0;
            const SB: f32 = 216.0 / 255.0;
            for px in buf.chunks_exact_mut(4) {
                let r = (px[0] as f32 * SR + 0.5) as u8;
                let g = (px[1] as f32 * SG + 0.5) as u8;
                let b = (px[2] as f32 * SB + 0.5) as u8;
                px[0] = b;
                px[1] = g;
                px[2] = r;
                px[3] = 255;
            }
        }
    }
}

fn baseline_crop_figure_scan(
    w: u32,
    h: u32,
    bgra: &[u8],
    rect: NormalizedRect,
) -> Option<(u32, u32, Vec<u8>)> {
    let rx0 = ((rect.x.clamp(0.0, 1.0) * w as f32).floor() as u32).min(w.saturating_sub(1));
    let ry0 = ((rect.y.clamp(0.0, 1.0) * h as f32).floor() as u32).min(h.saturating_sub(1));
    let rx1 = (((rect.x + rect.w.max(0.01)).clamp(rect.x, 1.0) * w as f32).ceil() as u32)
        .clamp(rx0 + 1, w);
    let ry1 = (((rect.y + rect.h.max(0.01)).clamp(rect.y, 1.0) * h as f32).ceil() as u32)
        .clamp(ry0 + 1, h);

    let (bg_b, bg_g, bg_r) = (255u8, 255u8, 255u8);
    const DIFF_THR: u8 = 12;
    let mut min_x = rx1;
    let mut min_y = ry1;
    let mut max_x = rx0;
    let mut max_y = ry0;
    let mut found_content = false;

    for y in ry0..ry1 {
        let row_base = (y as usize) * (w as usize);
        for x in rx0..rx1 {
            let off = (row_base + (x as usize)) * 4;
            if bgra[off + 3] <= 10 {
                continue;
            }
            if bgra[off].abs_diff(bg_b) > DIFF_THR
                || bgra[off + 1].abs_diff(bg_g) > DIFF_THR
                || bgra[off + 2].abs_diff(bg_r) > DIFF_THR
            {
                if !found_content {
                    min_x = x;
                    max_x = x;
                    min_y = y;
                    max_y = y;
                    found_content = true;
                } else {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
    }

    let (px0, py0, px1, py1) = if found_content {
        let pad = ((w.min(h) as f32) * 0.014).round().clamp(6.0, 24.0) as u32;
        let x0 = min_x.saturating_sub(pad).max(rx0);
        let y0 = min_y.saturating_sub(pad).max(ry0);
        let x1 = max_x.saturating_add(1).saturating_add(pad).min(rx1);
        let y1 = max_y.saturating_add(1).saturating_add(pad).min(ry1);
        (x0, y0, x1.max(x0 + 1), y1.max(y0 + 1))
    } else {
        (rx0, ry0, rx1, ry1)
    };

    let cw = px1 - px0;
    let ch = py1 - py0;
    let mut cropped = vec![0u8; (cw as usize) * (ch as usize) * 4];
    let row_bytes = (cw as usize) * 4;
    for row in 0..ch {
        let src_off = (((py0 + row) as usize) * (w as usize) + (px0 as usize)) * 4;
        let dst_off = (row as usize) * row_bytes;
        cropped[dst_off..dst_off + row_bytes]
            .copy_from_slice(&bgra[src_off..src_off + row_bytes]);
    }
    Some((cw, ch, cropped))
}

fn bench_p50_ms(iters: usize, mut f: impl FnMut()) -> f64 {
    f(); // warmup
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        times.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    times[times.len() / 2]
}

fn make_page_buffer(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![255u8; (w as usize) * (h as usize) * 4];
    // Synthetic figure block occupying the inner 60% x 50% with varied RGB ink.
    let x0 = w / 5;
    let x1 = w - w / 5;
    let y0 = h / 4;
    let y1 = h - h / 4;
    for y in y0..y1 {
        let row = (y as usize) * (w as usize);
        for x in x0..x1 {
            let off = (row + x as usize) * 4;
            buf[off] = ((x * 7 + y * 3) & 0xFF) as u8;
            buf[off + 1] = ((x * 5 + y * 11) & 0xFF) as u8;
            buf[off + 2] = ((x * 13 + y * 2) & 0xFF) as u8;
            buf[off + 3] = 255;
        }
    }
    buf
}

/// Draw all pages of the demo article on the processor and on the graphics card, and print the time
/// per page: the median of `runs`, and the range.
fn bench_demo_article(runs: usize) {
    let bytes = Arc::new(include_bytes!("../../../../assets/demo-article.pdf").to_vec());
    allow_pdf_gpu();
    prewarm_pdf_gpu_renderer();
    let started = Instant::now();
    while !is_pdf_gpu_ready() && started.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let gpu = gpu_adapter_summary();
    println!("demo article, time per page; graphics card: {}", gpu.as_deref().unwrap_or("none"));
    for scale in [0.85, 2.0] {
        for on_gpu in [false, true] {
            if on_gpu && gpu.is_none() {
                continue;
            }
            set_pdf_gpu_enabled(on_gpu);
            let mut size = (0, 0);
            let mut times: Vec<f64> = (0..=runs)
                .map(|_| {
                    let mut pages = 0;
                    let t0 = Instant::now();
                    while let Some((w, h, bgra)) =
                        rasterize_page_bgra(&bytes, pages, scale, 0, PageAppearance::Normal)
                    {
                        size = (w, h);
                        black_box(bgra.len());
                        pages += 1;
                    }
                    t0.elapsed().as_secs_f64() * 1000.0 / pages as f64
                })
                .skip(1) // warmup
                .collect();
            times.sort_by(f64::total_cmp);
            println!(
                "  {:>4}x{:<4} on the {}: {:7.1} ms ({:.1} to {:.1})",
                size.0,
                size.1,
                if on_gpu { "graphics card" } else { "processor    " },
                times[runs / 2],
                times[0],
                times[runs - 1],
            );
        }
    }
    set_pdf_gpu_enabled(true);
}

fn main() {
    let iters = 15usize;
    let (w, h) = (1224u32, 1584u32); // 2x HiDPI US Letter (~1.94 Mpx, 7.75 MiB)
    let src = make_page_buffer(w, h);
    let mut work = src.clone();

    println!(
        "zinc-pixel-bench: {w}x{h} ({:.2} Mpx, {:.2} MiB), {iters} iters p50",
        (w as f64 * h as f64) / 1e6,
        (src.len() as f64) / (1024.0 * 1024.0)
    );

    for appearance in [
        PageAppearance::Normal,
        PageAppearance::Dark,
        PageAppearance::Sepia,
    ] {
        work.copy_from_slice(&src);
        let before = bench_p50_ms(iters, || {
            baseline_recolor_rgba_to_bgra(black_box(&mut work), appearance);
            black_box(work[0]);
        });
        work.copy_from_slice(&src);
        let after = bench_p50_ms(iters, || {
            recolor_rgba_to_bgra(black_box(&mut work), appearance);
            black_box(work[0]);
        });
        println!(
            "  recolor_rgba_to_bgra ({:<6}): before={before:7.3} ms  after={after:7.3} ms  speedup={:.2}x",
            appearance.label(),
            before / after.max(1e-6)
        );
    }

    let rect = NormalizedRect {
        x: 0.05,
        y: 0.10,
        w: 0.90,
        h: 0.80,
    };
    let crop_before = bench_p50_ms(iters, || {
        let out = baseline_crop_figure_scan(w, h, black_box(&src), rect).expect("baseline crop");
        black_box(out.2.len());
    });
    let crop_after = bench_p50_ms(iters, || {
        let out = crop_figure_from_bgra(w, h, black_box(&src), rect).expect("crop");
        black_box(out.size(0));
    });
    println!(
        "  crop_figure_from_bgra        : before={crop_before:7.3} ms  after={crop_after:7.3} ms  speedup={:.2}x",
        crop_before / crop_after.max(1e-6)
    );
    bench_demo_article(5);
}
