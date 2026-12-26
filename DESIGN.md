# Valkyr — Design System (`DESIGN.md`)

## Visual Direction (Operate Mode)
**Precision Carbon & Signal Emerald** — a calm, architectural native Windows dark workstation inspired by pro desktop tools (OrbStack, Linear, Raycast). Surface elevation is quiet and intentional, navigation uses slim 3px emerald edge indicators rather than heavy boxes, status chips appear only for actionable states (never pill-soup), and strictly one focal primary CTA anchors each view.

## Palette & Contrast Floor
All body, label, and muted copy meets or exceeds **WCAG AA ≥ 4.5:1** contrast against its host surface. Secondary text on tinted banners is hue-tinted rather than neutral gray.

| Token | RGB | Role |
| --- | --- | --- |
| `bg_app` | `#0A0C10` `(10, 12, 16)` | Primary workspace canvas (pure carbon) |
| `bg_rail` | `#0D1016` `(13, 16, 22)` | Left navigation rail (`204px`, right-edge hairline only) |
| `bg_roster` | `#0F131A` `(15, 19, 26)` | Master instance roster column (`272px`) |
| `bg_footer` | `#0C0F14` `(12, 15, 20)` | Slim `36px` IDE-style status bar & console drawer |
| `bg_surface` | `#12161F` `(18, 22, 31)` | Elevated surface panels & segmented control tracks |
| `bg_surface_2` | `#181D28` `(24, 29, 40)` | Selected roster rows, secondary buttons |
| `bg_surface_hover` | `#1F2634` `(31, 38, 52)` | Interactive hover fill |
| `bg_seg_active` | `#2A3344` `(42, 51, 68)` | Active segmented control thumb (with 1px top specular line) |
| `bg_nav_active` | `#141D22` `(20, 29, 34)` | Active sidebar destination fill + 3px emerald edge bar |
| `border_hairline` | `#1E2431` `(30, 36, 49)` | Structural hairlines & section dividers |
| `border_control` | `#2C3547` `(44, 53, 71)` | Secondary button & input strokes |
| `TEXT_PRIMARY` | `#F4F6FA` `(244, 246, 250)` | Primary headings, labels, active values |
| `TEXT_SECONDARY` | `#A8B2C5` `(168, 178, 197)` | Form labels, descriptions, metadata |
| `TEXT_MUTED` | `#7A869C` `(122, 134, 156)` | Eyebrows, captions, shortcuts, secondary notes |
| `ACCENT` | `#10B981` `(16, 185, 129)` | Single focal primary CTA, running status, active edge indicator |
| `ACCENT_TINT` | `#0E261F` `(14, 38, 31)` | Active badge/banner tinted surface |
| `ACCENT_TEXT_SOFT` | `#B8E8D7` `(184, 232, 215)` | Secondary copy on emerald-tinted surfaces |
| `SEMANTIC_AMBER` | `#EBAA34` `(235, 170, 52)` | In-progress, unsaved changes, pending restart, unused storage |
| `SEMANTIC_RED` | `#E5484D` `(229, 72, 77)` | Destructive actions (Stop, Delete, Remove Image) and errors |

## Typography
- **UI Proportional**: `Segoe UI` (regular) & `Segoe UI Bold`.
- **Data / Paths / Telemetry**: `Consolas` monospace strictly for numeric specs, versions, ports, file paths, and console output.
- **Scale**: Page / hero title `20px Bold` · Section eyebrow `10.5px Bold UPPERCASE` · Row heading `13–14px Bold` · Body & control `12.5px` · Micro-telemetry `10–11px Mono`.

## Layout Architecture (Master–Detail Workstation)
- **Window default**: `1180×780` (min `980×620`).
- **Left navigation rail (`204px`)**: Valkyr crest + `vX.Y.Z`, 4 destinations (`Instances`, `Keymap Studio`, `Hardware`, `About`) with left 3px emerald indicator bars, bottom-pinned `Install APK...` + quiet hardware status.
- **Instances Master–Detail Split**:
  - **Roster (`272px`, independently scrollable)**: OS version tile + name + single concise spec line + 6px status dot + `+ New` header button + bottom-pinned `Storage & Images` entry showing exact GB usage and unused image count.
  - **Detail Pane (`flex`, independently scrollable)**: Borderless architectural workspace — live vector **Device Orientation Silhouette** (`16:9` / `9:16` with resolution & Hz), single focal `Launch` CTA, and hairline-separated `COMPUTE & DISPLAY`, `INPUT & DEVICE SPOOFER`, and `INSTANCE & SYSTEM` sections (zero nested cards, zero dead empty void).
- **Slim Status Bar Footer (`36px` collapsed / `214px` Console open)**: Single-line status dot, `Console` drawer toggle, truncated live activity text, and low-contrast shortcut legend.

## Signature Moves
1. **Live Vector Device Orientation Silhouette** in the Instance Inspector — updates instantly between Landscape (`16:9`) and Portrait (`9:16`), showing active resolution, refresh rate, and emerald screen luminance when running.
2. **Interactive Touch Canvas** in Keymap Studio — direct-manipulation WASD joystick ring, mouse-look anchor, and draggable hotkey/skill-shot nodes inside a titanium device bezel with real-time alignment crosshairs and normalized coordinate HUD.
