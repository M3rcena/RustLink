# Design System Master File — RustLink

Shared visual language for **RustLink Desktop** (Slint 1.19, Wayland/X11) and **RustLink Android** (Jetpack Compose / Material 3), tuned for high-contrast utility clarity across dark and light modes.

## Aesthetic Direction
- **Style:** Precision Obsidian Dark (default) + Crisp Slate Light — flat, clean surfaces with subtle `1px` borders, solid single-color primary actions, generous spacing, and zero visual clutter.
- **Explicit Visual Rules:**
  - **Solid primary buttons:** Primary CTAs use flat solid `accent` fills (hovering to `btn_bg_hover`) so buttons pop clearly — no gradient buttons.
  - **Clean card borders:** Subtle `1px` `border_subtle` outlines only — no decorative gradient borders or top card accent hairlines.
  - **Minimal chrome:** No unnecessary status dots, redundant pills, or decorative bubbles on device cards or linking screens.
  - **Custom brand emblem:** Squircle solid-accent `BrandMark` (`crates/rustlink-ui/assets/logo.svg` and Compose `BrandLogoMark`) paired with `RUST LINK` wordmark.

## Color Tokens

Tokens mirror `crates/rustlink-ui/ui/theme.slint` and `android/app/src/main/java/io/rustlink/android/ui/Theme.kt`.

### Surfaces & Text

| Token | Dark Mode | Light Mode | Role |
| --- | --- | --- | --- |
| `bg_app` | `#0b0c10` | `#f8fafc` | Window / screen backdrop |
| `bg_sidebar` | `#111216` | `#ffffff` | Collapsible desktop sidebar |
| `bg_card` | `#16171c` | `#ffffff` | Primary card surface |
| `bg_card_secondary` | `#1c1e24` | `#f1f5f9` | Nested list rows & recessed tiles |
| `bg_card_hover` | `#1e2027` | `#f1f5f9` | Interactive hover surface |
| `bg_input` | `#0f1014` | `#ffffff` | Inputs & empty progress tracks |
| `border_subtle` | `#ffffff18` | `#e2e8f0` | `1px` structural separation |
| `text_primary` | `#ffffff` | `#0f172a` | Headings & primary values |
| `text_secondary` | `#cbd5e1` | `#475569` | Descriptions & body copy |
| `text_muted` | `#64748b` | `#94a3b8` | Timestamps, metadata, hints |
| `success` | `#10b981` | `#10b981` | Connected / healthy charge |
| `warning` | `#f59e0b` | `#f59e0b` | Moderate charge / disconnected |
| `danger` | `#ef4444` | `#ef4444` | Low battery / missed calls / errors |

### Accent Theme Presets (Desktop)

| Preset | Name | `accent` | `btn_bg_hover` |
| --- | --- | --- | --- |
| `0` | Ocean Blue *(default)* | `#2563eb` | `#1e40af` |
| `1` | Cyber Purple | `#9333ea` | `#6b21a8` |
| `2` | Emerald | `#10b981` | `#047857` |
| `3` | Crimson Rose | `#e11d48` | `#9f1239` |
| `4` | Amber Gold | `#f59e0b` | `#b45309` |

## Typography & Iconography
- **Desktop Sans:** `Adwaita Sans` (system fallback), heavy bold (`800`–`900`) display numbers and titles, medium/semibold (`600`–`700`) metadata.
- **Icons:** Uniform crisp vector stroke icons (`SvgIcon` in Slint, Material Rounded icons on Android) plus real decoded 48×48 PNG Android app icons in the Notifications feed and Linux desktop popups.

## Screen Layouts

### Desktop (`rustlink-ui`, launched maximized)
- **Startup Splash (`splash.slint`):** Frameless centered window displaying `BrandMark`, progress bar, and live daemon boot stages.
- **Linking Screen (`welcome.slint`):** Single centered title (`Link your phone`) over two balanced side-by-side linking cards: **Scan QR Code** (pixelated crisp QR) and **Bluetooth Devices** (`Phones | All` filter, fixed-height scrollable rows).
- **Home Dashboard (`home.slint`):** Full-width fluid workspace (never squeezed into the center):
  - **Top row (50 / 50):** **Battery** card (vector circular `BatteryRingGauge` + 10-cell bar) and **Now Playing** media widget (AVRCP controls, empty bar when idle, `Open Player >` link to Media tab).
  - **Bottom row (~58 / 42):** Compact scrollable **Notifications** feed on the left (with app icons, `Locked` badge, dismiss `×`, `Clear all`), paired with two vertically stacked preview cards on the right: **Latest Calls** (`View all >` Calls tab) and **Latest Messages** (`View all >` Messages tab).
- **Dedicated Tabs (`main.slint`, `media.slint`):** Collapsible sidebar with **Home**, **Media**, **Calls**, **Messages**, **Contacts**, **Files**, **Events**, and **Settings** (including companion QR pairing card).

### Android (`android/.../ui/`)
- **Splash (`SplashScreen.kt`):** Full-screen centered logo, wordmark, and clean circular spinner (no card box or horizontal bar).
- **Linking Screen (`HomeScreen.kt`):** Lowered centered logo & title (`Link your PC`), **Scan QR Code** card, and a full-height **Bluetooth Devices** card stretching cleanly down above Android's navigation bar with internal scrolling.
- **Connected Dashboard (`HomeScreen.kt`):** Live Linux PC telemetry card (battery ring, RAM, OS, refresh) + Phone Battery & Notification Sync controls.
