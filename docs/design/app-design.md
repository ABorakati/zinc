# Zinc App Design Guide

This document defines the visual language, design tokens, interaction states, and shared components for the Zinc desktop and browser application (`gpui-rs/`). The project website has its own specification in `DESIGN.md` at the repository root; this guide governs the application itself.

Every visual value in the app comes from `ThemeTokens` and `GlassTokens` in `gpui-rs/crates/zn-ui-theme/`. New UI code must read these tokens rather than hardcoding colours, font names, or corner radii.

---

## 1. Colours

Zinc's default palette is **Quiet Paper**: warm neutral paper surfaces with crisp ink typography, a muted blue primary accent, and a teal journal highlight.

### Base Surface & Ink Tokens (`BasePalette::Paper`)

| Token | Light | Dark | Role |
| --- | --- | --- | --- |
| `canvas` | `#F7F6F3` | `#141413` | Outer window background behind workspace pane cards |
| `topbar` | `#F1EFEA` | `#1A1917` | Top chrome strip and tab bar background |
| `background` | `#FFFFFF` | `#1E1D1B` | Primary pane card surface, inputs, active tab fills |
| `card` | `#FBFAF8` | `#1A1917` | Secondary card and elevated section surface |
| `muted` | `#F4F2EE` | `#272623` | Recessed surfaces: search wells, segmented tracks, code blocks |
| `popover` | `#FFFFFF` | `#242320` | Floating menus, tooltips, pickers, dialogs |
| `foreground` | `#23221F` | `#EDEBE6` | Primary ink (titles, body text, active icons) |
| `secondary_foreground` | `#3B3934` | `#E4E1DA` | Secondary labels and badge text |
| `muted_foreground` | `#6B675F` | `#A29E94` | Captions, metadata, placeholders, resting chrome icons |
| `border` | `#E4E1DA` | `#35332F` | Standard 1 px borders on cards, popovers, dividers |
| `border_soft` | `#ECE9E3` | `#2C2A27` | Subtle hairlines between list rows and sections |
| `input` | `#D2CEC5` | `#47443E` | Interactive field and outline-button resting border |
| `secondary` / `accent` | `#F1EFEA` | `#2A2926` | Subtle tinted buttons and neutral highlight fills |

### Accent, Semantic & Status Tokens (`BasePalette::Paper`, `ColorSchemeId::Paper`)

| Token | Light | Dark | Role |
| --- | --- | --- | --- |
| `primary` | `#2B5FA8` | `#7BA3E6` | Primary actions, active toggles, links, selected states |
| `ring` | `#2B5FA8` | `#7BA3E6` | Keyboard focus ring (`:focus-visible`) and active input border |
| `primary_foreground` | `#FFFFFF` | `#0E121C` | Text and icons on `primary` fills |
| `primary_soft` | `#EEF3FA` | `#1D2431` | Subtle accent background tint (8–10% mix) |
| `primary_tint` | `#E3ECF9` | `#243350` | Stronger accent pill/chip fill (15–18% mix) |
| `primary_line` | `#C9D7EC` | `#35507E` | Accent border on tinted chips and callouts (30–32% mix) |
| `primary_deep` | `#1D467F` | `#A9C4F0` | High-contrast accent ink for text on tinted backgrounds |
| `header_tint` | `#F6F8FC` | `#1B212D` | Tinted item-pane header and section-header fill |
| `journal` | `#1F7A62` | `#55C2A0` | Publication/journal names (`JournalColorStyle::Teal`) |
| `destructive` / `_foreground` | `#C6352E` / `#FCFCFC` | `#E56B60` / `#1A0F0E` | Destructive actions (delete, empty trash) |
| `success` / `_foreground` | `#E7F6EC` / `#1F6B3B` | `#1B3B28` / `#74D498` | Success banners and badges |
| `warning` / `_foreground` | `#FAF2D8` / `#805B10` | `#3D3219` / `#E8C76A` | Warning banners and conflict notices |
| `error` / `_foreground` | `#FBE9E8` / `#B32A24` | `#3E1D1B` / `#F0877E` | Error banners and validation messages |
| `orange` | `#D9622B` | `#D9622B` | PDF attachment accent; use `open_pill_fg` for text on orange pills |
| `amber` | `#F59E0B` | `#F59E0B` | Star/favorite and highlight indicators |
| `switch_off` | Derived | Derived | Resting switch track (`mix_hsla(muted_foreground, 0.8, card)`) |

### Palettes, Accents & Contrast Rules

- **Base palettes (`BasePalette`)**: `Paper` (Quiet Paper, default), `Slate` (Cool Slate), `Sepia` (Warm Sepia), `RosePine` (Rosé Pine Dawn / Main), and `Oled` (True Black).
- **Accent schemes (`ColorSchemeId`)**: `Paper`, `Blue`, `Teal`, `Violet`, `Rose`, `Amber`, `Graphite`, and `Custom` hex.
- **Automatic contrast enforcement**:
  - Custom and scheme accents pass through `ensure_contrast(..., 4.5)` against all 6 opaque surfaces (`background`, `card`, `canvas`, `topbar`, `muted`, `popover`) so links and active labels always meet WCAG AA text contrast (4.5:1).
  - `primary_foreground` automatically chooses `#FFFFFF` or `#0E121C` based on higher contrast ratio.
  - `open_pill_fg` is computed with `ensure_contrast(..., 4.5)` against the orange pill hover fill.
  - `ContrastLevel::High` strengthens `border`, `border_soft`, `input` (enforced to >= 3.0:1 UI-component contrast), `muted_foreground`, `primary_line`, and glass borders.
- **Surface customization**:
  - `CardSurfaceStyle`: `Quiet` (default), `Outlined`, `Elevated` via `theme.card_surface_bg()` / `theme.card_surface_border(selected)`.
  - `SectionHeaderStyle`: `Neutral` (default) or `Tinted` via `theme.section_header_bg()` / `theme.section_header_border()`.
  - `ItemHeaderStyle`: `Tinted` (default), `Neutral`, or `Transparent` via `theme.item_header_bg()`.
- **Neutral glass layer (`GlassTokens`)**:
  - Glass panels, pointer hover spotlights, and pressed-button shadows are strictly neutral (warm grey, white, or black) and never take an accent tint.
  - Floating popovers and pickers use `theme.floating_surface_alpha()` (`0.91` light, `0.88` dark).
- **Helpers**: Use `with_alpha(color, alpha)`, `mix_hsla(a, t, b)`, `theme.adapt_accent(color)`, and `theme.tinted_pill(accent)` instead of inventing ad-hoc RGBA literals.

---

## 2. Typography

### Font Stacks

All primary UI fonts are bundled in `gpui-rs/assets/` so desktop and `wasm32` render identically without missing system fonts.

| Token | Choices / Default | Role |
| --- | --- | --- |
| `font_sans` | `Inter` (default), `Manrope`, `IBM Plex Sans`, `Source Sans 3`, or OS system font (`Segoe UI` / `.AppleSystemUIFont` / `DejaVu Sans`; falls back to `Inter` on `wasm32`) | UI chrome, labels, controls, table rows, metadata |
| `font_title` / `font_card_title` | `Manrope` (default), `MatchUi`, `Source Serif 4`, `Inter`, `IBM Plex Sans` | Item card titles, pane headers, dialog headings |
| `font_mono` | `Cascadia Mono` (Windows), `SF Mono` (macOS), `DejaVu Sans Mono` (Linux), `monospace` (`wasm32`) | Citation keys, DOIs, ISBNs, code blocks, source editors |

### Type Scale & Text-Size Scaling

The user chooses a base text size in Settings (default `13.0` px, up to `20.0` px). `ThemeTokens` exposes:

- `theme.scale = (base_size / 13.0).clamp(0.85, 20.0 / 13.0)` — multiply font sizes by `theme.scale`.
- `theme.fixed_height(base)` — returns `base * (self.scale / 1.2).max(1.0)`. Use this on every fixed-height single-line button, badge, pill, or row that holds text so labels never clip at 18 px or 20 px text size.
- `theme.sp(v)` — returns `px(v * self.scale)` for text-proportional spacing.

| Role | Base size (`13 px` default) | Weight | Usage |
| --- | --- | --- | --- |
| Dialog / panel heading | `15–16 px * scale` | `SEMIBOLD` (600) | Modal titles, empty-state titles |
| Item title (header) | `15–16 px * scale` | `SEMIBOLD` (600) | Selected item header (`font_title`) |
| Note body (`RichTheme`) | `(base_size + 2.0) * scale` | `NORMAL` (400) | Note editor body (`1.5x` line height) |
| Primary UI / card title | `13 px * scale` | `MEDIUM` / `SEMIBOLD` | Item cards, list rows, settings labels |
| Controls & buttons | `12.5 px * scale` | `MEDIUM` (primary) / `NORMAL` | `button()`, toolbar buttons, tabs |
| Secondary metadata | `11.5–12 px * scale` | `NORMAL` (400) | Authors, dates, URLs, descriptions |
| Badges, chips & section caps | `10.5–11 px * scale` | `MEDIUM` / `SEMIBOLD` | `count_badge()`, tag chips, micro labels |

### Bidirectional (RTL) Support

Use `zn_ui_theme::bidi` (`base_dir`, `block_dir`, `block_align`, `field_direction`, `bidi_isolate`) for user-authored text (item titles, abstracts, notes, table cells) so Arabic, Hebrew, and mixed-script strings align and punctuate cleanly. Code and LaTeX blocks always force `Dir::Ltr`.

---

## 3. Spacing & Layout

Zinc uses a **4 px base rhythm** with compact 2 px / 3 px micro-gaps inside dense toolbars and chips.

| Area | Typical values | Notes |
| --- | --- | --- |
| Workspace pane gutter | `6–8 px` | Space between pane cards (`canvas` shows through) |
| Pane card padding | `12–16 px` | Standard internal horizontal/vertical inset |
| Dialog / modal padding | `16–24 px` | Generous outer inset; `8–12 px` footer button gap |
| Control gaps | `4–8 px` | `4–6 px` icon-to-label gap; `6–8 px` between sibling controls |
| Control heights | `20–24 px` compact, `28–30 px` standard, `32–36 px` toolbar/search | Wrap text-bearing heights in `theme.fixed_height(...)` |
| Minimum shrink rule | `.min_w_0()` / `.min_h_0()` | Always set on flex children that truncate text or scroll |

---

## 4. Corner Radii

Corner rounding is controlled globally by **Settings → Appearance → Corner style** (`CornerStyle`), which maps to five semantic tokens on `ThemeTokens` plus full-pill rounding:

| Token | `Rounded` (default) | `Subtle` | `Sharp` | Semantic role |
| --- | --- | --- | --- | --- |
| `theme.radius_sm` | `4.0 px` | `2.5 px` | `1.0 px` | Micro elements: checkboxes, tags/chips, search tokens, inline badges, tiny icon buttons (`<= 24 px`), miniature PDF tiles, inline field editors, note toolbar buttons, block selection rings |
| `theme.radius_md` | `7.0 px` | `4.0 px` | `1.5 px` | Standard interactive controls & sub-cards: `button()`, `icon_button()`, `ZnTextInput`, toolbar buttons & search boxes, list/sidebar/menu rows, compact cards, preview strips, code blocks, segmented control tracks |
| `theme.radius_lg` | `10.0 px` | `6.0 px` | `2.0 px` | Elevated & grouped containers: item list cards, dialogs, popovers, dropdown menus, floating overlays, large preview stages, banners, editorial note blocks |
| `theme.radius_panel` | `14.0 px` | `8.0 px` | `2.0 px` | Top-level workspace pane cards (`card_surface()`, `glass_panel()`), workspace split containers, empty-state hero cards |
| `theme.radius_panel_inner()` | `13.0 px` | `7.0 px` | `1.0 px` | Edge-flush fills, tinted headers, or drag-and-drop outlines painted inside a 1 px bordered pane card: `(radius_panel - 1.0).max(0.0)` |
| `.rounded_full()` | Pill / circle | Pill / circle | Pill / circle | Geometrically round elements regardless of corner style: toggle switch tracks and thumbs, radio indicators, unread/status dots, avatars, `count_badge()`, scroll thumbs, pill badges, vertical quote rules |

### Radius Rules (Required for All UI Code)

1. **Never hardcode literal pixel radii** (`.rounded(px(6.))`, `.rounded_t(px(14.))`, `.rounded(px(999.))`) or GPUI's static Tailwind shortcuts (`.rounded_sm()`, `.rounded_md()`, `.rounded_lg()`, `.rounded_xl()`). Always pick one of the 5 tokens above or `.rounded_full()`.
2. **Derive inner panel curves dynamically**: GPUI clips to rectangles, so any child that paints a fill or drop outline flush with a pane card's top or bottom edge **must** use `px(theme.radius_panel_inner())` — never the static `CARD_INNER_RADIUS` constant (which only matches `Rounded`) and never `theme.radius_panel` (which bleeds behind the 1 px border).
3. **Nested controls step down one level**: An inner pill inside a `radius_md` segmented track uses `radius_sm`; an inner segment inside a `radius_lg` switcher uses `radius_md`.
4. **Micro skeleton bars**: Clamp to `theme.radius_sm.min((height_px * 0.5).max(1.0))` (as in `zn_ui_theme::skeleton::bar_radius`) so bars stay proportional while still becoming crisp in `Sharp` mode.
5. **Plugin canvas geometry exception**: Explicit radii supplied by a plugin in a `CanvasOp::Rect` drawing command represent plugin geometry, not app chrome, and keep their requested value.
6. **Note editor (`zn-ui-richtext`)**: `RichTheme::from_tokens` carries `radius_sm` and `radius_md` from `ThemeTokens` so note code blocks, unsupported-block callouts, and selection overlays track Corner style.

---

## 5. Elevation & Shadows

| Helper | Purpose |
| --- | --- |
| `theme.card_shadow()` | Top-level workspace pane cards (`card_surface()`, `glass_panel()`). Drops the 1 px spread ring (cards draw a real 1 px border so curved corners stay crisp without double-line artifacts) and drops the wide 32 px blur (which bled as a square halo behind rounded top corners). |
| `theme.raised_shadow()` | Floating popovers, menus, and modal dialogs that do not sit flush in the pane grid. |
| `theme.sm_shadow()` | Active segmented-control tabs, toggle switch thumbs, compact tooltips, thumbnails. |
| `theme.pill_shadow()` | Selected sidebar tree items (`pill_drop_shadow` + neutral `glass.ring_shadows()`). |
| `theme.primary_shadow()` | Primary CTA buttons (`ButtonVariant::Primary`). |
| `theme.selected_card_shadow()` | Selected library cards when elevated ring feedback is needed. |

---

## 6. Interactive States & Accessibility

### Visual States

- **Hover**: Neutral translucent wash (`with_alpha(theme.foreground, 0.05..0.06)` for ghost controls, `theme.muted` for outline buttons, `theme.glass.row_hover` for rows). List and sidebar rows also layer `glow_layer` / `sidebar_glow_layer` for subtle pointer-following feedback when **Settings > Appearance > Pointer glow** is on (off by default, because each pointer movement redraws the pane; automatically suppressed during active scrolling via `SCROLL_ACTIVITY_SUPPRESS_MS`).
- **Pressed / Active**: Use `zn_ui_theme::pressable(el, theme, hover_bg, has_fill)` on buttons so hover glow, pressed darkening (`pressed_shade`), and inset shadow (`pressed_inset`) stay uniform (`PRESS_OFFSET = 0.0` keeps toolbars flush).
- **Selected**: Library cards use `theme.card_surface_border(true)` (`glass.row_selected_ring`) plus `glass.row_selected` / `primary_soft`; sidebar rows use `pill_shadow()`. Always reserve a transparent 1 px resting border where a selected border appears so selection never shifts layout by 1 px.
- **Keyboard Focus (`:focus-visible`)**: Every interactive control uses `focus_ring_shadows(theme)` — a crisp 2 px `theme.ring` spread shadow with zero blur, shown only on keyboard focus via `.focus_visible(move |s| s.shadow(ring))`.
- **Disabled**: Reduce contrast/opacity and omit `.cursor_pointer()` and click handlers; keep labels readable.
- **Drag & Drop**: Drop targets inside pane cards paint `with_alpha(theme.primary, 0.10)` fill with a 2 px `theme.primary` border and `rounded_b(px(theme.radius_panel_inner()))` (or `rounded(px(theme.radius_panel))` on outer slots).

### Keyboard & Screen Reader Contract

- **Shared primitives are accessible by default**:
  - `button()` sets `.tab_index(0)`, `.role(Role::Button)`, `.aria_label(label)`, and `:focus-visible`.
  - `icon_button()` sets `.tab_index(0)`, `.role(Role::Button)`, `.aria_label(default_icon_label(icon_name))` (override with a more specific `.aria_label(...)` when context adds meaning), and `:focus-visible`.
  - `toggle_switch()` sets `.tab_index(0)`, `.role(Role::Switch)`, `.aria_toggled(Toggled::True | False)`, and `:focus-visible`; callers must attach `.aria_label(...)`.
  - `list_checkbox()` sets `.tab_index(0)`, `.role(Role::CheckBox)`, `.aria_toggled(True | False | Mixed)`, and `:focus-visible`.
  - `ZnTextInput` exposes `Role::TextInput`, `aria_label`, and `aria_placeholder`.
- **Keyboard shortcuts**:
  - `Tab` / `Shift+Tab` (checked via `is_tab_key`) moves focus between controls; modal dialogs trap focus inside the dialog and support `Enter` to confirm and `Escape` to cancel.
  - `F6` cycles between workspace panes.
  - `Menu` or `Shift+F10` (checked via `is_context_menu_key`) opens context menus on list rows, sidebar items, and tabs.
- **Dynamic content**: Give list containers `Role::List` / `Role::Table` with `aria_label`, rows `Role::ListItem` / `Role::Row` with selected state, dialogs `Role::Dialog`, and transient notifications toast/status semantics.

---

## 7. Core Shared Components (`zn-ui-theme`)

Reach for these primitives before building custom styled divs:

| Primitive | Module | Description |
| --- | --- | --- |
| `card_surface(theme)` | `primitives` | Top-level raised pane card: `radius_panel`, 1 px `border`, `background`, `card_shadow()`. |
| `glass_panel(theme)` | `glass` | Translucent glass pane card: `radius_panel` outer, `radius_panel_inner()` inner fill over neutral backdrop gradient, `card_shadow()`. |
| `button(id, label, icon, variant, height, theme)` | `primitives` | Quiet Paper button (`Primary`, `Outline`, `Ghost`, `Danger`), `radius_md`, `fixed_height`, `pressable`, keyboard + AccessKit ready. |
| `icon_button(id, icon, box_px, icon_px, active, accent, theme)` | `primitives` | Square icon toggle/action button, `radius_md`, `pressable`, default accessible label. |
| `toggle_switch(id, checked, theme)` | `primitives` | 36x20 px pill switch (`rounded_full`), `Role::Switch`, `:focus-visible`. |
| `list_checkbox(id, checked, indeterminate, theme)` | `primitives` | 16x16 px checkbox, `radius_sm`, tri-state `Toggled`, `:focus-visible`. |
| `ZnTextInput` | `text_input` | Single-line or multiline input with RTL/IME support, `radius_md` when bordered, `primary` focus border. |
| `count_badge(n, theme)` | `primitives` | Comma-formatted pill counter (`rounded_full`, `fixed_height(18.)`). |
| `divider(theme)` / `v_divider(h, theme)` | `primitives` | 1 px horizontal (`border_soft`) and vertical (`border`) hairlines. |
| `spinner(size_px, color)` | `primitives` | Rotating `loader` SVG (0.9 s period); render only while active. |
| `scroll_thumb_overlay(handle, theme)` | `primitives` | 4 px `rounded_full` overlay thumb for scrollable popovers and nested lists. |
| `skeleton::{bar, bar_full, lines, list_rows, paragraph_block, page_frame}` | `skeleton` | Zero-timer static placeholders deriving radii from `theme.radius_sm` / `theme.radius_md`. |
