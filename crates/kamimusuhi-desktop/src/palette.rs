//! The window's colors, in a light and a dark variant.
//!
//! Widgets ask for a color by role (`pal::text()`, `pal::panel()`), so every
//! view follows the active egui theme. The active variant is read from the
//! egui context once per frame ([`sync`]); nothing else keeps theme state.
//!
//! The hierarchy is deliberately calm: a soft neutral canvas holds crisp
//! elevated cards, and every divider is a hairline rather than a hard line.
//! Accent hues are reserved for state, so ordinary chrome stays quiet.

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{self, Color32};

/// Whether the dark variant is active. Light is the default.
static DARK_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Follow the context's theme; call at the start of each frame.
pub(crate) fn sync(ctx: &egui::Context) {
    DARK_ACTIVE.store(ctx.theme() == egui::Theme::Dark, Ordering::Relaxed);
    // Spacing is part of the palette's calm hierarchy; keep it asserted for
    // windows whose theme setup runs after this hook.
    crate::ui_helpers::ensure_calm_metrics(ctx);
}

/// The variant behind an egui theme (for building its visuals).
pub(crate) fn of(theme: egui::Theme) -> &'static Palette {
    match theme {
        egui::Theme::Dark => &DARK,
        egui::Theme::Light => &LIGHT,
    }
}

fn current() -> &'static Palette {
    if DARK_ACTIVE.load(Ordering::Relaxed) {
        &DARK
    } else {
        &LIGHT
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Declares the roles once: the struct, both variants and one accessor per
/// role that reads the active variant.
macro_rules! palette {
    ($($(#[$doc:meta])* $name:ident: $light:expr, $dark:expr;)*) => {
        pub(crate) struct Palette {
            $($(#[$doc])* pub(crate) $name: Color32,)*
        }

        pub(crate) const LIGHT: Palette = Palette { $($name: $light,)* };
        pub(crate) const DARK: Palette = Palette { $($name: $dark,)* };

        $(
            $(#[$doc])*
            // Widget-style roles are only read through `of` while a theme's
            // visuals are built; their accessors stay for symmetry.
            #[allow(dead_code)]
            pub(crate) fn $name() -> Color32 {
                current().$name
            }
        )*
    };
}

palette! {
    /// The window behind everything: a soft neutral canvas.
    bg: rgb(244, 245, 247), rgb(18, 20, 23);
    /// The sidebar rail, one hair lighter than the canvas.
    sidebar: rgb(249, 250, 252), rgb(21, 24, 28);
    /// Bars and cards: crisp surfaces lifted off the canvas.
    panel: rgb(255, 255, 255), rgb(26, 29, 33);
    /// Surfaces lifted off a panel: inputs' frames, tiles, bubbles.
    panel_raised: rgb(241, 243, 246), rgb(34, 38, 44);
    /// Hairline dividers between surfaces.
    border: rgb(224, 227, 232), rgb(49, 54, 62);
    text: rgb(29, 32, 38), rgb(231, 234, 239);
    muted: rgb(107, 114, 128), rgb(154, 163, 175);
    blue: rgb(45, 102, 214), rgb(108, 157, 255);
    green: rgb(26, 127, 85), rgb(76, 195, 138);
    amber: rgb(168, 110, 10), rgb(227, 179, 65);
    red: rgb(191, 54, 64), rgb(239, 107, 115);
    violet: rgb(110, 88, 200), rgb(164, 139, 255);
    // Extra hues for kinds, nodes and channels.
    teal: rgb(20, 116, 140), rgb(86, 188, 205);
    sand: rgb(146, 100, 40), rgb(206, 160, 100);
    mint: rgb(20, 128, 104), rgb(96, 200, 170);
    rose: rgb(186, 64, 118), rgb(232, 130, 176);
    sky: rgb(46, 106, 194), rgb(126, 174, 240);
    indigo: rgb(80, 94, 202), rgb(130, 148, 245);

    /// Text on a solid blue or red fill.
    on_accent: rgb(255, 255, 255), rgb(255, 255, 255);
    /// Text on a solid green or amber fill.
    on_bright: rgb(255, 255, 255), rgb(0, 0, 0);

    /// Resting fill of buttons and pickers.
    button: rgb(234, 237, 242), rgb(38, 42, 49);
    /// Label of a resting button, and of a hovered or pressed one.
    button_text: rgb(64, 72, 84), rgb(202, 210, 220);
    button_text_hot: rgb(29, 32, 38), rgb(255, 255, 255);
    /// Text-entry background.
    input: rgb(255, 255, 255), rgb(23, 26, 30);
    /// Striped rows and other barely-there fills.
    faint: rgb(246, 247, 249), rgb(24, 27, 31);
    widget_hover: rgb(236, 239, 244), rgb(43, 48, 56);
    widget_hover_stroke: rgb(168, 178, 194), rgb(84, 94, 108);
    widget_active: rgb(214, 224, 242), rgb(38, 60, 100);
    /// Selected text and selected list entries.
    selection: rgb(206, 222, 250), rgb(45, 78, 140);
    on_selection: rgb(22, 48, 96), rgb(255, 255, 255);

    /// A selected row in a list or the navigation.
    selected: rgb(232, 238, 250), rgb(32, 45, 66);
    selected_stroke: rgb(196, 211, 234), rgb(58, 74, 96);
    /// A hovered row.
    hover: rgb(239, 242, 246), rgb(32, 36, 42);

    /// A quiet accent wash: assistant indicator, focused composer, chips.
    accent_soft: rgb(236, 242, 254), rgb(28, 42, 66);
    /// A quiet success wash.
    success_soft: rgb(232, 246, 239), rgb(24, 48, 40);
    /// A quiet warning wash.
    warn_soft: rgb(253, 246, 231), rgb(48, 40, 22);
    /// A very soft drop shadow under floating chrome.
    shadow: Color32::from_black_alpha(18), Color32::from_black_alpha(70);

    /// The operator's message bubble.
    bubble: rgb(232, 240, 254), rgb(30, 56, 102);
    bubble_stroke: rgb(183, 205, 245), rgb(62, 104, 180);
    /// "あなた" above a bubble.
    bubble_label: rgb(34, 86, 176), rgb(190, 216, 255);
    /// "澪" above a reply.
    reply_label: rgb(20, 110, 78), rgb(140, 214, 182);

    /// Error banners.
    danger: rgb(253, 237, 239), rgb(56, 26, 32);
    danger_stroke: rgb(235, 168, 176), rgb(128, 56, 66);
    danger_text: rgb(158, 34, 46), rgb(255, 196, 200);
    /// Cards that wait on the operator.
    caution: rgb(253, 247, 234), rgb(42, 36, 22);
}
