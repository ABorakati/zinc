# Vendored GPUI crates

`gpui/`, `gpui_windows/` and `gpui_linux/` are the crates.io releases `gpui-unofficial` 1.32.0,
`gpui-windows-gpui-unofficial` 1.32.0 and `gpui-linux-gpui-unofficial` 1.32.0, used through
`[patch.crates-io]` in `gpui-rs/Cargo.toml`. The first commit that adds them changes nothing.
Examples, tests and benches were left out of `gpui/` to keep the copy small.

The right-to-left changes (Arabic, Hebrew and other right-to-left scripts) are
marked `Zinc:` in comments and are ported from the GPUIX fork's Zed patches
(`patches/zed/0005`, `0008` and the Windows part of `0009`), which came from
Quiet.md (https://github.com/s1dashu/quiet-md, MIT). Every other change is
under [Other changes](#other-changes); several of those have no `Zinc:` comment.

## `gpui_windows/src/direct_write.rs`

- **Glyph order (GPUIX 0005).** DirectWrite lists a right-to-left run's glyphs
  in reading order and advances them leftwards, so Arabic came out reversed with
  broken joining forms and Hebrew came out reversed. Right-to-left runs are now
  placed left to right and returned in visual order, as on macOS and Linux.
- **Paragraph direction (GPUIX 0005 and 0009).** A line whose first strong
  character is right to left reads right to left, so neutral characters and
  embedded Latin words sit where macOS puts them. A U+200E or U+200F mark at
  the start of a line forces its direction; the note editor uses this for
  paragraphs with an explicit direction.
- The upstream caret test no longer includes Hebrew strings, because their
  carets do not advance in byte order. `right_to_left_runs_in_visual_order`
  covers them instead. These tests run only on Windows.

## `gpui/src/text_system/line.rs`

- **Decorations (GPUIX 0008).** `paint_line` and `paint_line_background` look a
  glyph's style run up again from the start when its byte index runs backwards.
  Right-to-left glyphs come in visual order, so the forward-only lookup painted
  a coloured, underlined, struck-through or highlighted Arabic or Hebrew span
  with the previous span's style. This affects every platform.

## `gpui_linux/src/linux/wayland/scroll.rs` & `client.rs`

- **1:1 touchpad deltas & `AxisSource` buffering.** Upstream `gpui_linux` multiplies Wayland
  continuous touchpad deltas by `3.0` and drops `wl_pointer::Event::Axis` if `axis_source` is
  still `Wheel` before `Frame`. Zinc buffers `Axis`, `AxisSource` and `AxisStop` until `Frame`
  and uses `1.0` scale for logical surface pixels.
- **`TouchPhase` lifecycle & kinetic momentum.** Wayland `libinput` leaves kinetic scrolling to
  the client after `wl_pointer::Event::AxisStop`. Zinc tracks finger velocity, emits
  `TouchPhase::Started`/`Moved`/`Ended` (matching macOS AppKit and Windows DirectManipulation
  so `zn-ui-theme/src/overscroll.rs` rubber-bands cleanly), and drives a frame-rate-independent
  `calloop` exponential-friction glide cancelled on finger touch-down, click, pointer leave,
  or modifier changes.

## `gpui_linux/src/linux/wayland/window.rs`

- **Window size after `resize`.** The new window geometry is sent with the first buffer of the
  new size. Upstream sends it with the last buffer of the old size, and Sway then keeps showing
  the window at its old size with the bottom cut off.

## Other changes

"Why" is taken from the commit named and from the code's comments. "Upstream"
says whether the change looks suitable for Zed's GPUI; none has been sent.
The workspace does not run the vendored crates' own tests (they are not members),
so where no Zinc test is named the check is by hand, on the system named.

### `gpui/`

| File | What | Why (commit) | How to test | Upstream |
| --- | --- | --- | --- | --- |
| `src/text_system/line.rs` | `paint_line` and `paint_line_background` return early when the whole line is above or below the content mask. | Reading view scroll speed (`09b702ec`). | Scroll a long reading view; no line may vanish at the top or bottom edge. | Yes. |
| `src/text_system.rs` | `add_fonts` keeps fonts already resolved directly and bumps `font_generation` only when a missing or fallback entry is dropped. | Loading a font lazily no longer reshapes every window's text (`ded1193c`, `1cdc09af`). | Unit test `add_fonts_retains_direct_entries_and_only_bumps_generation_when_needed`. By hand: pick another reading font. | Yes. |
| `src/elements/text.rs` | `InteractiveText::on_right_click`; a redraw on mouse move only when the range or the cursor shape under the pointer changes. | Right-click link previews, hover cards (`537bbe26`). | `zn-ui-tests` `reader_link_preview`. | Yes, as two changes. |
| `src/window/a11y.rs`, `a11y/debug.rs`, `src/window.rs` | Accessibility tree pushes are skipped when unchanged and limited to one per 80 ms unless focus changes. The debug copy of the tree is off in release builds. | Screen reader traffic froze scrolling (`c69cbf71`). | Unit tests `platform_push_*` and `debug_recording_can_be_disabled_without_capturing_tree`. By hand: scroll with a screen reader on. | Yes. |
| `src/app/test_context.rs`, `src/window.rs` | `VisualTestContext::draw` also prepaints and paints deferred draws. | Tests could not see dropdowns once they floated (`3aebb4f5`). | The dropdown and context menu tests of `zn-ui-tests`. | Yes. |
| `Cargo.toml` | Examples and tests removed; `icu_segmenter` asks for 2.2.0, not 2.3.0. | Vendoring and the 1.32.0 upgrade (`6da8efea`, `55aa154f`). | `cargo metadata --locked`. | No. |

`Cargo.toml.orig` in the three GPUI folders is left over from 1.30.2. Cargo does
not read it.

### `gpui_linux/`

| File | What | Why (commit) | How to test | Upstream |
| --- | --- | --- | --- | --- |
| `src/linux/platform.rs` | `SCROLL_LINES` is 5, not 3. | Faster wheel scrolling on Wayland and X11 (`2d5dabea`). | Turn a mouse wheel over the item list. | No: a matter of taste. |
| `src/linux/wayland/window.rs` | A layer surface leaves a stretched axis to the compositor, keeps what it asked for, and resizes only on `Configure`. | Sidebar drags on Wayland kept a fixed surface (`cee2f4af`). | Unit tests in `layer_size_tests`. By hand: drag the citation sidebar's edge under Sway. | Yes. |

### `gpui_windows/`

| File | What | Why (commit) | How to test | Upstream |
| --- | --- | --- | --- | --- |
| `src/direct_write.rs` | The system font collection is read without checking for updates, a missing family is cached, and `add_fonts` with nothing to add only forgets those misses. | Font service rescans delayed startup by 100 to 380 ms and stalled drawing (`81ba08aa`, `ded1193c`). | Windows: the unit tests next to the change; time startup. | Partly: a font installed while the app runs is no longer found. |
| `src/directx_atlas.rs` | Up to 8 emptied atlas pages are kept and reused. | Creating textures while painting stalled scrolling (`ded1193c`). | Windows: unit test `test_empty_page_is_pooled_and_reused`. | Yes. |
| `src/platform.rs`, `src/window.rs`, `src/events.rs` | The vsync thread sleeps until a window needs a frame. | Idle CPU wakeups (`1cdc09af`). | Windows: an idle window uses no CPU; animations and resizing still draw. | Yes, after wider testing. |
| `src/platform.rs`, `src/window.rs` | Small and big window icons are loaded and set before the window is shown. | Blank taskbar icon (`13a34bf3`). | `zn-gpui-app` `tests/app_icon_regression.rs`; look at the Windows taskbar. | Yes. |
| `src/window.rs` | `zoom` restores a maximized window. | The custom title bar button only maximized (`4afcbbec`). | Windows: press maximize twice. | Yes. |
| `src/events.rs`, `src/window.rs` | Mouse tracking is re-armed between title bar and content, and hover is kept while the pointer stays on the window. | Tab hover flickered (`c1a9d981`). | Windows: move between the title bar and the tabs. | Yes. |
| `src/events.rs` | Losing mouse capture sends a mouse-up with click count 0; a caption button press is recorded before the input handler runs. A slow frame (50 ms or more) is logged. | Drags and pressed states stayed stuck (`c1a9d981` and later fixes). | Windows: Alt+Tab while dragging. | Yes, without the log line. |
| `src/direct_manipulation.rs`, `src/events.rs` | The fingers lifting reports `TouchPhase::Ended` before momentum; frames are polled for as long as a contact, gesture or reset needs them. | Elastic overscroll, and touchpad gestures lost when vsync idled (`fa819530`, `1cdc09af`, `6c1fe1ce`). | Windows touchpad: scroll past the end of a list, then scroll again at once. | Yes. |
| `build.rs`, `src/prebuilt_shaders_bytes.rs` | A release build without `fxc.exe` uses checked-in compiled shaders. | Cross-compiling Windows builds on Linux (`b1ba1911`). | The `windows-portable` cargo-xwin build. Regenerate the file when `shaders.hlsl` changes. | No: a generated file in the tree. |

## Not carried

GPUIX 0006 (wrap right-to-left text in reading order), 0007 (right-align
right-to-left paragraphs) and the GPUI part of 0009 (`TextStyle::text_direction`)
are not carried. The note editor does these itself on stock GPUI
(`zn-ui-richtext`: `bidi::row_starts`, right alignment for right-to-left
blocks, and direction marks). 0003 and 0004 are not right-to-left fixes; the
note editor works around them too.

## Updating

To move to a newer GPUI release, copy the new crates.io sources over these
folders, then re-apply the changes listed above.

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

Two further changes (`e68d69c1`):

- **`vello` (`src/lib.rs`, `Cargo.toml`).** The `util` module of surface and
  device helpers is left out and `wgpu/default` is off, because Zinc's reader
  owns its device. `vello_shaders` is taken from the folder next to it. Test:
  build `zn-ui-reader` and open a PDF. Upstream: no.
- **`vello_shaders/build.rs`.** Finds the shaders from the crate being built
  when the script runs, not when it was compiled, so checkouts that share a
  target directory do not read each other's shaders. Test: build two checkouts
  into one target directory. Upstream: yes.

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
