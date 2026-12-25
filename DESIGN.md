# Valkyr — Design System (`DESIGN.md`)

## Visual Direction (Operate Mode)
**Precision Obsidian & Signal Emerald** — a calm, high-contrast native Windows dark workspace tuned for extended desktop operation. Every surface step is intentional, color carries semantic meaning, and zero decorative chrome competes with controls or system state.

## Palette & Contrast Floor
All body, label, and muted copy meets or exceeds **WCAG AA ≥ 4.5:1** contrast against its host surface. Secondary text on tinted banners is hue-tinted rather than neutral gray.

| Token | RGB | Role |
| --- | --- | --- |
| `bg_app` | `#0B0E13` `(11, 14, 19)` | Primary canvas ground (cool obsidian) |
| `bg_rail` | `#0E1218` `(14, 18, 24)` | Left navigation rail & bottom telemetry bar |
| `bg_surface` | `#141922` `(20, 25, 34)` | Primary elevated section surfaces |
| `bg_surface_2` | `#1B212D` `(27, 33, 45)` | Control tracks, secondary buttons, keycaps |
| `bg_surface_hover` | `#232B3A` `(35, 43, 58)` | Interactive hover fill |
| `bg_seg_active` | `#2A3446` `(42, 52, 70)` | Active segmented control thumb |
| `bg_nav_active` | `#132222` `(19, 34, 34)` | Active sidebar destination tint |
| `border_hairline` | `#222938` `(34, 41, 56)` | Structural dividers and card strokes |
| `border_control` | `#323C4F` `(50, 60, 79)` | Interactive control borders |
| `TEXT_PRIMARY` | `#F2F4F8` `(242, 244, 248)` | Primary headings, labels, active values |
| `TEXT_SECONDARY` | `#AEB8CB` `(174, 184, 203)` | Form labels, descriptions, metadata |
| `TEXT_MUTED` | `#8692A8` `(134, 146, 168)` | Captions, shortcuts, secondary notes (≥ 5.2:1 on surface) |
| `ACCENT` | `#10B981` `(16, 185, 129)` | Primary CTA, ready status, active selection indicator |
| `ACCENT_TINT` | `#0F2A22` `(15, 42, 34)` | Active badge/banner tinted surface |
| `ACCENT_TEXT_SOFT` | `#BFEADB` `(191, 234, 219)` | Secondary copy on emerald-tinted surfaces |
| `SEMANTIC_AMBER` | `#E8A630` `(232, 166, 48)` | In-progress, unsaved changes, pending restart |
| `SEMANTIC_RED` | `#E5484D` `(229, 72, 77)` | Destructive actions (Stop, Delete) and errors |

## Typography
- **UI Proportional**: `Segoe UI` (regular) & `Segoe UI Bold` (weight hierarchy, no faux gradients).
- **Data / Paths / Telemetry**: `Consolas` monospace strictly for numeric telemetry, file paths, versions, console output, and keycap labels — never as decorative prose.
- **Scale**: Page title `20px Bold` · Card heading `15–17px Bold` · Section label `13.5px Bold` · Body & control `12.5px` · Metadata / badges `11–11.5px`.

## Layout, Density & Rhythm
- **Window default**: `1180×780` (min `980×620`) so Instances, Configuration, Keymap Studio, and System Images breathe without awkward mid-card clipping.
- **Left navigation rail**: fixed `220px`, brand header (`Valkyr` + `vX.Y.Z · Android Emulator`), 4 primary destinations (`Instances`, `Keymap Studio`, `Hardware & Engine`, `About`), bottom-pinned utilities (`Install APK...`, runtime readiness, GPU/Vulkan telemetry).
- **No nested cards, no one-sided stripe borders, no numbered eyebrows (`01 / 02`), no glyph/emoji icons**.
- **Consistent spacing rhythm**: `22px` outer horizontal margin, `14px` card padding, `12–14px` vertical separation between distinct cards, `8px` tight spacing inside control groups, more space above section subheadings than below.

## Signature Move
**Live Interactive 16:9 Touch Canvas** in Keymap Studio — direct-manipulation WASD joystick ring, mouse-look anchor, and draggable hotkey/skill-shot nodes with real-time alignment crosshairs and normalized coordinate readout.

## Interactive & Edge-Case Rules
- Strictly one primary CTA per surface; secondary actions use neutral fills; destructive actions use red only when immediately destructive.
- Long file paths truncate gracefully with full-path hover tooltips (`truncate()` + `on_hover_text`).
- Long transfers display percentage, MiB progress, live `MiB/s` speed, ETA, reconnect status, and a Cancel button that preserves partial progress for resume.
