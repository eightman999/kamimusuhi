//! Task Plane panel: external agent executors, their tasks, the usage ledger
//! and per-model statistics, as served by the resident's `/v1/agents`.
//!
//! Every field of the panel document is optional on the wire; missing values
//! render as "—" and unknown costs as "不明" (never as zero).

use std::sync::mpsc::Sender;

use eframe::egui::{self, Color32, RichText, Stroke};
use kamimusuhi_runtime::agent_exec::catalog;
use serde_json::{Value, json};

use crate::palette as pal;
use crate::remote_app::chip;
use kamimusuhi_resident::remote::RemoteCommand;

const DASH: &str = "—";
const UNKNOWN: &str = "不明";
const DETAIL_W: f32 = 440.0;
const BG_TRANSPARENT: Color32 = Color32::TRANSPARENT;

/// Detail keys shown first, in this order; any other key follows.
const DETAIL_KEYS: [(&str, &str); 13] = [
    ("executor", "実行者"),
    ("model", "モデル"),
    ("model_ref", "モデル参照"),
    ("billing", "課金"),
    ("task_kind", "種類"),
    ("workspace", "作業場所"),
    ("permissions", "権限"),
    ("routing", "経路選択"),
    ("shadow_routing", "影の経路"),
    ("external_session_id", "外部セッション"),
    ("tool_calls", "ツール呼出"),
    ("continues", "継続元"),
    ("eval", "評価"),
];

pub(crate) struct AgentsPanel {
    /// Last panel document; `None` until the first fetch.
    panel: Option<Value>,
    /// The node answered 404: it has no task plane.
    absent: bool,
    selected: Option<String>,
    filter: String,
    status_filter: &'static str,
    show_executors: bool,
    instruction: String,
    reply: Option<String>,
}

impl Default for AgentsPanel {
    fn default() -> Self {
        Self {
            panel: None,
            absent: false,
            selected: None,
            filter: String::new(),
            status_filter: "all",
            show_executors: true,
            instruction: String::new(),
            reply: None,
        }
    }
}

impl AgentsPanel {
    pub(crate) fn has_selection(&self) -> bool {
        self.selected.is_some()
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// The last panel document (shared with the coding surface).
    pub(crate) fn panel(&self) -> Option<&Value> {
        self.panel.as_ref()
    }

    /// The node answered 404: it has no task plane.
    pub(crate) fn absent(&self) -> bool {
        self.absent
    }

    pub(crate) fn set_panel(&mut self, panel: Value) {
        if panel.is_null() {
            self.absent = true;
            self.panel = None;
        } else {
            self.absent = false;
            self.panel = Some(panel);
        }
    }

    pub(crate) fn set_reply(&mut self, reply: Value) {
        let text = reply["message"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| reply.to_string());
        self.reply = Some(clip(&text, 300));
    }

    /// Tasks currently in progress (for the nav badge).
    pub(crate) fn running(&self) -> usize {
        self.tasks()
            .iter()
            .filter(|t| t["status"] == "in_progress")
            .count()
    }

    fn tasks(&self) -> Vec<&Value> {
        self.panel
            .as_ref()
            .and_then(|p| p["tasks"].as_array())
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        commands: &Sender<RemoteCommand>,
        focus_search: bool,
    ) -> Option<String> {
        let mut toast: Option<String> = None;
        let send = |body: Value| {
            let _ = commands.send(RemoteCommand::Agents(body));
        };
        let all_tasks: Vec<&Value> = self
            .panel
            .as_ref()
            .and_then(|p| p["tasks"].as_array())
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let count_all = all_tasks.len();
        let count_active = all_tasks.iter().filter(|t| is_active(t)).count();
        let count_done = all_tasks.iter().filter(|t| t["status"] == "done").count();
        let count_failed = all_tasks
            .iter()
            .filter(|t| matches!(t["status"].as_str(), Some("failed" | "cancelled")))
            .count();

        ui.horizontal(|ui| {
            ui.heading(RichText::new("外部エージェント").color(pal::text()));
            if let Some(p) = &self.panel {
                let h = &p["health"];
                ui.label(
                    RichText::new(format!(
                        "実行中 {}/{} · 待機含む {} · 経路 {}",
                        num_or_dash(&h["running"]),
                        num_or_dash(&h["max_concurrent"]),
                        num_or_dash(&h["queued_or_running"]),
                        text_or_dash(&h["routing_mode"]),
                    ))
                    .small()
                    .color(pal::muted()),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("↻ 再検査").clicked() {
                    send(json!({"action": "refresh"}));
                }
                ui.add_space(8.0);
                for (key, label) in [
                    ("failed", format!("失敗 ({count_failed})")),
                    ("done", format!("完了 ({count_done})")),
                    ("active", format!("実行中 ({count_active})")),
                    ("all", format!("すべて ({count_all})")),
                ] {
                    let selected = self.status_filter == key;
                    if ui
                        .add(
                            egui::Button::new(RichText::new(label).small().color(if selected {
                                pal::on_accent()
                            } else {
                                pal::text()
                            }))
                            .fill(if selected {
                                pal::blue()
                            } else {
                                pal::panel_raised()
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if selected { pal::blue() } else { pal::border() },
                            ))
                            .corner_radius(egui::CornerRadius::same(12)),
                        )
                        .clicked()
                    {
                        self.status_filter = key;
                    }
                }
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let search_resp = ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("🔍 タスク・実行者・モデルで検索… (⌘K / /)")
                    .desired_width(300.0),
            );
            if focus_search {
                search_resp.request_focus();
            }
            if !self.filter.is_empty() && ui.small_button("✕").clicked() {
                self.filter.clear();
            }
        });
        ui.separator();
        if self.absent {
            ui.add_space(20.0);
            ui.label(RichText::new("この node には Task Plane がありません").color(pal::muted()));
            return toast;
        }
        let Some(panel) = self.panel.clone() else {
            ui.label(RichText::new("読み込み中…").color(pal::muted()));
            return toast;
        };
        if let Some(e) = panel["health"]["config_error"]
            .as_str()
            .filter(|e| !e.is_empty())
        {
            ui.label(
                RichText::new(format!("設定エラー: {e}"))
                    .small()
                    .color(pal::red()),
            );
        }

        // Collapsible executor strip so task list can use full height.
        let exec_list = panel["health"]["executors"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let exec_ok = exec_list
            .iter()
            .filter(|e| executor_state(e).0 == "OK")
            .count();
        let exec_running: u64 = exec_list.iter().filter_map(|e| e["running"].as_u64()).sum();
        ui.horizontal(|ui| {
            let arrow = if self.show_executors { "▾" } else { "▸" };
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(format!(
                            "{arrow} 実行者 ({exec_ok}/{} OK · 実行中 {exec_running})",
                            exec_list.len()
                        ))
                        .small()
                        .color(pal::text()),
                    )
                    .fill(pal::panel_raised())
                    .stroke(Stroke::new(1.0, pal::border()))
                    .corner_radius(egui::CornerRadius::same(6)),
                )
                .clicked()
            {
                self.show_executors = !self.show_executors;
            }
            if let Some(r) = &self.reply {
                ui.label(
                    RichText::new(format!("直近の操作: {r}"))
                        .small()
                        .color(pal::muted()),
                );
            }
        });
        if self.show_executors {
            ui.add_space(4.0);
            executor_strip(ui, &panel["health"]["executors"]);
        }
        ui.add_space(6.0);

        let needle = self.filter.trim().to_lowercase();
        let mut tasks: Vec<&Value> = panel["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| match self.status_filter {
                "active" => is_active(t),
                "done" => t["status"] == "done",
                "failed" => matches!(t["status"].as_str(), Some("failed" | "cancelled")),
                _ => true,
            })
            .filter(|t| {
                if needle.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {} {} {}",
                    t["id"].as_str().unwrap_or(""),
                    t["title"].as_str().unwrap_or(""),
                    t["detail"]["executor"].as_str().unwrap_or(""),
                    t["detail"]["model"].as_str().unwrap_or(""),
                    t["detail"]["task_kind"].as_str().unwrap_or(""),
                )
                .to_lowercase();
                hay.contains(&needle)
            })
            .collect();
        tasks.sort_by(|a, b| sort_key(b).cmp(sort_key(a)));
        if self
            .selected
            .as_deref()
            .is_some_and(|id| !tasks.iter().any(|t| t["id"] == id))
        {
            self.selected = None;
        }

        if let Some(id) = self.selected.clone()
            && let Some(t) = tasks.iter().find(|t| t["id"] == id.as_str())
        {
            egui::SidePanel::right("agents-detail-side")
                .frame(
                    egui::Frame::new()
                        .fill(BG_TRANSPARENT)
                        .inner_margin(egui::Margin {
                            left: 10,
                            right: 0,
                            top: 0,
                            bottom: 0,
                        }),
                )
                .resizable(true)
                .default_width(DETAIL_W)
                .min_width(300.0)
                .max_width(680.0)
                .show_inside(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("agents-detail")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let (close, copied) = self.detail(ui, t, &send);
                            if copied.is_some() {
                                toast = copied;
                            }
                            if close {
                                self.selected = None;
                            }
                        });
                });
        }

        egui::ScrollArea::vertical()
            .id_salt("agents-list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if tasks.is_empty() {
                    ui.label(RichText::new("表示するタスクはありません").color(pal::muted()));
                }
                for t in &tasks {
                    if task_row(ui, t, self.selected.as_deref()) {
                        let id = t["id"].as_str().map(str::to_owned);
                        self.selected = if self.selected == id { None } else { id };
                        self.instruction.clear();
                    }
                }
                ui.add_space(10.0);
                ledger_card(ui, &panel["ledger"]);
                ui.add_space(10.0);
                stats_card(ui, &panel["stats"]);
            });
        toast
    }

    /// Returns `(close_requested, toast_message)`.
    fn detail(
        &mut self,
        ui: &mut egui::Ui,
        t: &Value,
        send: &dyn Fn(Value),
    ) -> (bool, Option<String>) {
        let id = t["id"].as_str().unwrap_or("");
        let status = t["status"].as_str().unwrap_or("");
        let mut close = false;
        let mut toast = None;
        egui::Frame::new()
            .fill(pal::panel())
            .stroke(Stroke::new(1.0, pal::border()))
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    chip(ui, status_label(status), status_color(status));
                    ui.add(
                        egui::Label::new(RichText::new(id).small().monospace().color(pal::muted()))
                            .selectable(true),
                    );
                    if ui
                        .small_button("📋")
                        .on_hover_text("タスク ID をコピー")
                        .clicked()
                    {
                        ui.ctx().copy_text(id.to_owned());
                        toast = Some("タスク ID をコピーしました".to_owned());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        if ui.small_button("閉じる (Esc)").clicked() {
                            close = true;
                        }
                    });
                });
                ui.add(
                    egui::Label::new(
                        RichText::new(t["title"].as_str().unwrap_or(DASH))
                            .strong()
                            .size(16.0)
                            .color(pal::text()),
                    )
                    .wrap()
                    .selectable(true),
                );
                ui.add_space(6.0);

                // Actions.
                ui.horizontal_wrapped(|ui| {
                    if is_active(t)
                        && ui
                            .add(
                                egui::Button::new(RichText::new("取消").color(pal::on_accent()))
                                    .fill(pal::red()),
                            )
                            .clicked()
                    {
                        send(json!({"action": "cancel", "id": id}));
                    }
                    if is_finished(t) {
                        let current = t["result"]["feedback"].as_str();
                        for (verdict, label, color) in [
                            ("accept", "採用", pal::green()),
                            ("reject", "不採用", pal::red()),
                        ] {
                            let chosen = current == Some(verdict);
                            let text = if chosen {
                                RichText::new(format!("✔ {label}")).color(pal::on_bright())
                            } else {
                                RichText::new(label).color(color)
                            };
                            let mut button =
                                egui::Button::new(text).stroke(Stroke::new(1.0, color));
                            if chosen {
                                button = button.fill(color);
                            }
                            if ui.add(button).clicked() {
                                send(json!({"action": "feedback", "id": id, "verdict": verdict}));
                            }
                        }
                        let (label, color) = review_label(&t["detail"]["review"]);
                        chip(ui, &label, color);
                    }
                });
                if let Some(note) = t["detail"]["review"]["note"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                {
                    ui.label(
                        RichText::new(format!("澪: {note}"))
                            .small()
                            .color(pal::muted()),
                    );
                }
                if is_finished(t)
                    && t["result"]["session_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                {
                    let edit = ui.add(
                        egui::TextEdit::multiline(&mut self.instruction)
                            .hint_text("同じセッションで続けて依頼する内容 (⌘/Ctrl+Enter で送信)")
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    let shortcut = edit.has_focus()
                        && ui.ctx().input(|i| {
                            i.key_pressed(egui::Key::Enter)
                                && (i.modifiers.ctrl || i.modifiers.command)
                        });
                    if (ui
                        .add(
                            egui::Button::new(RichText::new("続けて依頼").color(pal::on_accent()))
                                .fill(pal::blue()),
                        )
                        .clicked()
                        || shortcut)
                        && !self.instruction.trim().is_empty()
                    {
                        send(json!({"action": "continue", "id": id,
                            "instruction": self.instruction.trim()}));
                        self.instruction.clear();
                    }
                }
                ui.add_space(8.0);

                section(ui, "概要");
                let mut rows: Vec<(String, String)> = vec![
                    ("担当".into(), text_or_dash(&t["owner"])),
                    ("作成".into(), timestamp(&t["created"])),
                    ("更新".into(), timestamp(&t["updated"])),
                    ("終了".into(), timestamp(&t["finished"])),
                    ("所要".into(), fmt_duration(t["duration_secs"].as_f64())),
                    ("依存".into(), list_or_dash(&t["depends_on"])),
                ];
                let detail = &t["detail"];
                for (k, label) in DETAIL_KEYS {
                    rows.push((label.into(), text_or_dash(&detail[k])));
                }
                for (k, v) in detail.as_object().into_iter().flatten() {
                    if !DETAIL_KEYS.iter().any(|(key, _)| key == k) {
                        rows.push((k.clone(), text_or_dash(v)));
                    }
                }
                kv_grid(ui, ("agent-kv", id), &rows);

                ui.add_space(8.0);
                section(ui, "経過メモ");
                let notes: Vec<&Value> = t["notes"].as_array().into_iter().flatten().collect();
                if notes.is_empty() {
                    ui.label(RichText::new(DASH).small().color(pal::muted()));
                }
                for n in notes.iter().rev() {
                    ui.label(
                        RichText::new(format!(
                            "{} [{}] {}",
                            timestamp(&n["at"]),
                            n["by"].as_str().unwrap_or(DASH),
                            n["text"].as_str().unwrap_or("")
                        ))
                        .small()
                        .color(pal::text()),
                    );
                }

                ui.add_space(8.0);
                section(ui, "結果");
                if let Some(msg) = result_block(ui, id, &t["result"]) {
                    toast = Some(msg);
                }
            });
        (close, toast)
    }
}

// ── pieces ─────────────────────────────────────────────────────────────────

fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).small().strong().color(pal::muted()));
}

fn kv_grid(ui: &mut egui::Ui, id: impl std::hash::Hash, rows: &[(String, String)]) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([10.0, 4.0])
        .show(ui, |ui| {
            for (k, v) in rows {
                ui.label(RichText::new(k).small().color(pal::muted()));
                ui.add(
                    egui::Label::new(RichText::new(v).small().color(pal::text()))
                        .wrap()
                        .selectable(true),
                );
                ui.end_row();
            }
        });
}

fn executor_strip(ui: &mut egui::Ui, executors: &Value) {
    let list: Vec<&Value> = executors.as_array().into_iter().flatten().collect();
    if list.is_empty() {
        ui.label(
            RichText::new("実行者が設定されていません")
                .small()
                .color(pal::muted()),
        );
        return;
    }
    let cols = ((ui.available_width() / 245.0).floor() as usize).clamp(1, list.len().clamp(1, 4));
    for chunk in list.chunks(cols) {
        ui.columns(cols, |columns| {
            for (col_ui, e) in columns.iter_mut().zip(chunk.iter()) {
                let (state, color) = executor_state(e);
                egui::Frame::new()
                    .fill(pal::panel_raised())
                    .stroke(Stroke::new(1.0, color.gamma_multiply(0.7)))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(8.0)
                    .show(col_ui, |ui| {
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("●").color(color));
                                ui.label(
                                    RichText::new(text_or_dash(&e["name"]))
                                        .strong()
                                        .color(pal::text()),
                                );
                                ui.label(RichText::new(state).small().color(color));
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "{} / {} · 実行 {}/{}",
                                        text_or_dash(&e["adapter"]),
                                        text_or_dash(&e["protocol"]),
                                        num_or_dash(&e["running"]),
                                        num_or_dash(&e["max_concurrent"]),
                                    ))
                                    .small()
                                    .color(pal::muted()),
                                )
                                .truncate(),
                            );
                            let models = match &e["models"] {
                                Value::Array(a) => a.len().to_string(),
                                Value::Object(o) => o.len().to_string(),
                                other => num_or_dash(other),
                            };
                            // Billing is per model; the executor-wide fallback only
                            // matters when it is declared.
                            let billing = match e["default_billing"].as_str() {
                                None | Some("unknown") => "課金はモデル別".to_owned(),
                                Some(b) => b.to_owned(),
                            };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "モデル {models} · 既定 {} · {billing}",
                                        text_or_dash(&e["default_model"]),
                                    ))
                                    .small()
                                    .color(pal::muted()),
                                )
                                .truncate(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "harness {}",
                                        text_or_dash(&e["harness_version"])
                                    ))
                                    .small()
                                    .color(pal::muted()),
                                )
                                .truncate(),
                            );
                            let sup = &e["supervisor"];
                            if sup.is_object() {
                                let st = sup["state"].as_str().unwrap_or(DASH);
                                let color = match st {
                                    "running" => pal::green(),
                                    "starting" => pal::amber(),
                                    "failed" => pal::red(),
                                    _ => pal::muted(),
                                };
                                let conns = sup["connections"]
                                    .as_u64()
                                    .map(|n| format!(" · 接続 {n}"))
                                    .unwrap_or_default();
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "監督 {} {st}{conns}",
                                            text_or_dash(&sup["kind"])
                                        ))
                                        .small()
                                        .color(color),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(text_or_dash(&sup["detail"]));
                            }
                            if let Some(msg) = e["detail"].as_str().filter(|s| !s.is_empty()) {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(clip(msg, 72)).small().color(pal::muted()),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(msg);
                            }
                            if let Some(msg) = e["catalog_error"].as_str().filter(|s| !s.is_empty())
                            {
                                let (text, color) = if needs_login(e) {
                                    (
                                        format!(
                                            "ログインが必要（{} のホストで一度ログイン）",
                                            text_or_dash(&e["name"])
                                        ),
                                        pal::amber(),
                                    )
                                } else if msg == catalog::NO_DISCOVERY {
                                    (
                                        "モデル一覧なし（harness 既定モデル）".to_owned(),
                                        pal::muted(),
                                    )
                                } else {
                                    (format!("モデル一覧: {}", clip(msg, 64)), pal::amber())
                                };
                                ui.add(
                                    egui::Label::new(RichText::new(text).small().color(color))
                                        .truncate(),
                                )
                                .on_hover_text(msg);
                            }
                        });
                    });
            }
        });
        ui.add_space(6.0);
    }
}

/// Returns true when the row was clicked.
fn task_row(ui: &mut egui::Ui, t: &Value, selected: Option<&str>) -> bool {
    let id = t["id"].as_str().unwrap_or("");
    let status = t["status"].as_str().unwrap_or("");
    let color = status_color(status);
    let is_selected = selected == Some(id);
    let d = &t["detail"];
    let inner = egui::Frame::new()
        .fill(if is_selected {
            pal::selected()
        } else {
            pal::panel()
        })
        .stroke(Stroke::new(
            if is_selected { 2.0 } else { 1.0 },
            if is_selected {
                pal::blue()
            } else {
                pal::border()
            },
        ))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("●").color(color));
                ui.label(RichText::new(status_label(status)).small().color(color));
                ui.add(
                    egui::Label::new(
                        RichText::new(t["title"].as_str().unwrap_or(DASH))
                            .strong()
                            .color(pal::text()),
                    )
                    .truncate(),
                );
            });
            let mut meta = format!(
                "{} · {} · {} · {} · ツール {}",
                text_or_dash(&d["executor"]),
                text_or_dash(&d["model"]),
                text_or_dash(&d["billing"]),
                fmt_duration(t["duration_secs"].as_f64()),
                num_or_dash(&d["tool_calls"]),
            );
            let files_n = t["result"]["files_changed"].as_array().map_or(0, Vec::len);
            if files_n > 0 {
                meta.push_str(&format!(" · 📄 {files_n}"));
            }
            let cost = &t["result"]["cost"];
            if cost["reported_usd"].is_number() {
                meta.push_str(&format!(" · 報告 {}", fmt_usd(&cost["reported_usd"])));
            } else if cost["estimated_usd"].is_number() {
                meta.push_str(&format!(" · 推定 {}", fmt_usd(&cost["estimated_usd"])));
            }
            if t["result"]["read_only_violation"].as_bool() == Some(true) {
                meta.push_str(" · ⚠ 読み取り専用違反");
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(meta).small().color(pal::muted()));
                if is_finished(t) {
                    let (rlabel, rcolor) = review_label(&d["review"]);
                    chip(ui, &rlabel, rcolor);
                    match t["result"]["feedback"].as_str() {
                        Some("accept") => chip(ui, "✔ 採用", pal::green()),
                        Some("reject") => chip(ui, "✖ 不採用", pal::red()),
                        _ => {}
                    }
                }
            });
        });
    ui.add_space(4.0);
    let resp = ui.interact(
        inner.response.rect,
        egui::Id::new(("agent-task", id)),
        egui::Sense::click(),
    );
    if resp.hovered() && !is_selected {
        ui.painter().rect_stroke(
            inner.response.rect,
            8.0,
            Stroke::new(1.2, pal::widget_hover_stroke()),
            egui::StrokeKind::Inside,
        );
    }
    resp.clicked()
}

fn result_block(ui: &mut egui::Ui, id: &str, result: &Value) -> Option<String> {
    let mut toast = None;
    if !result.is_object() {
        ui.label(
            RichText::new("結果はまだありません")
                .small()
                .color(pal::muted()),
        );
        return toast;
    }
    if result["read_only_violation"].as_bool() == Some(true) {
        ui.label(
            RichText::new("⚠ 読み取り専用のはずのタスクがファイルを変更しました")
                .strong()
                .color(pal::red()),
        );
    }
    if let Some(e) = result["error"].as_str().filter(|e| !e.is_empty()) {
        ui.add(
            egui::Label::new(
                RichText::new(format!("エラー: {e}"))
                    .small()
                    .color(pal::red()),
            )
            .wrap()
            .selectable(true),
        );
    }
    let summary = result["summary"].as_str().unwrap_or("");
    egui::Frame::new()
        .fill(pal::panel_raised())
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(8.0)
        .show(ui, |ui| {
            if !summary.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("要約").small().color(pal::muted()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("📋 要約をコピー").clicked() {
                            ui.ctx().copy_text(summary.to_owned());
                            toast = Some("要約をコピーしました".to_owned());
                        }
                    });
                });
                ui.add_space(2.0);
            }
            egui::ScrollArea::vertical()
                .id_salt(("agent-summary", id))
                .max_height(240.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        egui::Label::new(
                            RichText::new(if summary.is_empty() { DASH } else { summary })
                                .color(pal::text()),
                        )
                        .wrap()
                        .selectable(true),
                    );
                });
        });
    ui.add_space(6.0);
    let cost = &result["cost"];
    let rows: Vec<(String, String)> = vec![
        ("使用量".into(), fmt_usage(&result["usage"])),
        (
            "費用".into(),
            format!(
                "報告 {} · 推定 {} · {}",
                fmt_usd(&cost["reported_usd"]),
                fmt_usd(&cost["estimated_usd"]),
                text_or_dash(&cost["billing"])
            ),
        ),
        (
            "変更ファイル".into(),
            list_or_dash(&result["files_changed"]),
        ),
        ("ツール活動".into(), list_or_dash(&result["tool_activity"])),
        ("セッション".into(), text_or_dash(&result["session_id"])),
        ("証跡".into(), text_or_dash(&result["evidence_id"])),
        ("評価".into(), text_or_dash(&result["eval"])),
        (
            "あなたの採否".into(),
            match result["feedback"].as_str() {
                Some("accept") => "採用".into(),
                Some("reject") => "不採用".into(),
                _ => text_or_dash(&result["feedback"]),
            },
        ),
    ];
    kv_grid(ui, ("agent-result", id), &rows);
    toast
}

fn ledger_card(ui: &mut egui::Ui, ledger: &Value) {
    crate::app::card(ui, "利用台帳", |ui| {
        if !ledger.is_object() {
            ui.label(RichText::new(DASH).small().color(pal::muted()));
            return;
        }
        ui.label(
            RichText::new(format!(
                "今日 {} · 今月 {}",
                text_or_dash(&ledger["day"]),
                text_or_dash(&ledger["month"])
            ))
            .small()
            .color(pal::muted()),
        );
        let (today, month, quotas) = (&ledger["today"], &ledger["this_month"], &ledger["quotas"]);
        let mut names: Vec<String> = [today, month, quotas]
            .iter()
            .flat_map(|v| v.as_object().into_iter().flatten().map(|(k, _)| k.clone()))
            .filter(|k| k != "_total")
            .collect();
        names.sort();
        names.dedup();
        if names.is_empty() && quotas.get("_total").is_none() {
            ui.label(
                RichText::new("記録はまだありません")
                    .small()
                    .color(pal::muted()),
            );
            return;
        }
        let total = quotas.get("_total").is_some() || names.len() > 1;
        egui::Grid::new("agent-ledger")
            .num_columns(6)
            .spacing([14.0, 4.0])
            .striped(true)
            .show(ui, |ui| {
                for h in [
                    "実行者",
                    "今日 件数",
                    "今日 費用",
                    "今日 tokens",
                    "今月 件数",
                    "今月 費用",
                ] {
                    ui.label(RichText::new(h).small().strong().color(pal::muted()));
                }
                ui.end_row();
                let rows = names
                    .iter()
                    .map(|n| (n.as_str(), today[n].clone(), month[n].clone()))
                    .chain(total.then(|| {
                        (
                            "_total",
                            today
                                .get("_total")
                                .cloned()
                                .unwrap_or_else(|| sum_usage(today)),
                            month
                                .get("_total")
                                .cloned()
                                .unwrap_or_else(|| sum_usage(month)),
                        )
                    }))
                    .collect::<Vec<_>>();
                for (name, d, m) in rows {
                    let q = &quotas[name];
                    let label = if name == "_total" { "合計" } else { name };
                    ui.label(RichText::new(label).small().strong().color(pal::text()));
                    for cell in [
                        fmt_count_quota(&d["tasks"], &q["max_tasks_per_day"]),
                        fmt_usd_quota(&d["usd"], &d["unpriced"], &q["max_usd_per_day"]),
                        fmt_tokens_quota(&d["tokens"], &q["max_tokens_per_day"]),
                        fmt_count_quota(&m["tasks"], &q["max_tasks_per_month"]),
                        fmt_usd_quota(&m["usd"], &m["unpriced"], &q["max_usd_per_month"]),
                    ] {
                        ui.label(RichText::new(cell).small().color(pal::text()));
                    }
                    ui.end_row();
                }
            });
    });
}

fn stats_card(ui: &mut egui::Ui, stats: &Value) {
    crate::app::card(ui, "実績（モデル × ハーネス）", |ui| {
        let rows: Vec<&Value> = stats.as_array().into_iter().flatten().collect();
        if rows.is_empty() {
            ui.label(
                RichText::new("実績はまだありません")
                    .small()
                    .color(pal::muted()),
            );
            return;
        }
        egui::ScrollArea::horizontal()
            .id_salt("agent-stats")
            .show(ui, |ui| {
                egui::Grid::new("agent-stats-grid")
                    .num_columns(9)
                    .spacing([12.0, 4.0])
                    .striped(true)
                    .show(ui, |ui| {
                        for h in [
                            "種類",
                            "実行者",
                            "モデル",
                            "n",
                            "成功",
                            "採用/不採用",
                            "中央値",
                            "平均費用",
                            "score",
                        ] {
                            ui.label(RichText::new(h).small().strong().color(pal::muted()));
                        }
                        ui.end_row();
                        for s in rows {
                            for cell in [
                                text_or_dash(&s["task_kind"]),
                                text_or_dash(&s["executor"]),
                                text_or_dash(&s["model"]),
                                num_or_dash(&s["n"]),
                                fmt_success(&s["succeeded"], &s["n"]),
                                format!(
                                    "{}/{}",
                                    num_or_dash(&s["accepted"]),
                                    num_or_dash(&s["rejected"])
                                ),
                                fmt_duration(s["median_ms"].as_f64().map(|ms| ms / 1000.0)),
                                fmt_usd(&s["mean_usd"]),
                                s["score"]
                                    .as_f64()
                                    .map_or_else(|| DASH.to_owned(), |x| format!("{x:.2}")),
                            ] {
                                ui.label(RichText::new(cell).small().color(pal::text()));
                            }
                            ui.end_row();
                        }
                    });
            });
    });
}

// ── pure helpers ───────────────────────────────────────────────────────────

pub(crate) fn is_active(t: &Value) -> bool {
    matches!(t["status"].as_str(), Some("waiting" | "in_progress"))
}

fn is_finished(t: &Value) -> bool {
    matches!(t["status"].as_str(), Some("done" | "failed" | "cancelled"))
}

fn sort_key(t: &Value) -> &str {
    t["created"]
        .as_str()
        .or_else(|| t["updated"].as_str())
        .unwrap_or("")
}

pub(crate) fn status_label(status: &str) -> &str {
    match status {
        "waiting" => "待機",
        "in_progress" => "実行中",
        "done" => "完了",
        "failed" => "失敗",
        "cancelled" => "取消",
        "" => DASH,
        other => other,
    }
}

pub(crate) fn status_color(status: &str) -> Color32 {
    match status {
        "waiting" => pal::violet(),
        "in_progress" => pal::blue(),
        "done" => pal::green(),
        "failed" => pal::red(),
        _ => pal::muted(),
    }
}

/// Whether the executor waits for the operator to log in. Older nodes do
/// not send `needs_login`, so the discovery error is read as well.
fn needs_login(e: &Value) -> bool {
    e["needs_login"].as_bool().unwrap_or(false)
        || e["catalog_error"]
            .as_str()
            .is_some_and(catalog::needs_login)
}

/// A discovery error that means more than "no model list".
fn catalog_problem(e: &Value) -> Option<&str> {
    e["catalog_error"]
        .as_str()
        .filter(|m| !m.is_empty() && *m != catalog::NO_DISCOVERY)
}

/// The individual's review of a finished task (`detail.review`).
pub(crate) fn review_label(review: &Value) -> (String, Color32) {
    if review.is_null() {
        return ("澪の評価: 待ち".to_owned(), pal::muted());
    }
    match review["verdict"].as_str() {
        Some("accept") => ("澪の評価: 採用".to_owned(), pal::green()),
        Some("reject") => ("澪の評価: 不採用".to_owned(), pal::red()),
        _ => ("澪の評価: 保留".to_owned(), pal::amber()),
    }
}

pub(crate) fn executor_state(e: &Value) -> (&'static str, Color32) {
    if e["enabled"].as_bool() == Some(false) {
        ("無効", pal::muted())
    } else if e["ok"].as_bool() != Some(true) {
        ("未検出", pal::red())
    } else if needs_login(e) {
        ("要ログイン", pal::amber())
    } else if catalog_problem(e).is_some() {
        ("一覧取得失敗", pal::amber())
    } else {
        ("OK", pal::green())
    }
}

pub(crate) fn clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut s: String = text.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

/// Any JSON value as display text; null / missing / empty → "—".
pub(crate) fn text_or_dash(v: &Value) -> String {
    match v {
        Value::Null => DASH.to_owned(),
        Value::String(s) if s.is_empty() => DASH.to_owned(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "はい" } else { "いいえ" }.to_owned(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn num_or_dash(v: &Value) -> String {
    if v.is_number() {
        v.to_string()
    } else {
        DASH.to_owned()
    }
}

fn list_or_dash(v: &Value) -> String {
    match v.as_array() {
        Some(a) if !a.is_empty() => a.iter().map(text_or_dash).collect::<Vec<_>>().join("\n"),
        Some(_) => DASH.to_owned(),
        None => text_or_dash(v),
    }
}

fn timestamp(v: &Value) -> String {
    v.as_str()
        .filter(|s| !s.is_empty())
        .map_or_else(|| DASH.to_owned(), |s| s.replace('T', " "))
}

/// Dollar amount; a missing / null price is unknown, never zero.
pub(crate) fn fmt_usd(v: &Value) -> String {
    match v.as_f64() {
        Some(x) if x == 0.0 || x.abs() >= 0.01 => format!("${x:.2}"),
        Some(x) => format!("${x:.4}"),
        None => UNKNOWN.to_owned(),
    }
}

fn fmt_tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

pub(crate) fn fmt_usage(usage: &Value) -> String {
    let part = |key: &str| {
        usage[key]
            .as_u64()
            .map_or_else(|| DASH.to_owned(), fmt_tokens)
    };
    format!(
        "入力 {} · 出力 {} · cache読 {} · cache書 {}",
        part("input_tokens"),
        part("output_tokens"),
        part("cache_read_tokens"),
        part("cache_write_tokens"),
    )
}

pub(crate) fn fmt_duration(secs: Option<f64>) -> String {
    let Some(secs) = secs.filter(|s| s.is_finite() && *s >= 0.0) else {
        return DASH.to_owned();
    };
    let s = secs.round() as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
    }
}

fn fmt_success(succeeded: &Value, n: &Value) -> String {
    match (succeeded.as_u64(), n.as_u64()) {
        (Some(ok), Some(n)) if n > 0 => {
            format!("{ok} ({:.0}%)", ok as f64 * 100.0 / n as f64)
        }
        (Some(ok), _) => ok.to_string(),
        _ => DASH.to_owned(),
    }
}

fn fmt_count_quota(used: &Value, max: &Value) -> String {
    let used = used.as_u64().unwrap_or(0);
    match max.as_u64() {
        Some(max) => format!("{used}/{max} 件"),
        None => format!("{used} 件"),
    }
}

fn fmt_usd_quota(used: &Value, unpriced: &Value, max: &Value) -> String {
    // No entry at all: nothing was spent (zero tasks), not an unknown price.
    let mut out = if used.is_null() {
        "$0.00".to_owned()
    } else {
        fmt_usd(used)
    };
    if max.is_number() {
        out = format!("{out}/{}", fmt_usd(max));
    }
    if let Some(n) = unpriced.as_u64().filter(|n| *n > 0) {
        out.push_str(&format!(" (+{n} 件{UNKNOWN})"));
    }
    out
}

fn fmt_tokens_quota(used: &Value, max: &Value) -> String {
    let used = fmt_tokens(used.as_u64().unwrap_or(0));
    match max.as_u64() {
        Some(max) => format!("{used}/{}", fmt_tokens(max)),
        None => used,
    }
}

/// Sum of per-executor ledger entries (for the total row).
fn sum_usage(per_executor: &Value) -> Value {
    let (mut tasks, mut usd, mut tokens, mut unpriced) = (0u64, 0f64, 0u64, 0u64);
    for (_, e) in per_executor.as_object().into_iter().flatten() {
        tasks += e["tasks"].as_u64().unwrap_or(0);
        usd += e["usd"].as_f64().unwrap_or(0.0);
        tokens += e["tokens"].as_u64().unwrap_or(0);
        unpriced += e["unpriced"].as_u64().unwrap_or(0);
    }
    json!({"tasks": tasks, "usd": usd, "tokens": tokens, "unpriced": unpriced})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_out_and_listless_harnesses_are_told_apart() {
        let ok = json!({"enabled": true, "ok": true});
        assert_eq!(executor_state(&ok).0, "OK");
        let listless = json!({"enabled": true, "ok": true,
                              "catalog_error": "no model discovery configured"});
        assert_eq!(executor_state(&listless).0, "OK");
        let devin = json!({"enabled": true, "ok": true, "catalog_error":
            "discovery Exited exit Some(1): Error: Not logged in. Run `devin auth login`"});
        assert_eq!(executor_state(&devin).0, "要ログイン");
        let agy = json!({"enabled": true, "ok": true, "catalog_error":
            "Error: Please sign in to view available models."});
        assert_eq!(executor_state(&agy).0, "要ログイン");
        let broken = json!({"enabled": true, "ok": true, "catalog_error": "timeout"});
        assert_eq!(executor_state(&broken).0, "一覧取得失敗");
        assert_eq!(executor_state(&json!({"enabled": false})).0, "無効");
        assert_eq!(
            executor_state(&json!({"enabled": true, "ok": false})).0,
            "未検出"
        );
    }

    #[test]
    fn unknown_cost_is_never_zero() {
        assert_eq!(fmt_usd(&Value::Null), "不明");
        assert_eq!(fmt_usd(&json!({})["reported_usd"]), "不明");
        assert_eq!(fmt_usd(&json!(0.0)), "$0.00");
        assert_eq!(fmt_usd(&json!(0.1234)), "$0.12");
        assert_eq!(fmt_usd(&json!(0.0042)), "$0.0042");
    }

    #[test]
    fn usage_and_durations_render_missing_as_dash() {
        assert_eq!(
            fmt_usage(&json!({"input_tokens": 12_345, "output_tokens": 800})),
            "入力 12.3k · 出力 800 · cache読 — · cache書 —"
        );
        assert_eq!(
            fmt_usage(&Value::Null),
            "入力 — · 出力 — · cache読 — · cache書 —"
        );
        assert_eq!(fmt_duration(None), "—");
        assert_eq!(fmt_duration(Some(42.4)), "42s");
        assert_eq!(fmt_duration(Some(185.0)), "3m05s");
        assert_eq!(fmt_duration(Some(3720.0)), "1h02m");
        assert_eq!(text_or_dash(&Value::Null), "—");
        assert_eq!(text_or_dash(&json!("")), "—");
    }

    #[test]
    fn ledger_quota_formatting() {
        assert_eq!(fmt_count_quota(&json!(3), &json!(20)), "3/20 件");
        assert_eq!(fmt_count_quota(&json!(3), &Value::Null), "3 件");
        assert_eq!(
            fmt_usd_quota(&json!(0.12), &json!(0), &json!(1.0)),
            "$0.12/$1.00"
        );
        assert_eq!(
            fmt_usd_quota(&json!(0.0), &json!(2), &Value::Null),
            "$0.00 (+2 件不明)"
        );
        assert_eq!(
            fmt_tokens_quota(&json!(1500), &json!(100_000)),
            "1.5k/100.0k"
        );
        let total = sum_usage(&json!({
            "a": {"tasks": 2, "usd": 0.5, "tokens": 10, "unpriced": 1},
            "b": {"tasks": 1, "usd": 0.25}
        }));
        assert_eq!(total["tasks"], 3);
        assert_eq!(total["unpriced"], 1);
        assert_eq!(fmt_usd(&total["usd"]), "$0.75");
    }
}
