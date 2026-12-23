//! Resident-mode window: conversation with the always-on individual, its
//! approval queue, system status and tool catalog.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Stroke};
use eframe::{App, Frame, NativeOptions};
use serde_json::Value;

use crate::app::{card, configure_theme};
use crate::coding_panel::CodingPanel;
use crate::palette as pal;
use crate::task_panel::AgentsPanel;
use crate::ui_helpers::{
    Toast, centered_column, filter_chip, fmt_ts_compact, handle_zoom_shortcuts, icon_button,
    nav_item, render_markdown, section_header, show_toast, small_colored,
};
use kamimusuhi_resident::remote::{RemoteCommand, RemoteConfig, RemoteEvent, receipt_notice};

/// The individual accepts at most this much per turn (runtime contract).
const MAX_INPUT_BYTES: usize = kamimusuhi_runtime::dialogue::MAX_INPUT_BYTES;

/// Comfortable reading column for the conversation and its composer.
const CHAT_COLUMN_W: f32 = 820.0;
/// Sidebar widths: a comfortable expanded rail and a compact icon rail.
const SIDEBAR_W: f32 = 228.0;
const SIDEBAR_RAIL_W: f32 = 58.0;

/// The two faces of the window: conversation with the individual, or
/// Codex-style project work on the task plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Dialogue,
    Coding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolPolicyFilter {
    All,
    Used,
    Direct,
    Judge,
    Approval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolPolicyKind {
    Direct,
    Identity,
    Judge,
    Approval,
}

#[derive(Debug, Clone, Default)]
struct ToolUsageStat {
    calls: usize,
    failures: usize,
    total_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Chat,
    Tasks,
    Agents,
    Approvals,
    Memory,
    Status,
    Tools,
}

#[derive(Debug, Clone)]
enum Entry {
    User {
        text: String,
        at: Option<String>,
        subject: Option<String>,
    },
    Assistant {
        text: String,
        meta: Option<Value>,
    },
    Notice {
        text: String,
        color: Color32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskViewMode {
    List,
    Board,
    Map,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskStatusFilter {
    All,
    Active,
    Attention,
    Waiting,
    Failed,
    Done,
}

pub fn run(
    commands: Sender<RemoteCommand>,
    events: Receiver<RemoteEvent>,
    subject: String,
    initial_url: Option<String>,
    initial_view: Option<&str>,
    theme: egui::ThemePreference,
) -> Result<(), String> {
    let view = match initial_view {
        Some("tasks" | "map") => View::Tasks,
        Some("agents") => View::Agents,
        Some("approvals") => View::Approvals,
        Some("memory" | "self") => View::Memory,
        Some("status") => View::Status,
        Some("tools") => View::Tools,
        _ => View::Chat,
    };
    let options = NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 880.0])
            .with_min_inner_size([900.0, 600.0])
            .with_title("澪 (Mio) — Kamimusuhi 常駐個体"),
        ..Default::default()
    };
    eframe::run_native(
        "Kamimusuhi Resident",
        options,
        Box::new(move |cc| {
            configure_theme(&cc.egui_ctx, theme);
            let mut app = RemoteApp::new(commands, events, subject, initial_url);
            app.view = view;
            if initial_view == Some("map") {
                app.task_view = TaskViewMode::Map;
            }
            if matches!(initial_view, Some("coding" | "code" | "project")) {
                app.mode = Mode::Coding;
            }
            app.focus_chat_input = view == View::Chat && app.mode == Mode::Dialogue;
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}

struct RemoteApp {
    commands: Sender<RemoteCommand>,
    events: Receiver<RemoteEvent>,
    subject: String,
    subjects: Vec<String>,
    subject_draft: String,
    drafts: HashMap<String, String>,
    history_subject: Option<String>,
    configured_url: Option<String>,
    url_draft: String,
    url: Option<String>,
    mode: Mode,
    view: View,
    entries: Vec<Entry>,
    input: String,
    chat_filter: String,
    /// The in-chat search field is opt-in (⌘K / `/` / the top-bar 🔍), so it
    /// never eats vertical space from the conversation.
    show_chat_search: bool,
    scroll_chat_bottom: bool,
    busy_since: Option<Instant>,
    error: Option<String>,
    last_failed_text: Option<String>,
    sent_history: Vec<String>,
    history_cursor: Option<usize>,
    send_on_enter: bool,
    compact_meta: bool,
    sidebar_compact: bool,
    ui_zoom: f32,
    show_settings: bool,
    focus_chat_input: bool,
    focus_search: bool,
    toast: Option<Toast>,
    status: Option<Value>,
    status_at: Option<Instant>,
    approvals: Vec<Value>,
    announced: HashSet<String>,
    /// Decisions (commitments) and ended delegated tasks already announced;
    /// `None` until the first listing, which is taken as already known.
    attention: Option<HashSet<String>>,
    ended: Option<HashSet<String>>,
    deciding: HashSet<String>,
    last_decisions: Vec<(String, Value)>,
    tools: Option<Value>,
    tool_filter: String,
    /// Selected tool group: `"all"`, `"builtin"`, or an MCP server id.
    tool_server: String,
    /// Policy/usage filter in the Tools catalog.
    tool_policy_filter: ToolPolicyFilter,
    /// Currently inspected tool name in the Tools detail drawer.
    selected_tool: Option<String>,
    /// Whether the Libraries & MCP server cards above the tool list are expanded.
    tools_show_infra: bool,
    tasks: Vec<Value>,
    task_filter: String,
    task_kind_filter: String,
    task_status_filter: TaskStatusFilter,
    task_hide_logs: bool,
    collapsed_lanes: HashSet<String>,
    expanded_done_lane: bool,
    expanded_notes_task: Option<String>,
    selected_task: Option<String>,
    show_done: bool,
    new_task_title: String,
    new_task_after_selected: bool,
    task_note: String,
    task_view: TaskViewMode,
    map_zoom: f32,
    /// Layout of the visible task graph from the last map frame.
    map_layout_cache: MapLayoutCache,
    /// Lookup tables over `tasks`, rebuilt only when the list is replaced.
    task_index: TaskIndex,
    agents: AgentsPanel,
    coding: CodingPanel,
    memory: Option<Value>,
    self_notes: Option<Value>,
    memory_domain: &'static str,
    memory_filter: String,
}

impl RemoteApp {
    fn new(
        commands: Sender<RemoteCommand>,
        events: Receiver<RemoteEvent>,
        subject: String,
        initial_url: Option<String>,
    ) -> Self {
        let url_draft = initial_url.as_deref().unwrap_or("").to_owned();
        Self {
            commands,
            events,
            subject,
            subjects: Vec::new(),
            subject_draft: String::new(),
            drafts: HashMap::new(),
            history_subject: None,
            configured_url: initial_url,
            url_draft,
            url: None,
            mode: Mode::Dialogue,
            view: View::Chat,
            entries: Vec::new(),
            input: String::new(),
            chat_filter: String::new(),
            show_chat_search: false,
            scroll_chat_bottom: false,
            busy_since: None,
            error: None,
            last_failed_text: None,
            sent_history: Vec::new(),
            history_cursor: None,
            send_on_enter: false,
            // Replies start quiet: route/tool trivia stays collapsed until
            // the operator asks for it.
            compact_meta: true,
            sidebar_compact: false,
            ui_zoom: 1.0,
            show_settings: false,
            focus_chat_input: true,
            focus_search: false,
            toast: None,
            status: None,
            status_at: None,
            approvals: Vec::new(),
            announced: HashSet::new(),
            attention: None,
            ended: None,
            deciding: HashSet::new(),
            last_decisions: Vec::new(),
            tools: None,
            tool_filter: String::new(),
            tool_server: "all".to_owned(),
            tool_policy_filter: ToolPolicyFilter::All,
            selected_tool: None,
            tools_show_infra: false,
            tasks: Vec::new(),
            task_filter: String::new(),
            task_kind_filter: "all".to_owned(),
            task_status_filter: TaskStatusFilter::All,
            task_hide_logs: true,
            collapsed_lanes: HashSet::new(),
            expanded_done_lane: false,
            expanded_notes_task: None,
            selected_task: None,
            show_done: true,
            new_task_title: String::new(),
            new_task_after_selected: false,
            task_note: String::new(),
            task_view: TaskViewMode::List,
            map_zoom: 1.0,
            map_layout_cache: MapLayoutCache::new(),
            task_index: TaskIndex::default(),
            agents: AgentsPanel::default(),
            coding: CodingPanel::default(),
            memory: None,
            self_notes: None,
            memory_domain: "all",
            memory_filter: String::new(),
        }
    }

    fn pending(&self) -> Vec<&Value> {
        self.approvals
            .iter()
            .filter(|a| a["state"] == "pending")
            .collect()
    }

    fn pending_proposals_count(&self) -> usize {
        self.memory
            .as_ref()
            .and_then(|m| m["pending_proposals"].as_array())
            .map_or(0, Vec::len)
    }

    fn load_history_entries(&mut self, history: &[Value]) {
        self.entries.clear();
        for turn in history {
            let subj = turn["subject"].as_str().map(str::to_owned);
            self.entries.push(Entry::User {
                text: turn["message"].as_str().unwrap_or("").to_owned(),
                at: turn["ts"].as_str().map(str::to_owned),
                subject: subj,
            });
            if let Some(text) = turn["response"].as_str().filter(|s| !s.is_empty()) {
                self.entries.push(Entry::Assistant {
                    text: text.to_owned(),
                    meta: Some(turn.clone()),
                });
            }
            if let Some(text) = receipt_notice(turn) {
                self.entries.push(Entry::Notice {
                    text: text.into(),
                    color: pal::red(),
                });
            }
        }
        if !self.entries.is_empty() {
            self.entries.push(Entry::Notice {
                text: "── ここまでが保存済みの会話です ──".to_owned(),
                color: pal::muted(),
            });
        }
    }

    fn switch_subject(&mut self, next: String) {
        let trimmed = next.trim().to_owned();
        if trimmed.is_empty() || trimmed == self.subject {
            return;
        }
        if self.busy_since.is_some() {
            self.error = Some("応答を待ってから会話を切り替えてください。".into());
            return;
        }
        if !matches!(trimmed.as_str(), "*" | "all")
            && !kamimusuhi_resident::dialogue::valid_subject(&trimmed)
        {
            self.error = Some(
                "会話名は先頭を半角英数字にし、半角英数字と . _ - を64文字以内で使ってください。"
                    .into(),
            );
            return;
        }
        if self
            .commands
            .send(RemoteCommand::SwitchSubject(trimmed.clone()))
            .is_err()
        {
            self.error = Some("通信ワーカーが停止しています。".into());
            return;
        }
        if !self.input.is_empty() {
            self.drafts
                .insert(self.subject.clone(), std::mem::take(&mut self.input));
        }
        self.input = self.drafts.remove(&trimmed).unwrap_or_default();
        self.subject = trimmed;
        self.subject_draft.clear();
        self.entries.clear();
        self.history_subject = None;
        self.memory = None;
        self.self_notes = None;
        self.last_failed_text = None;
        self.history_cursor = None;
        self.sent_history.clear();
        self.chat_filter.clear();
        self.error = None;
    }

    fn reconnect(&mut self, url_override: Option<String>) {
        if self.busy_since.is_some() {
            self.error = Some("応答待ちです。再接続の前に送信結果を確認してください。".into());
            return;
        }
        let _ = self.commands.send(RemoteCommand::Shutdown);
        self.configured_url = url_override.filter(|u| !u.trim().is_empty());
        self.url_draft = self.configured_url.as_deref().unwrap_or("").to_owned();
        let (commands, events) = kamimusuhi_resident::remote::spawn(RemoteConfig {
            url: self.configured_url.clone(),
            subject: self.subject.clone(),
        });
        self.commands = commands;
        self.events = events;
        self.url = None;
        self.history_subject = None;
        self.busy_since = None;
        self.error = None;
        self.coding.reset_connection();
        self.toast = Some(Toast::info("再接続を開始しました…"));
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                RemoteEvent::Connected { url } => {
                    self.url = Some(url);
                    self.error = None;
                }
                RemoteEvent::History {
                    subject,
                    subjects,
                    turns,
                    warning,
                } => {
                    if self.subject != subject || self.history_subject.is_some() {
                        continue;
                    }
                    if !subjects.is_empty() || warning.is_none() {
                        self.subjects = subjects;
                    }
                    self.history_subject = Some(subject);
                    if !turns.is_empty() || warning.is_none() {
                        self.load_history_entries(&turns);
                    }
                    if let Some(text) = warning {
                        self.entries.push(Entry::Notice {
                            text: text.into(),
                            color: pal::red(),
                        });
                    }
                }
                RemoteEvent::Memory {
                    subject,
                    memory,
                    self_notes,
                } => {
                    if self.subject != subject {
                        continue;
                    }
                    if let Some(m) = memory {
                        self.memory = Some(m);
                    }
                    if let Some(n) = self_notes {
                        self.self_notes = Some(n);
                    }
                }
                RemoteEvent::Reply { subject, result } => {
                    if self.subject != subject {
                        continue;
                    }
                    self.busy_since = None;
                    let reply = match result {
                        Ok(reply) => reply,
                        Err(error) => {
                            self.error = Some(format!(
                                "応答に失敗しました。再送前にタスクと履歴を確認してください。{error}"
                            ));
                            continue;
                        }
                    };
                    self.error = None;
                    self.last_failed_text = None;
                    let warning = receipt_notice(&reply);
                    self.entries.push(Entry::Assistant {
                        text: reply["response"].as_str().unwrap_or("").to_owned(),
                        meta: Some(reply),
                    });
                    if let Some(text) = warning {
                        self.entries.push(Entry::Notice {
                            text: text.into(),
                            color: pal::red(),
                        });
                    }
                }
                RemoteEvent::Status(status) => {
                    self.status = Some(status);
                    self.status_at = Some(Instant::now());
                }
                RemoteEvent::Approvals(list) => {
                    let first_load = self.announced.is_empty()
                        && self.url.is_some()
                        && self.approvals.is_empty();
                    for a in list.iter().filter(|a| a["state"] == "pending") {
                        let id = a["id"].as_str().unwrap_or("").to_owned();
                        if self.announced.insert(id) && !first_load {
                            self.entries.push(Entry::Notice {
                                text: format!("⚠ 承認待ちが追加されました: {}", approval_title(a)),
                                color: pal::amber(),
                            });
                            os_notify("澪: 承認待ち", &approval_title(a));
                        }
                    }
                    self.approvals = list;
                }
                RemoteEvent::Tools(tools) => self.tools = Some(tools),
                RemoteEvent::Tasks(tasks) => {
                    let ids = tasks
                        .iter()
                        .filter(|t| needs_decision(t))
                        .filter_map(|t| t["id"].as_str());
                    for id in newly_seen(&mut self.attention, ids) {
                        if let Some(t) = tasks.iter().find(|t| t["id"] == id.as_str()) {
                            let text = commitment_line(t);
                            self.entries.push(Entry::Notice {
                                text: format!("⚠ 判断が必要です: {text}"),
                                color: pal::amber(),
                            });
                            os_notify("澪: 判断が必要です", &text);
                        }
                    }
                    self.tasks = tasks;
                    self.task_index.rebuild(&self.tasks);
                }
                RemoteEvent::Agents(panel) => {
                    let tasks = panel["tasks"].as_array().cloned().unwrap_or_default();
                    let ids = tasks
                        .iter()
                        .filter(|t| delegation_ended(t))
                        .filter_map(|t| t["id"].as_str());
                    for id in newly_seen(&mut self.ended, ids) {
                        if let Some(t) = tasks.iter().find(|t| t["id"] == id.as_str()) {
                            let text = ended_line(t);
                            self.entries.push(Entry::Notice {
                                text: text.clone(),
                                color: pal::green(),
                            });
                            os_notify("澪: 委譲タスク", &text);
                        }
                    }
                    self.agents.set_panel(panel);
                }
                RemoteEvent::AgentsReply(reply) => {
                    // Replies to the coding surface's own requests stay there.
                    if !self.coding.on_reply(&reply) {
                        self.agents.set_reply(reply);
                    }
                }
                RemoteEvent::Decision { id, reply } => {
                    self.deciding.remove(&id);
                    let ok = reply["ok"].as_bool().unwrap_or(false);
                    self.entries.push(Entry::Notice {
                        text: format!(
                            "{} 承認 {id}: {}",
                            if ok { "✔" } else { "✘" },
                            reply["state"]
                                .as_str()
                                .or_else(|| reply["approval"]["state"].as_str())
                                .unwrap_or("?")
                        ),
                        color: if ok { pal::green() } else { pal::red() },
                    });
                    self.last_decisions.insert(0, (id, reply));
                    self.last_decisions.truncate(10);
                }
                RemoteEvent::Error(message) => {
                    // A failed request of the coding surface is shown there.
                    if !self.coding.on_error(&message) {
                        if self.mode == Mode::Coding || self.view != View::Chat {
                            self.toast = Some(Toast::warn(message.clone()));
                        }
                        self.error = Some(message);
                    }
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(if self.busy_since.is_some() {
            100
        } else {
            500
        }));
    }

    fn send(&mut self) {
        let text = self.input.trim().to_owned();
        if text.is_empty() || !self.send_text(text) {
            return;
        }
        self.input.clear();
        self.history_cursor = None;
        self.focus_chat_input = true;
    }

    fn send_text(&mut self, text: String) -> bool {
        if matches!(self.subject.as_str(), "*" | "all") {
            self.error = Some(
                "全 subject 横断表示中は送信できません。具体的な subject を選択してください。"
                    .to_owned(),
            );
            return false;
        }
        if text.is_empty()
            || self.busy_since.is_some()
            || self.url.is_none()
            || self.history_subject.is_none()
        {
            return false;
        }
        if text.len() > MAX_INPUT_BYTES {
            self.error = Some(format!("入力が {MAX_INPUT_BYTES} bytes を超えています。"));
            return false;
        }
        if self
            .commands
            .send(RemoteCommand::Send { text: text.clone() })
            .is_err()
        {
            self.error = Some("通信ワーカーが停止しています。下書きは保持しました。".into());
            return false;
        }
        if self.sent_history.last().map(String::as_str) != Some(text.as_str()) {
            self.sent_history.push(text.clone());
            if self.sent_history.len() > 50 {
                self.sent_history.remove(0);
            }
        }
        self.last_failed_text = Some(text.clone());
        self.entries.push(Entry::User {
            text: text.clone(),
            at: None,
            subject: Some(self.subject.clone()),
        });
        self.error = None;
        self.scroll_chat_bottom = true;
        self.busy_since = Some(Instant::now());
        true
    }

    /// Start an unbacked promise as a delegated task, or drop it.
    fn commitment_action(&mut self, id: &str, start: bool) {
        let body = if start {
            serde_json::json!({"action": "start", "id": id})
        } else {
            serde_json::json!({"action": "update", "id": id, "status": "cancelled",
                               "note": "操作者が取り消し"})
        };
        let _ = self.commands.send(RemoteCommand::Task(body));
    }

    fn decide(&mut self, id: &str, approve: bool) {
        if self.deciding.insert(id.to_owned()) {
            let _ = self.commands.send(RemoteCommand::Decide {
                id: id.to_owned(),
                approve,
            });
        }
    }

    // ── chrome ──────────────────────────────────────────────────────────

    /// The current surface's name, shown at the left of the top bar.
    fn view_title(&self) -> &'static str {
        if self.mode == Mode::Coding {
            return "Coding";
        }
        match self.view {
            View::Chat => "対話",
            View::Tasks => "タスク",
            View::Agents => "エージェント",
            View::Approvals => "承認",
            View::Memory => "記憶・自己",
            View::Status => "状態",
            View::Tools => "ツール",
        }
    }

    /// The live node the window is talking to, never a hard-coded host name.
    fn node_label(&self) -> String {
        self.status
            .as_ref()
            .and_then(|s| s["node"]["node"].as_str())
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "常駐ノード".to_owned())
    }

    /// The sidebar's live dot: connection first, then busy / failed state.
    fn status_dot_color(&self) -> Color32 {
        match (&self.url, self.busy_since) {
            (None, _) => pal::muted(),
            (Some(_), Some(_)) => pal::amber(),
            (Some(_), None) => match self.status.as_ref() {
                Some(s) if s["node_state"]["status"] == "failed" => pal::red(),
                _ => pal::green(),
            },
        }
    }

    /// Subject picker: one compact pill instead of a permanent toolbar row.
    fn subject_picker(&mut self, ui: &mut egui::Ui, next_subject: &mut Option<String>) {
        if let Some((badge, color)) = channel_badge(&self.subject) {
            chip(ui, badge, color);
        }
        let selected_label = if self.subject == "*" {
            "* (すべて)".to_owned()
        } else {
            self.subject.clone()
        };
        egui::ComboBox::from_id_salt("subject-select")
            .width(150.0)
            .selected_text(RichText::new(selected_label).small().color(pal::text()))
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(self.subject == "*", "* (全subject横断)")
                    .clicked()
                {
                    *next_subject = Some("*".to_owned());
                }
                let mut choices: Vec<String> = self.subjects.clone();
                if self.subject != "*" && !choices.contains(&self.subject) {
                    choices.insert(0, self.subject.clone());
                }
                for s in choices {
                    let label = match channel_badge(&s) {
                        Some((ch, _)) => format!("[{ch}] {s}"),
                        None => s.clone(),
                    };
                    if ui.selectable_label(self.subject == s, label).clicked() {
                        *next_subject = Some(s);
                    }
                }
                ui.separator();
                if ui
                    .selectable_label(false, "任意の subject を入力… (⚙)")
                    .clicked()
                {
                    self.show_settings = true;
                }
            });
    }

    /// A single 44px toolbar: identity on the left, actionable alerts and
    /// window controls on the right. Nothing permanent that is not needed.
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let mut next_subject: Option<String> = None;
        let mut do_reconnect = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if icon_button(ui, "☰", "サイドバーを切り替え (⌘B)") {
                self.sidebar_compact = !self.sidebar_compact;
            }
            ui.label(
                RichText::new(self.view_title())
                    .size(14.5)
                    .strong()
                    .color(pal::text()),
            );
            if self.mode == Mode::Coding {
                chip(ui, "</>", pal::blue());
            }
            if self.mode == Mode::Dialogue && self.view == View::Chat {
                ui.separator();
                self.subject_picker(ui, &mut next_subject);
                let searching = self.show_chat_search || !self.chat_filter.is_empty();
                if icon_button(ui, "🔍", "会話を検索 (⌘K / /)") {
                    if searching {
                        self.show_chat_search = false;
                        self.chat_filter.clear();
                    } else {
                        self.show_chat_search = true;
                        self.focus_search = true;
                    }
                }
                if searching && !self.chat_filter.is_empty() {
                    chip(ui, "検索中", pal::blue());
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if icon_button(ui, "⚙", "設定・ショートカット (⌘, / ?)") {
                    self.show_settings = !self.show_settings;
                }
                theme_toggle(ui);
                let (label, color) = match (&self.url, self.busy_since) {
                    (None, _) => ("未接続".to_owned(), pal::muted()),
                    (Some(_), Some(t)) if self.mode == Mode::Dialogue => {
                        (format!("考え中 {}s", t.elapsed().as_secs()), pal::amber())
                    }
                    (Some(url), _) => {
                        let (transport, _) = transport_badge(url);
                        (format!("オンライン · {transport}"), pal::green())
                    }
                };
                status_pill(ui, &label, color).on_hover_text(match &self.url {
                    Some(url) => format!("接続中: {url}\nノード: {}", self.node_label()),
                    None => "常駐個体に接続していません（⌘R で再接続）".to_owned(),
                });
                let need_dec = self.tasks.iter().filter(|t| needs_decision(t)).count();
                if need_dec > 0
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("⚠ 判断待ち {need_dec}"))
                                    .small()
                                    .strong()
                                    .color(pal::amber()),
                            )
                            .fill(pal::warn_soft())
                            .stroke(Stroke::new(1.0, pal::amber().gamma_multiply(0.6)))
                            .corner_radius(egui::CornerRadius::same(9)),
                        )
                        .on_hover_text("あなたの判断を待つタスクを開く")
                        .clicked()
                {
                    self.mode = Mode::Dialogue;
                    self.view = View::Tasks;
                    self.task_status_filter = TaskStatusFilter::Attention;
                }
                let pending = self.pending().len();
                if pending > 0
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("✋ 承認待ち {pending}"))
                                    .small()
                                    .strong()
                                    .color(pal::on_bright()),
                            )
                            .fill(pal::amber())
                            .corner_radius(egui::CornerRadius::same(9)),
                        )
                        .on_hover_text("承認待ちの操作を開く")
                        .clicked()
                {
                    self.mode = Mode::Dialogue;
                    self.view = View::Approvals;
                }
                if self.url.is_none() && icon_button(ui, "↻", "常駐個体へ再接続します (⌘R)")
                {
                    do_reconnect = true;
                }
            });
        });
        if do_reconnect {
            self.reconnect(self.configured_url.clone());
        }
        if let Some(subj) = next_subject {
            self.switch_subject(subj);
        }
    }

    fn nav(&mut self, ui: &mut egui::Ui) {
        // Footer and the single health pill are reserved first so a scrolling
        // body never covers them.
        egui::TopBottomPanel::bottom("remote-nav-footer")
            .frame(
                egui::Frame::new()
                    .fill(pal::sidebar())
                    .inner_margin(egui::Margin {
                        left: 0,
                        right: 0,
                        top: 6,
                        bottom: 0,
                    }),
            )
            .show_separator_line(false)
            .show_inside(ui, |ui| self.nav_footer(ui));
        egui::TopBottomPanel::bottom("remote-nav-health")
            .frame(
                egui::Frame::new()
                    .fill(pal::sidebar())
                    .inner_margin(egui::Margin::symmetric(0, 4)),
            )
            .show_separator_line(false)
            .show_inside(ui, |ui| self.health_pill(ui));

        ui.add_space(2.0);
        self.sidebar_header(ui);
        ui.add_space(12.0);
        self.mode_switch(ui);
        ui.add_space(4.0);
        match self.mode {
            Mode::Dialogue => self.nav_dialogue(ui),
            Mode::Coding => {
                self.coding
                    .sidebar(ui, self.agents.panel(), self.sidebar_compact);
            }
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        match mode {
            Mode::Dialogue => self.focus_chat_input = self.view == View::Chat,
            Mode::Coding => self.coding.focus(),
        }
    }

    /// 澪, a live dot and the node actually connected — no fixed host name.
    fn sidebar_header(&mut self, ui: &mut egui::Ui) {
        let node = self.node_label();
        let dot = self.status_dot_color();
        let connection = if self.url.is_some() {
            format!("{node} に接続中")
        } else {
            "未接続（⌘R で再接続）".to_owned()
        };
        let draw_dot = |ui: &mut egui::Ui| {
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(11.0, 11.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 3.5, dot);
            resp.on_hover_text(&connection);
        };
        if self.sidebar_compact {
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("澪").strong().size(19.0).color(pal::text()));
                draw_dot(ui);
            });
        } else {
            ui.horizontal(|ui| {
                ui.label(RichText::new("澪").strong().size(19.0).color(pal::text()));
                draw_dot(ui);
            });
            ui.add(egui::Label::new(RichText::new(&node).small().color(pal::muted())).truncate())
                .on_hover_text(&connection);
        }
    }

    /// 対話 / Coding segmented switch at the top of the sidebar. Segments are
    /// 32px tall so the whole control is an easy pointer target.
    fn mode_switch(&mut self, ui: &mut egui::Ui) {
        let open_changes = CodingPanel::open_changes(self.agents.panel());
        let coding_label = if open_changes > 0 {
            format!("</> ±{open_changes}")
        } else {
            "</>".to_owned()
        };
        let coding_hint = if open_changes > 0 {
            format!("プロジェクトで外部エージェントと作業 (⌘8) — 未反映の変更 {open_changes} 件")
        } else {
            "プロジェクトで外部エージェントと作業 (⌘8)".to_owned()
        };
        let mut next = None;
        let mut segment = |ui: &mut egui::Ui, mode: Mode, label: &str, hint: &str| {
            let selected = self.mode == mode;
            let button =
                egui::Button::new(RichText::new(label).small().strong().color(if selected {
                    pal::text()
                } else {
                    pal::muted()
                }))
                .fill(if selected {
                    pal::panel()
                } else {
                    Color32::TRANSPARENT
                })
                .stroke(if selected {
                    Stroke::new(1.0, pal::selected_stroke())
                } else {
                    Stroke::NONE
                })
                .corner_radius(egui::CornerRadius::same(8))
                .wrap_mode(egui::TextWrapMode::Extend);
            let clicked = ui
                .scope(|ui| {
                    ui.spacing_mut().button_padding = egui::vec2(4.0, 4.0);
                    ui.add_sized([ui.available_width(), 32.0], button)
                        .on_hover_text(hint)
                        .clicked()
                })
                .inner;
            if clicked {
                next = Some(mode);
            }
        };
        if self.sidebar_compact {
            segment(ui, Mode::Dialogue, "▣", "澪と対話 (⌘1)");
            ui.add_space(4.0);
            segment(ui, Mode::Coding, "</>", &coding_hint);
        } else {
            egui::Frame::new()
                .fill(pal::panel_raised())
                .stroke(Stroke::new(1.0, pal::border()))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(2.0)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    ui.columns(2, |cols| {
                        segment(&mut cols[0], Mode::Dialogue, "▣ 対話", "澪と対話 (⌘1)");
                        segment(&mut cols[1], Mode::Coding, &coding_label, &coding_hint);
                    });
                });
        }
        if let Some(mode) = next {
            self.set_mode(mode);
        }
    }

    fn nav_dialogue(&mut self, ui: &mut egui::Ui) {
        let pending = self.pending().len();
        let proposals = self.pending_proposals_count();
        let running_tasks = self
            .tasks
            .iter()
            .filter(|t| t["status"] == "in_progress")
            .count();
        let running_agents = self.agents.running();

        let workspace = [
            NavSpec {
                icon: "▣",
                label: "対話",
                badge: None,
                shortcut: "⌘1",
                view: View::Chat,
            },
            NavSpec {
                icon: "☰",
                label: "タスク",
                badge: (running_tasks > 0).then(|| (running_tasks.to_string(), pal::blue())),
                shortcut: "⌘2",
                view: View::Tasks,
            },
            NavSpec {
                icon: "✋",
                label: "承認",
                badge: (pending > 0).then(|| (pending.to_string(), pal::amber())),
                shortcut: "⌘4",
                view: View::Approvals,
            },
        ];
        let operations = [
            NavSpec {
                icon: "⇄",
                label: "エージェント",
                badge: (running_agents > 0).then(|| (running_agents.to_string(), pal::blue())),
                shortcut: "⌘3",
                view: View::Agents,
            },
            NavSpec {
                icon: "◈",
                label: "記憶・自己",
                badge: (proposals > 0).then(|| (proposals.to_string(), pal::amber())),
                shortcut: "⌘5",
                view: View::Memory,
            },
            NavSpec {
                icon: "⚒",
                label: "ツール",
                badge: None,
                shortcut: "⌘7",
                view: View::Tools,
            },
            NavSpec {
                icon: "◌",
                label: "状態",
                badge: None,
                shortcut: "⌘6",
                view: View::Status,
            },
        ];

        self.nav_group(ui, "ワークスペース", &workspace);
        self.nav_group(ui, "運用・観察", &operations);
    }

    fn nav_group(&mut self, ui: &mut egui::Ui, title: &str, items: &[NavSpec]) {
        if !self.sidebar_compact {
            section_header(ui, title);
        }
        for item in items {
            if nav_item(
                ui,
                item.icon,
                item.label,
                item.badge.clone(),
                item.shortcut,
                self.view == item.view,
                self.sidebar_compact,
            ) {
                self.view = item.view;
                if item.view == View::Chat {
                    self.focus_chat_input = true;
                }
            }
        }
    }

    /// One compact health summary instead of a permanent six-line dump.
    /// Hovering explains the parts; clicking jumps to the status view.
    fn health_pill(&mut self, ui: &mut egui::Ui) {
        let (summary, connected) = match self.status.as_ref() {
            Some(status) => (health_summary(status), true),
            None => (
                HealthSummary {
                    text: if self.url.is_some() {
                        "状態を取得中…".to_owned()
                    } else {
                        "未接続".to_owned()
                    },
                    color: pal::muted(),
                    ok: false,
                    detail: "常駐個体の状態をまだ取得していません。\n→ クリックで状態画面へ"
                        .to_owned(),
                },
                false,
            ),
        };
        let marker = if summary.ok { "●" } else { "⚠" };
        let text = if !connected {
            if self.sidebar_compact {
                "○".to_owned()
            } else {
                summary.text.clone()
            }
        } else if self.sidebar_compact {
            marker.to_owned()
        } else {
            format!("{marker} {}", summary.text)
        };
        let button = egui::Button::new(RichText::new(text).small().strong().color(summary.color))
            .fill(pal::panel())
            .stroke(Stroke::new(
                1.0,
                summary
                    .color
                    .gamma_multiply(if summary.ok { 0.35 } else { 0.8 }),
            ))
            .corner_radius(egui::CornerRadius::same(9));
        let height = if self.sidebar_compact { 26.0 } else { 30.0 };
        if ui
            .add_sized([ui.available_width(), height], button)
            .on_hover_text(&summary.detail)
            .clicked()
        {
            self.mode = Mode::Dialogue;
            self.view = View::Status;
        }
    }

    fn nav_footer(&mut self, ui: &mut egui::Ui) {
        let label = if self.url.is_none() {
            "↻ 再接続 (⌘R)"
        } else {
            "↻ 更新 (⌘R)"
        };
        let button = egui::Button::new(
            RichText::new(if self.sidebar_compact { "↻" } else { label })
                .small()
                .color(pal::button_text()),
        )
        .fill(pal::panel())
        .stroke(Stroke::new(1.0, pal::border()))
        .corner_radius(egui::CornerRadius::same(8));
        let resp = ui.add_sized(
            [
                ui.available_width(),
                if self.sidebar_compact { 26.0 } else { 28.0 },
            ],
            button,
        );
        let hover = match &self.url {
            Some(url) => format!("{url}\n更新（未接続時は再接続） (⌘R)"),
            None => "更新（未接続時は再接続） (⌘R)".to_owned(),
        };
        if resp.on_hover_text(hover).clicked() {
            if self.url.is_none() {
                self.reconnect(self.configured_url.clone());
            } else {
                let _ = self.commands.send(RemoteCommand::Refresh);
            }
        }
        if !self.sidebar_compact
            && let Some(t) = self.status_at
        {
            ui.label(
                RichText::new(format!("{}秒前に取得", t.elapsed().as_secs()))
                    .small()
                    .color(pal::muted()),
            );
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = self.show_settings;
        let mut reconnect_action: Option<Option<String>> = None;
        let mut next_subject: Option<String> = None;
        let mut next_zoom: Option<f32> = None;
        egui::Window::new("設定・ショートカット")
            .open(&mut open)
            .resizable(false)
            .default_width(440.0)
            .show(ctx, |ui| {
                ui.label(RichText::new("操作・表示").strong().color(pal::text()));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("テーマ").small().color(pal::muted()));
                    let current = ui.ctx().options(|o| o.theme_preference);
                    for (preference, label) in [
                        (egui::ThemePreference::Light, "ライト"),
                        (egui::ThemePreference::Dark, "ダーク"),
                        (egui::ThemePreference::System, "OS に合わせる"),
                    ] {
                        if ui.selectable_label(current == preference, label).clicked() {
                            ui.ctx().set_theme(preference);
                        }
                    }
                })
                .response
                .on_hover_text("起動時の既定はライト（--theme dark / system で変更）");
                ui.checkbox(
                    &mut self.send_on_enter,
                    "Enter で送信（Shift+Enter / Alt+Enter で改行）",
                );
                ui.checkbox(
                    &mut self.compact_meta,
                    "返答のメタ情報（経路・コスト・ツール）を折りたたむ",
                );
                ui.checkbox(
                    &mut self.sidebar_compact,
                    "左メニューをアイコンのみに折りたたむ (⌘B)",
                );
                ui.horizontal(|ui| {
                    ui.label(RichText::new("UI 拡大率").small().color(pal::muted()));
                    if ui.small_button("－").clicked() {
                        next_zoom =
                            Some(((self.ui_zoom - 0.1).clamp(0.8, 1.4) * 10.0).round() / 10.0);
                    }
                    ui.label(
                        RichText::new(format!("{:.0}%", self.ui_zoom * 100.0))
                            .monospace()
                            .color(pal::text()),
                    );
                    if ui.small_button("＋").clicked() {
                        next_zoom =
                            Some(((self.ui_zoom + 0.1).clamp(0.8, 1.4) * 10.0).round() / 10.0);
                    }
                    if ui.small_button("100%").clicked() {
                        next_zoom = Some(1.0);
                    }
                });
                ui.separator();
                ui.label(RichText::new("接続先・Subject").strong().color(pal::text()));
                ui.label(
                    RichText::new(format!(
                        "現在の接続: {}",
                        self.url.as_deref().unwrap_or("未接続")
                    ))
                    .small()
                    .color(pal::muted()),
                );
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.url_draft)
                            .hint_text("http://host:port（空欄で自動検出）")
                            .desired_width(240.0),
                    );
                    if ui.small_button("再接続").clicked() {
                        reconnect_action = Some(Some(self.url_draft.trim().to_owned()));
                    }
                    if ui.small_button("自動").clicked() {
                        reconnect_action = Some(None);
                    }
                });
                ui.horizontal(|ui| {
                    let draft_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.subject_draft)
                            .hint_text("任意の subject を入力…")
                            .desired_width(240.0),
                    );
                    let enter =
                        draft_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (ui.small_button("subject 切替").clicked() || enter)
                        && !self.subject_draft.trim().is_empty()
                    {
                        next_subject = Some(self.subject_draft.trim().to_owned());
                    }
                });
                ui.separator();
                ui.label(
                    RichText::new("キーボードショートカット")
                        .strong()
                        .color(pal::text()),
                );
                egui::Grid::new("shortcut-help-grid")
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        for (keys, desc) in [
                            ("⌘/Ctrl + 1..7 / F1..F7", "対話モードの画面を切り替え"),
                            ("⌘/Ctrl + 8 / F8", "Coding モード（プロジェクト）へ切り替え"),
                            ("⌘/Ctrl + N", "Coding モードで新しいスレッド"),
                            ("⌘/Ctrl + L  /  i", "対話入力欄へ移動"),
                            ("⌘/Ctrl + K  /  /", "現在の画面の検索欄へフォーカス"),
                            ("⌘/Ctrl + B", "左メニュー折りたたみ"),
                            ("⌘/Ctrl + M", "タスク一覧 / マップ表示を切り替え"),
                            ("⌘/Ctrl + R", "最新状態へ更新（未接続時は再接続）"),
                            ("⌘/Ctrl + +/-/0", "UI を拡大・縮小・リセット"),
                            ("⌘/Ctrl + ,  /  ?", "この設定・ヘルプを表示"),
                            ("↑ / ↓", "送信履歴を呼び出し（入力欄が空のとき）"),
                            ("Esc", "モーダル・詳細パネル・検索を閉じる"),
                        ] {
                            ui.label(RichText::new(keys).small().monospace().color(pal::blue()));
                            ui.label(RichText::new(desc).small().color(pal::text()));
                            ui.end_row();
                        }
                    });
            });
        self.show_settings = open;
        if let Some(zoom) = next_zoom {
            self.ui_zoom = zoom;
            ctx.set_zoom_factor(zoom);
        }
        if let Some(url_opt) = reconnect_action {
            self.reconnect(url_opt);
        }
        if let Some(subj) = next_subject {
            self.switch_subject(subj);
        }
    }

    // ── views ───────────────────────────────────────────────────────────

    fn chat(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let focus_search = std::mem::take(&mut self.focus_search);
        if focus_search {
            self.show_chat_search = true;
        }

        // Search is opt-in: ⌘K, `/`, or the top-bar 🔍 open this row; Esc
        // closes it and clears the filter. Otherwise chat keeps its height.
        if self.show_chat_search || !self.chat_filter.is_empty() {
            centered_column(ui, CHAT_COLUMN_W, |ui| {
                egui::Frame::new()
                    .fill(pal::panel())
                    .stroke(Stroke::new(1.0, pal::border()))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let field_w = (ui.available_width() - 250.0).max(140.0);
                            let search_resp = ui.add(
                                egui::TextEdit::singleline(&mut self.chat_filter)
                                    .hint_text("🔍 会話を検索…  (Esc で閉じる)")
                                    .desired_width(field_w)
                                    .frame(false),
                            );
                            if focus_search {
                                search_resp.request_focus();
                            }
                            let needle = self.chat_filter.trim().to_lowercase();
                            let turn_count = self
                                .entries
                                .iter()
                                .filter(|e| matches!(e, Entry::User { .. }))
                                .count();
                            if needle.is_empty() {
                                ui.label(
                                    RichText::new(format!("{turn_count} ターン"))
                                        .small()
                                        .color(pal::muted()),
                                );
                            } else {
                                let matched = self
                                    .entries
                                    .iter()
                                    .filter(|e| entry_matches(e, &needle))
                                    .count();
                                ui.label(
                                    RichText::new(format!("一致 {matched} 件"))
                                        .small()
                                        .color(pal::blue()),
                                );
                            }
                            let meta_label = if self.compact_meta {
                                "メタ: 簡潔"
                            } else {
                                "メタ: 詳細"
                            };
                            if ui
                                .small_button(RichText::new(meta_label).small().color(pal::muted()))
                                .on_hover_text("返答の経路・コスト・ツール表示を切り替え")
                                .clicked()
                            {
                                self.compact_meta = !self.compact_meta;
                            }
                            if icon_button(ui, "⬇", "最新のメッセージへ") {
                                self.scroll_chat_bottom = true;
                            }
                            if icon_button(ui, "✕", "検索を閉じる (Esc)") {
                                self.show_chat_search = false;
                                self.chat_filter.clear();
                            }
                        });
                    });
            });
            ui.add_space(8.0);
        }

        // Allocate the composer at the bottom first so multiline input and
        // dismissible error banners never clip the scroll viewport.
        let mut resend_text: Option<String> = None;
        let mut do_reconnect = false;
        let mut do_send = false;
        egui::TopBottomPanel::bottom("remote-chat-composer")
            .frame(egui::Frame::new().fill(pal::bg()).inner_margin(egui::Margin {
                left: 0,
                right: 0,
                top: 10,
                bottom: 0,
            }))
            .show_inside(ui, |ui| {
                centered_column(ui, CHAT_COLUMN_W, |ui| {
                if let Some(error) = self.error.clone() {
                    let mut clear_err = false;
                    egui::Frame::new()
                        .fill(pal::danger())
                        .stroke(Stroke::new(1.0, pal::danger_stroke()))
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(&error).color(pal::danger_text()));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("✕").clicked() {
                                            clear_err = true;
                                        }
                                        if self.url.is_none() && ui.small_button("↻ 再接続").clicked()
                                        {
                                            do_reconnect = true;
                                        }
                                        if let Some(failed) = self.last_failed_text.clone()
                                            && self.busy_since.is_none()
                                            && self.url.is_some()
                                        {
                                            if ui.small_button("入力欄へ戻す").clicked() {
                                                self.input = failed.clone();
                                                clear_err = true;
                                                self.focus_chat_input = true;
                                            }
                                            if ui.small_button("↻ 再送").clicked() {
                                                resend_text = Some(failed);
                                            }
                                        }
                                    },
                                );
                            });
                        });
                    if clear_err {
                        self.error = None;
                    }
                    ui.add_space(6.0);
                }

                let wildcard = matches!(self.subject.as_str(), "*" | "all");
                let can_send = self.busy_since.is_none()
                    && self.url.is_some()
                    && self.history_subject.is_some()
                    && !wildcard
                    && !self.input.trim().is_empty();
                let hint = if wildcard {
                    "全 subject 横断表示中 — 送信するには上のプルダウンから具体的な subject を選択してください"
                } else if self.url.is_none() {
                    "未接続（下書きのみ可能 — 右上の「↻」または ⌘R で接続）"
                } else if self.history_subject.is_none() {
                    "会話の履歴を確認しています…"
                } else if self.busy_since.is_some() {
                    "応答待ち中… 次のメッセージを下書きできます"
                } else if self.send_on_enter {
                    "メッセージを入力…  (Enter で送信 / Shift+Enter で改行)"
                } else {
                    "メッセージを入力…  (⌘/Ctrl + Enter で送信 / ↑↓ で履歴)"
                };

                let input_id = ui.make_persistent_id("remote-chat-input");
                let input_focused = ctx.memory(|m| m.focused() == Some(input_id));
                // One rounded card is the composer's frame; the text edit
                // itself stays frameless so there are no nested box strokes.
                egui::Frame::new()
                    .fill(pal::panel())
                    .stroke(Stroke::new(
                        1.0,
                        if input_focused {
                            pal::blue().gamma_multiply(0.7)
                        } else {
                            pal::border()
                        },
                    ))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let mut history_step: isize = 0;
                        if input_focused {
                            ctx.input_mut(|i| {
                                let cmd = i.modifiers.ctrl || i.modifiers.command;
                                if i.key_pressed(egui::Key::Enter) && cmd {
                                    i.consume_key(i.modifiers, egui::Key::Enter);
                                    if can_send {
                                        do_send = true;
                                    }
                                } else if self.send_on_enter
                                    && !i.modifiers.shift
                                    && !i.modifiers.alt
                                    && i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                                {
                                    if can_send {
                                        do_send = true;
                                    }
                                } else if i.key_pressed(egui::Key::ArrowUp)
                                    && !self.sent_history.is_empty()
                                    && (self.input.is_empty()
                                        || self.history_cursor.is_some_and(|c| {
                                            self.sent_history.get(c) == Some(&self.input)
                                        }))
                                {
                                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
                                    history_step = -1;
                                } else if i.key_pressed(egui::Key::ArrowDown)
                                    && self.history_cursor.is_some_and(|c| {
                                        self.sent_history.get(c) == Some(&self.input)
                                    })
                                {
                                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
                                    history_step = 1;
                                }
                            });
                        }
                        if history_step < 0 && !self.sent_history.is_empty() {
                            let next = match self.history_cursor {
                                None => self.sent_history.len() - 1,
                                Some(0) => 0,
                                Some(idx) => idx - 1,
                            };
                            self.history_cursor = Some(next);
                            self.input = self.sent_history[next].clone();
                        } else if history_step > 0 {
                            match self.history_cursor {
                                Some(idx) if idx + 1 < self.sent_history.len() => {
                                    self.history_cursor = Some(idx + 1);
                                    self.input = self.sent_history[idx + 1].clone();
                                }
                                Some(_) => {
                                    self.history_cursor = None;
                                    self.input.clear();
                                }
                                None => {}
                            }
                        }

                        let edit = egui::TextEdit::multiline(&mut self.input)
                            .id(input_id)
                            .hint_text(hint)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .frame(false);
                        let response = ui.add(edit);
                        if std::mem::take(&mut self.focus_chat_input) {
                            response.request_focus();
                        }
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let bytes = self.input.trim().len();
                            let over = bytes > MAX_INPUT_BYTES;
                            let mode_label = if self.send_on_enter {
                                "Enter: 送信"
                            } else {
                                "⌘+Enter: 送信"
                            };
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(mode_label).small().color(pal::muted()),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text(if self.send_on_enter {
                                    "クリックで ⌘+Enter 送信に切り替え（Shift+Enter は改行）"
                                } else {
                                    "クリックで Enter 送信に切り替え（Enter は改行）"
                                })
                                .clicked()
                            {
                                self.send_on_enter = !self.send_on_enter;
                            }
                            let meta_label = if self.compact_meta {
                                "メタ: 簡潔"
                            } else {
                                "メタ: 詳細"
                            };
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(meta_label).small().color(pal::muted()),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text("返答の経路・コスト・ツール表示を切り替え")
                                .clicked()
                            {
                                self.compact_meta = !self.compact_meta;
                            }
                            // Quiet byte count: only when the limit matters.
                            if over || bytes * 2 > MAX_INPUT_BYTES {
                                ui.label(
                                    RichText::new(format!("{bytes} / {MAX_INPUT_BYTES} B"))
                                        .small()
                                        .color(if over { pal::red() } else { pal::muted() }),
                                );
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let send = egui::Button::new(
                                        RichText::new("送信 ↵").strong().color(pal::on_accent()),
                                    )
                                    .fill(pal::blue())
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .min_size(egui::vec2(92.0, 32.0));
                                    if ui
                                        .add_enabled(can_send && !over, send)
                                        .on_hover_text(if self.send_on_enter {
                                            "送信 (Enter)"
                                        } else {
                                            "送信 (⌘/Ctrl + Enter)"
                                        })
                                        .clicked()
                                    {
                                        do_send = true;
                                    }
                                    if !self.input.is_empty()
                                        && ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new("クリア")
                                                        .small()
                                                        .color(pal::muted()),
                                                )
                                                .frame(false),
                                            )
                                            .clicked()
                                    {
                                        self.input.clear();
                                        self.history_cursor = None;
                                    }
                                },
                            );
                        });
                    });
                });
            });

        if do_reconnect {
            self.reconnect(self.configured_url.clone());
        }
        if let Some(text) = resend_text {
            self.send_text(text);
        }
        if do_send {
            self.send();
        }

        let mut decisions = Vec::new();
        let mut commitment_actions = Vec::new();
        let needle = self.chat_filter.trim().to_lowercase();
        let scroll_bottom = self.scroll_chat_bottom;
        self.scroll_chat_bottom = false;
        let show_subject_badges = self.subject == "*";
        let compact_meta = self.compact_meta;
        let mut copied_msg: Option<String> = None;

        egui::ScrollArea::vertical()
            .id_salt("remote-chat")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                centered_column(ui, CHAT_COLUMN_W, |ui| {
                if self.entries.is_empty() {
                    ui.add_space(56.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("澪と話す").size(22.0).color(pal::text()));
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("常駐する個体が記憶と連続性を持って応答します。必要に応じて参照データや MCP ツールを使います。")
                                .color(pal::muted()),
                        );
                        ui.add_space(18.0);
                        ui.label(RichText::new("よく使う質問を挿入:").small().color(pal::muted()));
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            for prompt in [
                                "今日の状態を教えて",
                                "保留中の承認やタスクはある？",
                                "最近の出来事を要約して",
                            ] {
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new(prompt).small().color(pal::text()))
                                            .fill(pal::panel())
                                            .stroke(Stroke::new(1.0, pal::border()))
                                            .corner_radius(egui::CornerRadius::same(10)),
                                    )
                                    .on_hover_text("入力欄に挿入")
                                    .clicked()
                                {
                                    self.input = prompt.to_owned();
                                    self.focus_chat_input = true;
                                }
                            }
                        });
                    });
                }
                for (idx, entry) in self.entries.iter().enumerate() {
                    if !needle.is_empty() && !entry_matches(entry, &needle) {
                        continue;
                    }
                    match entry {
                        Entry::User { text, at, subject } => {
                            let badge_subj = subject
                                .as_deref()
                                .filter(|s| show_subject_badges || *s != self.subject.as_str());
                            if let Some(msg) =
                                bubble(ui, idx, true, text, None, at.as_deref(), badge_subj, compact_meta)
                            {
                                copied_msg = Some(msg);
                            }
                        }
                        Entry::Assistant { text, meta } => {
                            let subj = meta
                                .as_ref()
                                .and_then(|m| m["subject"].as_str())
                                .filter(|s| show_subject_badges || *s != self.subject.as_str());
                            if let Some(msg) = bubble(
                                ui,
                                idx,
                                false,
                                text,
                                meta.as_ref(),
                                None,
                                subj,
                                compact_meta,
                            ) {
                                copied_msg = Some(msg);
                            }
                            if let Some(action) = meta
                                .as_ref()
                                .and_then(|m| background_of(m, &self.tasks))
                                .and_then(|bg| background_strip(ui, &bg))
                            {
                                commitment_actions.push(action);
                            }
                        }
                        Entry::Notice { text, color } => {
                            ui.vertical_centered(|ui| {
                                ui.label(RichText::new(text).small().color(*color));
                            });
                        }
                    }
                    ui.add_space(8.0);
                }
                // Pending approvals are actionable right in the conversation.
                for a in self.pending() {
                    let id = a["id"].as_str().unwrap_or("").to_owned();
                    let out = approval_card(ui, a, self.deciding.contains(&id), true);
                    if let Some(approve) = out.decision {
                        decisions.push((id, approve));
                    }
                    if let Some(msg) = out.toast {
                        copied_msg = Some(msg);
                    }
                    ui.add_space(8.0);
                }
                // So are promises no task backs, from any surface.
                for t in self.tasks.iter().filter(|t| needs_decision(t)) {
                    if let Some(action) = commitment_card(ui, t) {
                        commitment_actions.push(action);
                    }
                    ui.add_space(8.0);
                }
                if let Some(t) = self.busy_since {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!(
                                "考えています… {}s（参照・ツール使用時は 1〜2 分かかることがあります）",
                                t.elapsed().as_secs()
                            ))
                            .small()
                            .color(pal::muted()),
                        );
                    });
                }
                if scroll_bottom {
                    let (_, end_rect) =
                        ui.allocate_space(egui::vec2(ui.available_width(), 1.0));
                    ui.scroll_to_rect(end_rect, Some(egui::Align::BOTTOM));
                }
                });
            });

        if let Some(msg) = copied_msg {
            self.toast = Some(Toast::info(msg));
        }
        for (id, approve) in decisions {
            self.decide(&id, approve);
        }
        for (id, start) in commitment_actions {
            self.commitment_action(&id, start);
        }
    }

    fn approvals_view(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("承認").color(pal::text()));
        ui.label(
            RichText::new("個体が要求した書き換え操作です。承認するとその内容のまま実行され、Obsidian の場合は commit/push されます。")
                .small()
                .color(pal::muted()),
        );
        ui.separator();
        let mut decisions = Vec::new();
        let mut copied_msg: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("approvals")
            .show(ui, |ui| {
                let pending = self.pending();
                if pending.is_empty() {
                    ui.label(RichText::new("承認待ちはありません。").color(pal::muted()));
                }
                for a in pending {
                    let id = a["id"].as_str().unwrap_or("").to_owned();
                    let out = approval_card(ui, a, self.deciding.contains(&id), false);
                    if let Some(approve) = out.decision {
                        decisions.push((id, approve));
                    }
                    if let Some(msg) = out.toast {
                        copied_msg = Some(msg);
                    }
                    ui.add_space(10.0);
                }
                ui.add_space(12.0);
                ui.label(RichText::new("最近の決定").strong().color(pal::text()));
                for a in self
                    .approvals
                    .iter()
                    .filter(|a| a["state"] != "pending")
                    .take(20)
                {
                    let (state_label, color) = match a["state"].as_str() {
                        Some("done") => ("承認・実行済", pal::green()),
                        Some("rejected") => ("却下", pal::muted()),
                        Some("failed") => ("失敗", pal::red()),
                        Some(other) => (other, pal::muted()),
                        None => ("?", pal::muted()),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(state_label).small().strong().color(color));
                        ui.label(RichText::new(approval_title(a)).small().color(pal::text()));
                        ui.label(
                            RichText::new(fmt_ts_compact(a["decided"].as_str().unwrap_or("")))
                                .small()
                                .color(pal::muted()),
                        );
                    });
                    if let Some(err) = a["result"].get("error") {
                        ui.label(
                            RichText::new(format!("   error: {err}"))
                                .small()
                                .color(pal::red()),
                        );
                    }
                    if let Some(hook) = a["result"].get("after_approved") {
                        let line = hook["stdout"]
                            .as_array()
                            .and_then(|l| l.first())
                            .and_then(Value::as_str)
                            .or_else(|| {
                                hook["stderr"]
                                    .as_array()
                                    .and_then(|l| l.first())
                                    .and_then(Value::as_str)
                            })
                            .unwrap_or("");
                        ui.label(
                            RichText::new(format!("   after_approved: {line}"))
                                .small()
                                .color(pal::muted()),
                        );
                    }
                }
            });
        if let Some(msg) = copied_msg {
            self.toast = Some(Toast::info(msg));
        }
        for (id, approve) in decisions {
            self.decide(&id, approve);
        }
    }

    fn memory_view(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("記憶・自己改善").color(pal::text()));
            if let Some(mem) = &self.memory
                && let Some(ttl) = mem["cached_for_secs"].as_u64()
            {
                ui.label(
                    RichText::new(format!("キャッシュ {ttl}s · subject: {}", self.subject))
                        .small()
                        .color(pal::muted()),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("↻ 記憶を再取得").clicked() {
                    let _ = self.commands.send(RemoteCommand::FetchMemory);
                }
            });
        });
        ui.label(
            RichText::new(
                "個体のエピソード記憶・関係性記憶、C0自己モデル、未承認の改善提案、自己ノート、および自律思考 (Cognition) の状態を表示します。",
            )
            .small()
            .color(pal::muted()),
        );
        ui.separator();

        let mem = self.memory.clone();
        let cog_opt = self
            .status
            .as_ref()
            .and_then(|s| s.get("cognition"))
            .filter(|c| !c.is_null())
            .cloned();
        let memory_domain = &mut self.memory_domain;
        let memory_filter = &mut self.memory_filter;
        let focus_search = std::mem::take(&mut self.focus_search);
        let self_notes = self.self_notes.as_ref();

        egui::ScrollArea::vertical()
            .id_salt("memory-view")
            .show(ui, |ui| {
                // KPI strip
                let dom = mem.as_ref().map(|m| &m["domains"]);
                let ep_active = dom.and_then(|d| d["episodic"]["active"].as_u64());
                let ep_total = dom.and_then(|d| d["episodic"]["total"].as_u64());
                let rel_active = dom.and_then(|d| d["relationship"]["active"].as_u64());
                let rel_total = dom.and_then(|d| d["relationship"]["total"].as_u64());
                let self_entries = mem
                    .as_ref()
                    .and_then(|m| m["self_model"]["fields"].as_object())
                    .map_or(0usize, |f| {
                        f.values().map(|v| v.as_array().map_or(0, Vec::len)).sum()
                    });
                let proposals_n = mem
                    .as_ref()
                    .and_then(|m| m["pending_proposals"].as_array())
                    .map_or(0, Vec::len);
                let notes_n = self_notes
                    .and_then(|n| n["self_notes"].as_array())
                    .map_or(0, Vec::len);

                ui.horizontal_wrapped(|ui| {
                    kpi_tile(
                        ui,
                        "ACTIVATION",
                        &mem.as_ref()
                            .and_then(|m| m["activation_seq"].as_u64())
                            .map_or_else(|| "—".to_owned(), |n| format!("#{n}")),
                        &mem.as_ref()
                            .and_then(|m| {
                                m["individual_id"]
                                    .as_str()
                                    .or_else(|| m["individual"].as_str())
                            })
                            .map(short_str)
                            .unwrap_or_else(|| "読み込み中".to_owned()),
                        pal::blue(),
                    );
                    kpi_tile(
                        ui,
                        "EPISODIC",
                        &match (ep_active, ep_total) {
                            (Some(a), Some(t)) => format!("{a}/{t}"),
                            _ => "—".to_owned(),
                        },
                        "active / total",
                        pal::green(),
                    );
                    kpi_tile(
                        ui,
                        "RELATIONSHIP",
                        &match (rel_active, rel_total) {
                            (Some(a), Some(t)) => format!("{a}/{t}"),
                            _ => "—".to_owned(),
                        },
                        "active / total",
                        pal::violet(),
                    );
                    kpi_tile(
                        ui,
                        "SELF MODEL",
                        &if mem.is_some() {
                            self_entries.to_string()
                        } else {
                            "—".to_owned()
                        },
                        "entries",
                        pal::text(),
                    );
                    kpi_tile(
                        ui,
                        "PROPOSALS",
                        &if mem.is_some() {
                            proposals_n.to_string()
                        } else {
                            "—".to_owned()
                        },
                        "pending",
                        if proposals_n > 0 {
                            pal::amber()
                        } else {
                            pal::muted()
                        },
                    );
                    kpi_tile(
                        ui,
                        "SELF NOTES",
                        &if self_notes.is_some() {
                            notes_n.to_string()
                        } else {
                            "—".to_owned()
                        },
                        "recent scratch",
                        pal::blue(),
                    );
                });
                ui.add_space(8.0);

                if let Some(cog) = &cog_opt {
                    card(ui, "自律思考 (Idle / API Cognition)", |ui| {
                        let st = cog["state"].as_str().unwrap_or("disabled");
                        let color = match st {
                            "completed" | "idle" => pal::green(),
                            "busy" => pal::amber(),
                            "failed" => pal::red(),
                            _ => pal::muted(),
                        };
                        ui.horizontal_wrapped(|ui| {
                            chip(ui, st, color);
                            if let Some(subj) = cog["subject"].as_str().filter(|x| !x.is_empty()) {
                                chip(ui, &format!("subject: {subj}"), pal::blue());
                            }
                            if let Some(ms) = cog["latency_ms"].as_u64() {
                                chip(ui, &format!("{ms} ms"), pal::muted());
                            }
                            if let Some(reason) = cog["reason"].as_str().filter(|x| !x.is_empty()) {
                                ui.label(RichText::new(reason).small().color(pal::text()));
                            }
                            if let Some(at) = cog["last_run"].as_str().filter(|x| !x.is_empty()) {
                                ui.label(
                                    RichText::new(format!("最終実行 {}", fmt_ts(at)))
                                        .small()
                                        .color(pal::muted()),
                                );
                            }
                        });
                    });
                    ui.add_space(8.0);
                }

                let Some(mem) = &mem else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new("記憶レポートを取得中…")
                                .small()
                                .color(pal::muted()),
                        );
                    });
                    return;
                };

                responsive_two_col(
                    ui,
                    |ui| {
                        // Left: memory records
                        card(ui, "記憶レコード", |ui| {
                            ui.horizontal_wrapped(|ui| {
                                for (key, label) in [
                                    ("all", "すべて"),
                                    ("episodic", "episodic"),
                                    ("relationship", "relationship"),
                                ] {
                                    ui.selectable_value(memory_domain, key, label);
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(memory_filter)
                                        .hint_text("🔍 記憶を検索… (⌘K / /)")
                                        .desired_width(240.0),
                                );
                                if focus_search {
                                    resp.request_focus();
                                }
                                if !memory_filter.is_empty() && ui.small_button("✕").clicked() {
                                    memory_filter.clear();
                                }
                            });
                            ui.add_space(6.0);

                            let needle = memory_filter.trim().to_lowercase();
                            let mut records: Vec<(&str, &Value)> = Vec::new();
                            for dom_name in ["episodic", "relationship"] {
                                if *memory_domain != "all" && *memory_domain != dom_name {
                                    continue;
                                }
                                if let Some(arr) = mem["domains"][dom_name]["records"].as_array() {
                                    for r in arr {
                                        records.push((dom_name, r));
                                    }
                                }
                            }
                            records.sort_by(|a, b| {
                                b.1["created_at"]
                                    .as_str()
                                    .unwrap_or("")
                                    .cmp(a.1["created_at"].as_str().unwrap_or(""))
                            });
                            let mut shown = 0usize;
                            for (dom_name, r) in &records {
                                let body = memory_payload_text(&r["payload"]);
                                let subj_key = r["subject_key"].as_str().unwrap_or("—");
                                let tags_str = r["tags"]
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(Value::as_str)
                                            .collect::<Vec<_>>()
                                            .join(" ")
                                    })
                                    .unwrap_or_default();
                                if !needle.is_empty()
                                    && !body.to_lowercase().contains(&needle)
                                    && !subj_key.to_lowercase().contains(&needle)
                                    && !tags_str.to_lowercase().contains(&needle)
                                {
                                    continue;
                                }
                                shown += 1;
                                egui::Frame::new()
                                    .fill(pal::panel_raised())
                                    .stroke(Stroke::new(1.0, pal::border()))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(8.0)
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_wrapped(|ui| {
                                            chip(
                                                ui,
                                                dom_name,
                                                if *dom_name == "episodic" {
                                                    pal::green()
                                                } else {
                                                    pal::violet()
                                                },
                                            );
                                            chip(ui, subj_key, pal::blue());
                                            if let Some((ch, c)) = channel_badge(subj_key) {
                                                chip(ui, ch, c);
                                            }
                                            if let Some(u) = r["use_count"].as_u64() {
                                                ui.label(
                                                    RichText::new(format!("×{u}"))
                                                        .small()
                                                        .color(pal::muted()),
                                                );
                                            }
                                            if let Some(at) = r["created_at"].as_str() {
                                                ui.label(
                                                    RichText::new(fmt_ts(at))
                                                        .small()
                                                        .color(pal::muted()),
                                                );
                                            }
                                        });
                                        ui.add_space(4.0);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&body).small().color(pal::text()),
                                            )
                                            .wrap()
                                            .selectable(true),
                                        );
                                        if let Some(tags) =
                                            r["tags"].as_array().filter(|t| !t.is_empty())
                                        {
                                            ui.add_space(4.0);
                                            ui.horizontal_wrapped(|ui| {
                                                for t in tags {
                                                    if let Some(ts) = t.as_str() {
                                                        chip(ui, ts, pal::muted());
                                                    }
                                                }
                                            });
                                        }
                                    });
                                ui.add_space(6.0);
                            }
                            if shown == 0 {
                                ui.label(
                                    RichText::new("一致する記憶レコードはありません。")
                                        .small()
                                        .color(pal::muted()),
                                );
                            }
                        });
                    },
                    |ui| {
                        // Right: proposals, self_notes, self_model, writeback
                        card(ui, "未承認の改善提案 (Pending Proposals)", |ui| {
                            let pending = mem["pending_proposals"]
                                .as_array()
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            if pending.is_empty() {
                                ui.label(
                                    RichText::new("保留中の改善提案はありません。")
                                        .small()
                                        .color(pal::muted()),
                                );
                            } else {
                                for p in pending {
                                    egui::Frame::new()
                                        .fill(pal::panel_raised())
                                        .stroke(Stroke::new(1.0, pal::amber().gamma_multiply(0.7)))
                                        .corner_radius(egui::CornerRadius::same(8))
                                        .inner_margin(8.0)
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal_wrapped(|ui| {
                                                chip(
                                                    ui,
                                                    p["kind"].as_str().unwrap_or("?"),
                                                    pal::amber(),
                                                );
                                                chip(
                                                    ui,
                                                    p["status"].as_str().unwrap_or("?"),
                                                    pal::muted(),
                                                );
                                                if let Some(pid) = p["proposal_id"].as_str() {
                                                    ui.label(
                                                        RichText::new(pid)
                                                            .small()
                                                            .monospace()
                                                            .color(pal::muted()),
                                                    );
                                                }
                                            });
                                            ui.add_space(3.0);
                                            let target = p["target"].as_str().unwrap_or("?");
                                            let key = p["target_key"]
                                                .as_str()
                                                .map(|k| format!(".{k}"))
                                                .unwrap_or_default();
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(format!(
                                                        "{target}{key} → {}",
                                                        p["proposed_value"]
                                                    ))
                                                    .small()
                                                    .color(pal::text()),
                                                )
                                                .wrap()
                                                .selectable(true),
                                            );
                                            if let Some(eff) = p["expected_effect"]
                                                .as_str()
                                                .filter(|s| !s.is_empty())
                                            {
                                                ui.label(
                                                    RichText::new(format!("期待効果: {eff}"))
                                                        .small()
                                                        .color(pal::muted()),
                                                );
                                            }
                                        });
                                    ui.add_space(6.0);
                                }
                            }
                        });
                        ui.add_space(8.0);
                        card(ui, "自己ノート (Self Notes · unverified)", |ui| {
                            let notes = self_notes
                                .and_then(|n| n["self_notes"].as_array())
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            if notes.is_empty() {
                                ui.label(
                                    RichText::new("self_notes はまだありません。")
                                        .small()
                                        .color(pal::muted()),
                                );
                            } else {
                                for n in notes.iter().rev() {
                                    egui::Frame::new()
                                        .fill(pal::panel_raised())
                                        .stroke(Stroke::new(1.0, pal::border()))
                                        .corner_radius(egui::CornerRadius::same(8))
                                        .inner_margin(8.0)
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal_wrapped(|ui| {
                                                chip(
                                                    ui,
                                                    n["kind"].as_str().unwrap_or("note"),
                                                    pal::blue(),
                                                );
                                                let nid = n["note_id"]
                                                    .as_str()
                                                    .map(str::to_owned)
                                                    .unwrap_or_else(|| {
                                                        format!(
                                                            "sn-{}",
                                                            n["seq"].as_u64().unwrap_or(0)
                                                        )
                                                    });
                                                ui.label(
                                                    RichText::new(nid)
                                                        .small()
                                                        .monospace()
                                                        .color(pal::muted()),
                                                );
                                                if let Some(at) = n["created_at"].as_str() {
                                                    ui.label(
                                                        RichText::new(fmt_ts(at))
                                                            .small()
                                                            .color(pal::muted()),
                                                    );
                                                }
                                            });
                                            ui.add_space(3.0);
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(n["text"].as_str().unwrap_or(""))
                                                        .small()
                                                        .color(pal::text()),
                                                )
                                                .wrap()
                                                .selectable(true),
                                            );
                                            if let Some(refs) = n["evidence_refs"]
                                                .as_array()
                                                .filter(|r| !r.is_empty())
                                            {
                                                let joined = refs
                                                    .iter()
                                                    .filter_map(Value::as_str)
                                                    .collect::<Vec<_>>()
                                                    .join(", ");
                                                ui.label(
                                                    RichText::new(format!("refs: {joined}"))
                                                        .small()
                                                        .color(pal::muted()),
                                                );
                                            }
                                        });
                                    ui.add_space(6.0);
                                }
                            }
                        });
                        ui.add_space(8.0);
                        card(ui, "自己モデル / Writeback 健全性", |ui| {
                            let wb = &mem["memory_writeback"];
                            if wb.is_object() {
                                let wb_state = wb["state"].as_str().unwrap_or("?");
                                let ok = wb["unresolved"].as_u64().unwrap_or(0) == 0
                                    && wb["aborted"].as_u64().unwrap_or(0) == 0;
                                node_row(
                                    ui,
                                    "writeback",
                                    ok,
                                    &format!(
                                        "{wb_state} · unresolved {} · aborted {}",
                                        wb["unresolved"], wb["aborted"]
                                    ),
                                );
                            }
                            let proj = &mem["self_projection"];
                            if proj.is_object() {
                                ui.label(
                                    RichText::new(format!(
                                        "self_projection: surfaced {}/{} · excluded {}",
                                        proj["surfaced_entries"],
                                        proj["stored_entries"],
                                        proj["excluded_count"]
                                    ))
                                    .small()
                                    .color(pal::muted()),
                                );
                            }
                            ui.add_space(4.0);
                            if let Some(fields) = mem["self_model"]["fields"].as_object() {
                                for (field, entries) in fields {
                                    let arr = entries.as_array().map(Vec::as_slice).unwrap_or(&[]);
                                    if arr.is_empty() {
                                        continue;
                                    }
                                    egui::CollapsingHeader::new(
                                        RichText::new(format!("{field} ({})", arr.len()))
                                            .small()
                                            .color(pal::text()),
                                    )
                                    .id_salt(("self-field", field))
                                    .show(ui, |ui| {
                                        for e in arr {
                                            let key = e["key"]
                                                .as_str()
                                                .map(|k| format!("[{k}] "))
                                                .unwrap_or_default();
                                            let conf = e["confidence"]
                                                .as_f64()
                                                .map(|c| format!(" ({c:.2})"))
                                                .unwrap_or_default();
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(format!(
                                                        "{key}{}{conf}",
                                                        e["value"]
                                                    ))
                                                    .small()
                                                    .color(pal::muted()),
                                                )
                                                .wrap()
                                                .selectable(true),
                                            );
                                        }
                                    });
                                }
                            }
                        });
                    },
                );
            });
    }

    fn status_view(&mut self, ui: &mut egui::Ui) {
        let mut copied_report = false;
        ui.horizontal(|ui| {
            ui.heading(RichText::new("状態").color(pal::text()));
            if let Some(t) = self.status_at {
                ui.label(
                    RichText::new(format!("{}秒前に更新", t.elapsed().as_secs()))
                        .small()
                        .color(pal::muted()),
                );
            }
            if let Some(s) = &self.status {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("📋 状態レポートをコピー").clicked() {
                        let (rendered, _) = kamimusuhi_resident::status::render(s);
                        ui.ctx().copy_text(rendered);
                        copied_report = true;
                    }
                });
            }
        });
        if copied_report {
            self.toast = Some(Toast::info("状態レポートをコピーしました"));
        }
        ui.separator();
        let Some(s) = &self.status else {
            ui.spinner();
            return;
        };

        let n = &s["node"];
        let ns = &s["node_state"];
        let r = &s["routing"];
        let cg = &r["cost_guard"];
        let proc_m = &s["process"];
        let cog = &s["cognition"];

        egui::ScrollArea::vertical()
            .id_salt("status")
            .show(ui, |ui| {
                // Top summary: four scannable cards, then the details.
                let uptime = n["uptime_secs"]
                    .as_u64()
                    .map_or_else(|| "—".to_owned(), fmt_uptime);
                let node_state = ns["status"].as_str().unwrap_or("—");
                let day_usd = cg["daily_usd"]
                    .as_f64()
                    .map_or_else(|| "—".to_owned(), |v| format!("${v:.3}"));
                let rss = proc_m["rss_bytes"]
                    .as_u64()
                    .map_or_else(|| "—".to_owned(), |b| format!("{} MiB", b / (1024 * 1024)));
                let cpu = proc_m["cpu_pct_avg"]
                    .as_f64()
                    .map_or_else(|| "—".to_owned(), |c| format!("{c:.1}%"));
                let cog_st = cog["state"].as_str().unwrap_or("disabled");
                let primary = r["active_primary"].as_str().unwrap_or("なし");
                let mcp = s["mcp"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let mcp_running = mcp.iter().filter(|m| m["state"] == "running").count();
                let mcp_tools: u64 = mcp.iter().filter_map(|m| m["tools"].as_u64()).sum();
                let (io_label, io_color, io_note) =
                    interoception_summary(s.get("interoception"));
                let summary = [
                    (
                        "ノード・稼働",
                        node_state.to_owned(),
                        format!(
                            "{} · {} · up {uptime}\nRSS {rss} · CPU {cpu} · hosts {}",
                            n["node"].as_str().unwrap_or("?"),
                            ns["mode"]
                                .as_str()
                                .unwrap_or(n["mode"].as_str().unwrap_or("?")),
                            n["dialogue_hosts"],
                        ),
                        if ns["status"] == "busy" {
                            pal::amber()
                        } else {
                            pal::green()
                        },
                    ),
                    (
                        "ルーティング・容量",
                        primary.to_owned(),
                        format!(
                            "{} req · 今日 {day_usd}\n{}",
                            r["requests"],
                            provider_capacity_note(r)
                        ),
                        if r["active_primary"].is_null() {
                            pal::red()
                        } else {
                            pal::blue()
                        },
                    ),
                    ("自律・恒常性", io_label, io_note, io_color),
                    (
                        "MCP サーバー",
                        format!("{mcp_running}/{}", mcp.len()),
                        format!("{mcp_tools} tools · 思考 {cog_st}"),
                        if mcp_running == mcp.len() {
                            pal::green()
                        } else {
                            pal::amber()
                        },
                    ),
                ];
                if ui.available_width() >= 720.0 {
                    ui.columns(4, |cols| {
                        for (col, (label, value, note, color)) in cols.iter_mut().zip(&summary) {
                            summary_tile(col, label, value, note, *color);
                        }
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        for (label, value, note, color) in &summary {
                            kpi_tile(ui, label, value, note, *color);
                        }
                    });
                }
                ui.add_space(8.0);

                responsive_two_col(
                    ui,
                    |ui| {
                    card(ui, "ノード & ピア", |ui| {
                        node_row(
                            ui,
                            n["node"].as_str().unwrap_or("?"),
                            true,
                            &format!(
                                "{} ({}) · 起動 {} · epoch {} · K-CORE {}",
                                n["role"].as_str().unwrap_or(""),
                                n["mode"].as_str().unwrap_or(""),
                                n["uptime_secs"]
                                    .as_u64()
                                    .map_or_else(|| "-".to_owned(), fmt_uptime),
                                n["boot_epoch"],
                                n["kcore"].as_str().unwrap_or("-")
                            ),
                        );
                        if let Some(goal) = ns["active_goal"]["goal"].as_str() {
                            ui.label(
                                RichText::new(format!("稼働目標: {goal}"))
                                    .small()
                                    .color(pal::blue()),
                            );
                        }
                        if let Some(sess) = ns["active_sessions"]
                            .as_array()
                            .filter(|a| !a.is_empty())
                        {
                            let list: Vec<&str> = sess.iter().filter_map(Value::as_str).collect();
                            ui.label(
                                RichText::new(format!("実行中セッション: {}", list.join(", ")))
                                    .small()
                                    .color(pal::amber()),
                            );
                        }
                        for (id, p) in s["peers"].as_object().into_iter().flatten() {
                            let ok = p["healthy"].as_bool().unwrap_or(false);
                            let d = &p["detail"];
                            let gpu = d["gpu"]
                                .as_array()
                                .map(|g| {
                                    g.iter()
                                        .map(|x| {
                                            format!(
                                                "{} {}/{}MiB",
                                                x["name"].as_str().unwrap_or(""),
                                                x["memory_used_mib"],
                                                x["memory_total_mib"]
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                })
                                .unwrap_or_default();
                            let reached = d["reached_via"]
                                .as_str()
                                .map(|u| {
                                    let (tr, _) = transport_badge(u);
                                    format!(" · {tr}")
                                })
                                .unwrap_or_default();
                            node_row(
                                ui,
                                id,
                                ok,
                                &if ok {
                                    format!(
                                        "{} · {}ms{reached} · local LLM {}{}",
                                        d["role"].as_str().unwrap_or(""),
                                        p["latency_ms"],
                                        d["local_llm"],
                                        if gpu.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" · {gpu}")
                                        }
                                    )
                                } else {
                                    format!("DOWN: {}", p["error"].as_str().unwrap_or(""))
                                },
                            );
                            if let Some(cands) = d["candidates"].as_array().filter(|c| !c.is_empty()) {
                                let parts: Vec<String> = cands
                                    .iter()
                                    .map(|c| {
                                        let u = c["url"].as_str().unwrap_or("?");
                                        let (tr, _) = transport_badge(u);
                                        if c["ok"].as_bool().unwrap_or(false) {
                                            format!("{tr} {}ms", c["latency_ms"])
                                        } else {
                                            format!("{tr} ×")
                                        }
                                    })
                                    .collect();
                                ui.label(
                                    RichText::new(format!("   経路候補: {}", parts.join(" · ")))
                                        .small()
                                        .color(pal::muted()),
                                );
                            }
                        }
                    });
                    ui.add_space(8.0);
                    card(ui, "ルーティング & Cost Guard", |ui| {
                        let order = r["order"]
                            .as_array()
                            .map(|o| {
                                o.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(" → ")
                            })
                            .unwrap_or_default();
                        ui.label(
                            RichText::new(format!(
                                "Primary: {}  (order: {order})",
                                r["active_primary"].as_str().unwrap_or("なし")
                            ))
                            .color(pal::text()),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Cost Guard: session {} (残 {}) · day {} · month {} · unpriced {}",
                                fmt_opt_usd(&cg["session_usd"]),
                                fmt_opt_usd(&cg["session_remaining_usd"]),
                                fmt_opt_usd(&cg["daily_usd"]),
                                fmt_opt_usd(&cg["monthly_usd"]),
                                cg["unpriced_requests"],
                            ))
                            .small()
                            .color(pal::muted()),
                        );
                        ui.add_space(4.0);
                        for (name, t) in r["tiers"].as_object().into_iter().flatten() {
                            let ok = t["healthy"].as_bool().unwrap_or(false);
                            node_row(
                                ui,
                                name,
                                ok,
                                &if ok {
                                    format!("{}ms", t["latency_ms"])
                                } else {
                                    t["error"].as_str().unwrap_or("").to_owned()
                                },
                            );
                        }
                        if let Some(cap) = r["provider_capacity"]
                            .as_object()
                            .filter(|m| !m.is_empty())
                        {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("プロバイダ容量 (L3)")
                                    .small()
                                    .strong()
                                    .color(pal::text()),
                            );
                            for (gname, g) in cap {
                                let in_flight = g["in_flight"].as_u64().unwrap_or(0);
                                let waiting = g["waiting"].as_u64().unwrap_or(0);
                                let headroom = g["headroom_ratio"]
                                    .as_f64()
                                    .map(|v| format!("{:.0}%", (v * 100.0).clamp(0.0, 100.0)))
                                    .unwrap_or_else(|| "—".to_owned());
                                let exhausted = g["window_exhausted"].as_bool().unwrap_or(false);
                                let cd = g["cooldown_remaining_ms"].as_u64().unwrap_or(0);
                                let healthy = !exhausted && cd == 0;
                                let mut desc = format!("実行 {in_flight} · 待機 {waiting} · 余力 {headroom}");
                                if cd > 0 {
                                    desc.push_str(&format!(" · 冷却 {}s", cd / 1000));
                                }
                                if exhausted {
                                    desc.push_str(" · 枠上限");
                                }
                                node_row(ui, gname, healthy, &desc);
                            }
                        }
                        if let Some(last) = r.get("last_route").filter(|v| !v.is_null()) {
                            let lane = last["lane"]
                                .as_str()
                                .map(|l| format!("[{l}] "))
                                .unwrap_or_default();
                            let cost = kamimusuhi_resident::status::route_cost_label(last)
                                .map(|c| format!(" · {c}"))
                                .unwrap_or_default();
                            let cache = kamimusuhi_resident::status::route_cache_label(last)
                                .map(|c| format!(" · {c}"))
                                .unwrap_or_default();
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "直近: {lane}{} {} · {}ms{cost}{cache}",
                                    last["tier"].as_str().unwrap_or("-"),
                                    last["model"].as_str().unwrap_or(""),
                                    last["latency_ms"],
                                ))
                                .small()
                                .color(pal::muted()),
                            );
                        }
                    });
                    ui.add_space(8.0);
                    card(ui, "Light / Heavy 委譲 (Delegations)", |ui| {
                        let del = &s["delegations"];
                        if !del["enabled"].as_bool().unwrap_or(false) {
                            ui.label(RichText::new("無効").small().color(pal::muted()));
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "待機 {} · 完了 {} · 失敗 {} · timeout {} · retry {} · 直近 {}ms",
                                    del["pending"],
                                    del["completed"],
                                    del["failed"],
                                    del["timeouts"],
                                    del["retries"],
                                    del["last_latency_ms"],
                                ))
                                .small()
                                .color(pal::text()),
                            );
                            if let Some(err) = del["last_error"].as_str().filter(|e| !e.is_empty()) {
                                ui.label(RichText::new(format!("last_error: {err}")).small().color(pal::red()));
                            }
                            for item in del["recent"].as_array().into_iter().flatten().take(5) {
                                let st = item["state"].as_str().unwrap_or("?");
                                node_row(
                                    ui,
                                    item["task_id"].as_str().unwrap_or("?"),
                                    st == "completed" || st == "running" || st == "pending",
                                    &format!(
                                        "{st} · {} → {}",
                                        item["type"].as_str().unwrap_or("-"),
                                        item["node"].as_str().unwrap_or("-")
                                    ),
                                );
                            }
                        }
                    });
                    },
                    |ui| {
                    // Right column
                    card(ui, "Cognition & K-CORE", |ui| {
                        let cog_st = cog["state"].as_str().unwrap_or("disabled");
                        let cog_reason = cog["reason"].as_str().unwrap_or("-");
                        node_row(
                            ui,
                            "Cognition",
                            cog_st != "failed",
                            &format!(
                                "{cog_st} · subject {} · {cog_reason} · {}",
                                cog["subject"].as_str().unwrap_or("-"),
                                cog["last_run"].as_str().map(fmt_ts).unwrap_or_else(|| "-".to_owned())
                            ),
                        );
                        if cog_reason == "COGITATION_IDENTITY_ACCEPT_REQUIRED" {
                            ui.label(
                                RichText::new("⚠ 設定・モデル変更の未承認状態です。identity-accept を実行してください。")
                                    .small()
                                    .color(pal::amber()),
                            );
                        }
                        let kc = &s["kcore"];
                        let kc_st = kc["state"].as_str().unwrap_or("disabled");
                        node_row(
                            ui,
                            "K-CORE",
                            kc_st != "failed",
                            &format!(
                                "{kc_st} · restarts {} · last {}",
                                kc["restarts"],
                                kc["last_output"]["at"]
                                    .as_str()
                                    .map(fmt_ts)
                                    .unwrap_or_else(|| "-".to_owned())
                            ),
                        );
                    });
                    ui.add_space(8.0);
                    if let Some(tp) = s.get("task_plane").filter(|v| v.is_object()) {
                        card(ui, "Task Plane (L2 Swarm)", |ui| {
                            if let Some(err) = tp["config_error"].as_str() {
                                ui.label(
                                    RichText::new(format!("⚠ 設定エラー: {err}"))
                                        .small()
                                        .color(pal::red()),
                                );
                            }
                            let execs = tp["executors"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                            if execs.is_empty() {
                                ui.label(RichText::new("Executor なし").small().color(pal::muted()));
                            }
                            for ex in execs {
                                let name = ex["name"].as_str().unwrap_or("?");
                                let adapter = ex["adapter"].as_str().unwrap_or("-");
                                let cat_err = ex["catalog_error"].as_str();
                                let ok = cat_err.is_none() && ex["healthy"].as_bool() != Some(false);
                                let info = match cat_err {
                                    Some(e) => format!("{adapter} · error: {e}"),
                                    None => format!(
                                        "{adapter} · {}",
                                        ex["default_model"].as_str().unwrap_or("auto")
                                    ),
                                };
                                node_row(ui, name, ok, &info);
                            }
                        });
                        ui.add_space(8.0);
                    }
                    ui.add_space(8.0);
                    if let Some(io) = s.get("interoception").filter(|v| v.is_object()) {
                        card(ui, "恒常性 (Interoception)", |ui| {
                            let snap = &io["snapshot"];
                            let flag = |ok: bool| {
                                if ok { pal::green() } else { pal::amber() }
                            };
                            node_row(
                                ui,
                                "睡眠圧",
                                !io["sleep_pressure_high"].as_bool().unwrap_or(false),
                                &format!(
                                    "しきい値 {} · 反射モード {}",
                                    io["salience_threshold"]
                                        .as_f64()
                                        .map(|v| format!("{v:.2}"))
                                        .unwrap_or_else(|| "—".to_owned()),
                                    if io["degrade_to_reflex"].as_bool().unwrap_or(false) {
                                        "有効"
                                    } else {
                                        "無効"
                                    }
                                ),
                            );
                            ui.horizontal_wrapped(|ui| {
                                for (key, label, ok_when_high) in [
                                    ("compute_pressure", "計算圧", false),
                                    ("memory_integrity", "記憶整合", true),
                                    ("budget_headroom", "予算余力", true),
                                    ("connectivity_health", "接続性", true),
                                    ("consolidation_debt", "統合負債", false),
                                ] {
                                    if let Some(v) = snap[key].as_f64() {
                                        let good = (v >= 0.5) == ok_when_high;
                                        small_colored(
                                            ui,
                                            format!("{label} {v:.2}"),
                                            flag(good),
                                        );
                                    }
                                }
                            });
                            if let Some(reasons) = io["reasons"]
                                .as_array()
                                .filter(|r| !r.is_empty())
                            {
                                let joined = reasons
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(" · ");
                                ui.label(
                                    RichText::new(format!("理由: {joined}"))
                                        .small()
                                        .color(pal::muted()),
                                );
                            }
                        });
                        ui.add_space(8.0);
                    }
                    card(ui, "Commitments & Intercom (個体間通信)", |ui| {
                        let cm = &s["commitments"];
                        if cm["enabled"].as_bool().unwrap_or(false) {
                            let tot = &cm["totals"];
                            ui.label(
                                RichText::new(format!(
                                    "Commitments: 計 {} · 試行 {} · 継続 {} · エスカレーション {}",
                                    tot["created"],
                                    tot["attempts"],
                                    tot["resumes"],
                                    tot["escalated_now"],
                                ))
                                .small()
                                .color(pal::text()),
                            );
                            for esc in cm["escalated"].as_array().into_iter().flatten() {
                                ui.label(
                                    RichText::new(format!(
                                        "⚠ 確認待ち {}: {}",
                                        esc["id"].as_str().unwrap_or("?"),
                                        esc["question"]
                                            .as_str()
                                            .or_else(|| esc["goal"].as_str())
                                            .unwrap_or("")
                                    ))
                                    .small()
                                    .color(pal::amber()),
                                );
                            }
                        } else {
                            ui.label(RichText::new("Commitments: 無効").small().color(pal::muted()));
                        }
                        ui.add_space(4.0);
                        let ic = &s["intercom"];
                        if ic["enabled"].as_bool().unwrap_or(false) {
                            let ob = &ic["outbox"];
                            let convs = ic["conversations"].as_array().map_or(0, Vec::len);
                            ui.label(
                                RichText::new(format!(
                                    "Intercom: inbound {} · outbox queued {} / dead {} · 会話 {convs} 件",
                                    ic["inbound_queued"], ob["queued"], ob["dead"]
                                ))
                                .small()
                                .color(pal::text()),
                            );
                        } else {
                            ui.label(RichText::new("Intercom: 無効").small().color(pal::muted()));
                        }
                    });
                    ui.add_space(8.0);
                    card(ui, "NAS & HAI", |ui| {
                        let nas = &s["nas"];
                        let warn = nas["spool_warn"].as_bool().unwrap_or(false);
                        node_row(
                            ui,
                            nas["root"].as_str().unwrap_or("NAS (未設定)"),
                            nas["probe"]["healthy"].as_bool().unwrap_or(false),
                            &format!(
                                "未配送 {} files / {} bytes{} · 最終同期 {}",
                                nas["spool_backlog_files"],
                                nas["spool_backlog_bytes"],
                                if warn { " ⚠ LARGE" } else { "" },
                                nas["sync"]["last_success"]
                                    .as_str()
                                    .map(fmt_ts)
                                    .unwrap_or_else(|| "-".to_owned())
                            ),
                        );
                        let hai = &s["routing"]["tiers"]["hai"];
                        let low_bal = s["hai_account"]["detail"]["low_balance"]
                            .as_bool()
                            .unwrap_or(false);
                        node_row(
                            ui,
                            "HAI API",
                            hai["healthy"].as_bool().unwrap_or(false),
                            &format!(
                                "{}ms · 残高 {} JPY{}",
                                hai["latency_ms"],
                                s["hai_account"]["detail"]["balance_jpy"]
                                    .as_str()
                                    .unwrap_or("-"),
                                if low_bal { " ⚠ LOW" } else { "" }
                            ),
                        );
                    });
                    ui.add_space(8.0);
                    card(ui, "MCP サーバー / 定期ジョブ / Snapshot", |ui| {
                        for m in s["mcp"].as_array().into_iter().flatten() {
                            let ok = m["state"] == "running";
                            node_row(
                                ui,
                                m["name"].as_str().unwrap_or("?"),
                                ok,
                                &if ok {
                                    format!("{} tools", m["tools"])
                                } else {
                                    m["error"].as_str().unwrap_or("").to_owned()
                                },
                            );
                        }
                        for (name, j) in s["jobs"].as_object().into_iter().flatten() {
                            node_row(
                                ui,
                                name,
                                j["ok"].as_bool().unwrap_or(false),
                                &format!(
                                    "最終 {}",
                                    j["last_run"]
                                        .as_str()
                                        .map(fmt_ts)
                                        .unwrap_or_else(|| "-".to_owned())
                                ),
                            );
                        }
                        let snap = &s["snapshot"];
                        node_row(
                            ui,
                            "snapshot",
                            snap["ok"].as_bool().unwrap_or(false),
                            &snap["at"]
                                .as_str()
                                .map(fmt_ts)
                                .unwrap_or_else(|| "-".to_owned()),
                        );
                    });
                    },
                );
            });
    }

    fn tools_view(&mut self, ui: &mut egui::Ui) {
        let total = self
            .tools
            .as_ref()
            .and_then(|t| t["tools"].as_array())
            .map_or(0, Vec::len);
        let usage_map = collect_session_tool_usage(&self.entries);
        let used_unique = usage_map.len();
        let mut copied_toast: Option<String> = None;

        ui.horizontal(|ui| {
            ui.heading(RichText::new("ツール").color(pal::text()));
            if total > 0 {
                chip(ui, &format!("{total} 件"), pal::blue());
            }
            if used_unique > 0 {
                chip(
                    ui,
                    &format!("この会話で使用 {used_unique} 種"),
                    pal::violet(),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let infra_label = if self.tools_show_infra {
                    "▾ ライブラリ・MCP詳細を隠す"
                } else {
                    "▸ ライブラリ・MCP詳細"
                };
                if ui.small_button(infra_label).clicked() {
                    self.tools_show_infra = !self.tools_show_infra;
                }
            });
        });
        ui.separator();

        let Some(tools) = self.tools.clone() else {
            ui.spinner();
            return;
        };
        let focus_search = std::mem::take(&mut self.focus_search);
        let all_tools = tools["tools"].as_array().map(Vec::as_slice).unwrap_or(&[]);

        // Count per server and per policy kind in a single pass.
        let mut server_counts: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        let mut builtin_count = 0usize;
        let mut direct_count = 0usize;
        let mut judge_count = 0usize;
        let mut approval_count = 0usize;
        for t in all_tools {
            let f = &t["function"];
            let name = f["name"].as_str().unwrap_or("");
            let desc = f["description"].as_str().unwrap_or("");
            match tool_server_of(name) {
                Some(server) => *server_counts.entry(server.to_owned()).or_insert(0) += 1,
                None => builtin_count += 1,
            }
            match tool_policy_kind(name, desc) {
                ToolPolicyKind::Direct | ToolPolicyKind::Identity => direct_count += 1,
                ToolPolicyKind::Judge => judge_count += 1,
                ToolPolicyKind::Approval => approval_count += 1,
            }
        }

        // Optional collapsible Infrastructure summary (Libraries & MCP servers).
        if self.tools_show_infra {
            responsive_two_col(
                ui,
                |ui| {
                    card(ui, "参照ライブラリ", |ui| {
                        let libs = tools["libraries"]
                            .as_array()
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        if libs.is_empty() {
                            ui.label(RichText::new("ライブラリなし").small().color(pal::muted()));
                        }
                        for l in libs {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(l["name"].as_str().unwrap_or("?"))
                                        .strong()
                                        .color(pal::text()),
                                );
                                chip(
                                    ui,
                                    &format!("@{}", l["node"].as_str().unwrap_or("?")),
                                    pal::muted(),
                                );
                            });
                            let desc = l["description"].as_str().unwrap_or("");
                            if !desc.is_empty() {
                                ui.label(RichText::new(desc).small().color(pal::muted()));
                            }
                        }
                    });
                },
                |ui| {
                    card(ui, "MCP サーバー", |ui| {
                        for m in tools["mcp_servers"].as_array().into_iter().flatten() {
                            let ok = m["state"] == "running";
                            let srv_name = m["name"].as_str().unwrap_or("?");
                            node_row(
                                ui,
                                &format!("{srv_name} @{}", m["node"].as_str().unwrap_or("?")),
                                ok,
                                &format!(
                                    "{} tools · {}",
                                    m["tools"],
                                    m["description"].as_str().unwrap_or("")
                                ),
                            );
                        }
                    });
                },
            );
            ui.add_space(8.0);
        }

        // Sticky top filter toolbar: Search + Policy chips + Server chips.
        ui.horizontal_wrapped(|ui| {
            let search_resp = ui.add(
                egui::TextEdit::singleline(&mut self.tool_filter)
                    .hint_text("🔍 名前・説明・引数で検索… (⌘K / /)")
                    .desired_width(280.0),
            );
            if focus_search {
                search_resp.request_focus();
            }
            if !self.tool_filter.is_empty() && ui.small_button("✕").clicked() {
                self.tool_filter.clear();
            }
            ui.separator();
            for (kind, label, count, color) in [
                (
                    ToolPolicyFilter::All,
                    "すべて",
                    all_tools.len(),
                    pal::blue(),
                ),
                (
                    ToolPolicyFilter::Used,
                    "使用済み",
                    used_unique,
                    pal::violet(),
                ),
                (
                    ToolPolicyFilter::Direct,
                    "直接実行",
                    direct_count,
                    pal::green(),
                ),
                (ToolPolicyFilter::Judge, "要判定", judge_count, pal::blue()),
                (
                    ToolPolicyFilter::Approval,
                    "要承認",
                    approval_count,
                    pal::amber(),
                ),
            ] {
                if kind == ToolPolicyFilter::Used && count == 0 {
                    continue;
                }
                if filter_chip(ui, label, count, self.tool_policy_filter == kind, color) {
                    self.tool_policy_filter = kind;
                }
            }
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if filter_chip(
                ui,
                "全サーバー",
                all_tools.len(),
                self.tool_server == "all",
                pal::blue(),
            ) {
                self.tool_server = "all".to_owned();
            }
            if builtin_count > 0
                && filter_chip(
                    ui,
                    "組み込み",
                    builtin_count,
                    self.tool_server == "builtin",
                    pal::sand(),
                )
            {
                self.tool_server = "builtin".to_owned();
            }
            for (server, count) in &server_counts {
                let running = tools["mcp_servers"]
                    .as_array()
                    .and_then(|arr| {
                        arr.iter()
                            .find(|m| m["name"].as_str() == Some(server.as_str()))
                    })
                    .is_none_or(|m| m["state"] == "running");
                let chip_color = if running { pal::violet() } else { pal::red() };
                if filter_chip(ui, server, *count, self.tool_server == *server, chip_color) {
                    self.tool_server = server.clone();
                }
            }
        });
        ui.add_space(6.0);

        let needle = self.tool_filter.trim().to_lowercase();
        let selected_srv = if self.tool_server == "builtin" {
            ""
        } else if self.tool_server == "all" {
            "*"
        } else {
            self.tool_server.as_str()
        };

        let mut groups: std::collections::BTreeMap<String, Vec<&Value>> =
            std::collections::BTreeMap::new();
        for t in all_tools {
            let f = &t["function"];
            let name = f["name"].as_str().unwrap_or("");
            let desc = f["description"].as_str().unwrap_or("");
            let policy = tool_policy_kind(name, desc);
            let policy_ok = match self.tool_policy_filter {
                ToolPolicyFilter::All => true,
                ToolPolicyFilter::Used => usage_map.contains_key(name),
                ToolPolicyFilter::Direct => {
                    matches!(policy, ToolPolicyKind::Direct | ToolPolicyKind::Identity)
                }
                ToolPolicyFilter::Judge => policy == ToolPolicyKind::Judge,
                ToolPolicyFilter::Approval => policy == ToolPolicyKind::Approval,
            };
            if !policy_ok {
                continue;
            }
            let key = tool_server_of(name).unwrap_or("").to_owned();
            if selected_srv != "*" && key != selected_srv {
                continue;
            }
            if !needle.is_empty() {
                let name_hit = name.to_lowercase().contains(&needle);
                let desc_hit = desc.to_lowercase().contains(&needle);
                let param_hit = f["parameters"]["properties"]
                    .as_object()
                    .is_some_and(|props| props.keys().any(|k| k.to_lowercase().contains(&needle)));
                if !name_hit && !desc_hit && !param_hit {
                    continue;
                }
            }
            groups.entry(key).or_default().push(t);
        }

        let filtered_count: usize = groups.values().map(Vec::len).sum();
        let selected_value = self.selected_tool.as_deref().and_then(|sel| {
            all_tools
                .iter()
                .find(|t| t["function"]["name"].as_str() == Some(sel))
        });

        let render_list =
            |ui: &mut egui::Ui,
             selected_tool: &mut Option<String>,
             groups: &std::collections::BTreeMap<String, Vec<&Value>>| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{filtered_count} / {total} 件を表示"))
                            .small()
                            .color(pal::muted()),
                    );
                    if selected_tool.is_some() {
                        ui.label(
                            RichText::new("· クリックで詳細を表示 / Esc で閉じる")
                                .small()
                                .color(pal::muted()),
                        );
                    }
                });
                ui.add_space(4.0);
                if groups.is_empty() {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new(
                            "条件に一致するツールはありません。フィルターを見直してください。",
                        )
                        .color(pal::muted()),
                    );
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("tools-list")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (server, list) in groups {
                            let (label, color) = if server.is_empty() {
                                ("組み込み".to_owned(), pal::sand())
                            } else {
                                (server.clone(), pal::violet())
                            };
                            let open = selected_srv != "*"
                                || !needle.is_empty()
                                || self.tool_policy_filter != ToolPolicyFilter::All
                                || server.is_empty()
                                || list.len() <= 20;
                            egui::CollapsingHeader::new(
                                RichText::new(format!("{label}   ·   {} 件", list.len()))
                                    .small()
                                    .strong()
                                    .color(color),
                            )
                            .id_salt(("tool-group", server.clone()))
                            .default_open(open)
                            .show(ui, |ui| {
                                for t in list {
                                    let f = &t["function"];
                                    let name = f["name"].as_str().unwrap_or("");
                                    let short = tool_short_name(name);
                                    let desc = f["description"].as_str().unwrap_or("");
                                    let summary = clean_tool_description(desc);
                                    let policy = tool_policy_kind(name, desc);
                                    let is_sel = selected_tool.as_deref() == Some(name);
                                    let stat = usage_map.get(name);
                                    let fill = if is_sel {
                                        pal::panel_raised()
                                    } else {
                                        Color32::TRANSPARENT
                                    };
                                    let stroke = if is_sel {
                                        Stroke::new(1.2, pal::blue())
                                    } else {
                                        Stroke::new(0.5, pal::border().gamma_multiply(0.5))
                                    };
                                    let resp = egui::Frame::new()
                                        .fill(fill)
                                        .stroke(stroke)
                                        .corner_radius(egui::CornerRadius::same(7))
                                        .inner_margin(egui::Margin::symmetric(8, 5))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(
                                                    RichText::new(short)
                                                        .monospace()
                                                        .strong()
                                                        .color(if is_sel {
                                                            pal::blue()
                                                        } else {
                                                            pal::text()
                                                        }),
                                                );
                                                match policy {
                                                    ToolPolicyKind::Identity => {
                                                        chip(ui, "本人限定", pal::violet());
                                                    }
                                                    ToolPolicyKind::Judge => {
                                                        chip(ui, "要判定", pal::blue());
                                                    }
                                                    ToolPolicyKind::Approval => {
                                                        chip(ui, "要承認", pal::amber());
                                                    }
                                                    ToolPolicyKind::Direct => {}
                                                }
                                                if let Some(st) = stat {
                                                    let col = if st.failures > 0 {
                                                        pal::red()
                                                    } else {
                                                        pal::green()
                                                    };
                                                    chip(ui, &format!("使用 ×{}", st.calls), col);
                                                }
                                            });
                                            if !summary.is_empty() {
                                                let preview: String =
                                                    summary.chars().take(110).collect();
                                                ui.label(
                                                    RichText::new(preview)
                                                        .small()
                                                        .color(pal::muted()),
                                                );
                                            }
                                        })
                                        .response
                                        .interact(egui::Sense::click());
                                    if resp.clicked() {
                                        *selected_tool = Some(name.to_owned());
                                    }
                                    ui.add_space(3.0);
                                }
                            });
                            ui.add_space(4.0);
                        }
                    });
            };

        let render_inspector = |ui: &mut egui::Ui,
                                selected: Option<&Value>,
                                selected_tool: &mut Option<String>,
                                copied_toast: &mut Option<String>| {
            egui::ScrollArea::vertical()
                .id_salt("tools-inspector")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if let Some(t) = selected {
                        let f = &t["function"];
                        let name = f["name"].as_str().unwrap_or("");
                        let desc = f["description"].as_str().unwrap_or("");
                        let server = tool_server_of(name).unwrap_or("組み込み");
                        let policy = tool_policy_kind(name, desc);
                        card(ui, "ツール詳細", |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(tool_short_name(name))
                                        .size(15.0)
                                        .strong()
                                        .monospace()
                                        .color(pal::text()),
                                );
                                chip(ui, server, pal::violet());
                                let (plabel, pcol) = match policy {
                                    ToolPolicyKind::Direct => ("直接実行", pal::green()),
                                    ToolPolicyKind::Identity => ("本人限定", pal::violet()),
                                    ToolPolicyKind::Judge => ("要判定", pal::blue()),
                                    ToolPolicyKind::Approval => ("要承認", pal::amber()),
                                };
                                chip(ui, plabel, pcol);
                            });
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(name).small().monospace().color(pal::muted()),
                                );
                                if ui.small_button("📋 名前コピー").clicked() {
                                    ui.ctx().copy_text(name.to_owned());
                                    *copied_toast = Some(format!("`{name}` をコピーしました"));
                                }
                                if ui.small_button("📋 スキーマJSON").clicked() {
                                    let pretty = serde_json::to_string_pretty(&f["parameters"])
                                        .unwrap_or_else(|_| "{}".to_owned());
                                    ui.ctx().copy_text(pretty);
                                    *copied_toast = Some("パラメータスキーマをコピーしました".to_owned());
                                }
                            });
                            if let Some(st) = usage_map.get(name) {
                                ui.add_space(6.0);
                                let ok_count = st.calls.saturating_sub(st.failures);
                                let avg_ms = if st.calls > 0 {
                                    st.total_ms / st.calls as u64
                                } else {
                                    0
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "この会話での実績: {} 回呼出（成功 {} / 失敗 {} · 平均 {}ms）",
                                        st.calls, ok_count, st.failures, avg_ms
                                    ))
                                    .small()
                                    .color(if st.failures > 0 {
                                        pal::amber()
                                    } else {
                                        pal::green()
                                    }),
                                );
                            }
                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(clean_tool_description(desc))
                                        .small()
                                        .color(pal::text()),
                                )
                                .wrap()
                                .selectable(true),
                            );
                            ui.add_space(10.0);
                            let props = f["parameters"]["properties"].as_object();
                            let required: HashSet<&str> = f["parameters"]["required"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .collect();
                            ui.label(
                                RichText::new(format!(
                                    "パラメータ ({} 個)",
                                    props.map_or(0, serde_json::Map::len)
                                ))
                                .small()
                                .strong()
                                .color(pal::text()),
                            );
                            ui.add_space(4.0);
                            if let Some(props) = props.filter(|p| !p.is_empty()) {
                                for (pname, spec) in props {
                                    let req = required.contains(pname.as_str());
                                    let ptype = spec["type"].as_str().unwrap_or("any");
                                    let enum_vals = spec["enum"].as_array().map(|arr| {
                                        arr.iter()
                                            .filter_map(Value::as_str)
                                            .collect::<Vec<_>>()
                                            .join(" | ")
                                    });
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(pname)
                                                .small()
                                                .monospace()
                                                .strong()
                                                .color(pal::text()),
                                        );
                                        if req {
                                            chip(ui, "必須", pal::amber());
                                        }
                                        chip(ui, ptype, pal::muted());
                                    });
                                    if let Some(ev) = enum_vals {
                                        ui.label(
                                            RichText::new(format!("   選択肢: {ev}"))
                                                .small()
                                                .monospace()
                                                .color(pal::blue()),
                                        );
                                    }
                                    if let Some(pdesc) = spec["description"].as_str() {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!("   {pdesc}"))
                                                    .small()
                                                    .color(pal::muted()),
                                            )
                                            .wrap(),
                                        );
                                    }
                                    ui.add_space(3.0);
                                }
                            } else {
                                ui.label(
                                    RichText::new("引数なし")
                                        .small()
                                        .color(pal::muted()),
                                );
                            }
                        });
                    } else {
                        card(ui, "この会話で使用されたツール", |ui| {
                            if usage_map.is_empty() {
                                ui.label(
                                    RichText::new(
                                        "この会話ではまだツールが呼ばれていません。\n左の一覧から任意のツールをクリックすると、説明・引数スキーマ・ポリシーを確認できます。",
                                    )
                                    .small()
                                    .color(pal::muted()),
                                );
                            } else {
                                let mut ranked: Vec<(&String, &ToolUsageStat)> =
                                    usage_map.iter().collect();
                                ranked.sort_by(|a, b| {
                                    b.1.calls.cmp(&a.1.calls).then_with(|| a.0.cmp(b.0))
                                });
                                for (tname, st) in ranked.into_iter().take(12) {
                                    let avg_ms = if st.calls > 0 {
                                        st.total_ms / st.calls as u64
                                    } else {
                                        0
                                    };
                                    ui.horizontal_wrapped(|ui| {
                                        if ui
                                            .selectable_label(
                                                false,
                                                RichText::new(tool_short_name(tname))
                                                    .monospace()
                                                    .color(pal::text()),
                                            )
                                            .clicked()
                                        {
                                            *selected_tool = Some(tname.clone());
                                        }
                                        chip(
                                            ui,
                                            &format!("×{}", st.calls),
                                            if st.failures > 0 {
                                                pal::red()
                                            } else {
                                                pal::green()
                                            },
                                        );
                                        if avg_ms > 0 {
                                            ui.label(
                                                RichText::new(format!("{avg_ms}ms"))
                                                    .small()
                                                    .color(pal::muted()),
                                            );
                                        }
                                    });
                                }
                            }
                        });
                    }
                });
        };

        let mut next_selected = self.selected_tool.clone();
        if ui.available_width() >= 840.0 {
            let total_w = ui.available_width();
            let left_w = (total_w * 0.56).max(360.0);
            let right_w = (total_w - left_w - 12.0).max(280.0);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, ui.available_height()),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| render_list(ui, &mut next_selected, &groups),
                );
                ui.add_space(10.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, ui.available_height()),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        render_inspector(ui, selected_value, &mut next_selected, &mut copied_toast)
                    },
                );
            });
        } else {
            render_list(ui, &mut next_selected, &groups);
            if selected_value.is_some() {
                ui.add_space(8.0);
                render_inspector(ui, selected_value, &mut next_selected, &mut copied_toast);
            }
        }
        self.selected_tool = next_selected;
        if let Some(msg) = copied_toast {
            self.toast = Some(Toast::info(msg));
        }
    }
}

impl App for RemoteApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut Frame) {
        pal::sync(ctx);
        self.poll(ctx);
        if let Some(msg) = handle_zoom_shortcuts(ctx, &mut self.ui_zoom) {
            self.toast = Some(Toast::info(msg));
        }
        let typing = ctx.wants_keyboard_input();
        let mut trigger_refresh = false;
        ctx.input(|i| {
            let cmd = i.modifiers.ctrl || i.modifiers.command;
            let dialogue_view = [
                (egui::Key::Num1, egui::Key::F1, View::Chat),
                (egui::Key::Num2, egui::Key::F2, View::Tasks),
                (egui::Key::Num3, egui::Key::F3, View::Agents),
                (egui::Key::Num4, egui::Key::F4, View::Approvals),
                (egui::Key::Num5, egui::Key::F5, View::Memory),
                (egui::Key::Num6, egui::Key::F6, View::Status),
                (egui::Key::Num7, egui::Key::F7, View::Tools),
            ]
            .into_iter()
            .find(|(num, f, _)| (cmd && i.key_pressed(*num)) || i.key_pressed(*f))
            .map(|(_, _, view)| view);
            if let Some(view) = dialogue_view {
                self.mode = Mode::Dialogue;
                self.view = view;
                self.focus_chat_input = view == View::Chat;
            } else if (cmd && i.key_pressed(egui::Key::Num8)) || i.key_pressed(egui::Key::F8) {
                self.mode = Mode::Coding;
                self.coding.focus();
            } else if cmd && i.key_pressed(egui::Key::N) && self.mode == Mode::Coding {
                self.coding.new_thread(None);
            } else if cmd && i.key_pressed(egui::Key::K) {
                self.focus_search = true;
            } else if cmd && i.key_pressed(egui::Key::L) {
                self.mode = Mode::Dialogue;
                self.view = View::Chat;
                self.focus_chat_input = true;
            } else if cmd && i.key_pressed(egui::Key::B) {
                self.sidebar_compact = !self.sidebar_compact;
            } else if cmd && i.key_pressed(egui::Key::Comma) {
                self.show_settings = !self.show_settings;
            } else if cmd && i.key_pressed(egui::Key::R) {
                trigger_refresh = true;
            } else if cmd && i.key_pressed(egui::Key::M) && self.view == View::Tasks {
                self.task_view = if self.task_view == TaskViewMode::Map {
                    TaskViewMode::List
                } else {
                    TaskViewMode::Map
                };
            } else if i.key_pressed(egui::Key::Escape) {
                if self.show_settings {
                    self.show_settings = false;
                } else if self.mode == Mode::Coding {
                    self.coding.dismiss();
                } else if self.view == View::Tasks && self.selected_task.is_some() {
                    self.selected_task = None;
                } else if self.view == View::Agents && self.agents.has_selection() {
                    self.agents.clear_selection();
                } else {
                    match self.view {
                        View::Chat => {
                            self.chat_filter.clear();
                            self.show_chat_search = false;
                        }
                        View::Tasks => {
                            self.task_filter.clear();
                            self.task_status_filter = TaskStatusFilter::All;
                        }
                        View::Memory => self.memory_filter.clear(),
                        View::Tools => {
                            if self.selected_tool.is_some() {
                                self.selected_tool = None;
                            } else {
                                self.tool_filter.clear();
                                self.tool_policy_filter = ToolPolicyFilter::All;
                            }
                        }
                        _ => {}
                    }
                }
            } else if !typing {
                if i.events
                    .iter()
                    .any(|ev| matches!(ev, egui::Event::Text(t) if t == "?"))
                    || (i.key_pressed(egui::Key::Slash) && i.modifiers.shift)
                {
                    self.show_settings = !self.show_settings;
                } else if i.key_pressed(egui::Key::Slash) && !cmd {
                    self.focus_search = true;
                } else if i.key_pressed(egui::Key::I) && !cmd {
                    if self.mode == Mode::Coding {
                        self.coding.focus();
                    } else {
                        self.view = View::Chat;
                        self.focus_chat_input = true;
                    }
                }
            }
        });
        if trigger_refresh {
            if self.url.is_none() {
                self.reconnect(self.configured_url.clone());
            } else {
                let _ = self.commands.send(RemoteCommand::Refresh);
                self.toast = Some(Toast::info("最新状態を取得しています…"));
            }
        }
        egui::TopBottomPanel::top("remote-top")
            .frame(
                egui::Frame::new()
                    .fill(pal::panel())
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| self.top_bar(ui));
        egui::SidePanel::left("remote-nav")
            .frame(
                egui::Frame::new()
                    .fill(pal::sidebar())
                    .inner_margin(egui::Margin::symmetric(
                        if self.sidebar_compact { 6 } else { 10 },
                        8,
                    )),
            )
            .resizable(false)
            .exact_width(match (self.sidebar_compact, self.mode) {
                (true, _) => SIDEBAR_RAIL_W,
                (false, Mode::Dialogue) => SIDEBAR_W,
                (false, Mode::Coding) => 268.0,
            })
            .show(ctx, |ui| self.nav(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal::bg()).inner_margin(16.0))
            .show(ctx, |ui| match self.view {
                _ if self.mode == Mode::Coding => {
                    let connected = self.url.is_some();
                    if let Some(msg) = self.coding.show(
                        ui,
                        ctx,
                        self.agents.panel(),
                        self.agents.absent(),
                        &self.commands,
                        connected,
                        self.send_on_enter,
                    ) {
                        self.toast = Some(Toast::info(msg));
                    }
                }
                View::Chat => self.chat(ui, ctx),
                View::Tasks => self.tasks_view(ui),
                View::Agents => {
                    let focus = std::mem::take(&mut self.focus_search);
                    if let Some(msg) = self.agents.show(ui, &self.commands, focus) {
                        self.toast = Some(Toast::info(msg));
                    }
                }
                View::Approvals => self.approvals_view(ui),
                View::Memory => self.memory_view(ui),
                View::Status => self.status_view(ui),
                View::Tools => self.tools_view(ui),
            });
        self.settings_window(ctx);
        show_toast(ctx, &mut self.toast);
    }
}

impl Drop for RemoteApp {
    fn drop(&mut self) {
        let _ = self.commands.send(RemoteCommand::Shutdown);
    }
}

// ── widgets ────────────────────────────────────────────────────────────────

/// One row of the sidebar navigation.
struct NavSpec {
    icon: &'static str,
    label: &'static str,
    badge: Option<(String, Color32)>,
    shortcut: &'static str,
    view: View,
}

/// The single-line health summary shown at the bottom of the sidebar.
struct HealthSummary {
    text: String,
    color: Color32,
    ok: bool,
    detail: String,
}

/// Fold node / peer / NAS / routing / MCP state into one scannable sentence.
fn health_summary(status: &Value) -> HealthSummary {
    let node = status["node"]["node"].as_str().unwrap_or("?");
    let role = status["node"]["role"].as_str().unwrap_or("");
    let peers = status["peers"].as_object();
    let peer_total = peers.map_or(0, serde_json::Map::len);
    let peers_down = peers.map_or(0, |p| {
        p.values()
            .filter(|v| !v["healthy"].as_bool().unwrap_or(false))
            .count()
    });
    let nas_configured =
        status["nas"]["configured"].as_bool().unwrap_or(false) || status["nas"]["root"].is_string();
    let nas_ok = status["nas"]["probe"]["healthy"].as_bool().unwrap_or(false);
    let mcp = status["mcp"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mcp_running = mcp.iter().filter(|m| m["state"] == "running").count();
    let mcp_down = mcp.len() - mcp_running;
    let primary = status["routing"]["active_primary"].as_str().unwrap_or("");
    let hai_ok = status["routing"]["tiers"]["hai"]["healthy"]
        .as_bool()
        .unwrap_or(true);
    let cog_state = status["cognition"]["state"].as_str().unwrap_or("disabled");
    let node_failed = status["node_state"]["status"] == "failed";

    let mut issues = Vec::new();
    if mcp_down > 0 {
        issues.push(format!("MCP {mcp_down}件異常"));
    }
    if peers_down > 0 {
        issues.push(format!("ピア {peers_down}件切断"));
    }
    if nas_configured && !nas_ok {
        issues.push("NAS 異常".to_owned());
    }
    if primary.is_empty() {
        issues.push("経路なし".to_owned());
    }
    if !hai_ok {
        issues.push("HAI 異常".to_owned());
    }
    if node_failed {
        issues.push("ノード停止".to_owned());
    }
    if cog_state == "failed" {
        issues.push("思考 失敗".to_owned());
    }
    let ok = issues.is_empty();
    let text = if issues.is_empty() {
        if mcp.is_empty() {
            "正常".to_owned()
        } else {
            format!("正常 (MCP {mcp_running}/{})", mcp.len())
        }
    } else if issues.len() == 1 {
        issues[0].clone()
    } else {
        // The pill is one line: lead with the first issue and count the rest.
        format!("{} 他{}件", issues[0], issues.len() - 1)
    };
    let color = if ok { pal::green() } else { pal::amber() };
    let mut detail = if role.is_empty() {
        format!("ノード: {node}\n")
    } else {
        format!("ノード: {node} ({role})\n")
    };
    detail.push_str(&if peer_total == 0 {
        "ピア: なし\n".to_owned()
    } else {
        format!("ピア: {} 正常 / {peer_total}\n", peer_total - peers_down)
    });
    detail.push_str(if !nas_configured {
        "NAS: 未設定\n"
    } else if nas_ok {
        "NAS: 正常\n"
    } else {
        "NAS: 異常\n"
    });
    detail.push_str(&format!(
        "経路: {} · HAI {}\n",
        if primary.is_empty() {
            "なし"
        } else {
            primary
        },
        if hai_ok { "正常" } else { "異常" }
    ));
    if mcp.is_empty() {
        detail.push_str("MCP: 未登録\n");
    } else if mcp_down > 0 {
        let down = mcp
            .iter()
            .filter(|m| m["state"] != "running")
            .filter_map(|m| m["name"].as_str())
            .collect::<Vec<_>>()
            .join(", ");
        detail.push_str(&format!(
            "MCP: {mcp_running}/{} 稼働 (異常: {down})\n",
            mcp.len()
        ));
    } else {
        detail.push_str(&format!("MCP: {mcp_running}/{} 稼働\n", mcp.len()));
    }
    detail.push_str("→ クリックで状態画面へ");
    HealthSummary {
        text,
        color,
        ok,
        detail,
    }
}

/// `mcp__fio__read_file` belongs to the `fio` server; plain names are built in.
fn tool_server_of(name: &str) -> Option<&str> {
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .map(|(server, _)| server)
        .filter(|server| !server.is_empty())
}

/// Strip the `mcp__<server>__` prefix when displaying a tool inside its group.
fn tool_short_name(name: &str) -> &str {
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .map(|(_, short)| short)
        .filter(|short| !short.is_empty())
        .unwrap_or(name)
}

/// Classify a tool's execution gate from its name and description.
fn tool_policy_kind(name: &str, desc: &str) -> ToolPolicyKind {
    if desc.contains("要承認") {
        ToolPolicyKind::Approval
    } else if desc.contains("要判定") {
        ToolPolicyKind::Judge
    } else if matches!(
        name,
        "self_inspect" | "host_exec" | "self_note" | "improve" | "self_improve" | "memory_used"
    ) {
        ToolPolicyKind::Identity
    } else {
        ToolPolicyKind::Direct
    }
}

/// Strip noisy `[MCP ...]` / `[要判定: ...]` / `[Operator note]` boilerplate so
/// list previews show the actual purpose of the tool.
fn clean_tool_description(desc: &str) -> String {
    let mut s = desc.trim();
    loop {
        if let Some(rest) = s.strip_prefix("[MCP ")
            && let Some((_, after)) = rest.split_once(']')
        {
            s = after.trim_start();
            continue;
        }
        if (s.starts_with("[要判定") || s.starts_with("[要承認"))
            && let Some((_, after)) = s.split_once(']')
        {
            s = after.trim_start();
            continue;
        }
        break;
    }
    if let Some((head, _)) = s.split_once("\n[Operator note]") {
        s = head.trim();
    } else if let Some((head, _)) = s.split_once("[Operator note]") {
        s = head.trim();
    }
    s.to_owned()
}

/// Classify a resident URL into a short transport badge (`CF` / `LAN` / `Tailnet` / `Local`).
fn transport_badge(url: &str) -> (&'static str, Color32) {
    let lower = url.to_ascii_lowercase();
    let host = lower
        .split_once("://")
        .map_or(lower.as_str(), |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if host == "127.0.0.1" || host == "localhost" || host == "[::1]" {
        ("Local", pal::muted())
    } else if host.starts_with("100.") {
        ("Tailnet", pal::blue())
    } else if host.starts_with("192.168.") || host.starts_with("10.") || host.starts_with("172.") {
        ("LAN", pal::green())
    } else if lower.starts_with("https://") {
        ("CF", pal::violet())
    } else {
        ("Remote", pal::muted())
    }
}

/// Aggregate tool-call statistics across the current chat session's assistant replies.
fn collect_session_tool_usage(
    entries: &[Entry],
) -> std::collections::BTreeMap<String, ToolUsageStat> {
    let mut map: std::collections::BTreeMap<String, ToolUsageStat> =
        std::collections::BTreeMap::new();
    for entry in entries {
        let Entry::Assistant {
            meta: Some(meta), ..
        } = entry
        else {
            continue;
        };
        for t in meta["tool_calls"].as_array().into_iter().flatten() {
            let Some(name) = t["name"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let stat = map.entry(name.to_owned()).or_default();
            stat.calls += 1;
            if t["ok"].as_bool() == Some(false) {
                stat.failures += 1;
            }
            stat.total_ms = stat
                .total_ms
                .saturating_add(t["latency_ms"].as_u64().unwrap_or(0));
        }
    }
    map
}

/// A one-line provider-capacity rollup for the status summary.
fn provider_capacity_note(routing: &Value) -> String {
    let Some(groups) = routing["provider_capacity"]
        .as_object()
        .filter(|groups| !groups.is_empty())
    else {
        return "容量情報なし".to_owned();
    };
    let parts: Vec<String> = groups
        .iter()
        .map(|(name, group)| {
            let in_flight = group["in_flight"].as_u64().unwrap_or(0);
            let waiting = group["waiting"].as_u64().unwrap_or(0);
            let cooldown = group["cooldown_remaining_ms"].as_u64().unwrap_or(0);
            let mut part = if waiting > 0 {
                format!("{name} 実行{in_flight}·待{waiting}")
            } else {
                format!("{name} {in_flight}")
            };
            if cooldown > 0 {
                part.push_str(&format!("·冷却{}s", cooldown / 1000));
            }
            part
        })
        .collect();
    parts.join(" · ")
}

/// The interoception summary: a state label plus the pressures behind it.
fn interoception_summary(block: Option<&Value>) -> (String, Color32, String) {
    let Some(io) = block.filter(|b| b.is_object()) else {
        return (
            "—".to_owned(),
            pal::muted(),
            "interoception 未提供".to_owned(),
        );
    };
    let snapshot = &io["snapshot"];
    let reflex = io["degrade_to_reflex"].as_bool().unwrap_or(false);
    let sleep_high = io["sleep_pressure_high"].as_bool().unwrap_or(false);
    let (label, color) = if reflex {
        ("反射モード", pal::amber())
    } else if sleep_high {
        ("要休息", pal::amber())
    } else {
        ("安定", pal::green())
    };
    let num = |value: &Value| {
        value
            .as_f64()
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "—".to_owned())
    };
    let note = format!(
        "計算圧 {} · 予算余力 {} · しきい値 {}",
        num(&snapshot["compute_pressure"]),
        num(&snapshot["budget_headroom"]),
        num(&io["salience_threshold"]),
    );
    (label.to_owned(), color, note)
}

fn summary_tile(ui: &mut egui::Ui, label: &str, value: &str, note: &str, color: Color32) {
    egui::Frame::new()
        .fill(pal::panel())
        .stroke(Stroke::new(1.0, pal::border()))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                ui.label(RichText::new(label).small().strong().color(pal::muted()));
                ui.add_space(4.0);
                ui.label(RichText::new(value).strong().size(19.0).color(color));
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(note).small().color(pal::muted())).wrap());
            });
        });
}

/// A quiet status pill for the top bar.
fn status_pill(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.10))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.45)))
        .corner_radius(egui::CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().strong().color(color));
        })
        .response
}

/// One-click Light / Dark toggle.
fn theme_toggle(ui: &mut egui::Ui) {
    let dark = ui.ctx().theme() == egui::Theme::Dark;
    let (glyph, tooltip) = if dark {
        ("☀", "ライトテーマに切り替え")
    } else {
        ("☾", "ダークテーマに切り替え")
    };
    if icon_button(ui, glyph, tooltip) {
        ui.ctx().set_theme(if dark {
            egui::ThemePreference::Light
        } else {
            egui::ThemePreference::Dark
        });
    }
}

fn channel_badge(subject: &str) -> Option<(&'static str, Color32)> {
    if matches!(subject, "*" | "all") {
        Some(("横断", pal::violet()))
    } else if subject.starts_with("slack-") {
        Some(("Slack", pal::teal()))
    } else if subject.starts_with("discord-") {
        Some(("Discord", pal::indigo()))
    } else {
        None
    }
}

fn entry_matches(entry: &Entry, needle: &str) -> bool {
    match entry {
        Entry::User { text, subject, .. } => {
            text.to_lowercase().contains(needle)
                || subject
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains(needle))
        }
        Entry::Assistant { text, meta } => {
            if text.to_lowercase().contains(needle) {
                return true;
            }
            meta.as_ref().is_some_and(|m| {
                m["subject"]
                    .as_str()
                    .is_some_and(|s| s.to_lowercase().contains(needle))
                    || m["tool_calls"].as_array().is_some_and(|arr| {
                        arr.iter().any(|t| {
                            t["name"]
                                .as_str()
                                .is_some_and(|n| n.to_lowercase().contains(needle))
                        })
                    })
            })
        }
        Entry::Notice { .. } => false,
    }
}

fn memory_payload_text(payload: &Value) -> String {
    if let Some(s) = payload.as_str() {
        return s.to_owned();
    }
    for key in ["text", "summary", "fact", "description", "content"] {
        if let Some(s) = payload[key].as_str().filter(|v| !v.is_empty()) {
            return s.to_owned();
        }
    }
    serde_json::to_string(payload).unwrap_or_default()
}

fn short_str(s: &str) -> String {
    if s.chars().count() <= 16 {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(15).collect();
        out.push('…');
        out
    }
}

fn fmt_ts(ts: &str) -> String {
    ts.replace('T', " ").trim_end_matches('Z').to_owned()
}

fn fmt_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d {}h", secs / 86400, (secs % 86400) / 3600)
    }
}

fn fmt_opt_usd(v: &Value) -> String {
    v.as_f64()
        .map_or_else(|| "—".to_owned(), |x| format!("${x:.3}"))
}

fn kpi_tile(ui: &mut egui::Ui, label: &str, value: &str, note: &str, color: Color32) {
    egui::Frame::new()
        .fill(pal::panel_raised())
        .stroke(Stroke::new(1.0, pal::border()))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_min_width(136.0);
                ui.label(RichText::new(label).small().color(pal::muted()));
                ui.label(RichText::new(value).strong().size(18.0).color(color));
                ui.label(RichText::new(note).small().color(pal::muted()));
            });
        });
}

fn node_row(ui: &mut egui::Ui, name: &str, ok: bool, detail: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("●").color(if ok { pal::green() } else { pal::red() }));
        ui.label(RichText::new(name).strong().color(pal::text()));
        ui.add(egui::Label::new(RichText::new(detail).small().color(pal::muted())).wrap());
    });
}

pub(crate) fn chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .stroke(Stroke::new(1.0, color))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().color(color));
        });
}

fn responsive_two_col(
    ui: &mut egui::Ui,
    left: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    if ui.available_width() >= 860.0 {
        let mut left = Some(left);
        let mut right = Some(right);
        ui.columns(2, |cols| {
            if let Some(f) = left.take() {
                f(&mut cols[0]);
            }
            if let Some(f) = right.take() {
                f(&mut cols[1]);
            }
        });
    } else {
        left(ui);
        ui.add_space(10.0);
        right(ui);
    }
}

#[allow(clippy::too_many_arguments)]
fn bubble(
    ui: &mut egui::Ui,
    idx: usize,
    user: bool,
    text: &str,
    meta: Option<&Value>,
    at: Option<&str>,
    subject: Option<&str>,
    compact_meta: bool,
) -> Option<String> {
    let mut copied = None;
    // Inside the centered reading column: a user bubble never spans the whole
    // column, and a reply card stops short of both edges.
    let column = ui.available_width();
    let max_w = if user {
        column * 0.78
    } else {
        (column - 8.0).max(280.0)
    };
    let (fill, stroke) = if user {
        (pal::bubble(), pal::bubble_stroke())
    } else {
        (pal::panel(), pal::border())
    };
    ui.with_layout(
        if user {
            egui::Layout::right_to_left(egui::Align::Min)
        } else {
            egui::Layout::left_to_right(egui::Align::Min)
        },
        |ui| {
            egui::Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0, stroke))
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(12.0)
                .show(ui, |ui| {
                    ui.set_max_width(max_w);
                    // The parent row is left/right aligned; the bubble body
                    // itself must stack top-to-bottom and wrap.
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            if !user {
                                // A quiet accent rail marks 澪's replies.
                                let (bar, _) = ui.allocate_exact_size(
                                    egui::vec2(3.0, 13.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(bar, 2.0, pal::reply_label());
                                ui.add_space(2.0);
                            }
                            ui.label(
                                RichText::new(if user { "あなた" } else { "澪" })
                                    .small()
                                    .strong()
                                    .color(if user {
                                        pal::bubble_label()
                                    } else {
                                        pal::reply_label()
                                    }),
                            );
                            if let Some(subj) = subject.filter(|s| !s.is_empty()) {
                                if let Some((ch, color)) = channel_badge(subj) {
                                    chip(ui, ch, color);
                                } else {
                                    ui.label(RichText::new(subj).small().color(pal::muted()));
                                }
                            }
                            if let Some(ts) = at.or_else(|| meta.and_then(|m| m["ts"].as_str())) {
                                ui.label(
                                    RichText::new(fmt_ts_compact(ts))
                                        .small()
                                        .color(pal::muted()),
                                )
                                .on_hover_text(fmt_ts(ts));
                            }
                            if ui
                                .small_button(RichText::new("📋").small().color(pal::muted()))
                                .on_hover_text("本文をコピー")
                                .clicked()
                            {
                                ui.ctx().copy_text(text.to_owned());
                                copied = Some("本文をコピーしました".to_owned());
                            }
                        });
                        ui.add_space(8.0);
                        if user {
                            ui.add(
                                egui::Label::new(RichText::new(text).color(pal::text()))
                                    .wrap()
                                    .selectable(true),
                            );
                        } else if let Some(msg) = render_markdown(ui, ("remote-md", idx), text) {
                            copied = Some(msg);
                        }
                        if let Some(meta) = meta {
                            let tools = meta["tool_calls"].as_array().cloned().unwrap_or_default();
                            let tier = meta["tier"].as_str();
                            let route = meta.get("route").filter(|r| !r.is_null());
                            let latency = meta["latency_ms"].as_u64();
                            let lookups = meta["reference_lookups"].as_u64().unwrap_or(0);
                            if tier.is_some()
                                || route.is_some()
                                || latency.is_some()
                                || !tools.is_empty()
                                || lookups > 0
                            {
                                ui.add_space(8.0);
                                let render_meta = |ui: &mut egui::Ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        if let Some(route) = route {
                                            if let Some(target) =
                                                kamimusuhi_resident::status::route_target_label(
                                                    route,
                                                )
                                            {
                                                chip(
                                                    ui,
                                                    &target,
                                                    if route["tier"].as_str() == Some("hai") {
                                                        pal::amber()
                                                    } else {
                                                        pal::green()
                                                    },
                                                );
                                            }
                                            if let Some(cost) =
                                                kamimusuhi_resident::status::route_cost_label(route)
                                            {
                                                let color = match route["billing"].as_str() {
                                                    Some("metered") => pal::amber(),
                                                    _ => pal::green(),
                                                };
                                                chip(ui, &cost, color);
                                            }
                                            if let Some(cached) =
                                                route["cached_tokens"].as_u64().filter(|c| *c > 0)
                                            {
                                                chip(ui, &format!("cache {cached}"), pal::muted());
                                            }
                                        } else if let Some(tier) = tier {
                                            chip(
                                                ui,
                                                &format!("via {tier}"),
                                                if tier == "hai" {
                                                    pal::amber()
                                                } else {
                                                    pal::green()
                                                },
                                            );
                                        }
                                        if let Some(ms) = latency {
                                            chip(
                                                ui,
                                                &format!("{:.1}s", ms as f64 / 1000.0),
                                                pal::muted(),
                                            );
                                        }
                                        if lookups > 0 {
                                            chip(ui, &format!("参照 {lookups}"), pal::blue());
                                        }
                                        let mut counts: Vec<(String, usize, bool)> = Vec::new();
                                        for t in &tools {
                                            let name = t["name"]
                                                .as_str()
                                                .unwrap_or("?")
                                                .trim_start_matches("mcp__")
                                                .replace("__", "/");
                                            let ok = t["ok"].as_bool().unwrap_or(true);
                                            if let Some(entry) =
                                                counts.iter_mut().find(|(n, _, _)| *n == name)
                                            {
                                                entry.1 += 1;
                                                entry.2 &= ok;
                                            } else {
                                                counts.push((name, 1, ok));
                                            }
                                        }
                                        for (name, n, ok) in counts {
                                            let label = if n > 1 {
                                                format!("🔧 {name} ×{n}")
                                            } else {
                                                format!("🔧 {name}")
                                            };
                                            chip(
                                                ui,
                                                &label,
                                                if ok { pal::violet() } else { pal::red() },
                                            );
                                        }
                                    });
                                    if !tools.is_empty() {
                                        ui.add_space(6.0);
                                        let ok_n = tools
                                            .iter()
                                            .filter(|t| t["ok"].as_bool().unwrap_or(true))
                                            .count();
                                        let fail_n = tools.len().saturating_sub(ok_n);
                                        let total_tool_ms: u64 = tools
                                            .iter()
                                            .filter_map(|t| t["latency_ms"].as_u64())
                                            .sum();
                                        let header = if fail_n > 0 {
                                            format!(
                                                "使用ツール詳細 ({}件 · 成功 {ok_n} / 失敗 {fail_n} · {:.1}s)",
                                                tools.len(),
                                                total_tool_ms as f64 / 1000.0
                                            )
                                        } else {
                                            format!(
                                                "使用ツール詳細 ({}件 · {:.1}s)",
                                                tools.len(),
                                                total_tool_ms as f64 / 1000.0
                                            )
                                        };
                                        egui::CollapsingHeader::new(
                                            RichText::new(header)
                                                .small()
                                                .strong()
                                                .color(if fail_n > 0 {
                                                    pal::red()
                                                } else {
                                                    pal::muted()
                                                }),
                                        )
                                        .id_salt(("tool-details", idx))
                                        .show(ui, |ui| {
                                            egui::Frame::new()
                                                .fill(pal::panel_raised())
                                                .stroke(Stroke::new(0.8, pal::border()))
                                                .corner_radius(egui::CornerRadius::same(8))
                                                .inner_margin(egui::Margin::symmetric(8, 6))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    for (ti, t) in tools.iter().enumerate() {
                                                        if ti > 0 {
                                                            ui.separator();
                                                        }
                                                        let raw_name =
                                                            t["name"].as_str().unwrap_or("?");
                                                        let srv = tool_server_of(raw_name)
                                                            .unwrap_or("組み込み");
                                                        let short = tool_short_name(raw_name);
                                                        let ok =
                                                            t["ok"].as_bool().unwrap_or(true);
                                                        let ms = t["latency_ms"]
                                                            .as_u64()
                                                            .map(|m| format!("{m}ms"))
                                                            .unwrap_or_default();
                                                        ui.horizontal_wrapped(|ui| {
                                                            ui.label(
                                                                RichText::new(if ok {
                                                                    "✔"
                                                                } else {
                                                                    "✘"
                                                                })
                                                                .small()
                                                                .strong()
                                                                .color(if ok {
                                                                    pal::green()
                                                                } else {
                                                                    pal::red()
                                                                }),
                                                            );
                                                            chip(ui, srv, pal::muted());
                                                            ui.label(
                                                                RichText::new(short)
                                                                    .small()
                                                                    .strong()
                                                                    .monospace()
                                                                    .color(if ok {
                                                                        pal::text()
                                                                    } else {
                                                                        pal::red()
                                                                    }),
                                                            );
                                                            if !ms.is_empty() {
                                                                chip(ui, &ms, pal::blue());
                                                            }
                                                            if let Some(tid) =
                                                                t["task"]["id"].as_str()
                                                            {
                                                                chip(
                                                                    ui,
                                                                    &format!("task:{tid}"),
                                                                    pal::violet(),
                                                                );
                                                            }
                                                            if let Some(ev) =
                                                                t["evidence_id"].as_str()
                                                            {
                                                                let short_ev: String =
                                                                    ev.chars().take(12).collect();
                                                                ui.label(
                                                                    RichText::new(short_ev)
                                                                        .small()
                                                                        .monospace()
                                                                        .color(pal::muted()),
                                                                )
                                                                .on_hover_text(ev);
                                                            }
                                                            if ui
                                                                .small_button(
                                                                    RichText::new("📋")
                                                                        .small()
                                                                        .color(pal::muted()),
                                                                )
                                                                .on_hover_text(
                                                                    "ツール呼出JSONをコピー",
                                                                )
                                                                .clicked()
                                                            {
                                                                let pretty =
                                                                    serde_json::to_string_pretty(t)
                                                                        .unwrap_or_default();
                                                                ui.ctx().copy_text(pretty);
                                                            }
                                                        });
                                                        if let Some(err) = t["error"]
                                                            .as_str()
                                                            .filter(|s| !s.is_empty())
                                                        {
                                                            let preview: String =
                                                                err.chars().take(180).collect();
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "   ⚠ {preview}"
                                                                ))
                                                                .small()
                                                                .color(pal::red()),
                                                            );
                                                        } else if let Some(arg_val) =
                                                            t.get("arguments").filter(|v| {
                                                                !v.is_null()
                                                                    && v.as_object()
                                                                        .is_none_or(|m| !m.is_empty())
                                                            })
                                                        {
                                                            let compact = arg_val.to_string();
                                                            let preview: String =
                                                                compact.chars().take(140).collect();
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "   args: {preview}"
                                                                ))
                                                                .small()
                                                                .monospace()
                                                                .color(pal::muted()),
                                                            );
                                                        }
                                                    }
                                                });
                                        });
                                    }
                                };
                                if compact_meta {
                                    // Keep tool usage immediately scannable in 1 compact line
                                    // even when route/latency trivia stays collapsed.
                                    if !tools.is_empty() {
                                        let mut counts: Vec<(String, usize, bool)> = Vec::new();
                                        for t in &tools {
                                            let raw = t["name"].as_str().unwrap_or("?");
                                            let short = match tool_server_of(raw) {
                                                Some(srv) => {
                                                    format!("{srv}/{}", tool_short_name(raw))
                                                }
                                                None => raw.to_owned(),
                                            };
                                            let ok = t["ok"].as_bool().unwrap_or(true);
                                            if let Some(entry) =
                                                counts.iter_mut().find(|(n, _, _)| *n == short)
                                            {
                                                entry.1 += 1;
                                                entry.2 &= ok;
                                            } else {
                                                counts.push((short, 1, ok));
                                            }
                                        }
                                        ui.horizontal_wrapped(|ui| {
                                            let shown = counts.len().min(4);
                                            for (name, n, ok) in &counts[..shown] {
                                                let lbl = if *n > 1 {
                                                    format!("🔧 {name} ×{n}")
                                                } else {
                                                    format!("🔧 {name}")
                                                };
                                                chip(
                                                    ui,
                                                    &lbl,
                                                    if *ok { pal::violet() } else { pal::red() },
                                                );
                                            }
                                            if counts.len() > shown {
                                                chip(
                                                    ui,
                                                    &format!("+{} 種", counts.len() - shown),
                                                    pal::muted(),
                                                );
                                            }
                                        });
                                        ui.add_space(2.0);
                                    }
                                    let summary = format!(
                                        "メタ情報{}{}",
                                        latency.map_or(String::new(), |ms| {
                                            format!(" · {:.1}s", ms as f64 / 1000.0)
                                        }),
                                        if tools.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" · ツール{}件の詳細", tools.len())
                                        }
                                    );
                                    egui::CollapsingHeader::new(
                                        RichText::new(summary).small().color(pal::muted()),
                                    )
                                    .id_salt(("meta-compact", idx))
                                    .show(ui, render_meta);
                                } else {
                                    render_meta(ui);
                                }
                            }
                        }
                    });
                });
        },
    );
    copied
}

/// What a reply left running after the turn, as the chat shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Background {
    /// Tasks the individual delegated during the turn.
    Started(Vec<String>),
    /// A promise with no task behind it, waiting for the operator.
    Unstarted {
        id: String,
    },
    /// That promise, since started by the operator.
    Delegated(String),
    Cancelled,
}

fn task_label(task: &Value) -> String {
    let id = task["id"].as_str().unwrap_or("?");
    match task["executor"].as_str() {
        Some(executor) => format!("{id} · {executor}"),
        None => id.to_owned(),
    }
}

/// The reply's `background`, with a promise's state taken from the board
/// (which changes after the reply arrives).
fn background_of(meta: &Value, tasks: &[Value]) -> Option<Background> {
    let background = &meta["background"];
    match background["state"].as_str()? {
        "started" => Some(Background::Started(
            background["tasks"]
                .as_array()?
                .iter()
                .map(task_label)
                .collect(),
        )),
        "unstarted" => {
            let id = background["task_id"].as_str()?.to_owned();
            let task = tasks.iter().find(|t| t["id"].as_str() == Some(id.as_str()));
            Some(match task.map(|t| (t["status"].as_str(), t)) {
                Some((Some("done"), t)) if t["detail"]["delegated"].is_object() => {
                    Background::Delegated(task_label(&t["detail"]["delegated"]))
                }
                Some((Some("cancelled" | "done"), _)) => Background::Cancelled,
                _ => Background::Unstarted { id },
            })
        }
        _ => None,
    }
}

/// The strip under a reply. Returns (commitment id, start?) when clicked.
fn background_strip(ui: &mut egui::Ui, background: &Background) -> Option<(String, bool)> {
    let mut action = None;
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.add_space(12.0);
        match background {
            Background::Started(tasks) => {
                for task in tasks {
                    chip(ui, &format!("▶ 裏で実行中 {task}"), pal::green());
                }
                ui.label(
                    RichText::new("進捗は「外部エージェント」で確認できます")
                        .small()
                        .color(pal::muted()),
                );
            }
            Background::Unstarted { id } => {
                chip(ui, "⚠ 引き受けたが未着手（タスク未作成）", pal::amber());
                if ui
                    .small_button(RichText::new("▶ タスクとして開始").color(pal::green()))
                    .on_hover_text("この依頼を外部エージェントに委譲し、裏で実行します")
                    .clicked()
                {
                    action = Some((id.clone(), true));
                }
                if ui.small_button("取り消し").clicked() {
                    action = Some((id.clone(), false));
                }
            }
            Background::Delegated(task) => chip(ui, &format!("▶ 委譲済み {task}"), pal::green()),
            Background::Cancelled => chip(ui, "✕ 未着手のまま取り消し", pal::muted()),
        }
    });
    action
}

/// A board task only the operator can move on: a promise without a task.
fn needs_decision(task: &Value) -> bool {
    task["kind"] == "promise" && task["status"] == "awaiting_operator"
}

/// A delegated task that has stopped running.
fn delegation_ended(task: &Value) -> bool {
    matches!(
        task["status"].as_str(),
        Some("done" | "failed" | "cancelled")
    )
}

/// IDs in `ids` not seen before. The first call only records what is
/// there: those were known before this window opened.
fn newly_seen<'a>(
    seen: &mut Option<HashSet<String>>,
    ids: impl Iterator<Item = &'a str>,
) -> Vec<String> {
    let first = seen.is_none();
    let seen = seen.get_or_insert_with(HashSet::new);
    ids.filter(|id| seen.insert((*id).to_owned()))
        .filter(|_| !first)
        .map(str::to_owned)
        .collect()
}

fn clip_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn commitment_line(task: &Value) -> String {
    format!(
        "澪が引き受けた作業がタスクになっていません（{}）— {}",
        task["id"].as_str().unwrap_or("?"),
        clip_line(task["detail"]["message"].as_str().unwrap_or(""), 80)
    )
}

fn ended_line(task: &Value) -> String {
    let state = match task["status"].as_str() {
        Some("done") => "完了",
        Some("failed") => "失敗",
        _ => "取り消し",
    };
    let title = task["title"].as_str().unwrap_or("");
    format!(
        "▶ 委譲タスクが{state}しました（{}）— {}",
        task["id"].as_str().unwrap_or("?"),
        clip_line(title.strip_prefix("委譲: ").unwrap_or(title), 80)
    )
}

/// A card for a promise no task backs. Returns (id, start?) when clicked.
fn commitment_card(ui: &mut egui::Ui, task: &Value) -> Option<(String, bool)> {
    let id = task["id"].as_str().unwrap_or("").to_owned();
    let mut action = None;
    card(
        ui,
        "⚠ 判断待ち: 澪が引き受けたが、タスクは作成されていません",
        |ui| {
            for (label, key) in [("依頼", "message"), ("澪の返事", "response")] {
                if let Some(text) = task["detail"][key].as_str() {
                    ui.label(
                        RichText::new(format!("{label}: {}", clip_line(text, 200)))
                            .small()
                            .color(pal::muted()),
                    );
                }
            }
            ui.horizontal_wrapped(|ui| {
            if ui
                .button(RichText::new("▶ タスクとして開始").color(pal::green()))
                .on_hover_text("外部エージェントに委譲して裏で実行します（依頼文に実行者名があればそれを使います）")
                .clicked()
            {
                action = Some((id.clone(), true));
            }
            if ui.button("取り消し").clicked() {
                action = Some((id.clone(), false));
            }
        });
        },
    );
    action
}

/// A system notification (macOS), so a decision is not missed while the
/// window is in the background.
fn os_notify(title: &str, body: &str) {
    #[cfg(target_os = "macos")]
    {
        let quote = |s: &str| {
            format!(
                "\"{}\"",
                clip_line(s, 200).replace('\\', "\\\\").replace('"', "\\\"")
            )
        };
        let script = format!(
            "display notification {} with title {}",
            quote(body),
            quote(title)
        );
        if let Ok(mut child) = std::process::Command::new("osascript")
            .args(["-e", &script])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (title, body);
}

fn approval_title(a: &Value) -> String {
    let args = &a["arguments"];
    let target = ["path", "file", "note", "oldPath", "url"]
        .iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
        .unwrap_or("");
    format!(
        "{} {}",
        a["exposed"]
            .as_str()
            .unwrap_or("?")
            .trim_start_matches("mcp__")
            .replace("__", "/"),
        target
    )
}

struct ApprovalCardOut {
    decision: Option<bool>,
    toast: Option<String>,
}

/// Returns decision (`Some(true)` for approve, `Some(false)` for reject) and copy toast.
fn approval_card(ui: &mut egui::Ui, a: &Value, deciding: bool, compact: bool) -> ApprovalCardOut {
    let mut out = ApprovalCardOut {
        decision: None,
        toast: None,
    };
    egui::Frame::new()
        .fill(pal::caution())
        .stroke(Stroke::new(1.0, pal::amber()))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(820.0));
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("✋ 承認待ち").strong().color(pal::amber()));
                ui.label(RichText::new(approval_title(a)).strong().color(pal::text()));
                ui.label(
                    RichText::new(fmt_ts_compact(a["created"].as_str().unwrap_or("")))
                        .small()
                        .color(pal::muted()),
                );
            });
            let args = &a["arguments"];
            let content = ["content", "newString", "text"]
                .iter()
                .find_map(|k| args.get(*k).and_then(Value::as_str));
            if let Some(content) = content {
                egui::ScrollArea::vertical()
                    .id_salt(("approval-content", a["id"].as_str().unwrap_or("")))
                    .max_height(if compact { 120.0 } else { 260.0 })
                    .show(ui, |ui| {
                        ui.label(RichText::new(content).monospace().color(pal::text()));
                    });
            }
            egui::CollapsingHeader::new(RichText::new("引数（JSON）").small().color(pal::muted()))
                .id_salt(("approval-args", a["id"].as_str().unwrap_or("")))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(serde_json::to_string_pretty(args).unwrap_or_default())
                            .monospace()
                            .small()
                            .color(pal::muted()),
                    );
                });
            ui.horizontal_wrapped(|ui| {
                if deciding {
                    ui.spinner();
                    ui.label(RichText::new("実行中…").small().color(pal::muted()));
                } else {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("承認して実行")
                                    .strong()
                                    .color(pal::on_bright()),
                            )
                            .fill(pal::green()),
                        )
                        .clicked()
                    {
                        out.decision = Some(true);
                    }
                    if ui
                        .add(
                            egui::Button::new(RichText::new("却下").color(pal::text()))
                                .fill(pal::panel_raised()),
                        )
                        .clicked()
                    {
                        out.decision = Some(false);
                    }
                }
                if ui
                    .small_button("📋 引数コピー")
                    .on_hover_text("承認内容の引数 JSON をコピー")
                    .clicked()
                {
                    let pretty = serde_json::to_string_pretty(args).unwrap_or_default();
                    ui.ctx().copy_text(pretty);
                    out.toast = Some("引数をコピーしました".to_owned());
                }
                ui.label(
                    RichText::new(format!("ID {}", a["id"].as_str().unwrap_or("")))
                        .small()
                        .color(pal::muted()),
                );
            });
        });
    out
}

// ── task board ──────────────────────────────────────────────────────────────

fn lanes() -> [(&'static str, &'static str, Color32); 6] {
    [
        ("in_progress", "進行中", pal::blue()),
        ("awaiting_operator", "あなたの判断待ち", pal::amber()),
        ("waiting", "待機", pal::violet()),
        ("on_hold", "保留", pal::muted()),
        ("failed", "失敗", pal::red()),
        ("done", "完了・取消", pal::green()),
    ]
}

const CARD_W: f32 = 286.0;
const CARD_H: f32 = 104.0;

fn lane_of(task: &Value) -> &str {
    match task["status"].as_str().unwrap_or("") {
        "failed" => "failed",
        "cancelled" => "done",
        other => other,
    }
}

fn kind_tile(kind: &str) -> (&'static str, Color32) {
    match kind {
        "dialogue" => ("話", pal::blue()),
        "tool" => ("具", pal::violet()),
        "approval" => ("承", pal::amber()),
        "commit" => ("反", pal::green()),
        "job" => ("定", pal::teal()),
        "manual" => ("手", pal::sand()),
        "commitment" => ("目", pal::amber()),
        "promise" => ("約", pal::amber()),
        "delegated" => ("委", pal::green()),
        "agent" => ("自", pal::mint()),
        _ => ("澪", pal::rose()),
    }
}

fn kind_label_ja(kind: &str) -> &'static str {
    match kind {
        "dialogue" => "対話",
        "tool" => "ツール",
        "approval" => "承認",
        "commit" => "反映",
        "job" => "定期",
        "manual" => "手動",
        "commitment" => "目標",
        "promise" => "約束",
        "delegated" => "委譲",
        "agent" => "自律",
        _ => "その他",
    }
}

fn is_work_task(t: &Value) -> bool {
    !matches!(t["kind"].as_str(), Some("dialogue" | "tool"))
}

fn task_display_title(t: &Value) -> String {
    let raw = t["title"].as_str().unwrap_or("").trim_start();
    let stripped = ["対話: ", "目標: ", "定期ジョブ: ", "承認: ", "約束: "]
        .iter()
        .find_map(|prefix| raw.strip_prefix(prefix))
        .unwrap_or(raw);
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn task_latest_note(t: &Value) -> Option<&str> {
    t["notes"]
        .as_array()?
        .iter()
        .rev()
        .filter_map(|n| n["text"].as_str().map(str::trim))
        .find(|s| !s.is_empty())
}

pub(crate) fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn fmt_relative_age_at(
    ts_unix: u64,
    now_unix: u64,
    fallback_iso: Option<&str>,
) -> String {
    if ts_unix > 0 && now_unix >= ts_unix {
        let diff = now_unix - ts_unix;
        if diff < 60 {
            "たった今".to_owned()
        } else if diff < 3600 {
            format!("{}分前", diff / 60)
        } else if diff < 86_400 {
            format!("{}時間前", diff / 3600)
        } else if diff < 7 * 86_400 {
            format!("{}日前", diff / 86_400)
        } else {
            fallback_iso
                .map(fmt_ts_compact)
                .unwrap_or_else(|| format!("{}日前", diff / 86_400))
        }
    } else {
        fallback_iso.map(fmt_ts_compact).unwrap_or_default()
    }
}

fn task_sort_key(t: &Value) -> u64 {
    t["updated_at"]
        .as_u64()
        .or_else(|| t["created_at"].as_u64())
        .unwrap_or(0)
}

fn task_age_label(t: &Value, now_unix: u64) -> String {
    let ts = task_sort_key(t);
    let iso = t["updated"].as_str().or_else(|| t["created"].as_str());
    fmt_relative_age_at(ts, now_unix, iso)
}

fn node_color(node: &str) -> Color32 {
    if node == "pi" {
        pal::mint()
    } else {
        pal::sky()
    }
}

/// Indices over the current task list, rebuilt only when the list is
/// replaced. `task()` and `successors()` used to scan all tasks per call;
/// task rows, cards and the detail panel call them for every visible task
/// on every 60 FPS frame, which made the task views O(N²) in the number of
/// tasks. The indices are rebuilt once per task update instead.
#[derive(Default)]
struct TaskIndex {
    /// First task index per id, matching the old `iter().find()` lookup.
    by_id: std::collections::HashMap<String, usize>,
    /// Task indices whose `depends_on` names the key, in list order.
    successors: std::collections::HashMap<String, Vec<usize>>,
}

impl TaskIndex {
    fn rebuild(&mut self, tasks: &[Value]) {
        self.by_id.clear();
        self.successors.clear();
        for (index, task) in tasks.iter().enumerate() {
            let Some(id) = task["id"].as_str() else {
                continue;
            };
            self.by_id.entry(id.to_owned()).or_insert(index);
            for dep in task["depends_on"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let successors = self.successors.entry(dep.to_owned()).or_default();
                // A task listing the same prerequisite twice is still one
                // successor, as in the old per-task `.any()` scan.
                if successors.last() != Some(&index) {
                    successors.push(index);
                }
            }
        }
    }

    fn get<'a>(&self, tasks: &'a [Value], id: &str) -> Option<&'a Value> {
        self.by_id.get(id).and_then(|index| tasks.get(*index))
    }

    fn successors<'a>(&self, tasks: &'a [Value], id: &str) -> Vec<&'a Value> {
        self.successors.get(id).map_or_else(Vec::new, |indices| {
            indices
                .iter()
                .filter_map(|index| tasks.get(*index))
                .collect()
        })
    }
}

impl RemoteApp {
    fn task(&self, id: &str) -> Option<&Value> {
        self.task_index.get(&self.tasks, id)
    }

    fn successors(&self, id: &str) -> Vec<&Value> {
        self.task_index.successors(&self.tasks, id)
    }

    fn is_linked_to_selection(&self, t: &Value) -> bool {
        let id = t["id"].as_str().unwrap_or("");
        self.selected_task.as_deref().is_some_and(|sel| {
            t["depends_on"]
                .as_array()
                .is_some_and(|d| d.iter().any(|x| x.as_str() == Some(sel)))
                || self.task(sel).is_some_and(|s| {
                    s["depends_on"]
                        .as_array()
                        .is_some_and(|d| d.iter().any(|x| x.as_str() == Some(id)))
                })
        })
    }

    fn task_in_scope(&self, t: &Value) -> bool {
        if self.task_kind_filter != "all"
            && t["kind"].as_str() != Some(self.task_kind_filter.as_str())
        {
            return false;
        }
        if self.task_hide_logs
            && !matches!(self.task_kind_filter.as_str(), "dialogue" | "tool")
            && !is_work_task(t)
        {
            return false;
        }
        let needle = self.task_filter.trim().to_lowercase();
        if needle.is_empty() {
            return true;
        }
        let kind = t["kind"].as_str().unwrap_or("");
        let hay = format!(
            "{} {} {} {} {} {} {}",
            t["id"].as_str().unwrap_or(""),
            t["title"].as_str().unwrap_or(""),
            kind,
            kind_label_ja(kind),
            t["node"].as_str().unwrap_or(""),
            t["owner"].as_str().unwrap_or(""),
            task_latest_note(t).unwrap_or(""),
        )
        .to_lowercase();
        hay.contains(&needle)
    }

    fn task_matches(&self, t: &Value) -> bool {
        if !self.task_in_scope(t) {
            return false;
        }
        match self.task_status_filter {
            TaskStatusFilter::All => true,
            TaskStatusFilter::Active => t["status"] == "in_progress",
            TaskStatusFilter::Attention => t["status"] == "awaiting_operator",
            TaskStatusFilter::Waiting => {
                matches!(t["status"].as_str(), Some("waiting" | "on_hold"))
            }
            TaskStatusFilter::Failed => t["status"] == "failed",
            TaskStatusFilter::Done => matches!(t["status"].as_str(), Some("done" | "cancelled")),
        }
    }

    fn tasks_view(&mut self, ui: &mut egui::Ui) {
        let mut scope_total = 0usize;
        let mut cnt_active = 0usize;
        let mut cnt_attention = 0usize;
        let mut cnt_waiting = 0usize;
        let mut cnt_failed = 0usize;
        let mut cnt_done = 0usize;
        for t in &self.tasks {
            if !self.task_in_scope(t) {
                continue;
            }
            scope_total += 1;
            match t["status"].as_str().unwrap_or("") {
                "in_progress" => cnt_active += 1,
                "awaiting_operator" => cnt_attention += 1,
                "waiting" | "on_hold" => cnt_waiting += 1,
                "failed" => cnt_failed += 1,
                "done" | "cancelled" => cnt_done += 1,
                _ => {}
            }
        }
        let hidden_logs = self.tasks.iter().filter(|t| !is_work_task(t)).count();
        let visible_total = self
            .tasks
            .iter()
            .filter(|t| {
                let show_terminal = self.show_done
                    || matches!(
                        self.task_status_filter,
                        TaskStatusFilter::Done | TaskStatusFilter::Failed
                    );
                (show_terminal || !matches!(t["status"].as_str(), Some("done" | "cancelled")))
                    && self.task_matches(t)
            })
            .count();

        ui.horizontal(|ui| {
            ui.heading(RichText::new("タスク").color(pal::text()));
            ui.label(
                RichText::new(format!(
                    "進行中 {cnt_active} · 表示 {visible_total} / 全 {} 件",
                    self.tasks.len()
                ))
                .small()
                .color(pal::muted()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let show_done_enabled = self.task_status_filter != TaskStatusFilter::Done;
                ui.add_enabled(
                    show_done_enabled,
                    egui::Checkbox::new(
                        &mut self.show_done,
                        RichText::new("完了を表示").small().color(pal::muted()),
                    ),
                );
                ui.add_space(8.0);
                ui.selectable_value(&mut self.task_view, TaskViewMode::Map, "マップ (⌘M)");
                ui.selectable_value(&mut self.task_view, TaskViewMode::Board, "ボード");
                ui.selectable_value(&mut self.task_view, TaskViewMode::List, "リスト");
            });
        });
        ui.add_space(4.0);

        // Status & Scope summary strip.
        egui::Frame::new()
            .fill(pal::panel())
            .stroke(Stroke::new(1.0, pal::border()))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let status_pills = [
                        (
                            TaskStatusFilter::All,
                            format!("すべて {scope_total}"),
                            pal::text(),
                        ),
                        (
                            TaskStatusFilter::Active,
                            format!("● 進行中 {cnt_active}"),
                            pal::blue(),
                        ),
                        (
                            TaskStatusFilter::Attention,
                            format!("● 判断待ち {cnt_attention}"),
                            pal::amber(),
                        ),
                        (
                            TaskStatusFilter::Waiting,
                            format!("● 待機・保留 {cnt_waiting}"),
                            pal::violet(),
                        ),
                        (
                            TaskStatusFilter::Failed,
                            format!("● 失敗 {cnt_failed}"),
                            pal::red(),
                        ),
                        (
                            TaskStatusFilter::Done,
                            format!("● 完了 {cnt_done}"),
                            pal::green(),
                        ),
                    ];
                    for (mode, label, color) in status_pills {
                        let selected = self.task_status_filter == mode;
                        let text = RichText::new(label).small().color(if selected {
                            pal::on_accent()
                        } else {
                            color
                        });
                        if ui
                            .add(
                                egui::Button::new(text)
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
                            self.task_status_filter = if selected && mode != TaskStatusFilter::All {
                                TaskStatusFilter::All
                            } else {
                                mode
                            };
                        }
                    }
                    ui.separator();
                    ui.selectable_value(&mut self.task_hide_logs, true, "作業のみ");
                    let logs_label = if hidden_logs > 0 {
                        format!("対話・ツール含む (+{hidden_logs})")
                    } else {
                        "対話・ツール含む".to_owned()
                    };
                    ui.selectable_value(&mut self.task_hide_logs, false, logs_label);
                });
            });
        ui.add_space(6.0);

        let focus_search = std::mem::take(&mut self.focus_search);
        // Search + kind + new task composer.
        ui.horizontal_wrapped(|ui| {
            let search_resp = ui.add(
                egui::TextEdit::singleline(&mut self.task_filter)
                    .hint_text("🔍 タスク・経過を検索… (⌘K / /)")
                    .desired_width(210.0),
            );
            if focus_search {
                search_resp.request_focus();
            }
            if !self.task_filter.is_empty() && ui.small_button("✕").clicked() {
                self.task_filter.clear();
            }
            let kind_label = match self.task_kind_filter.as_str() {
                "all" => "すべての種類",
                other => kind_label_ja(other),
            };
            egui::ComboBox::from_id_salt("task-kind-filter")
                .width(140.0)
                .selected_text(kind_label)
                .show_ui(ui, |ui| {
                    for (k, lbl) in [
                        ("all", "すべての種類"),
                        ("commitment", "目標 (commitment)"),
                        ("agent", "自律 (agent)"),
                        ("promise", "約束 (promise)"),
                        ("delegated", "委譲 (delegated)"),
                        ("approval", "承認 (approval)"),
                        ("job", "定期 (job)"),
                        ("manual", "手動 (manual)"),
                        ("commit", "反映 (commit)"),
                        ("dialogue", "対話 (dialogue)"),
                        ("tool", "ツール (tool)"),
                    ] {
                        ui.selectable_value(&mut self.task_kind_filter, k.to_owned(), lbl);
                    }
                });
            if (!self.task_filter.is_empty()
                || self.task_kind_filter != "all"
                || self.task_status_filter != TaskStatusFilter::All)
                && ui.small_button("フィルタ解除").clicked()
            {
                self.task_filter.clear();
                self.task_kind_filter = "all".to_owned();
                self.task_status_filter = TaskStatusFilter::All;
            }
            ui.separator();
            let title_resp = ui.add(
                egui::TextEdit::singleline(&mut self.new_task_title)
                    .hint_text("新しいタスクを追加… (Enter)")
                    .desired_width(230.0),
            );
            if self.selected_task.is_some() {
                ui.checkbox(
                    &mut self.new_task_after_selected,
                    RichText::new("選択中の後に続ける")
                        .small()
                        .color(pal::muted()),
                );
            }
            let enter = title_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui
                .add(
                    egui::Button::new(RichText::new("＋ 追加").color(pal::on_accent()))
                        .fill(pal::blue()),
                )
                .clicked()
                || enter)
                && !self.new_task_title.trim().is_empty()
            {
                let depends: Vec<String> = if self.new_task_after_selected {
                    self.selected_task.clone().into_iter().collect()
                } else {
                    Vec::new()
                };
                let _ = self.commands.send(RemoteCommand::Task(serde_json::json!({
                    "action": "create", "title": self.new_task_title.trim(),
                    "status": "waiting", "depends_on": depends})));
                self.new_task_title.clear();
                self.toast = Some(Toast::info("タスクを追加しました"));
            }
        });
        ui.add_space(6.0);

        if let Some(id) = self.selected_task.clone() {
            egui::SidePanel::right("task-detail-side")
                .resizable(true)
                .default_width(360.0)
                .min_width(280.0)
                .max_width(560.0)
                .frame(
                    egui::Frame::new()
                        .fill(pal::bg())
                        .inner_margin(egui::Margin {
                            left: 10,
                            right: 0,
                            top: 0,
                            bottom: 0,
                        }),
                )
                .show_inside(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("task-detail")
                        .show(ui, |ui| self.task_detail(ui, &id));
                });
        }

        let mut clicked: Option<String> = None;
        match self.task_view {
            TaskViewMode::List => self.task_list_view(ui, &mut clicked),
            TaskViewMode::Board => self.task_board_view(ui, &mut clicked),
            TaskViewMode::Map => self.task_map(ui, &mut clicked),
        }
        if let Some(id) = clicked {
            self.selected_task = if self.selected_task.as_deref() == Some(id.as_str()) {
                None
            } else {
                Some(id)
            };
            self.task_note.clear();
        }
    }

    fn task_list_view(&mut self, ui: &mut egui::Ui, clicked: &mut Option<String>) {
        let now = now_unix_secs();
        let hidden_logs = self.tasks.iter().filter(|t| !is_work_task(t)).count();
        let show_done_lane = self.show_done || self.task_status_filter == TaskStatusFilter::Done;
        let show_failed_lane = self.show_done
            || matches!(
                self.task_status_filter,
                TaskStatusFilter::All | TaskStatusFilter::Failed
            );

        egui::ScrollArea::vertical()
            .id_salt("task-list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut total_rows = 0usize;
                let mut empty_lanes: Vec<&str> = Vec::new();
                for (key, label, color) in lanes() {
                    if key == "done" && !show_done_lane {
                        continue;
                    }
                    if key == "failed" && !show_failed_lane {
                        continue;
                    }
                    let mut lane: Vec<&Value> = self
                        .tasks
                        .iter()
                        .filter(|t| lane_of(t) == key && self.task_matches(t))
                        .collect();
                    if lane.is_empty() {
                        empty_lanes.push(label);
                        continue;
                    }
                    lane.sort_by_key(|t| std::cmp::Reverse(task_sort_key(t)));
                    total_rows += lane.len();

                    let collapsed = self.collapsed_lanes.contains(key);
                    ui.horizontal(|ui| {
                        let (bar, _) =
                            ui.allocate_exact_size(egui::vec2(4.0, 18.0), egui::Sense::hover());
                        ui.painter().rect_filled(bar, 2.0, color);
                        let arrow = if collapsed { "▸" } else { "▾" };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!("{arrow}  {label}"))
                                        .strong()
                                        .size(14.5)
                                        .color(pal::text()),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            if collapsed {
                                self.collapsed_lanes.remove(key);
                            } else {
                                self.collapsed_lanes.insert(key.to_owned());
                            }
                        }
                        chip(ui, &format!("{}件", lane.len()), color);
                    });

                    if !collapsed {
                        ui.add_space(4.0);
                        let limit = if matches!(key, "done" | "failed")
                            && self.task_status_filter == TaskStatusFilter::All
                            && !self.expanded_done_lane
                        {
                            10
                        } else {
                            lane.len()
                        };
                        for t in lane.iter().take(limit) {
                            if self.task_row(ui, t, now) {
                                *clicked = Some(t["id"].as_str().unwrap_or("").to_owned());
                            }
                            ui.add_space(5.0);
                        }
                        if lane.len() > 10
                            && matches!(key, "done" | "failed")
                            && self.task_status_filter == TaskStatusFilter::All
                        {
                            let hidden = lane.len() - limit;
                            let btn_label = if self.expanded_done_lane {
                                "件数を折りたたむ".to_owned()
                            } else {
                                format!("さらに {hidden} 件を表示")
                            };
                            if ui.small_button(btn_label).clicked() {
                                self.expanded_done_lane = !self.expanded_done_lane;
                            }
                            ui.add_space(4.0);
                        }
                    }
                    ui.add_space(8.0);
                }

                if total_rows == 0 {
                    ui.add_space(28.0);
                    ui.vertical_centered(|ui| {
                        if self.task_hide_logs && hidden_logs > 0 {
                            ui.label(
                                RichText::new(format!(
                                    "該当する作業タスクはありません（対話・ツールログ {hidden_logs} 件は非表示）"
                                ))
                                .color(pal::muted()),
                            );
                            ui.add_space(8.0);
                            if ui.button("対話・ツールログも表示").clicked() {
                                self.task_hide_logs = false;
                            }
                        } else {
                            ui.label(
                                RichText::new("条件に一致するタスクはありません。").color(pal::muted()),
                            );
                            if !self.task_filter.is_empty()
                                || self.task_kind_filter != "all"
                                || self.task_status_filter != TaskStatusFilter::All
                            {
                                ui.add_space(8.0);
                                if ui.button("フィルタ解除").clicked() {
                                    self.task_filter.clear();
                                    self.task_kind_filter = "all".to_owned();
                                    self.task_status_filter = TaskStatusFilter::All;
                                }
                            }
                        }
                    });
                } else if !empty_lanes.is_empty() && self.task_status_filter == TaskStatusFilter::All {
                    ui.label(
                        RichText::new(format!("該当なし: {}", empty_lanes.join(" · ")))
                            .small()
                            .color(pal::muted()),
                    );
                }
            });
    }

    fn task_row(&self, ui: &mut egui::Ui, t: &Value, now: u64) -> bool {
        let id = t["id"].as_str().unwrap_or("");
        let status = t["status"].as_str().unwrap_or("");
        let kind = t["kind"].as_str().unwrap_or("");
        let selected = self.selected_task.as_deref() == Some(id);
        let linked = self.is_linked_to_selection(t);
        let failed = status == "failed";
        let st_color = status_color(status);
        let (_, kind_col) = kind_tile(kind);
        let kind_ja = kind_label_ja(kind);
        let title = task_display_title(t);
        let latest_note = task_latest_note(t);

        let owner = match t["owner"].as_str().unwrap_or("") {
            "operator" => "あなた",
            "mio" => "澪",
            _ => "system",
        };
        let age = task_age_label(t, now);
        let deps_n = t["depends_on"].as_array().map_or(0, Vec::len);
        let notes_n = t["notes"].as_array().map_or(0, Vec::len);

        let border = if selected {
            Stroke::new(2.0, pal::blue())
        } else if linked {
            Stroke::new(1.5, pal::amber())
        } else if failed {
            Stroke::new(1.0, pal::red().gamma_multiply(0.75))
        } else {
            Stroke::new(1.0, pal::border())
        };

        let frame_resp = egui::Frame::new()
            .fill(if selected {
                pal::selected()
            } else {
                pal::panel_raised()
            })
            .stroke(border)
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (bar, _) =
                        ui.allocate_exact_size(egui::vec2(4.0, 22.0), egui::Sense::hover());
                    ui.painter().rect_filled(bar, 2.0, st_color);
                    chip(ui, kind_ja, kind_col);
                    if status == "on_hold" {
                        chip(ui, "保留", pal::muted());
                    } else if status == "cancelled" {
                        chip(ui, "取消", pal::muted());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut meta_parts = Vec::new();
                        if deps_n > 0 {
                            meta_parts.push(format!("⛓{deps_n}"));
                        }
                        if notes_n > 0 {
                            meta_parts.push(format!("💬{notes_n}"));
                        }
                        if let Some(d) = t["duration_secs"].as_u64() {
                            meta_parts.push(format!("{d}s"));
                        }
                        meta_parts.push(owner.to_owned());
                        if !age.is_empty() {
                            meta_parts.push(age.clone());
                        }
                        ui.label(
                            RichText::new(meta_parts.join(" · "))
                                .small()
                                .color(pal::muted()),
                        );
                    });
                });
                ui.add_space(3.0);
                ui.add(
                    egui::Label::new(RichText::new(&title).strong().size(13.5).color(if failed {
                        pal::danger_text()
                    } else {
                        pal::text()
                    }))
                    .wrap(),
                );
                if let Some(note) = latest_note {
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!("↳ {}", clip_line(note, 110)))
                            .small()
                            .color(if failed { pal::red() } else { pal::muted() }),
                    );
                }
            })
            .response;

        let resp = ui.interact(
            frame_resp.rect,
            ui.make_persistent_id(("task-row", id)),
            egui::Sense::click(),
        );
        if resp.hovered() && !selected {
            ui.painter().rect_stroke(
                frame_resp.rect,
                8.0,
                Stroke::new(1.2, pal::widget_hover_stroke()),
                egui::StrokeKind::Inside,
            );
        }
        let full_hover = t["updated"]
            .as_str()
            .or_else(|| t["created"].as_str())
            .map(|ts| format!("{title}\nID: {id} · 更新: {}", fmt_ts(ts)))
            .unwrap_or_else(|| format!("{title}\nID: {id}"));
        resp.on_hover_text(full_hover).clicked()
    }

    fn task_board_view(&mut self, ui: &mut egui::Ui, clicked: &mut Option<String>) {
        let now = now_unix_secs();
        let show_done_lane = self.show_done || self.task_status_filter == TaskStatusFilter::Done;
        let show_failed_lane = self.show_done
            || matches!(
                self.task_status_filter,
                TaskStatusFilter::All | TaskStatusFilter::Failed
            );
        egui::ScrollArea::vertical()
            .id_salt("task-board")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut rects: std::collections::HashMap<String, egui::Rect> =
                    std::collections::HashMap::new();
                for (key, label, color) in lanes() {
                    if key == "done" && !show_done_lane {
                        continue;
                    }
                    if key == "failed" && !show_failed_lane {
                        continue;
                    }
                    let mut lane: Vec<&Value> = self
                        .tasks
                        .iter()
                        .filter(|t| lane_of(t) == key && self.task_matches(t))
                        .collect();
                    lane.sort_by_key(|t| std::cmp::Reverse(task_sort_key(t)));
                    if matches!(key, "done" | "failed")
                        && self.task_status_filter == TaskStatusFilter::All
                        && !self.expanded_done_lane
                    {
                        lane.truncate(24);
                    }
                    let is_empty = lane.is_empty();
                    let collapsed = self.collapsed_lanes.contains(key);
                    let mut toggle_collapse = false;
                    egui::Frame::new()
                        .fill(pal::panel())
                        .stroke(Stroke::new(1.0, pal::border()))
                        .corner_radius(egui::CornerRadius::same(12))
                        .inner_margin(if is_empty || collapsed {
                            egui::Margin::symmetric(10, 6)
                        } else {
                            egui::Margin::same(10)
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(
                                    egui::vec2(5.0, 20.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(r, 2.0, color);
                                let arrow = if collapsed { "▸" } else { "▾" };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(if is_empty {
                                                label.to_owned()
                                            } else {
                                                format!("{arrow} {label}")
                                            })
                                            .strong()
                                            .size(if is_empty { 14.0 } else { 15.5 })
                                            .color(
                                                if is_empty { pal::muted() } else { pal::text() },
                                            ),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE),
                                    )
                                    .clicked()
                                    && !is_empty
                                {
                                    toggle_collapse = true;
                                }
                                if is_empty {
                                    ui.label(RichText::new("— なし").small().color(pal::muted()));
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        chip(ui, &format!("{}件", lane.len()), color);
                                    },
                                );
                            });
                            if !is_empty && !collapsed {
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
                                    for (i, t) in lane.iter().enumerate() {
                                        let id = t["id"].as_str().unwrap_or("").to_owned();
                                        let (rect, response) = self.task_card(ui, t, i + 1, now);
                                        if response.clicked() {
                                            *clicked = Some(id.clone());
                                        }
                                        rects.insert(id, rect);
                                    }
                                });
                            }
                        });
                    if toggle_collapse {
                        if collapsed {
                            self.collapsed_lanes.remove(key);
                        } else {
                            self.collapsed_lanes.insert(key.to_owned());
                        }
                    }
                    ui.add_space(10.0);
                }
                // Dependency links: faint for visible pairs, bright around the selection.
                let painter = ui.painter();
                let selected = self.selected_task.clone().unwrap_or_default();
                for hot_pass in [false, true] {
                    for t in &self.tasks {
                        let Some(to) = t["id"].as_str().and_then(|id| rects.get(id)) else {
                            continue;
                        };
                        for dep in t["depends_on"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                        {
                            let Some(from) = rects.get(dep) else { continue };
                            let hot = !selected.is_empty()
                                && (dep == selected || t["id"].as_str() == Some(selected.as_str()));
                            if hot != hot_pass {
                                continue;
                            }
                            let a = egui::pos2(from.right(), from.center().y);
                            let b = egui::pos2(to.left(), to.center().y);
                            let (a, b) = if b.x > a.x + 20.0 {
                                (a, b)
                            } else {
                                (
                                    egui::pos2(from.center().x, from.bottom()),
                                    egui::pos2(to.center().x, to.top()),
                                )
                            };
                            let dx = ((b.x - a.x).abs() * 0.5).max(40.0);
                            let (c1, c2) = if (a.y - from.bottom()).abs() < 1.0 {
                                (egui::pos2(a.x, a.y + dx), egui::pos2(b.x, b.y - dx))
                            } else {
                                (egui::pos2(a.x + dx, a.y), egui::pos2(b.x - dx, b.y))
                            };
                            let stroke = if hot {
                                Stroke::new(2.4, pal::amber())
                            } else {
                                Stroke::new(1.0, pal::muted().gamma_multiply(0.3))
                            };
                            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                                [a, c1, c2, b],
                                false,
                                Color32::TRANSPARENT,
                                stroke,
                            ));
                            draw_arrowhead(
                                painter,
                                b,
                                c2,
                                stroke.color,
                                if hot { 6.5 } else { 4.5 },
                            );
                        }
                    }
                }
            });
    }

    fn task_card(
        &self,
        ui: &mut egui::Ui,
        t: &Value,
        number: usize,
        now: u64,
    ) -> (egui::Rect, egui::Response) {
        let id = t["id"].as_str().unwrap_or("");
        let status = t["status"].as_str().unwrap_or("");
        let selected = self.selected_task.as_deref() == Some(id);
        let linked = self.is_linked_to_selection(t);
        let failed = status == "failed";
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(CARD_W, CARD_H), egui::Sense::click());
        let painter = ui.painter_at(rect.expand(2.0));
        let border = if selected {
            Stroke::new(2.0, pal::blue())
        } else if linked {
            Stroke::new(1.6, pal::amber())
        } else if failed {
            Stroke::new(1.0, pal::red())
        } else if response.hovered() {
            Stroke::new(1.0, pal::widget_hover_stroke())
        } else {
            Stroke::new(1.0, pal::border())
        };
        painter.rect(
            rect,
            10.0,
            pal::panel_raised(),
            border,
            egui::StrokeKind::Inside,
        );
        let bar = egui::Rect::from_min_size(rect.min, egui::vec2(4.0, CARD_H));
        painter.rect_filled(
            bar,
            egui::CornerRadius {
                nw: 10,
                sw: 10,
                ne: 0,
                se: 0,
            },
            status_color(status),
        );
        let kind = t["kind"].as_str().unwrap_or("");
        let (glyph, tile_color) = kind_tile(kind);
        let tile =
            egui::Rect::from_min_size(rect.min + egui::vec2(12.0, 12.0), egui::vec2(34.0, 34.0));
        painter.rect_filled(tile, 8.0, tile_color.gamma_multiply(0.25));
        painter.text(
            tile.center(),
            egui::Align2::CENTER_CENTER,
            glyph,
            egui::FontId::proportional(16.0),
            tile_color,
        );
        // Title (clean prefix, wrapped up to three lines).
        let title = task_display_title(t);
        let galley = ui.painter().layout(
            title.clone(),
            egui::FontId::proportional(13.0),
            if failed {
                pal::danger_text()
            } else {
                pal::text()
            },
            CARD_W - 88.0,
        );
        let clip = egui::Rect::from_min_size(
            rect.min + egui::vec2(54.0, 10.0),
            egui::vec2(CARD_W - 88.0, 62.0),
        );
        ui.painter_at(clip).galley(clip.min, galley, pal::text());
        // Number badge.
        painter.text(
            rect.right_top() + egui::vec2(-10.0, 10.0),
            egui::Align2::RIGHT_TOP,
            number.to_string(),
            egui::FontId::proportional(11.0),
            pal::muted(),
        );
        // Footer: node, kind, badges, owner, relative age.
        let node = t["node"].as_str().unwrap_or("?");
        let footer_y = rect.bottom() - 15.0;
        painter.text(
            egui::pos2(rect.left() + 12.0, footer_y),
            egui::Align2::LEFT_CENTER,
            format!("● {node} · {}", kind_label_ja(kind)),
            egui::FontId::proportional(10.5),
            node_color(node),
        );
        let notes_n = t["notes"].as_array().map_or(0, Vec::len);
        let deps_n = t["depends_on"].as_array().map_or(0, Vec::len);
        let mut badges = String::new();
        if deps_n > 0 {
            badges.push_str(&format!("⛓{deps_n} "));
        }
        if notes_n > 0 {
            badges.push_str(&format!("💬{notes_n}"));
        }
        if !badges.is_empty() {
            painter.text(
                egui::pos2(rect.left() + 106.0, footer_y),
                egui::Align2::LEFT_CENTER,
                badges.trim_end(),
                egui::FontId::proportional(10.5),
                pal::muted(),
            );
        }
        let owner = match t["owner"].as_str().unwrap_or("") {
            "operator" => "あなた",
            "mio" => "澪",
            _ => "system",
        };
        let when = t["duration_secs"]
            .as_u64()
            .map_or_else(|| task_age_label(t, now), |d| format!("{d}s"));
        painter.text(
            egui::pos2(rect.right() - 10.0, footer_y),
            egui::Align2::RIGHT_CENTER,
            format!("{owner} · {when}"),
            egui::FontId::proportional(11.0),
            pal::muted(),
        );
        if failed {
            painter.text(
                egui::pos2(rect.right() - 10.0, rect.top() + 26.0),
                egui::Align2::RIGHT_TOP,
                "失敗",
                egui::FontId::proportional(10.5),
                pal::red(),
            );
        }
        (rect, response.on_hover_text(title))
    }

    fn task_detail(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(t) = self.task(id).cloned() else {
            ui.label(RichText::new("タスクが見つかりません").color(pal::muted()));
            return;
        };
        let now = now_unix_secs();
        let mut goto: Option<String> = None;
        let mut close = false;
        let mut copied_id = false;
        egui::Frame::new()
            .fill(pal::panel())
            .stroke(Stroke::new(1.0, pal::border()))
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(12.0)
            .show(ui, |ui| {
                let kind = t["kind"].as_str().unwrap_or("");
                let status = t["status"].as_str().unwrap_or("");
                let status_label = match status {
                    "in_progress" => "進行中",
                    "awaiting_operator" => "あなたの判断待ち",
                    "waiting" => "待機",
                    "on_hold" => "保留",
                    "done" => "完了",
                    "failed" => "失敗",
                    "cancelled" => "取消",
                    other => other,
                };
                ui.horizontal(|ui| {
                    let (glyph, color) = kind_tile(kind);
                    ui.label(RichText::new(glyph).size(20.0).color(color));
                    chip(ui, status_label, status_color(status));
                    chip(ui, kind_label_ja(kind), color);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        if ui.small_button("閉じる (Esc)").clicked() {
                            close = true;
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(RichText::new(id).small().monospace().color(pal::muted()))
                            .selectable(true),
                    );
                    if ui
                        .small_button("📋 ID")
                        .on_hover_text("タスク ID をコピー")
                        .clicked()
                    {
                        ui.ctx().copy_text(id.to_owned());
                        copied_id = true;
                    }
                });
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(task_display_title(&t))
                            .strong()
                            .size(15.5)
                            .color(pal::text()),
                    )
                    .wrap()
                    .selectable(true),
                );
                ui.add_space(6.0);
                let created_s = t["created"]
                    .as_str()
                    .map(fmt_ts_compact)
                    .unwrap_or_default();
                let updated_s = t["updated"]
                    .as_str()
                    .map(|u| format!("{} ({})", fmt_ts_compact(u), task_age_label(&t, now)))
                    .unwrap_or_default();
                egui::Grid::new(("task-kv", id))
                    .num_columns(2)
                    .spacing([10.0, 4.0])
                    .show(ui, |ui| {
                        for (k, v) in [
                            ("ノード", t["node"].as_str().unwrap_or("").to_owned()),
                            (
                                "担当",
                                match t["owner"].as_str().unwrap_or("") {
                                    "operator" => "あなた".to_owned(),
                                    "mio" => "澪".to_owned(),
                                    other => other.to_owned(),
                                },
                            ),
                            ("作成", created_s),
                            ("更新", updated_s),
                        ] {
                            ui.label(RichText::new(k).small().color(pal::muted()));
                            ui.label(RichText::new(v).small().color(pal::text()));
                            ui.end_row();
                        }
                        if let Some(subj) = t["detail"]["subject"].as_str() {
                            ui.label(RichText::new("subject").small().color(pal::muted()));
                            ui.label(RichText::new(subj).small().color(pal::text()));
                            ui.end_row();
                        }
                        if let Some(exec) = t["detail"]["executor"].as_str() {
                            ui.label(RichText::new("実行者").small().color(pal::muted()));
                            ui.label(RichText::new(exec).small().color(pal::text()));
                            ui.end_row();
                        }
                    });
                if let Some(msg) = t["detail"]["message"].as_str().filter(|s| !s.is_empty()) {
                    ui.add_space(4.0);
                    ui.label(RichText::new("依頼文").small().strong().color(pal::muted()));
                    ui.add(
                        egui::Label::new(
                            RichText::new(clip_line(msg, 240))
                                .small()
                                .color(pal::text()),
                        )
                        .wrap()
                        .selectable(true),
                    );
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("前タスク")
                        .small()
                        .strong()
                        .color(pal::muted()),
                );
                let deps: Vec<String> = t["depends_on"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect();
                if deps.is_empty() {
                    ui.label(RichText::new("なし").small().color(pal::muted()));
                }
                for dep in deps {
                    let label = self
                        .task(&dep)
                        .map(task_display_title)
                        .unwrap_or_else(|| dep.clone());
                    if ui
                        .link(RichText::new(format!("← {label}")).small())
                        .clicked()
                    {
                        goto = Some(dep);
                    }
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new("次タスク")
                        .small()
                        .strong()
                        .color(pal::muted()),
                );
                let next: Vec<(String, String)> = self
                    .successors(id)
                    .iter()
                    .map(|s| {
                        (
                            s["id"].as_str().unwrap_or("").to_owned(),
                            task_display_title(s),
                        )
                    })
                    .collect();
                if next.is_empty() {
                    ui.label(RichText::new("なし").small().color(pal::muted()));
                }
                for (nid, title) in next {
                    if ui
                        .link(RichText::new(format!("→ {title}")).small())
                        .clicked()
                    {
                        goto = Some(nid);
                    }
                }
                if t["kind"] == "approval"
                    && t["status"] == "awaiting_operator"
                    && let Some(aid) = t["detail"]["approval"].as_str()
                {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("承認して実行").color(pal::on_bright()),
                                )
                                .fill(pal::green()),
                            )
                            .clicked()
                        {
                            let _ = self.commands.send(RemoteCommand::Decide {
                                id: aid.to_owned(),
                                approve: true,
                            });
                        }
                        if ui.button("却下").clicked() {
                            let _ = self.commands.send(RemoteCommand::Decide {
                                id: aid.to_owned(),
                                approve: false,
                            });
                        }
                    });
                }
                ui.add_space(8.0);
                let notes = t["notes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let all_notes = self.expanded_notes_task.as_deref() == Some(id);
                let note_limit = if all_notes { notes.len() } else { 6 };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("メモ・経過 ({}件)", notes.len()))
                            .small()
                            .strong()
                            .color(pal::muted()),
                    );
                    if notes.len() > 6 {
                        let lbl = if all_notes {
                            "直近6件のみ".to_owned()
                        } else {
                            format!("すべて表示 (+{}件)", notes.len() - 6)
                        };
                        if ui.small_button(lbl).clicked() {
                            self.expanded_notes_task =
                                if all_notes { None } else { Some(id.to_owned()) };
                        }
                    }
                });
                for n in notes.iter().rev().take(note_limit) {
                    let when = n["at"]
                        .as_u64()
                        .map(|ts| fmt_relative_age_at(ts, now, None))
                        .filter(|s| !s.is_empty())
                        .map(|s| format!("{s} "))
                        .unwrap_or_default();
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{when}[{}] {}",
                                n["by"].as_str().unwrap_or(""),
                                n["text"].as_str().unwrap_or("")
                            ))
                            .small()
                            .color(pal::text()),
                        )
                        .wrap()
                        .selectable(true),
                    );
                }
                if t["kind"] == "promise" && t["status"] == "awaiting_operator" {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("澪が引き受けたが、タスクは作成されていません。")
                            .small()
                            .color(pal::amber()),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button(RichText::new("▶ タスクとして開始").color(pal::green()))
                            .clicked()
                        {
                            self.commitment_action(id, true);
                        }
                        if ui.button("取り消し").clicked() {
                            self.commitment_action(id, false);
                        }
                    });
                }
                let editable = matches!(t["kind"].as_str(), Some("manual" | "agent"));
                if editable {
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        for (st, label) in [
                            ("in_progress", "進行中"),
                            ("waiting", "待機"),
                            ("on_hold", "保留"),
                            ("done", "完了"),
                        ] {
                            if ui.small_button(label).clicked() {
                                let _ =
                                    self.commands.send(RemoteCommand::Task(serde_json::json!({
                                    "action": "update", "id": id, "status": st})));
                            }
                        }
                    });
                }
                let note_edit = ui.add(
                    egui::TextEdit::multiline(&mut self.task_note)
                        .hint_text("メモを追加 (⌘/Ctrl+Enter で貼る)")
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                );
                let note_shortcut = note_edit.has_focus()
                    && ui.ctx().input(|i| {
                        i.key_pressed(egui::Key::Enter) && (i.modifiers.ctrl || i.modifiers.command)
                    });
                if (ui.button("メモを貼る").clicked() || note_shortcut)
                    && !self.task_note.trim().is_empty()
                {
                    let _ = self.commands.send(RemoteCommand::Task(serde_json::json!({
                        "action": "update", "id": id, "note": self.task_note.trim()})));
                    self.task_note.clear();
                }
                if !editable {
                    ui.label(
                        RichText::new("自動記録されたタスクは状態を変更できません（メモは可）")
                            .small()
                            .color(pal::muted()),
                    );
                }
            });
        if copied_id {
            self.toast = Some(Toast::info(format!("タスク ID をコピーしました: {id}")));
        }
        if close {
            self.selected_task = None;
        }
        if let Some(g) = goto {
            self.selected_task = Some(g);
        }
    }
}

fn draw_arrowhead(
    painter: &egui::Painter,
    tip: egui::Pos2,
    from: egui::Pos2,
    color: Color32,
    size: f32,
) {
    let dir = tip - from;
    let len = dir.length();
    if len < 0.5 {
        painter.circle_filled(tip, size * 0.45, color);
        return;
    }
    let u = dir / len;
    let perp = egui::vec2(-u.y, u.x);
    let back = tip - u * size * 1.4;
    let left = back + perp * size * 0.65;
    let right = back - perp * size * 0.65;
    painter.add(egui::Shape::convex_polygon(
        vec![tip, left, right],
        color,
        Stroke::NONE,
    ));
}

// ── task map (mind-map style) ─────────────────────────────────────────────

const NODE_W: f32 = 210.0;
const NODE_H: f32 = 58.0;
const COL_GAP: f32 = 70.0;
const ROW_GAP: f32 = 14.0;
const GROUP_GAP: f32 = 34.0;

fn status_color(status: &str) -> Color32 {
    match status {
        "in_progress" => pal::blue(),
        "awaiting_operator" => pal::amber(),
        "waiting" => pal::violet(),
        "on_hold" => pal::muted(),
        "failed" => pal::red(),
        "cancelled" => pal::muted(),
        _ => pal::green(),
    }
}

/// Longest prerequisite chain below `id` (cycle-safe).
fn chain_depth<'a>(
    id: &'a str,
    deps: &std::collections::HashMap<&'a str, Vec<&'a str>>,
    memo: &mut std::collections::HashMap<&'a str, usize>,
    stack: &mut std::collections::HashSet<&'a str>,
) -> usize {
    if let Some(d) = memo.get(id) {
        return *d;
    }
    if !stack.insert(id) {
        return 0;
    }
    let d = deps.get(id).map_or(0, |ds| {
        ds.iter()
            .map(|p| chain_depth(p, deps, memo, stack) + 1)
            .max()
            .unwrap_or(0)
    });
    stack.remove(id);
    memo.insert(id, d);
    d
}

fn root_of<'a>(parent: &mut std::collections::HashMap<&'a str, &'a str>, x: &'a str) -> &'a str {
    let mut r = x;
    while parent[r] != r {
        r = parent[r];
    }
    parent.insert(x, r);
    r
}

/// Layered layout: each connected group of tasks becomes one block;
/// prerequisites sit left of their successors (column = longest
/// prerequisite chain) and blocks stack top to bottom, most recent first.
fn map_layout(tasks: &[&Value]) -> (Vec<(String, egui::Pos2)>, egui::Vec2) {
    use std::collections::{HashMap, HashSet};
    let ids: HashSet<&str> = tasks.iter().filter_map(|t| t["id"].as_str()).collect();
    let deps: HashMap<&str, Vec<&str>> = tasks
        .iter()
        .filter_map(|t| {
            let id = t["id"].as_str()?;
            let d = t["depends_on"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|d| ids.contains(d))
                .collect();
            Some((id, d))
        })
        .collect();
    let mut memo = HashMap::new();
    for id in &ids {
        chain_depth(id, &deps, &mut memo, &mut HashSet::new());
    }
    let mut parent: HashMap<&str, &str> = ids.iter().map(|i| (*i, *i)).collect();
    for (id, ds) in &deps {
        for d in ds {
            let (a, b) = (root_of(&mut parent, id), root_of(&mut parent, d));
            if a != b {
                parent.insert(a, b);
            }
        }
    }
    let mut groups: HashMap<&str, Vec<&Value>> = HashMap::new();
    for t in tasks {
        if let Some(id) = t["id"].as_str() {
            let root = root_of(&mut parent, id);
            groups.entry(root).or_default().push(t);
        }
    }
    let mut groups: Vec<Vec<&Value>> = groups.into_values().collect();
    groups.sort_by_key(|g| {
        std::cmp::Reverse(
            g.iter()
                .filter_map(|t| t["updated_at"].as_u64())
                .max()
                .unwrap_or(0),
        )
    });
    let mut out = Vec::new();
    let (mut y, mut max_x) = (10.0_f32, 0.0_f32);
    for mut members in groups {
        members.sort_by_key(|t| t["created_at"].as_u64().unwrap_or(0));
        let mut rows: HashMap<usize, usize> = HashMap::new();
        let mut rows_used = 0usize;
        for t in members {
            let id = t["id"].as_str().unwrap_or("");
            let col = memo.get(id).copied().unwrap_or(0);
            let row = rows.entry(col).or_insert(0);
            let x = 10.0 + col as f32 * (NODE_W + COL_GAP);
            out.push((
                id.to_owned(),
                egui::pos2(x, y + *row as f32 * (NODE_H + ROW_GAP)),
            ));
            *row += 1;
            rows_used = rows_used.max(*row);
            max_x = max_x.max(x + NODE_W);
        }
        y += rows_used as f32 * (NODE_H + ROW_GAP) + GROUP_GAP;
    }
    (out, egui::vec2(max_x + 20.0, y + 10.0))
}

/// Everything `map_layout` reads from the visible task list: identity,
/// status, dependency edges and the timestamps it sorts groups by. Hashing
/// this is a linear byte walk with no allocation, so an unchanged graph is
/// detected far more cheaply than the Union-Find + memo + sorts it guards.
fn map_layout_fingerprint(tasks: &[&Value]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    tasks.len().hash(&mut hasher);
    for t in tasks {
        t["id"].as_str().unwrap_or("").hash(&mut hasher);
        t["status"].as_str().unwrap_or("").hash(&mut hasher);
        t["created_at"].as_u64().unwrap_or(0).hash(&mut hasher);
        t["updated_at"].as_u64().unwrap_or(0).hash(&mut hasher);
        match t["depends_on"].as_array() {
            Some(deps) => {
                deps.len().hash(&mut hasher);
                for d in deps {
                    d.as_str().unwrap_or("").hash(&mut hasher);
                }
            }
            // Absent and empty edge lists lay out identically.
            None => 0usize.hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// Cached `map_layout` output for the task graph it last saw.
///
/// The map view is drawn on every repaint (60 FPS while busy), and the
/// layout itself only changes when a task id, status, timestamp or edge
/// changes. Steady-state frames therefore reuse the previous positions
/// instead of recomputing the layout each frame.
struct MapLayoutCache {
    fingerprint: Option<u64>,
    positions: Vec<(String, egui::Pos2)>,
    size: egui::Vec2,
    hits: u64,
    misses: u64,
}

impl MapLayoutCache {
    fn new() -> Self {
        Self {
            fingerprint: None,
            positions: Vec::new(),
            size: egui::Vec2::ZERO,
            hits: 0,
            misses: 0,
        }
    }

    /// Positions and canvas size for `tasks`; the layout is recomputed only
    /// when the graph's fingerprint changed since the last call.
    fn layout(&mut self, tasks: &[&Value]) -> (&[(String, egui::Pos2)], egui::Vec2) {
        let fingerprint = map_layout_fingerprint(tasks);
        if self.fingerprint == Some(fingerprint) {
            self.hits += 1;
        } else {
            self.misses += 1;
            let (positions, size) = map_layout(tasks);
            self.positions = positions;
            self.size = size;
            self.fingerprint = Some(fingerprint);
        }
        (&self.positions, self.size)
    }
}

fn map_cluster_bounds(
    tasks: &[&Value],
    rect_of: &std::collections::HashMap<&str, egui::Rect>,
) -> Vec<egui::Rect> {
    use std::collections::{HashMap, HashSet};
    let ids: HashSet<&str> = tasks.iter().filter_map(|t| t["id"].as_str()).collect();
    let mut parent: HashMap<&str, &str> = ids.iter().map(|i| (*i, *i)).collect();
    for t in tasks {
        let Some(id) = t["id"].as_str() else { continue };
        for dep in t["depends_on"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|d| ids.contains(d))
        {
            let (a, b) = (root_of(&mut parent, id), root_of(&mut parent, dep));
            if a != b {
                parent.insert(a, b);
            }
        }
    }
    let mut groups: HashMap<&str, (usize, egui::Rect)> = HashMap::new();
    for id in ids {
        let Some(rect) = rect_of.get(id) else {
            continue;
        };
        let root = root_of(&mut parent, id);
        groups
            .entry(root)
            .and_modify(|(cnt, box_r)| {
                *cnt += 1;
                *box_r = box_r.union(*rect);
            })
            .or_insert((1, *rect));
    }
    groups
        .into_values()
        .filter(|(cnt, _)| *cnt > 1)
        .map(|(_, r)| r.expand(10.0))
        .collect()
}

impl RemoteApp {
    fn task_map(&mut self, ui: &mut egui::Ui, clicked: &mut Option<String>) {
        let show_terminal = self.show_done
            || matches!(
                self.task_status_filter,
                TaskStatusFilter::Done | TaskStatusFilter::Failed
            );
        let visible: Vec<&Value> = self
            .tasks
            .iter()
            .filter(|t| {
                (show_terminal
                    || !matches!(t["status"].as_str(), Some("done" | "failed" | "cancelled")))
                    && self.task_matches(t)
            })
            .collect();
        if visible.is_empty() {
            ui.label(RichText::new("表示するタスクはありません").color(pal::muted()));
            return;
        }
        let z = self.map_zoom.clamp(0.75, 1.25);
        // Reuse the last layout when nothing in the graph changed: 60 FPS
        // repaints must not re-run Union-Find, the chain-depth memo and the
        // group sorts every frame.
        let (positions, size) = self.map_layout_cache.layout(&visible);
        let by_id: std::collections::HashMap<&str, &Value> = visible
            .iter()
            .filter_map(|t| t["id"].as_str().map(|id| (id, *t)))
            .collect();
        let selected = self.selected_task.as_deref().unwrap_or("");
        // Legend strip + zoom controls above map canvas.
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("表示 {} 件", visible.len()))
                    .small()
                    .color(pal::muted()),
            );
            for (lbl, col) in [
                ("進行中", pal::blue()),
                ("判断待ち", pal::amber()),
                ("待機", pal::violet()),
                ("保留", pal::muted()),
                ("完了", pal::green()),
                ("失敗", pal::red()),
            ] {
                ui.label(RichText::new(format!("● {lbl}")).small().color(col));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new("ドラッグで移動").small().color(pal::muted()));
                ui.separator();
                for (pct, val) in [("125%", 1.25_f32), ("100%", 1.0_f32), ("75%", 0.75_f32)] {
                    if ui
                        .selectable_label((self.map_zoom - val).abs() < 0.01, pct)
                        .clicked()
                    {
                        self.map_zoom = val;
                    }
                }
                ui.label(RichText::new("ズーム").small().color(pal::muted()));
            });
        });
        ui.add_space(4.0);
        egui::ScrollArea::both()
            .id_salt("task-map")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let (canvas, canvas_resp) = ui.allocate_exact_size(size * z, egui::Sense::drag());
                if canvas_resp.dragged() {
                    ui.scroll_with_delta(canvas_resp.drag_delta());
                }
                let origin = canvas.min.to_vec2();
                let node_w = NODE_W * z;
                let node_h = NODE_H * z;
                let rect_of: std::collections::HashMap<&str, egui::Rect> = positions
                    .iter()
                    .map(|(id, p)| {
                        (
                            id.as_str(),
                            egui::Rect::from_min_size(
                                egui::pos2(p.x * z, p.y * z) + origin,
                                egui::vec2(node_w, node_h),
                            ),
                        )
                    })
                    .collect();
                let painter = ui.painter().clone();
                // Cluster background frames for connected multi-task workflows.
                for cluster in map_cluster_bounds(&visible, &rect_of) {
                    painter.rect(
                        cluster,
                        12.0 * z,
                        pal::panel().gamma_multiply(0.85),
                        Stroke::new(1.0, pal::border().gamma_multiply(0.8)),
                        egui::StrokeKind::Inside,
                    );
                }
                // Edges first: prerequisite → successor.
                for hot_pass in [false, true] {
                    for (id, to) in &rect_of {
                        let Some(t) = by_id.get(id) else { continue };
                        for dep in t["depends_on"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                        {
                            let Some(from) = rect_of.get(dep) else {
                                continue;
                            };
                            let hot = !selected.is_empty() && (dep == selected || *id == selected);
                            if hot != hot_pass {
                                continue;
                            }
                            let a = egui::pos2(from.right(), from.center().y);
                            let b = egui::pos2(to.left(), to.center().y);
                            let dx = ((b.x - a.x) * 0.5).max(30.0 * z);
                            let c2 = egui::pos2(b.x - dx, b.y);
                            let color = if hot {
                                pal::amber()
                            } else {
                                pal::muted().gamma_multiply(0.55)
                            };
                            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                                [a, egui::pos2(a.x + dx, a.y), c2, b],
                                false,
                                Color32::TRANSPARENT,
                                Stroke::new(if hot { 2.4 } else { 1.4 }, color),
                            ));
                            draw_arrowhead(&painter, b, c2, color, if hot { 6.5 } else { 5.0 });
                        }
                    }
                }
                // Nodes.
                for (id, rect) in &rect_of {
                    let Some(t) = by_id.get(id) else { continue };
                    let status = t["status"].as_str().unwrap_or("");
                    let color = status_color(status);
                    let response = ui.interact(
                        *rect,
                        egui::Id::new(("map-node", *id)),
                        egui::Sense::click(),
                    );
                    if status == "awaiting_operator" {
                        // Where work is blocked on you: glow around the node.
                        painter.rect_filled(
                            rect.expand(6.0),
                            14.0 * z,
                            pal::amber().gamma_multiply(0.28),
                        );
                    }
                    let stroke = if *id == selected {
                        Stroke::new(2.2, pal::text())
                    } else if response.hovered() {
                        Stroke::new(1.6, color)
                    } else {
                        Stroke::new(1.0, color.gamma_multiply(0.7))
                    };
                    painter.rect(
                        *rect,
                        10.0 * z,
                        pal::panel_raised(),
                        stroke,
                        egui::StrokeKind::Inside,
                    );
                    let bar = egui::Rect::from_min_size(rect.min, egui::vec2(5.0 * z, node_h));
                    painter.rect_filled(
                        bar,
                        egui::CornerRadius {
                            nw: (10.0 * z).round() as u8,
                            sw: (10.0 * z).round() as u8,
                            ne: 0,
                            se: 0,
                        },
                        color,
                    );
                    let (glyph, tile) = kind_tile(t["kind"].as_str().unwrap_or(""));
                    painter.text(
                        rect.min + egui::vec2(20.0 * z, node_h / 2.0),
                        egui::Align2::CENTER_CENTER,
                        glyph,
                        egui::FontId::proportional(16.0 * z),
                        tile,
                    );
                    let galley = painter.layout(
                        t["title"].as_str().unwrap_or("").to_owned(),
                        egui::FontId::proportional(12.0 * z),
                        pal::text(),
                        (node_w - 44.0 * z).max(24.0),
                    );
                    let clip = egui::Rect::from_min_size(
                        rect.min + egui::vec2(34.0 * z, 6.0 * z),
                        egui::vec2((node_w - 42.0 * z).max(24.0), 32.0 * z),
                    );
                    ui.painter_at(clip).galley(clip.min, galley, pal::text());
                    let status_ja = match status {
                        "in_progress" => "進行中",
                        "awaiting_operator" => "承認待ち",
                        "waiting" => "待機",
                        "on_hold" => "保留",
                        "failed" => "失敗",
                        "cancelled" => "取消",
                        _ => "完了",
                    };
                    painter.text(
                        egui::pos2(rect.left() + 34.0 * z, rect.bottom() - 11.0 * z),
                        egui::Align2::LEFT_CENTER,
                        format!("{status_ja} · {}", t["node"].as_str().unwrap_or("")),
                        egui::FontId::proportional(10.5 * z),
                        color,
                    );
                    if response.clicked() {
                        *clicked = Some((*id).to_owned());
                    }
                    response.on_hover_text(t["title"].as_str().unwrap_or(""));
                }
            });
    }
}

#[cfg(test)]
mod dialogue_tests {
    use super::*;
    use serde_json::json;
    use std::sync::mpsc;

    #[test]
    fn subject_changes_isolate_drafts_late_events_and_turns() {
        let (commands, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let mut app = RemoteApp::new(commands, events, "one".into(), None);
        let ctx = egui::Context::default();
        app.url = Some("http://127.0.0.1".into());
        app.input = "only for one".into();
        app.last_failed_text = Some("retry in one".into());
        app.memory = Some(json!({"subject":"one"}));
        app.sent_history.push("one".into());
        app.switch_subject("two".into());
        assert!(matches!(rx.recv().unwrap(), RemoteCommand::SwitchSubject(s) if s == "two"));
        assert!(app.input.is_empty() && app.sent_history.is_empty());
        assert!(app.last_failed_text.is_none() && app.memory.is_none());
        assert!(!app.send_text("before history".into()));
        for subject in ["two", "one"] {
            tx.send(RemoteEvent::History {
                subject: subject.into(),
                subjects: vec!["one".into(), "two".into()],
                turns: vec![json!({"message":subject,"response":"ok"})],
                warning: None,
            })
            .unwrap();
            tx.send(RemoteEvent::Memory {
                subject: subject.into(),
                memory: Some(json!({"subject":subject})),
                self_notes: None,
            })
            .unwrap();
        }
        app.poll(&ctx);
        assert_eq!(app.subject, "two");
        assert_eq!(app.memory.as_ref().unwrap()["subject"], "two");
        assert!(matches!(&app.entries[0], Entry::User {text, ..} if text == "two"));
        assert!(app.send_text("reply to two".into()));
        assert!(matches!(rx.recv().unwrap(), RemoteCommand::Send {text} if text == "reply to two"));
        app.switch_subject("one".into());
        assert_eq!(app.subject, "two");
        tx.send(RemoteEvent::Reply {
            subject: "one".into(),
            result: Ok(json!({"response":"late"})),
        })
        .unwrap();
        app.poll(&ctx);
        assert!(app.busy_since.is_some());
        tx.send(RemoteEvent::Reply {
            subject: "two".into(),
            result: Ok(json!({"response":"new","history_saved":false})),
        })
        .unwrap();
        app.poll(&ctx);
        assert!(app.busy_since.is_none());
        assert!(
            matches!(app.entries.last(), Some(Entry::Notice { text, .. }) if text.contains("履歴未保存"))
        );
        app.switch_subject("one".into());
        assert_eq!(app.input, "only for one");
        assert!(app.entries.is_empty() && app.memory.is_none());
        app.history_subject = Some("one".into());
        drop(rx);
        app.send();
        assert_eq!(app.input, "only for one");
        assert!(app.entries.is_empty());
    }
}

#[cfg(test)]
mod map_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_decisions_that_appear_later_are_announced() {
        use serde_json::json;
        let mut seen = None;
        let first = [json!({"id": "c1", "kind": "promise", "status": "awaiting_operator"})];
        let ids = |tasks: &[Value]| -> Vec<String> {
            tasks
                .iter()
                .filter(|t| needs_decision(t))
                .filter_map(|t| t["id"].as_str().map(str::to_owned))
                .collect()
        };
        let first_ids = ids(&first);
        assert!(newly_seen(&mut seen, first_ids.iter().map(String::as_str)).is_empty());
        let later = [
            json!({"id": "c1", "kind": "promise", "status": "awaiting_operator"}),
            json!({"id": "c2", "kind": "promise", "status": "awaiting_operator"}),
            json!({"id": "c3", "kind": "promise", "status": "cancelled"}),
            json!({"id": "d1", "kind": "dialogue", "status": "awaiting_operator"}),
        ];
        let later_ids = ids(&later);
        assert_eq!(
            newly_seen(&mut seen, later_ids.iter().map(String::as_str)),
            vec!["c2".to_owned()]
        );
        assert!(newly_seen(&mut seen, later_ids.iter().map(String::as_str)).is_empty());
        assert!(delegation_ended(&json!({"status": "failed"})));
        assert!(!delegation_ended(&json!({"status": "running"})));
    }

    #[test]
    fn a_reply_shows_what_it_left_running() {
        use serde_json::json;
        let started = json!({"background": {"state": "started",
            "tasks": [{"id": "t1", "executor": "devin"}]}});
        assert_eq!(
            background_of(&started, &[]),
            Some(Background::Started(vec!["t1 · devin".to_owned()]))
        );
        let promise = json!({"background": {"state": "unstarted", "task_id": "c1"}});
        assert_eq!(
            background_of(&promise, &[]),
            Some(Background::Unstarted {
                id: "c1".to_owned()
            })
        );
        let board = [json!({"id": "c1", "status": "done",
            "detail": {"delegated": {"id": "t2", "executor": "opencode"}}})];
        assert_eq!(
            background_of(&promise, &board),
            Some(Background::Delegated("t2 · opencode".to_owned()))
        );
        let board = [json!({"id": "c1", "status": "cancelled"})];
        assert_eq!(background_of(&promise, &board), Some(Background::Cancelled));
        assert_eq!(background_of(&json!({"background": null}), &[]), None);
        assert_eq!(background_of(&json!({}), &[]), None);
    }

    #[test]
    fn prerequisites_sit_left_of_successors() {
        let a = json!({"id": "a", "created_at": 1, "updated_at": 1, "depends_on": []});
        let b = json!({"id": "b", "created_at": 2, "updated_at": 2, "depends_on": ["a"]});
        let c = json!({"id": "c", "created_at": 3, "updated_at": 3, "depends_on": ["b", "a"]});
        let lone = json!({"id": "z", "created_at": 4, "updated_at": 9, "depends_on": []});
        let tasks = [&a, &b, &c, &lone];
        let (pos, size) = map_layout(&tasks);
        let x = |id: &str| pos.iter().find(|(i, _)| i == id).expect("placed").1.x;
        let y = |id: &str| pos.iter().find(|(i, _)| i == id).expect("placed").1.y;
        assert!(
            x("a") < x("b") && x("b") < x("c"),
            "chain goes left to right"
        );
        assert!(y("z") < y("a"), "most recently updated group is on top");
        assert!(size.x >= x("c") + NODE_W);
    }

    #[test]
    fn cycles_do_not_hang() {
        let a = json!({"id": "a", "depends_on": ["b"]});
        let b = json!({"id": "b", "depends_on": ["a"]});
        let (pos, _) = map_layout(&[&a, &b]);
        assert_eq!(pos.len(), 2);
    }

    #[test]
    fn map_layout_cache_hits_unchanged_graphs_and_invalidates_on_mutation() {
        let a = json!({"id": "a", "status": "in_progress", "created_at": 1,
            "updated_at": 1, "depends_on": []});
        let b = json!({"id": "b", "status": "waiting", "created_at": 2,
            "updated_at": 2, "depends_on": ["a"]});
        let mut cache = MapLayoutCache::new();

        let first = cache.layout(&[&a, &b]).0.to_vec();
        assert_eq!((cache.hits, cache.misses), (0, 1), "first frame computes");

        // An unchanged graph is a hit and returns the very same layout.
        let steady = cache.layout(&[&a, &b]).0.to_vec();
        assert_eq!(
            (cache.hits, cache.misses),
            (1, 1),
            "steady-state frame reuses the cached layout"
        );
        assert_eq!(first, steady);

        // Dropping the edge changes the graph: the next frame recomputes.
        let b_unlinked = json!({"id": "b", "status": "waiting", "created_at": 2,
            "updated_at": 2, "depends_on": []});
        let mutated = cache.layout(&[&a, &b_unlinked]).0.to_vec();
        assert_eq!(
            (cache.hits, cache.misses),
            (1, 2),
            "a mutation invalidates immediately"
        );
        assert_ne!(first, mutated, "the new graph has a different layout");

        // A status-only change is part of the key too.
        let b_done = json!({"id": "b", "status": "done", "created_at": 2,
            "updated_at": 2, "depends_on": ["a"]});
        cache.layout(&[&a, &b_done]);
        assert_eq!((cache.hits, cache.misses), (1, 3));
    }

    #[test]
    fn task_display_title_strips_redundant_prefix_and_collapses_spaces() {
        let t1 = json!({"title": "対話:   起きてる？\n確認テスト"});
        assert_eq!(task_display_title(&t1), "起きてる？ 確認テスト");
        let t2 = json!({"title": "目標: ターン別の応答時間を記録する"});
        assert_eq!(task_display_title(&t2), "ターン別の応答時間を記録する");
        let t3 = json!({"title": "定期ジョブ: obsidian-pull"});
        assert_eq!(task_display_title(&t3), "obsidian-pull");
    }

    #[test]
    fn lane_of_separates_failed_from_done() {
        assert_eq!(lane_of(&json!({"status": "failed"})), "failed");
        assert_eq!(lane_of(&json!({"status": "cancelled"})), "done");
        assert_eq!(lane_of(&json!({"status": "in_progress"})), "in_progress");
    }

    #[test]
    fn is_work_task_filters_routine_dialogue_and_tool_logs() {
        assert!(!is_work_task(&json!({"kind": "dialogue"})));
        assert!(!is_work_task(&json!({"kind": "tool"})));
        assert!(is_work_task(&json!({"kind": "commitment"})));
        assert!(is_work_task(&json!({"kind": "agent"})));
        assert!(is_work_task(&json!({"kind": "job"})));
    }

    #[test]
    fn fmt_relative_age_at_formats_buckets_and_fallback() {
        let now = 2_000_000;
        assert_eq!(fmt_relative_age_at(now - 30, now, None), "たった今");
        assert_eq!(fmt_relative_age_at(now - 180, now, None), "3分前");
        assert_eq!(fmt_relative_age_at(now - 7_200, now, None), "2時間前");
        assert_eq!(fmt_relative_age_at(now - 172_800, now, None), "2日前");
        assert_eq!(
            fmt_relative_age_at(now - 900_000, now, Some("2026-11-06T06:26:53Z")),
            "11/06 06:26"
        );
    }
}

#[cfg(test)]
mod chrome_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mcp_tool_names_map_to_their_server() {
        assert_eq!(tool_server_of("mcp__fio__read_file"), Some("fio"));
        assert_eq!(
            tool_server_of("mcp__chrome_web__navigate"),
            Some("chrome_web")
        );
        assert_eq!(tool_server_of("read_file"), None);
        // A truncated name has no server part to group under.
        assert_eq!(tool_server_of("mcp__broken"), None);
        assert_eq!(tool_server_of("mcp____x"), None);
    }

    #[test]
    fn health_summary_is_all_clear_or_names_the_failing_part() {
        let healthy = json!({
            "node": {"node": "agent-laptop", "role": "resident"},
            "node_state": {"status": "running"},
            "peers": {"node-b": {"healthy": true}},
            "nas": {"configured": true, "probe": {"healthy": true}},
            "routing": {"active_primary": "hai", "tiers": {"hai": {"healthy": true}}},
            "mcp": [
                {"name": "fio", "state": "running"},
                {"name": "fs", "state": "running"}
            ],
            "cognition": {"state": "idle"}
        });
        let summary = health_summary(&healthy);
        assert!(summary.ok);
        assert_eq!(summary.text, "正常 (MCP 2/2)");
        assert!(summary.detail.contains("ノード: agent-laptop"));
        assert!(summary.detail.contains("MCP: 2/2 稼働"));

        let degraded = json!({
            "node": {"node": "agent-laptop"},
            "node_state": {"status": "running"},
            "peers": {},
            "nas": {"configured": false},
            "routing": {"active_primary": "hai", "tiers": {"hai": {"healthy": true}}},
            "mcp": [
                {"name": "fio", "state": "running"},
                {"name": "fs", "state": "failed"}
            ],
            "cognition": {"state": "idle"}
        });
        let summary = health_summary(&degraded);
        assert!(!summary.ok);
        assert_eq!(summary.text, "MCP 1件異常");
        assert!(summary.detail.contains("異常: fs"));
        assert!(summary.detail.contains("NAS: 未設定"));
    }

    #[test]
    fn provider_capacity_note_folds_load_waiters_and_cooldowns() {
        assert_eq!(provider_capacity_note(&json!({})), "容量情報なし");
        let routing = json!({
            "provider_capacity": {
                "gpu": {"in_flight": 0, "waiting": 2, "cooldown_remaining_ms": 1500},
                "hai": {"in_flight": 1, "waiting": 0, "cooldown_remaining_ms": 0}
            }
        });
        assert_eq!(
            provider_capacity_note(&routing),
            "gpu 実行0·待2·冷却1s · hai 1"
        );
    }

    #[test]
    fn interoception_summary_names_the_regulator_state() {
        assert_eq!(interoception_summary(None).0, "—");
        let stable = json!({
            "snapshot": {"compute_pressure": 0.1, "budget_headroom": 0.9},
            "sleep_pressure_high": false,
            "degrade_to_reflex": false,
            "salience_threshold": 0.5
        });
        let (label, _, note) = interoception_summary(Some(&stable));
        assert_eq!(label, "安定");
        assert!(note.contains("計算圧 0.10"));
        assert!(note.contains("予算余力 0.90"));

        let reflex = json!({
            "snapshot": {},
            "sleep_pressure_high": false,
            "degrade_to_reflex": true,
            "salience_threshold": 0.5
        });
        assert_eq!(interoception_summary(Some(&reflex)).0, "反射モード");
    }

    #[test]
    fn tool_helpers_extract_short_name_policy_and_clean_description() {
        assert_eq!(tool_short_name("mcp__rustxng__search"), "search");
        assert_eq!(tool_short_name("self_inspect"), "self_inspect");

        assert_eq!(
            tool_policy_kind("self_inspect", "Inspect and edit"),
            ToolPolicyKind::Identity
        );
        assert_eq!(
            tool_policy_kind(
                "mcp__fio__shell_operation",
                "[MCP fio] [要判定: ...] Linux操作"
            ),
            ToolPolicyKind::Judge
        );
        assert_eq!(
            tool_policy_kind("mcp__obsidian__write", "[要承認] 書き込み"),
            ToolPolicyKind::Approval
        );
        assert_eq!(
            tool_policy_kind("mcp__rustxng__search", "[MCP rustxng] Web search"),
            ToolPolicyKind::Direct
        );

        assert_eq!(
            clean_tool_description(
                "[MCP fio] [要判定: 判定モデル] Linux操作\n[Operator note] memo"
            ),
            "Linux操作"
        );
    }

    #[test]
    fn transport_badge_and_session_tool_usage_classify_correctly() {
        assert_eq!(transport_badge("https://mio.furinlab.com").0, "CF");
        assert_eq!(transport_badge("http://192.168.40.220:7860").0, "LAN");
        assert_eq!(transport_badge("http://100.82.214.69:7860").0, "Tailnet");
        assert_eq!(transport_badge("http://127.0.0.1:7860").0, "Local");

        let entries = vec![Entry::Assistant {
            text: "ok".to_owned(),
            meta: Some(json!({
                "tool_calls": [
                    {"name": "mcp__rustxng__search", "ok": true, "latency_ms": 200},
                    {"name": "mcp__rustxng__search", "ok": false, "latency_ms": 400},
                    {"name": "library_rag_search", "ok": true, "latency_ms": 120}
                ]
            })),
        }];
        let stats = collect_session_tool_usage(&entries);
        assert_eq!(stats["mcp__rustxng__search"].calls, 2);
        assert_eq!(stats["mcp__rustxng__search"].failures, 1);
        assert_eq!(stats["mcp__rustxng__search"].total_ms, 600);
        assert_eq!(stats["library_rag_search"].calls, 1);
    }
}
