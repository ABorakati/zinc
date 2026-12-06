# Vendored GPUI crates

`gpui/`, `gpui_windows/` and `gpui_linux/` are the crates.io releases `gpui-unofficial` 1.30.2,
`gpui-windows-gpui-unofficial` 1.30.2 and `gpui-linux-gpui-unofficial` 1.30.2, used through
`[patch.crates-io]` in `gpui-rs/Cargo.toml`. The first commit that adds them changes nothing.
Examples, tests and benches were left out of `gpui/` to keep the copy small.

Zinc's changes are marked `Zinc:` in comments. They fix right-to-left text
(Arabic, Hebrew and other right-to-left scripts) and are ported from the GPUIX
fork's Zed patches (`patches/zed/0005`, `0008` and the Windows part of `0009`),
which came from Quiet.md (https://github.com/s1dashu/quiet-md, MIT).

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

## Not carried

GPUIX 0006 (wrap right-to-left text in reading order), 0007 (right-align
right-to-left paragraphs) and the GPUI part of 0009 (`TextStyle::text_direction`)
are not carried. The note editor does these itself on stock GPUI
(`zn-ui-richtext`: `bidi::row_starts`, right alignment for right-to-left
blocks, and direction marks). 0003 and 0004 are not right-to-left fixes; the
note editor works around them too.

## Updating

To move to a newer GPUI release, copy the new crates.io sources over these
folders, then re-apply the `Zinc:` changes.
