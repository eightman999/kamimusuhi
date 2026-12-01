//! Shared UI helpers for `kamimusuhi-desktop`: toast feedback, lightweight
//! Markdown/code-block rendering, left-aligned navigation items, compact
//! timestamps, and UI zoom shortcuts.
//!
//! The same module owns the theme's visual language: soft neutral surfaces,
//! hairline borders, 8–12pt corners and generous spacing / hit targets.

use std::hash::Hash;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Stroke};

use crate::palette as pal;

/// A small, muted label for secondary text.
pub(crate) fn muted_small(ui: &mut egui::Ui, text: impl std::fmt::Display) {
    ui.label(RichText::new(text.to_string()).small().color(pal::muted()));
}

/// A full-size muted label.
pub(crate) fn muted_body(ui: &mut egui::Ui, text: impl std::fmt::Display) {
    ui.label(RichText::new(text.to_string()).color(pal::muted()));
}

/// A small primary-text label.
pub(crate) fn text_small(ui: &mut egui::Ui, text: impl std::fmt::Display) {
    ui.label(RichText::new(text.to_string()).small().color(pal::text()));
}

/// A full-size primary-text label.
pub(crate) fn text_body(ui: &mut egui::Ui, text: impl std::fmt::Display) {
    ui.label(RichText::new(text.to_string()).color(pal::text()));
}

/// A small, strong section heading in muted text.
pub(crate) fn section_label(ui: &mut egui::Ui, text: impl std::fmt::Display) {
    ui.label(
        RichText::new(text.to_string())
            .small()
            .strong()
            .color(pal::muted()),
    );
}

/// A strong primary-text label.
pub(crate) fn strong_text(ui: &mut egui::Ui, text: impl std::fmt::Display) {
    ui.label(RichText::new(text.to_string()).strong().color(pal::text()));
}

/// A label in an explicit colour.
pub(crate) fn colored(ui: &mut egui::Ui, text: impl std::fmt::Display, color: Color32) {
    ui.label(RichText::new(text.to_string()).color(color));
}

/// A small label in an explicit colour.
pub(crate) fn small_colored(ui: &mut egui::Ui, text: impl std::fmt::Display, color: Color32) {
    ui.label(RichText::new(text.to_string()).small().color(color));
}

/// A strong label in an explicit colour.
pub(crate) fn strong_colored(ui: &mut egui::Ui, text: impl std::fmt::Display, color: Color32) {
    ui.label(RichText::new(text.to_string()).strong().color(color));
}

/// A small, strong primary-text label.
pub(crate) fn strong_text_small(ui: &mut egui::Ui, text: impl std::fmt::Display) {
    ui.label(
        RichText::new(text.to_string())
            .small()
            .strong()
            .color(pal::text()),
    );
}

/// A full-size section heading.
pub(crate) fn heading_label(ui: &mut egui::Ui, text: impl std::fmt::Display) {
    ui.heading(RichText::new(text.to_string()).color(pal::text()));
}

/// A quiet section header for the sidebar and grouped lists: small, strong
/// and muted, so it names a group without competing with its items.
pub(crate) fn section_header(ui: &mut egui::Ui, text: impl std::fmt::Display) {
    ui.add_space(10.0);
    ui.label(
        RichText::new(text.to_string())
            .small()
            .strong()
            .color(pal::muted()),
    );
    ui.add_space(2.0);
}

/// A comfortable icon button for the top bar: a real 30×28 hit target with
/// no resting chrome, so the bar stays quiet until it is used.
pub(crate) fn icon_button(ui: &mut egui::Ui, glyph: &str, tooltip: &str) -> bool {
    ui.add(
        egui::Button::new(RichText::new(glyph).size(15.0).color(pal::button_text()))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .corner_radius(egui::CornerRadius::same(8))
            .min_size(egui::vec2(30.0, 28.0)),
    )
    .on_hover_text(tooltip)
    .clicked()
}

/// Run `add` inside a horizontally centered column of at most `max_width`.
///
/// Long-form content (the conversation stream and its composer) reads best at
/// ~65–80 characters per line; on a wide window the column stays centered so
/// the eye never sweeps the full width of the display.
pub(crate) fn centered_column(ui: &mut egui::Ui, max_width: f32, add: impl FnOnce(&mut egui::Ui)) {
    let available = ui.available_width();
    let width = max_width.min(available);
    let side = ((available - width) * 0.5).max(0.0);
    ui.horizontal_top(|ui| {
        if side > 0.0 {
            ui.add_space(side);
        }
        ui.vertical(|ui| {
            ui.set_width(width);
            add(ui);
        });
    });
}

/// Black or white, whichever stays legible on `fill`. Used only for solid
/// accent chips, so the choice follows the hue rather than the theme.
fn readable_on(fill: Color32) -> Color32 {
    let luma =
        0.299 * f32::from(fill.r()) + 0.587 * f32::from(fill.g()) + 0.114 * f32::from(fill.b());
    if luma >= 150.0 {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

/// A horizontal filter chip with a tool count. Selected chips fill with their
/// own hue; resting chips stay on the elevated surface with a hairline.
pub(crate) fn filter_chip(
    ui: &mut egui::Ui,
    label: &str,
    count: usize,
    selected: bool,
    color: Color32,
) -> bool {
    let text = if count > 0 {
        format!("{label} {count}")
    } else {
        label.to_owned()
    };
    let fg = if selected { readable_on(color) } else { color };
    ui.add(
        egui::Button::new(RichText::new(text).small().strong().color(fg))
            .fill(if selected { color } else { pal::panel_raised() })
            .stroke(Stroke::new(
                1.0,
                if selected { color } else { pal::border() },
            ))
            .corner_radius(egui::CornerRadius::same(12)),
    )
    .on_hover_text(if selected {
        "この絞り込みを表示中"
    } else {
        "このグループに絞り込む"
    })
    .clicked()
}

#[derive(Debug, Clone)]
pub(crate) struct Toast {
    pub(crate) message: String,
    pub(crate) color: Color32,
    pub(crate) until: Instant,
}

impl Toast {
    pub(crate) fn info(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            color: pal::green(),
            until: Instant::now() + Duration::from_millis(1800),
        }
    }

    pub(crate) fn warn(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            color: pal::amber(),
            until: Instant::now() + Duration::from_millis(2400),
        }
    }
}

pub(crate) fn show_toast(ctx: &egui::Context, slot: &mut Option<Toast>) {
    let Some(toast) = slot.as_ref() else {
        return;
    };
    if Instant::now() >= toast.until {
        *slot = None;
        return;
    }
    let msg = toast.message.clone();
    let color = toast.color;
    egui::Area::new(egui::Id::new("desktop-toast"))
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-18.0, -18.0))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(pal::panel_raised())
                .stroke(Stroke::new(1.0, color))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("●").small().color(color));
                        ui.label(RichText::new(msg).small().strong().color(pal::text()));
                    });
                });
        });
    ctx.request_repaint_after(Duration::from_millis(120));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MdBlock {
    Heading(u8, String),
    Bullet(String),
    Paragraph(String),
    Code { lang: Option<String>, body: String },
}

pub(crate) fn parse_markdown(text: &str) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let mut in_code = false;
    let mut code_lang: Option<String> = None;
    let mut code_lines: Vec<&str> = Vec::new();

    let flush_para = |para: &mut Vec<&str>, blocks: &mut Vec<MdBlock>| {
        if !para.is_empty() {
            blocks.push(MdBlock::Paragraph(para.join("\n")));
            para.clear();
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if in_code {
            if trimmed.starts_with("```") {
                blocks.push(MdBlock::Code {
                    lang: code_lang.take(),
                    body: code_lines.join("\n"),
                });
                code_lines.clear();
                in_code = false;
            } else {
                code_lines.push(line);
            }
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("```") {
            flush_para(&mut para, &mut blocks);
            in_code = true;
            let lang = rest.trim();
            code_lang = (!lang.is_empty()).then(|| lang.to_owned());
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para, &mut blocks);
            continue;
        }

        let trimmed_start = line.trim_start();
        if let Some(h) = trimmed_start.strip_prefix("### ") {
            flush_para(&mut para, &mut blocks);
            blocks.push(MdBlock::Heading(3, h.trim().to_owned()));
        } else if let Some(h) = trimmed_start.strip_prefix("## ") {
            flush_para(&mut para, &mut blocks);
            blocks.push(MdBlock::Heading(2, h.trim().to_owned()));
        } else if let Some(h) = trimmed_start.strip_prefix("# ") {
            flush_para(&mut para, &mut blocks);
            blocks.push(MdBlock::Heading(1, h.trim().to_owned()));
        } else if let Some(b) = trimmed_start
            .strip_prefix("- ")
            .or_else(|| trimmed_start.strip_prefix("* "))
            .or_else(|| trimmed_start.strip_prefix("• "))
        {
            flush_para(&mut para, &mut blocks);
            blocks.push(MdBlock::Bullet(b.trim().to_owned()));
        } else {
            para.push(line);
        }
    }

    if in_code {
        blocks.push(MdBlock::Code {
            lang: code_lang.take(),
            body: code_lines.join("\n"),
        });
    } else {
        flush_para(&mut para, &mut blocks);
    }
    blocks
}

pub(crate) fn extract_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = text;
    while let Some(pos) = [rest.find("https://"), rest.find("http://")]
        .into_iter()
        .flatten()
        .min()
    {
        let tail = &rest[pos..];
        let end = tail
            .find(|c: char| {
                !c.is_ascii()
                    || c.is_ascii_whitespace()
                    || matches!(c, '<' | '>' | '"' | '\'' | '`')
            })
            .unwrap_or(tail.len());
        let cleaned = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
        if cleaned.len() > "http://a".len() && !urls.iter().any(|u| u == cleaned) {
            urls.push(cleaned.to_owned());
        }
        rest = &tail[end.max(1)..];
    }
    urls
}

/// Renders lightweight Markdown blocks (headings, bullets, paragraphs, and
/// fenced code blocks with copy buttons) plus clickable URLs.
/// Returns a toast notice when a code block is copied.
pub(crate) fn render_markdown(ui: &mut egui::Ui, id_salt: impl Hash, text: &str) -> Option<String> {
    let mut copied = None;
    let blocks = parse_markdown(text);
    let block_count = blocks.len();
    for (idx, block) in blocks.into_iter().enumerate() {
        match block {
            MdBlock::Heading(level, title) => {
                let size = match level {
                    1 => 17.5,
                    2 => 15.5,
                    _ => 14.5,
                };
                ui.add(
                    egui::Label::new(RichText::new(title).strong().size(size).color(pal::text()))
                        .wrap()
                        .selectable(true),
                );
            }
            MdBlock::Bullet(item) => {
                ui.horizontal_top(|ui| {
                    ui.add_space(4.0);
                    ui.label(RichText::new("•").strong().color(pal::blue()));
                    ui.add(
                        egui::Label::new(RichText::new(item).color(pal::text()))
                            .wrap()
                            .selectable(true),
                    );
                });
            }
            MdBlock::Paragraph(p) => {
                ui.add(
                    egui::Label::new(RichText::new(p).color(pal::text()))
                        .wrap()
                        .selectable(true),
                );
            }
            MdBlock::Code { lang, body } => {
                egui::Frame::new()
                    .fill(pal::bg())
                    .stroke(Stroke::new(1.0, pal::border()))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(10.0)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.as_deref().unwrap_or("code"))
                                    .small()
                                    .monospace()
                                    .color(pal::muted()),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .small_button(
                                            RichText::new("📋 コピー").small().color(pal::muted()),
                                        )
                                        .on_hover_text("コードをコピー")
                                        .clicked()
                                    {
                                        ui.ctx().copy_text(body.clone());
                                        copied = Some("コードをコピーしました".to_owned());
                                    }
                                },
                            );
                        });
                        ui.add_space(3.0);
                        egui::ScrollArea::horizontal()
                            .id_salt((&id_salt, "code", idx))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&body).monospace().small().color(pal::text()),
                                    )
                                    .selectable(true),
                                );
                            });
                    });
            }
        }
        if idx + 1 < block_count {
            ui.add_space(4.0);
        }
    }

    let urls = extract_urls(text);
    if !urls.is_empty() {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            for url in urls.into_iter().take(4) {
                let label = if url.chars().count() > 48 {
                    let prefix: String = url.chars().take(45).collect();
                    format!("🔗 {prefix}…")
                } else {
                    format!("🔗 {url}")
                };
                ui.hyperlink_to(RichText::new(label).small().color(pal::blue()), &url);
            }
        });
    }
    copied
}

pub(crate) fn fmt_ts_compact(ts: &str) -> String {
    let trimmed = ts.trim();
    if let Some((date, rest)) = trimmed.split_once('T').or_else(|| trimmed.split_once(' ')) {
        let mut dp = date.split('-');
        let (_y, m, d) = (dp.next(), dp.next(), dp.next());
        let mut tp = rest.split(':');
        let (hh, mm) = (tp.next(), tp.next());
        if let (Some(m), Some(d), Some(hh), Some(mm)) = (m, d, hh, mm)
            && m.len() == 2
            && d.len() == 2
            && hh.len() == 2
            && mm.len() == 2
        {
            return format!("{m}/{d} {hh}:{mm}");
        }
    }
    trimmed.chars().take(16).collect()
}

pub(crate) fn nav_item(
    ui: &mut egui::Ui,
    icon: &str,
    label: &str,
    badge: Option<(String, Color32)>,
    shortcut: &str,
    selected: bool,
    compact: bool,
) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 34.0), egui::Sense::click());
    let fill = if selected {
        pal::selected()
    } else if resp.hovered() {
        pal::hover()
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if selected {
        Stroke::new(1.0, pal::selected_stroke())
    } else {
        Stroke::NONE
    };
    let painter = ui.painter();
    painter.rect(rect, 8.0, fill, stroke, egui::StrokeKind::Inside);
    if selected {
        // A short accent rail marks the active row without a second border.
        let bar = egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 8.0), egui::vec2(3.0, 18.0));
        painter.rect_filled(bar, 2.0, pal::blue());
    }

    let text_color = if let Some((_, b_col)) = &badge
        && *b_col == pal::amber()
        && !selected
    {
        pal::amber()
    } else if selected || resp.hovered() {
        pal::text()
    } else {
        pal::muted()
    };

    if compact {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            icon,
            egui::FontId::proportional(16.0),
            text_color,
        );
        if let Some((_, b_col)) = badge {
            painter.circle_filled(rect.right_top() + egui::vec2(-6.0, 7.0), 3.5, b_col);
        }
    } else {
        let badge_w = badge.as_ref().map_or(0.0, |(b, _)| {
            (b.chars().count() as f32 * 7.5 + 18.0).max(26.0)
        });
        let label_clip = egui::Rect::from_min_max(
            rect.min + egui::vec2(10.0, 0.0),
            rect.max - egui::vec2(badge_w + 8.0, 0.0),
        );
        let galley = painter.layout_no_wrap(
            format!("{icon}  {label}"),
            egui::FontId::proportional(13.0),
            text_color,
        );
        let text_pos = egui::pos2(label_clip.left(), rect.center().y - galley.size().y * 0.5);
        ui.painter_at(label_clip)
            .galley(text_pos, galley, text_color);

        if let Some((b_text, b_col)) = badge {
            let b_rect = egui::Rect::from_center_size(
                egui::pos2(rect.right() - badge_w * 0.5 - 6.0, rect.center().y),
                egui::vec2(badge_w - 4.0, 20.0),
            );
            painter.rect(
                b_rect,
                10.0,
                b_col.gamma_multiply(0.18),
                Stroke::new(1.0, b_col.gamma_multiply(0.75)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                b_rect.center(),
                egui::Align2::CENTER_CENTER,
                b_text,
                egui::FontId::proportional(11.0),
                b_col,
            );
        }
    }

    let hover = if compact {
        format!("{label}  ({shortcut})")
    } else {
        format!("ショートカット: {shortcut}")
    };
    resp.on_hover_text(hover).clicked()
}

pub(crate) fn handle_zoom_shortcuts(ctx: &egui::Context, zoom: &mut f32) -> Option<String> {
    let mut next: Option<f32> = None;
    ctx.input(|i| {
        let cmd = i.modifiers.ctrl || i.modifiers.command;
        if !cmd {
            return;
        }
        if i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals) {
            next = Some((*zoom + 0.1).clamp(0.8, 1.4));
        } else if i.key_pressed(egui::Key::Minus) {
            next = Some((*zoom - 0.1).clamp(0.8, 1.4));
        } else if i.key_pressed(egui::Key::Num0) {
            next = Some(1.0);
        }
    });
    if let Some(new_zoom) = next
        && (new_zoom - *zoom).abs() > 0.001
    {
        *zoom = (new_zoom * 10.0).round() / 10.0;
        ctx.set_zoom_factor(*zoom);
        return Some(format!("表示倍率 {:.0}%", *zoom * 100.0));
    }
    None
}

/// Installs the palette's widget style for both themes and selects the
/// one to start in. Styling only the active theme would leave the other
/// with egui's defaults the moment the preference (or the system) changes.
pub(crate) fn apply_theme_base(ctx: &egui::Context, preference: egui::ThemePreference) {
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.set_visuals_of(theme, visuals_of(theme));
    }
    ctx.set_theme(preference);
    pal::sync(ctx);
    // Avoid double-scaling alongside `handle_zoom_shortcuts`.
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
}

/// Generous, calm metrics shared by every surface: comfortable row spacing,
/// roomy button padding and a 28px minimum hit target.
const CALM_ITEM_SPACING: egui::Vec2 = egui::vec2(10.0, 8.0);
const CALM_BUTTON_PADDING: egui::Vec2 = egui::vec2(11.0, 5.0);
const CALM_INTERACT_HEIGHT: f32 = 28.0;

/// Keeps the shared metrics in place while the window runs.
///
/// `configure_theme` installs typography after this module's palette hook, so
/// spacing is re-asserted (once, then only when something changed) whenever
/// the active theme's style drifts back to a tighter default.
pub(crate) fn ensure_calm_metrics(ctx: &egui::Context) {
    let style = ctx.style();
    let needs = style.spacing.item_spacing != CALM_ITEM_SPACING
        || style.spacing.button_padding != CALM_BUTTON_PADDING
        || style.spacing.interact_size.y < CALM_INTERACT_HEIGHT;
    if !needs {
        return;
    }
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = CALM_ITEM_SPACING;
        style.spacing.button_padding = CALM_BUTTON_PADDING;
        style.spacing.interact_size.y = style.spacing.interact_size.y.max(CALM_INTERACT_HEIGHT);
        style.spacing.menu_margin = egui::Margin::same(8);
        style.spacing.indent = 18.0;
    });
}

fn visuals_of(theme: egui::Theme) -> egui::Visuals {
    let p = pal::of(theme);
    let mut visuals = match theme {
        egui::Theme::Dark => egui::Visuals::dark(),
        egui::Theme::Light => egui::Visuals::light(),
    };
    visuals.panel_fill = p.bg;
    visuals.window_fill = p.panel;
    visuals.window_stroke = Stroke::new(1.0, p.border);
    visuals.window_corner_radius = egui::CornerRadius::same(12);
    visuals.menu_corner_radius = egui::CornerRadius::same(10);
    visuals.window_shadow = egui::epaint::Shadow {
        offset: [0, 6],
        blur: 22,
        spread: 0,
        color: p.shadow,
    };
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: p.shadow,
    };
    visuals.faint_bg_color = p.faint;
    visuals.extreme_bg_color = p.input;
    visuals.hyperlink_color = p.blue;
    // Cards, inputs and bubbles all sit on the same 8pt corner scale.
    let radius = egui::CornerRadius::same(8);
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = p.panel;
    widgets.noninteractive.weak_bg_fill = p.panel;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    widgets.noninteractive.fg_stroke.color = p.text;
    widgets.noninteractive.corner_radius = radius;
    widgets.inactive.bg_fill = p.panel_raised;
    widgets.inactive.weak_bg_fill = p.button;
    widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    widgets.inactive.fg_stroke.color = p.button_text;
    widgets.inactive.corner_radius = radius;
    widgets.hovered.bg_fill = p.widget_hover;
    widgets.hovered.weak_bg_fill = p.widget_hover;
    widgets.hovered.bg_stroke = Stroke::new(1.0, p.widget_hover_stroke);
    widgets.hovered.fg_stroke.color = p.button_text_hot;
    widgets.hovered.corner_radius = radius;
    widgets.active.bg_fill = p.widget_active;
    widgets.active.weak_bg_fill = p.widget_active;
    widgets.active.bg_stroke = Stroke::new(1.0, p.blue);
    widgets.active.fg_stroke.color = p.button_text_hot;
    widgets.active.corner_radius = radius;
    widgets.open.bg_fill = p.panel_raised;
    widgets.open.weak_bg_fill = p.button;
    widgets.open.bg_stroke = Stroke::new(1.0, p.blue);
    widgets.open.fg_stroke.color = p.text;
    widgets.open.corner_radius = radius;
    visuals.selection.bg_fill = p.selection;
    visuals.selection.stroke.color = p.on_selection;
    visuals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_markdown_headings_bullets_and_code_blocks() {
        let input = "# Title\nIntro line\nsecond line\n\n- item one\n* item two\n\n```rust\nfn main() {}\n```";
        let blocks = parse_markdown(input);
        assert_eq!(
            blocks,
            vec![
                MdBlock::Heading(1, "Title".to_owned()),
                MdBlock::Paragraph("Intro line\nsecond line".to_owned()),
                MdBlock::Bullet("item one".to_owned()),
                MdBlock::Bullet("item two".to_owned()),
                MdBlock::Code {
                    lang: Some("rust".to_owned()),
                    body: "fn main() {}".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn unclosed_code_fence_is_preserved_as_code() {
        let blocks = parse_markdown("確認コマンド:\n```sh\ncargo test");
        assert_eq!(
            blocks,
            vec![
                MdBlock::Paragraph("確認コマンド:".to_owned()),
                MdBlock::Code {
                    lang: Some("sh".to_owned()),
                    body: "cargo test".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn extracts_urls_and_strips_trailing_punctuation() {
        let text = "詳細はこちら (https://example.com/a/b?x=1)、または http://127.0.0.1:7860/status。重複 https://example.com/a/b?x=1";
        assert_eq!(
            extract_urls(text),
            vec![
                "https://example.com/a/b?x=1".to_owned(),
                "http://127.0.0.1:7860/status".to_owned(),
            ]
        );
    }

    #[test]
    fn formats_timestamps_compactly_and_safely() {
        assert_eq!(fmt_ts_compact("2026-11-25T10:05:31.123Z"), "11/25 10:05");
        assert_eq!(fmt_ts_compact("2026-01-02 09:04:00"), "01/02 09:04");
        assert_eq!(fmt_ts_compact("短い日本語時刻"), "短い日本語時刻");
        assert_eq!(fmt_ts_compact(""), "");
    }
}
