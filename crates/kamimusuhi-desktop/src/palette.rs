//! The window's colors, in a light and a dark variant.
//!
//! Widgets ask for a color by role (`pal::text()`, `pal::panel()`), so every
//! view follows the active egui theme. The active variant is read from the
//! egui context once per frame ([`sync`]); nothing else keeps theme state.

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{self, Color32};

/// Whether the dark variant is active. Light is the default.
static DARK_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Follow the context's theme; call at the start of each frame.
pub(crate) fn sync(ctx: &egui::Context) {
    DARK_ACTIVE.store(ctx.theme() == egui::Theme::Dark, Ordering::Relaxed);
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
    /// The window behind everything.
    bg: rgb(243, 246, 250), rgb(8, 15, 24);
    /// Bars and cards.
    panel: rgb(255, 255, 255), rgb(13, 24, 36);
    /// Surfaces lifted off a panel: inputs' frames, tiles, bubbles.
    panel_raised: rgb(235, 240, 247), rgb(19, 32, 47);
    border: rgb(206, 215, 227), rgb(44, 67, 92);
    text: rgb(24, 34, 48), rgb(224, 233, 244);
    muted: rgb(92, 108, 128), rgb(156, 176, 200);
    blue: rgb(30, 104, 214), rgb(49, 129, 235);
    green: rgb(17, 138, 84), rgb(47, 206, 132);
    amber: rgb(176, 112, 8), rgb(243, 181, 62);
    red: rgb(204, 50, 68), rgb(235, 96, 110);
    violet: rgb(112, 82, 214), rgb(166, 138, 255);
    // Extra hues for kinds, nodes and channels.
    teal: rgb(14, 116, 150), rgb(80, 180, 200);
    sand: rgb(146, 94, 30), rgb(200, 150, 90);
    mint: rgb(13, 128, 100), rgb(90, 200, 165);
    rose: rgb(190, 60, 120), rgb(230, 120, 170);
    sky: rgb(40, 100, 200), rgb(120, 170, 240);
    indigo: rgb(72, 88, 214), rgb(120, 140, 245);

    /// Text on a solid blue or red fill.
    on_accent: rgb(255, 255, 255), rgb(255, 255, 255);
    /// Text on a solid green or amber fill.
    on_bright: rgb(255, 255, 255), rgb(0, 0, 0);

    /// Resting fill of buttons and pickers.
    button: rgb(229, 236, 245), rgb(19, 32, 47);
    /// Label of a resting button, and of a hovered or pressed one.
    button_text: rgb(58, 74, 96), rgb(200, 214, 232);
    button_text_hot: rgb(24, 34, 48), rgb(255, 255, 255);
    /// Text-entry background.
    input: rgb(255, 255, 255), rgb(10, 18, 28);
    /// Striped rows and other barely-there fills.
    faint: rgb(243, 246, 250), rgb(15, 27, 41);
    widget_hover: rgb(217, 229, 245), rgb(26, 51, 79);
    widget_hover_stroke: rgb(128, 168, 224), rgb(70, 118, 178);
    widget_active: rgb(196, 217, 247), rgb(29, 79, 138);
    /// Selected text and selected list entries.
    selection: rgb(188, 215, 252), rgb(49, 129, 235);
    on_selection: rgb(18, 56, 124), rgb(255, 255, 255);

    /// A selected row in a list or the navigation.
    selected: rgb(217, 231, 252), rgb(24, 62, 111);
    selected_stroke: rgb(112, 160, 232), rgb(46, 108, 185);
    /// A hovered row.
    hover: rgb(228, 235, 244), rgb(19, 36, 56);

    /// The operator's message bubble.
    bubble: rgb(222, 235, 255), rgb(22, 66, 126);
    bubble_stroke: rgb(140, 184, 245), rgb(45, 121, 222);
    /// "あなた" above a bubble.
    bubble_label: rgb(28, 88, 178), rgb(183, 218, 255);
    /// "澪" above a reply.
    reply_label: rgb(14, 120, 78), rgb(133, 219, 184);

    /// Error banners.
    danger: rgb(253, 235, 237), rgb(66, 28, 37);
    danger_stroke: rgb(232, 150, 160), rgb(145, 53, 69);
    danger_text: rgb(150, 28, 44), rgb(255, 191, 196);
    /// Cards that wait on the operator.
    caution: rgb(255, 246, 222), rgb(40, 34, 18);
}
