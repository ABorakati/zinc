# Vendored GPUI crates

`gpui/`, `gpui_linux/`, `gpui_windows/`, `gpui_d3d11/` and `gpui_wgpu/` are the crates.io
releases `gpui`, `gpui_platform_linux`, `gpui_platform_windows`, `gpui_renderer_d3d11` and
`gpui_renderer_wgpu` 0.3.0 (GPUI 2.3, published by zed-industries/gpui from `v0.3.0`, commit
`531fd5df`), used through `[patch.crates-io]` in `gpui-rs/Cargo.toml`. The commit that adds them
changes nothing. `examples/`, `tests/`, `benches/` and `Cargo.lock` are left out to keep the
copy small; the manifests are unchanged.

To run these crates' tests, add the folder to the workspace `members` for the run and pass
`--features test-support`. The `gpui` tests also need upstream's `examples/` and the IBM Plex
Sans and Lilex fonts under `gpui-rs/assets/fonts/`.

One upstream test is changed: `text_is_measured_again_when_fonts_are_added` (`src/taffy.rs`)
added an empty list and expected every layout to be dropped. Zinc's `add_fonts` drops them
only when some family was missing, so the test now adds the family its text asks for. The two
tests after it cover a missing family (measured again and painted with the new font) and a
found one (left alone). The generation is one for the whole app, so when any family was
missing, all text is measured again.

The right-to-left changes (Arabic, Hebrew and other right-to-left scripts) are
marked `Zinc:` in comments and are ported from the GPUIX fork's Zed patches
(`patches/zed/0008` and the Windows part of `0009`), which came from
Quiet.md (https://github.com/s1dashu/quiet-md, MIT). Every other change is
under [Other changes](#other-changes); several of those have no `Zinc:` comment.

## `gpui_windows/src/direct_write.rs`

- **Paragraph direction (GPUIX 0009).** A line whose first strong character is
  right to left reads right to left, so neutral characters and embedded Latin
  words sit where macOS puts them. A U+200E or U+200F mark at the start of a
  line forces its direction; the note editor uses this for paragraphs with an
  explicit direction. `right_to_left_runs_in_visual_order` covers it, and one
  case of upstream's `rtl_runs_are_laid_out_in_visual_order` expects it. These
  tests run only on Windows.
- GPUIX 0005 (the glyph order of right-to-left runs) is upstream since 0.3.0.

## `gpui/src/text_system/line.rs` & `line_layout.rs`

- **Decorations (GPUIX 0008).** `paint_line` and `paint_line_background` look a
  glyph's style run up again from the start when its byte index runs backwards.
  Right-to-left glyphs come in visual order, so the forward-only lookup painted
  a coloured, underlined, struck-through or highlighted Arabic or Hebrew span
  with the previous span's style. This affects every platform.
- **Multi-line right-to-left wrapping.** Upstream `compute_wrap_boundaries`
  wraps shaped visual glyphs left-to-right and `paint_line` paints wrapped
  chunks top-to-bottom. Because an RTL paragraph is shaped in visual order with
  its logical end at `x = 0` and its logical start at `x = layout.width`, any
  wrapped Arabic or Hebrew paragraph rendered upside-down (last line on top,
  first line at the bottom). `is_rtl_visual_layout` detects RTL visual order by
  comparing the mean visual x-position of the first logical half against the
  second half (immune to RLI/PDI edge isolates and kerning offsets), wraps RTL
  lines from the right edge leftward so the first line holds the logical start,
  and paints wrapped RTL chunks bottom-to-top with right alignment (when default
  `TextAlign::Left` was given). LTR and single-line text take the original path
  unchanged. Covered by `test_wrap_boundaries_rtl_paragraph_keeps_logical_start_on_right`.

## `gpui_wgpu/src/wgpu_context.rs` & `wgpu_renderer.rs`

- **One setup of graphics at a time.** Zinc opens further connections to the graphics card on
  other threads (PDF pages, text recognition, search). The Vulkan loader crashes when that
  happens while a window makes its swapchain. Both hold the lock of `crates/zn-gpu-lock`, which
  explains it. Debug builds do not name graphics objects unless `WGPU_DEBUG=1` is set.

## `gpui_linux/src/linux/x11/client.rs` & `window.rs`

- **A held key is marked as held (`is_held`).** X11 repeats the press of a held key and, unless
  asked not to, sends a release before each. Zinc asks for repeats without releases, and keeps
  the keys that are down. Without it, a held Delete key emptied the list.
- **A keyboard grab is not a loss of focus.** X11 sends `FocusOut` (mode `Grab`) when another program, or
  a shortcut that works everywhere, grabs the keyboard. Upstream marks the window inactive then. Zinc
  ignores it, so that the Citation Manager knows that it was called from Zinc.
- **Frames at the rate of the screen that shows the window (`ScreenRefresh`).** Upstream takes the rate of the
  first screen once, so a window on a 120 Hz screen next to a 60 Hz one drew 60 frames a second. Covered by
  `a_window_follows_the_rate_of_the_screen_that_shows_most_of_it`.
- **Root-space window bounds and multi-window focus on reparenting WMs.** Upstream overwrote
  `state.bounds.origin` with parent-relative coordinates from non-synthetic `ConfigureNotify`
  events (e.g. `(1, 22)` under Openbox), shifted new windows right by `+ 2` px in `create_window`,
  and let a late `FocusOut` or pointer-only focus event clear `keyboard_focused_window` / IME for
  another window. Zinc translates non-synthetic `ConfigureNotify` / `ReparentNotify` origins to
  root coordinates, ignores hidden/minimized origin changes, drops the `+ 2` x offset, ignores
  `NotifyDetail::POINTER` focus events, and clears global focus/IME on `FocusOut` only if that
  window still holds focus. Covered by `configure_updates_origin_on_move_and_top_left_resize_and_ignores_hidden_moves`.

## `gpui_wgpu/src/cosmic_text_system.rs`

- **Right-to-left punctuation and space run grouping (`compute_run_spans`).** Upstream
  `compute_run_spans` assigns every ASCII/primary-covered codepoint (spaces, `.`, `…`, `(`, `)`)
  back to the primary font (`Inter`) even inside an Arabic or Hebrew fallback run (`Noto Sans
  Arabic` / `Noto Sans Hebrew`). When `cosmic-text` shapes those split font spans, neutral
  punctuation shifts across RTL word boundaries (`"بحث…"` or `"(واحد في كل سطر)."`). Zinc keeps
  `Inter` as the primary font for Latin text and numbers, and groups Unicode `Common`/`Inherited`
  non-digit graphemes between or beside RTL script letters into that RTL fallback's span
  (using the UAX #9 paragraph direction at line edges and RTL/LTR boundaries). Runs without RTL
  script characters take the original fast path unchanged, so English and CJK shaping are
  unaffected. Covered by unit tests `run_spans_arabic_*`, `run_spans_hebrew_*`, and
  `run_spans_english_sentence_with_one_arabic_word_*`. Windows (`DirectWrite`) and macOS
  (`CoreText`) perform native paragraph-level bidi and font fallback without `compute_run_spans`
  and were checked by code inspection only (not tested live on Windows or macOS).

## `gpui_linux/src/linux/x11/window.rs`

- **Windows open where they were asked to.** Upstream does not put the requested position in
  `WM_NORMAL_HINTS`, so window managers place every window themselves and a saved position is lost.

## `gpui_linux/src/linux/wayland/scroll.rs` & `client.rs`

- **Touchpad scroll scale & `AxisSource` buffering.** Upstream `gpui_linux` multiplies Wayland
  continuous touchpad deltas by `3.0` and drops `wl_pointer::Event::Axis` if `axis_source` is
  still `Wheel` before `Frame`. Zinc buffers `Axis`, `AxisSource` and `AxisStop` until `Frame`
  and scales them by `gpui::touchpad_scroll_scale()` (`src/interactive.rs`): 4 as in Firefox,
  and the user can change it. The glide after a flick starts at the page's speed, so it grows with
  the scale: a slower start would brake the page as the fingers lift.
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
so where no Zinc test is named the check is by hand, on the system named. To run the tests, see above.

### `gpui/`

| File | What | Why (commit) | How to test | Upstream |
| --- | --- | --- | --- | --- |
| `src/app.rs`, `src/window.rs` | `App::observe_input` runs a callback before input or an action is handled in any window. | The freeze monitor has to notice that somebody uses Zinc, in every window. | `zn-gpui-app` `input_from_any_window_ends_the_rest`. | No: only Zinc needs it. |
| `src/elements/div.rs`, `src/window.rs` | `click_timing(ClickTiming::Press)` runs the `on_click` listeners of an element when the left button goes down. The default is still the release, also for a double click, a click with a modifier key, a tap, and a press on something inside that can be clicked or dragged. | Selecting items and sidebar entries feels faster. | `zn-ui-tests` `press_clicks`. | Maybe: opt-in, but a matter of taste. |
| `src/window.rs` | A file dragged in from another program counts as pointer input, like a mouse move. | After a key press, nothing counts as under the pointer until the mouse moves over the window, so dropped files were ignored. | `zn-ui-tests` `files_can_be_dropped_after_a_key_press`. | Yes. |
| `src/window.rs` | `paint_drop_shadows` paints a shadow with a spread but no blur and no offset as a border around the element, not as a filled shape under it. | A focus ring filled every control without a background, such as the search box. | Unit test `test_a_sharp_spread_shadow_is_a_ring_around_the_element`. By hand: press Tab until the tools button beside the search box has the focus; its icon must stay visible. | Yes: it is what CSS does. |
| `src/text_system/line.rs` | `paint_line` and `paint_line_background` return early when the whole line is above or below the content mask. | Reading view scroll speed (`09b702ec`). | Scroll a long reading view; no line may vanish at the top or bottom edge. | Yes. |
| `src/text_system.rs` | `add_fonts` keeps fonts already resolved directly and bumps `font_generation` only when a missing or fallback entry is dropped. | Loading a font lazily no longer reshapes every window's text (`ded1193c`, `1cdc09af`). It also bumps when nothing is cached yet. | Unit test `add_fonts_retains_direct_entries_and_only_bumps_generation_when_needed`. By hand: pick another reading font. | Yes. |
| `src/elements/text.rs`, `src/text_system/line_wrapper.rs` | Latin text that is much wider than its place is cut off without shaping all of it first (`is_clearly_wider`). | Every title that scrolls into the list was shaped twice. | Unit test `only_latin_text_far_over_the_width_is_clearly_wider`. | Yes. |
| `src/elements/text.rs` | `InteractiveText::on_right_click`; a redraw on mouse move only when the range or the cursor shape under the pointer changes. | Right-click link previews, hover cards (`537bbe26`). | `zn-ui-tests` `reader_link_preview`. | Yes, as two changes. |
| `src/window.rs` | The platform window reports its bounds to the accessibility adapter when the adapter is set up and whenever the bounds change. Upstream never calls `a11y_update_window_bounds`. | AT-SPI placed the window at (-1,-1) with no size, so tools refused to click anything. | X11: move, resize and maximize the window; its accessibility bounds follow. Wayland, Windows and macOS do nothing in that call. | Yes. |
| `src/platform.rs`, `src/queue.rs` | `on_worker_idle` sets what a thread of the background executor does when it runs out of work; `pop_timeout` waits for work for a limited time. | See `src/linux/dispatcher.rs` below. | See there. | Maybe: only useful with an allocator that keeps memory per thread. |
| `src/window/a11y.rs`, `a11y/debug.rs`, `src/window.rs` | Accessibility tree pushes are skipped when unchanged and limited to one per 80 ms unless focus changes. The debug copy of the tree is off in release builds. | Screen reader traffic froze scrolling (`c69cbf71`). | Unit tests `platform_push_*` and `debug_recording_can_be_disabled_without_capturing_tree`. By hand: scroll with a screen reader on. | Yes. |
| `src/app/test_context.rs`, `src/platform/test/window.rs` | `VisualTestContext::simulate_accessibility_action` asks for an action on a node, as a screen reader does. | Tests could connect a screen reader but not click through it. | `zn-ui-tests` `list_accessibility`. | Yes. |
| `src/app/test_context.rs`, `src/window.rs` | `VisualTestContext::draw` also prepaints and paints deferred draws. | Tests could not see dropdowns once they floated (`3aebb4f5`). | The dropdown and context menu tests of `zn-ui-tests`. | Yes. |

### `gpui_linux/`

| File | What | Why (commit) | How to test | Upstream |
| --- | --- | --- | --- | --- |
| `Cargo.toml` | `oo7` is 0.6, not 0.7. | 0.7 adds a second `zbus` and `ashpd` to the build, and the keyring code needs nothing from it. | `cargo tree -d`; by hand on Linux: a saved password is still read. | No. |
| `src/linux/wayland/client.rs` | Key and modifier events are ignored while the keyboard has no keymap. | A keyboard that connects with `KeymapFormat::NoKeymap` crashed the app. | Under Sway, connect a virtual keyboard (`zwp_virtual_keyboard_v1`) that sends no keymap; Zinc keeps running. | Yes. |
| `src/linux/platform.rs` | `SCROLL_LINES` is 5, not 3. | Faster wheel scrolling on Wayland and X11 (`2d5dabea`). | Turn a mouse wheel over the item list. | No: a matter of taste. |
| `src/linux/dispatcher.rs` | A worker thread that had no work for a second calls `gpui::worker_is_idle`. | These threads never end, and the allocator keeps the freed memory of each until it works again: tens of megabytes after drawing PDF pages. | Browse papers with PDFs and wait two seconds; the anonymous memory in `/proc/<pid>/smaps_rollup` falls. | See `gpui/src/platform.rs`. |
| `src/linux/wayland/window.rs` | A layer surface leaves a stretched axis to the compositor, keeps what it asked for, and resizes only on `Configure`. | Sidebar drags on Wayland kept a fixed surface (`cee2f4af`). | Unit tests in `layer_size_tests`. By hand: drag the citation sidebar's edge under Sway. | Yes. |

### `gpui_windows/`

| File | What | Why (commit) | How to test | Upstream |
| --- | --- | --- | --- | --- |
| `src/direct_write.rs` | The system font collection is read without checking for updates, a missing family is cached, and `add_fonts` with nothing to add only forgets those misses. | Font service rescans delayed startup by 100 to 380 ms and stalled drawing (`81ba08aa`, `ded1193c`). | Windows: the unit tests next to the change; time startup. | Partly: a font installed while the app runs is no longer found. |
| `gpui_d3d11/src/directx_atlas.rs` | Up to 8 emptied atlas pages are kept and reused. | Creating textures while painting stalled scrolling (`ded1193c`). | Windows: unit test `test_empty_page_is_pooled_and_reused`. | Yes. |
| `src/platform.rs`, `src/window.rs`, `src/events.rs` | The vsync thread sleeps until a window needs a frame. | Idle CPU wakeups (`1cdc09af`). | Windows: an idle window uses no CPU; animations and resizing still draw. | Yes, after wider testing. |
| `src/platform.rs`, `src/window.rs` | Small and big window icons are loaded and set before the window is shown. | Blank taskbar icon (`13a34bf3`). | `zn-gpui-app` `tests/app_icon_regression.rs`; look at the Windows taskbar. | Yes. |
| `src/window.rs`, `gpui/src/platform.rs`, `gpui/src/window.rs` | A window that opens maximized is maximized before it is first shown (`WindowParams::maximized`). Upstream maximizes it afterwards. | The first frame had the restored size and left a white strip at the right and bottom edges. | Windows: close Zinc maximized and open it again; the window never shows at the smaller size. | Yes. |
| `src/events.rs`, `src/window.rs` | A changed size is drawn inside `WM_SIZE`, except while the user drags (`in_size_move_loop`). | Resizing empties the swap chain, and Windows starts its maximize animation when the message returns. | Windows: maximize and restore; the content is there from the first moment. | Yes. |
| `src/window.rs` | `zoom` restores a maximized window. | The custom title bar button only maximized (`4afcbbec`). | Windows: press maximize twice. | Yes. |
| `src/events.rs`, `src/window.rs` | Mouse tracking is re-armed between title bar and content, and hover is kept while the pointer stays on the window. | Tab hover flickered (`c1a9d981`). | Windows: move between the title bar and the tabs. | Yes. |
| `src/events.rs` | Losing mouse capture sends a mouse-up with click count 0; a caption button press is recorded before the input handler runs. A slow frame (50 ms or more) is logged. | Drags and pressed states stayed stuck (`c1a9d981` and later fixes). | Windows: Alt+Tab while dragging. | Yes, without the log line. |
| `src/direct_manipulation.rs`, `src/events.rs` | The fingers lifting reports `TouchPhase::Ended` before momentum; frames are polled for as long as a contact, gesture or reset needs them. | Elastic overscroll, and touchpad gestures lost when vsync idled (`fa819530`, `1cdc09af`, `6c1fe1ce`). | Windows touchpad: scroll past the end of a list, then scroll again at once. | Yes. |
| `gpui_d3d11/build.rs`, `prebuilt_shaders/` | A build without `fxc.exe` uses the checked-in `.cso` files. | Cross-compiling Windows builds on Linux (`b1ba1911`). | The `windows-portable` cargo-xwin build. Rebuild the files when `shaders.hlsl` changes. | No: generated files in the tree. |

## Not carried

GPUIX 0006 (wrap right-to-left text in reading order), 0007 (right-align
right-to-left paragraphs) and the GPUI part of 0009 (`TextStyle::text_direction`)
are not carried. The note editor does these itself
(`zn-ui-richtext`: `bidi::row_starts`, right alignment for right-to-left
blocks, and direction marks). 0003 and 0004 are not right-to-left fixes; the
note editor works around them too.

## Updating

To move to a newer GPUI release, copy the new crates.io sources over these folders in one
commit, then re-apply the changes listed above.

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
- **`src/lib.rs` & others (`OutlineGlyph::style`).** Say whether the font of a
  glyph is bold or italic, by its data, its descriptor or its name (also the
  names that TeX, URW and publishers use), for headings set in the size of the
  text.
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

# Vendored Citationberg 0.6.1

`citationberg/` (`0.6.1`) is the crates.io release (MIT OR Apache-2.0, Typst)
patched through `[patch.crates-io]` in both `gpui-rs/Cargo.toml` and
`core/native/Cargo.toml`.

- **`Cargo.toml` (`quick-xml`).** Bumps `quick-xml` from `0.38.1` to `0.41`
  (matching upstream `typst/citationberg#44`) to clear `RUSTSEC-2026-0194` and
  `RUSTSEC-2026-0195` without upgrading `hayagriva` past `0.9.1`. Zero source
  files are changed.

## Dropping

Remove `gpui-rs/third_party/citationberg/`, the `[patch.crates-io]` entries in
`gpui-rs/Cargo.toml` and `core/native/Cargo.toml`, and `"citationberg"` from
`scripts/third-party-licenses.ts` once crates.io has a `citationberg` release
with `quick-xml >= 0.41` (see `typst/citationberg#49`) and a compatible
`hayagriva` release.

---

# Vendored AccessKit for macOS 0.26.3

`accesskit_macos/` is the crates.io release `0.26.3` (MIT OR Apache-2.0, AccessKit), patched through
`[patch.crates-io]` in `gpui-rs/Cargo.toml`. It connects GPUI's windows to VoiceOver and other
accessibility programs. `CHANGELOG.md`, `Cargo.lock` and `Cargo.toml.orig` are left out.

- **`src/subclass.rs`.** This is the file of `accesskit_macos` `0.27.2`, except that a view
  which AppKit already observes gets no VoiceOver support instead of a panic (GPUI shows a window first). AccessKit swaps the
  class of a window's view, and AppKit does the same when it watches the view (key-value observing).
  When a window closed, `0.26.3` put the old class back; AppKit then found its observer missing and aborted
  Zinc. `0.27.2` keeps the class if AppKit has swapped it too.
- **`LICENSE-MIT` and `LICENSE.chromium`** come from the AccessKit repository (tag
  `accesskit_macos-v0.26.3`). The sources name them, but the crates.io release leaves them out.

Test: `zn-gpui-app` `tests/mac_window_close.rs` (macOS).

## Dropping

Remove `gpui-rs/third_party/accesskit_macos/`, its line in `gpui-rs/Cargo.toml` and its name in
`scripts/third-party-licenses.ts` once GPUI uses `accesskit_macos` `0.27.2` or newer. Raise `accesskit`
and `accesskit_macos` in `gpui-rs/crates/zn-gpui-app/Cargo.toml` to GPUI's versions at the same time:
the test uses them, and would otherwise test `0.26.3`.
