# Vendored GPUI crates

`gpui/`, `gpui_linux/`, `gpui_windows/` and `gpui_d3d11/` are the crates.io releases
`gpui`, `gpui_platform_linux`, `gpui_platform_windows` and `gpui_renderer_d3d11` 0.3.0
(GPUI 2.3, published by zed-industries/gpui from `v0.3.0`, commit `531fd5df`), used through
`[patch.crates-io]` in `gpui-rs/Cargo.toml`. The first commit that adds them changes nothing.
`examples/`, `tests/`, `benches/` and `Cargo.lock` are left out to keep the copy small; the
manifests are unchanged.

To run these crates' tests, add the folder to the workspace `members` for the run and pass
`--features test-support`. The `gpui` tests also need upstream's `examples/` and the IBM Plex
Sans and Lilex fonts under `gpui-rs/assets/fonts/`. One upstream test,
`text_is_measured_again_when_fonts_are_added`, fails on purpose: it expects `add_fonts` to drop
all layouts, which Zinc's `add_fonts` change does not do.

Zinc's changes are marked `Zinc:` in comments or listed here. The right-to-left changes are
ported from the GPUIX fork's Zed patches (`patches/zed/0008` and the Windows part of `0009`),
which came from Quiet.md (https://github.com/s1dashu/quiet-md, MIT).

## `gpui`

- **`InteractiveText::on_right_click` (`src/elements/text.rs`).** Right-clicks on clickable
  ranges, and a repaint only when the hovered range or the cursor shape changes.
- **Decorations (GPUIX 0008, `src/text_system/line.rs`).** `paint_line` and
  `paint_line_background` look a glyph's style run up again from the start when its byte index
  runs backwards. Right-to-left glyphs come in visual order, so the forward-only lookup painted
  a coloured, underlined, struck-through or highlighted Arabic or Hebrew span with the previous
  span's style.
- **Off-screen lines (`src/text_system/line.rs`).** Lines wholly outside the content mask are
  not painted.
- **`add_fonts` (`src/text_system.rs`).** Keeps fonts that resolved directly, and bumps the font
  generation only when a missing or fallback entry is dropped (or nothing was resolved yet).
- **Deferred draws in `test_context` (`src/app/test_context.rs`, `src/window.rs`).**
- **Accessibility throttle (`src/window.rs`, `src/window/a11y.rs`, `a11y/debug.rs`).** Non-focus
  tree pushes are at least 80 ms apart, and release builds keep no debug copy of the tree.

## `gpui_windows`

- **Paragraph direction (GPUIX 0009, `src/direct_write.rs`).** A line whose first strong
  character is right to left reads right to left, so neutral characters and embedded Latin words
  sit where macOS puts them. A U+200E or U+200F mark at the start of a line forces its
  direction; the note editor uses this for paragraphs with an explicit direction. One case of
  upstream's `rtl_runs_are_laid_out_in_visual_order` expects this. These tests run only on
  Windows. GPUIX 0005 (glyph order of right-to-left runs) is upstream since 0.3.0.
- **Missing fonts (`src/direct_write.rs`).** Misses are cached, without rescanning the system
  font collection.
- **DirectManipulation polling (`src/direct_manipulation.rs`)**, including the lift report that
  lets elastic overscroll spring back.
- **Frame pacing and input (`src/platform.rs`, `window.rs`, `events.rs`).** The vsync thread
  sleeps when no window wants a frame; `WM_CAPTURECHANGED` releases a held button;
  `TME_NONCLIENT` tracking keeps hover across the custom titlebar; big and small window class
  icons; the titlebar maximize button also restores.

## `gpui_d3d11`

- **Atlas free pool (`src/directx_atlas.rs`).** Up to 8 emptied texture pages are reused.
- **`prebuilt_shaders/`.** The `.cso` files for builds on hosts without `fxc.exe`
  (`GPUI_SHADERS_DIR`, set by `scripts/package-fast-portable-win.sh`). They must be rebuilt on
  Windows whenever `src/shaders.hlsl` changes: copy them from this crate's `OUT_DIR`.

## `gpui_linux`

- **1:1 touchpad deltas and momentum (`src/linux/wayland/scroll.rs`, `client.rs`).** Upstream
  multiplies Wayland continuous deltas and drops `wl_pointer::Event::Axis` if the axis source is
  still `Wheel` before `Frame`. Zinc buffers `Axis`, `AxisSource` and `AxisStop` until `Frame`,
  uses a 1.0 scale, emits `TouchPhase::Started`/`Moved`/`Ended`, and drives a `calloop` glide
  cancelled by touch-down, click, pointer leave or modifier changes. `SCROLL_LINES` is 5.
- **Window size after `resize` (`src/linux/wayland/window.rs`).** The new window geometry is
  sent with the first buffer of the new size; Sway otherwise keeps the old size.
- **Layer-shell size requests (same file).** Stretched axes are left to the compositor, and a
  configured size is not sent back as a new request.

## Not carried

GPUIX 0006 (wrap right-to-left text in reading order), 0007 (right-align right-to-left
paragraphs) and the GPUI part of 0009 (`TextStyle::text_direction`) are not carried. The note
editor does these itself (`zn-ui-richtext`: `bidi::row_starts`, right alignment for
right-to-left blocks, and direction marks). 0003 and 0004 are not right-to-left fixes; the note
editor works around them too.

## Updating

To move to a newer GPUI release, copy the new crates.io sources over these folders in one
commit, then re-apply the changes above, one commit each.

---

# Vendored Hayro 0.10 crates

`hayro_jpeg2000/` (`0.6.0`), `hayro_jbig2/` (`0.5.0`), `hayro_cmap/` (`0.1.2`),
`hayro_font/` (`0.6.0`), `hayro_syntax/` (`0.10.0`) and `hayro_interpret/`
(`0.10.0`) are the crates.io releases patched through `[patch.crates-io]` in
both `core/native/Cargo.toml` and `gpui-rs/Cargo.toml`. Every public signature
consumed by unvendored `hayro = "0.10.0"` is preserved unchanged.

Zinc's changes are marked `Zinc:` in comments. They cherry-pick unmerged
safety limits, decompression/allocation bomb guards, CJK text/rendering fixes,
and path-handling fixes audited from `darkline/vendor/hayro-*.patch` and
`craft-libs/vendor/` against Hayro `0.10.0`.

## `hayro_jpeg2000` (`0.6.0`)

- **`src/j2c/codestream.rs` (`num_tiles`).** Reject codestreams declaring more
  than 65,535 tiles (the 16-bit `Isot` limit in ISO/IEC 15444-1 Annex A.4.2)
  with `ValidationError::ImageTooLarge` before tile setup allocations. Adds
  unit test `tile_count_tests::more_tiles_than_a_tile_part_can_number`.

## `hayro_jbig2` (`0.5.0`)

- **`src/lib.rs` (`page_bitmap_area`).** Reject page-refining regions whose
  origin plus dimensions extend past the page bitmap before allocating an
  oversized blank reference. Adds unit test
  `refinement_tests::a_refinement_region_past_the_page`.
- Already merged upstream in `0.5.0` (verified, no patch needed): `i16`
  adaptive template pixel X offsets (`-HDPW`) in `decode/mod.rs` and
  `decode/pattern.rs`, empty height-class stall guard in `decode/symbol.rs`,
  and `MemoryBudget`-bounded bitplane allocation in `gray_scale.rs`.

## `hayro_cmap` (`0.1.2`)

- **`src/bcmap/mod.rs` (`SEGMENT_USECMAP`).** Pass `depth + 1` instead of
  `depth` into `parse::parse_inner` so self-referencing binary CMaps hit the
  16-level nesting limit instead of overflowing the stack.
- **`src/parse.rs` (`#3177`).** Skip malformed `codespacerange`, `cidrange`,
  `cidchar`, `bfchar`, and `bfrange` entries and unresolvable `usecmap`
  references instead of discarding the whole CMap, returning `None` only when
  nothing usable was parsed. Adds unit tests
  `tests::bad_bfchar_entry_is_skipped` and
  `tests::unresolvable_usecmap_is_skipped`.
- Already present in `0.1.2`: public `codespace_ranges()`, `base()`,
  `cid_ranges()`, and `notdef_ranges()` accessors.

## `hayro_font` (`0.6.0`)

- **`src/cid.rs` (`read_code`, `codespace_len`).** When no CID matches, step
  by the CMap's codespace range byte length (falling back through `usecmap`
  bases) so an unmapped multi-byte CJK code cannot desynchronize the rest of
  the byte stream.
- **`src/cid.rs` & `src/program/mod.rs` (embedded reverse `cmap`).** When an
  embedded SFNT Type0 font lacks a code-indexed `/ToUnicode` map, recover
  Unicode from its own `cmap` table (skipping private-use code points and
  preferring unified ideographs over compatibility blocks) before falling back
  to a CID-indexed UCS2 CMap.
- **`src/cid.rs` & `src/program/mod.rs` (`vert`/`vrt2` vertical forms, `#7665`).**
  For non-embedded vertical CJK Type0 fonts, substitute GSUB `vert`/`vrt2`
  single substitutions (capped at 65,536 entries) or Unicode vertical
  presentation forms.
- **`src/true_type.rs` (`read_encoding`).** Use `saturating_add(1)` on
  `/Differences` codes to prevent signed overflow at `i64::MAX`.
- Already present in `0.6.0`: range-based `Widths<T>` (`BTreeMap`) and UCS2
  fallback for embedded fonts.

## `hayro_syntax` (`0.10.0`)

- **`src/lib.rs` (`MAX_DECODED_STREAM_LEN`).** Public 256 MiB hard safety
  ceiling enforced by stream decoders.
- **`src/filter/ascii_85.rs`, `lzw_flate.rs`, `run_length.rs`.** Cap decoded
  output at `MAX_DECODED_STREAM_LEN` across `ASCII85Decode` (including `z`
  4-byte zero runs), `FlateDecode` (both `zlib-rs` `unsafe` and `miniz_oxide`
  pure-Rust paths), `LZWDecode`, and `RunLengthDecode`.
- **`src/filter/ccitt.rs`.** Refuse overflowing `/Columns`, bound known `/Rows`
  and unknown `/Rows 0` decodes by both `MAX_DECODED_STREAM_LEN` and a 2^28
  pixel ceiling, and cap row-buffer growth in `push_row`.
- **`src/filter/jpx.rs`.** Step down `target_resolution` when intermediate JPX
  buffers would exceed `MAX_DECODED_STREAM_LEN`, and tighten `scale()` from
  `bit_per_component > 32` to `> 16` to avoid shift overflow.
- **`src/object/stream.rs`.** Reject filter chains longer than 8 filters.
- **`src/reader.rs` & `src/object/indirect.rs`.** Cap indirect object
  resolution depth at `MAX_OBJECT_RESOLUTION_DEPTH = 64` to prevent stack
  overflow from long non-cyclic chains.
- Already present in `0.10.0`: `skip_blanks_before_eol` (`#3378`) in
  `object/stream.rs`.

## `hayro_interpret` (`0.10.0`)

- **`src/function/type0.rs`.** Bound the derived `Vec<f32>` sample table by
  `hayro_syntax::MAX_DECODED_STREAM_LEN` before decoding the stream, and check
  bit length in `u64`.
- **`src/interpret/mod.rs` (`LineTo`, `CubicTo`, `CubicStartTo`, `CubicEndTo`).**
  After a closed subpath (`re`, ISO 32000-2 Table 59), emit `move_to(last_point)`
  before the next segment so `kurbo::BezPath` starts cleanly at `(x, y)` instead
  of carrying a bare segment after `ClosePath`. (`RectPath` already sets
  `last_point` and `sub_path_start` to `(x, y)` in `0.10.0`.)
- **`src/interpret/mod.rs` (`interpret_annotation`, `appearance_state`).** Skip
  degenerate or non-finite `/BBox` / `/Rect` before dividing, and pick `/AP /N`
  state subdictionary entries deterministically.
- **`src/x_object/image.rs`, `decode/mod.rs`, `decode/mask.rs`, `decode/image.rs`.**
  Enforce a 2^28 image pixel ceiling in `ImageXObject::new`, add
  `bounded_packed_grid`, and use checked arithmetic bounded by
  `MAX_DECODED_STREAM_LEN` in `fix_image_length`, `decode_bilevel_mask_data`,
  `convert_to_rgb`, and `decode_color_key_mask`.
- Already present in `0.10.0`: `MAX_FUNCTION_DEPTH` in `function/mod.rs`,
  `MAX_PROCEDURE_DEPTH` and checked `idiv` in `function/type4.rs`, and
  `MAX_NESTED_INTERPRETATION_DEPTH` checks in `font/type3.rs` and `pattern.rs`.

## Updating

To move to a newer Hayro release, copy the new crates.io sources over these
folders, re-apply the `Zinc:` changes, and verify every `pub` signature against
the unvendored `hayro` crate.

---

# Vendored Vello 0.12 crates

`vello/` (`0.12.1`) and `vello_shaders/` (`0.12.1`) are the crates.io releases
(Apache-2.0 OR MIT, Linebender) patched with `anomalyco/darkline`'s dynamic GPU
work-buffer sizing (`render_to_texture_sized`, `bump_usage`,
`free_pooled_buffers`, `bin_data` underflow guard) and Apple Metal WGSL
intrinsic rewrites, targeting standard crates.io `wgpu = "30.0.0"` on desktop
for hardware-accelerated PDF rendering (`zn-ui-reader::gpu_render`) with
automatic seamless fallback to `vello_cpu`.

---

# Vendored tiny_http 0.12

`tiny_http/` is the crates.io release `tiny_http` 0.12.0 (MIT OR Apache-2.0), patched through
`[patch.crates-io]` in `gpui-rs/Cargo.toml`. Examples, tests and benches were left out. Zinc's
changes are marked `Zinc:` in comments.

- **`Server::stop_accepting` (`src/accept.rs`, `src/lib.rs`).** Upstream can only stop accepting
  by dropping the server, which loses the clients it has accepted and leaves a stray connection in
  the socket's queue. The citation engine hands its sockets to the next process and must do
  neither. From outside, this only worked on Linux: making the socket non-blocking through a
  second handle has no effect on Windows, and accepted connections inherit the flag on Windows and
  macOS, so a request that arrived slowly was dropped.
- **`Server::connections_without_request`.** Tells a server that is ending which clients still
  have to send their request.
- **`accept` errors.** A client that gives up before it is accepted no longer ends the server.
- **Security fixes that upstream does not have.** A request is answered `400` and the connection
  closed when `Transfer-Encoding` is anything but one `chunked`, comes with a `Content-Length`, or
  when `Content-Length` is not one plain number (CVE-2026-66752). Headers with a line break are
  refused (CVE-2026-66753).
- **`Drop`.** Does not connect to the port when nothing accepts from it any more, and does not wait
  longer than one second.
