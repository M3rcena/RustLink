# Design System Master File — RustLink

Generated with `ui-ux-pro-max` (verified against `dark-mode-oled`, `VPN & Privacy Tool` / `API Developer Portal` color palettes, `Modern Dark Cinema` typography, and `ux-guidelines.csv`).

## Aesthetic Direction
- **Style:** Dark Mode (OLED-refined) + Flat Precision Utility (inspired by Linear, GNOME Adwaita Dark, and COSMIC)
- **Principles:** High contrast (>= 7:1 primary text, >= 4.5:1 secondary text), subtle `rgba(255,255,255,0.08)` hairline borders instead of heavy boxes, restrained accent glows, crisp vector icons, zero clutter.

## Color Tokens

| Token | Hex / RGBA | Role |
| --- | --- | --- |
| `BG_CANVAS` | `#060913` | Deep obsidian window backdrop |
| `BG_SIDEBAR` | `#0A0F1E` | Sidebar surface |
| `BG_SURFACE` | `#0F172A` | Primary card / panel surface |
| `BG_SURFACE_ALT` | `#162033` | Recessed surface / hover surface |
| `BORDER_HAIRLINE` | `rgba(255, 255, 255, 0.08)` | Subtle surface separation |
| `BORDER_STRONG` | `rgba(255, 255, 255, 0.14)` | Interactive hover / focus border |
| `TEXT_PRIMARY` | `#F8FAFC` | Headings and primary values |
| `TEXT_SECONDARY` | `#CBD5E1` | Body prose |
| `TEXT_MUTED` | `#94A3B8` | Metadata, captions, secondary labels |
| `ACCENT` | `#3B82F6` | Primary CTA and focus ring |
| `ACCENT_SOFT` | `#60A5FA` | Secondary link highlights |
| `SUCCESS` | `#22C55E` | Connected / paired / encrypted signal |
| `WARNING` | `#F59E0B` | Pending SAS pairing confirmation |
| `DANGER` | `#EF4444` | Destructive actions & errors |

## Typography
- **UI Sans:** `Adwaita Sans` (Fedora GNOME native Inter-based sans; falls back to system sans-serif)
  - Display: `34px`, Weight `Bold`
  - H1: `24px`, Weight `Semibold`
  - H2 / Card Title: `16px`, Weight `Semibold`
  - Body: `14px`, Weight `Normal`
  - Caption / Label: `12px`, Weight `Medium`
- **Technical Monospace:** `Adwaita Mono` (falls back to system monospace) — used exclusively for Device IDs, SHA-256 fingerprints, 6-digit SAS codes, TCP/UDP addresses, and event timestamps.

## Iconography
- Vector-only geometric stroke icons (`1.75px` uniform stroke width, rounded joins/caps), rendered crisp on `iced::widget::Canvas` — zero emojis as UI icons.

## Spacing & Rhythm
- Strict 4/8px scale: `4`, `8`, `12`, `16`, `20`, `24`, `32`, `40`.
- Card radii: `12px` standard cards, `16px` hero panels, `8px` controls/inputs, `999px` status pills.

## UX Guardrails
- **User Freedom:** Loading and welcome screens always provide an immediate `Skip` option.
- **No Fake Stalls:** Loading screen reflects live daemon IPC readiness with a brief smooth handoff.
- **Active Navigation Clarity:** Active sidebar item shows a 3px left accent indicator bar + elevated fill + primary text color.
- **Zero Idle Overhead:** Animation ticker runs only during Loading/Welcome and unsubscribes automatically in the Workspace.
