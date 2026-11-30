//! Coding (project) mode: a Codex-style surface over the resident's task
//! plane (`/v1/agents`).
//!
//! * a **project** is a task-plane workspace;
//! * a **thread** is a delegated task plus the tasks that continue it
//!   (`detail.continues`);
//! * sending in a new thread is `delegate`, a follow-up is `continue`, and a
//!   write thread's isolated branch is merged or dropped with `apply` /
//!   `discard`.
//!
//! Nothing here adds wire surface: the panel document already polled for the
//! "外部エージェント" view is the only data source, so the two views can never
//! disagree. The full text of a prompt is only known for threads started from
//! this window; older turns fall back to the (clipped) task title.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Stroke};
use kamimusuhi_resident::remote::RemoteCommand;
use serde_json::{Value, json};

use crate::palette as pal;
use crate::remote_app::{chip, fmt_relative_age_at, now_unix_secs};
use crate::task_panel::{
    clip, executor_state, fmt_duration, fmt_usage, fmt_usd, is_active, review_label, status_color,
    status_label, text_or_dash,
};
use crate::ui_helpers::{fmt_ts_compact, render_markdown};

/// The task plane's limit for an objective / follow-up instruction.
const OBJECTIVE_CHARS: usize = 8_000;
/// Reading width of the transcript and the composer.
const COLUMN_W: f32 = 860.0;
/// Prefix the remote worker puts on a failed `/v1/agents` call.
const AGENT_ERROR_PREFIX: &str = "外部エージェント操作に失敗しました";
/// The client gives a task-plane call 60 s; after that no reply will come.
const REPLY_TIMEOUT: Duration = Duration::from_secs(75);
/// How long a just-created thread may be missing from the panel.
const FRESH_GRACE: Duration = Duration::from_secs(45);

/// `(wire value, label, what it allows)`.
const PERMISSIONS: [(&str, &str, &str); 3] = [
    (
        "read_only",
        "読み取り専用",
        "読む・探す・分析するだけ。ファイルは変更しません",
    ),
    (
        "workspace_write",
        "書き込み（隔離）",
        "専用の git worktree とブランチで編集・実行します。「反映」するまで workspace 本体は変わりません",
    ),
    (
        "autonomous_workspace",
        "フルオート",
        "ハーネスが許す操作を確認なしで実行します（--yolo 相当）。作業は隔離 worktree 内です",
    ),
];

const KINDS: [(&str, &str); 6] = [
    ("coding", "実装"),
    ("debug", "デバッグ"),
    ("review", "レビュー"),
    ("research", "調査"),
    ("planning", "設計"),
    ("general", "汎用"),
];

const SUGGESTIONS: [(&str, &str, &str); 4] = [
    (
        "このリポジトリの構成と主要なモジュールを説明して",
        "research",
        "read_only",
    ),
    (
        "失敗しているテストを見つけて原因を直して",
        "debug",
        "workspace_write",
    ),
    (
        "直近のコミットをレビューして問題点を挙げて",
        "review",
        "read_only",
    ),
    (
        "TODO / FIXME を洗い出して優先度順に整理して",
        "planning",
        "read_only",
    ),
];

/// Which harness / model runs a new thread.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// The task plane's own routing.
    Auto,
    /// A harness with its default model.
    Executor(String),
    /// A catalog reference (`executor:model`).
    Model(String),
}

/// A request sent to the task plane whose reply has not arrived.
struct Pending {
    prompt: String,
    /// The thread it continues; `None` starts a new thread.
    root: Option<String>,
    since: Instant,
}

/// A delegated task and the tasks continuing it, oldest first.
struct Thread<'a> {
    root: &'a str,
    turns: Vec<&'a Value>,
}

impl<'a> Thread<'a> {
    fn first(&self) -> &'a Value {
        self.turns[0]
    }

    fn last(&self) -> &'a Value {
        self.turns[self.turns.len() - 1]
    }

    fn workspace(&self) -> &'a str {
        self.first()["detail"]["workspace"].as_str().unwrap_or("")
    }

    fn is_running(&self) -> bool {
        self.turns.iter().any(|t| is_active(t))
    }

    fn sort_key(&self) -> u64 {
        self.last()["created_at"].as_u64().unwrap_or(0)
    }

    /// The merge commit, once the thread's branch was applied.
    fn applied(&self) -> Option<&'a str> {
        self.turns
            .iter()
            .rev()
            .find_map(|t| t["detail"]["applied"].as_str())
    }

    fn discarded(&self) -> bool {
        self.turns
            .iter()
            .any(|t| t["detail"]["discarded"].as_bool() == Some(true))
    }

    /// The latest turn that carries the thread's worktree and branch.
    fn worktree_turn(&self) -> Option<&'a Value> {
        self.turns
            .iter()
            .rev()
            .find(|t| t["detail"]["worktree"].is_string() && t["detail"]["branch"].is_string())
            .copied()
    }

    /// Finished work sitting on its branch, neither merged nor dropped.
    fn has_open_changes(&self) -> bool {
        !self.is_running()
            && self.applied().is_none()
            && !self.discarded()
            && self.worktree_turn().is_some_and(|t| changed_files(t) > 0)
    }
}

/// Groups delegated tasks into threads, most recently active first.
/// Evaluation runs are graded elsewhere and are not conversations.
fn build_threads(tasks: &[Value]) -> Vec<Thread<'_>> {
    let tasks: Vec<&Value> = tasks
        .iter()
        .filter(|t| t["detail"]["eval"].is_null())
        .collect();
    let parent: HashMap<&str, &str> = tasks
        .iter()
        .filter_map(|t| Some((t["id"].as_str()?, t["detail"]["continues"].as_str()?)))
        .collect();
    let known: HashSet<&str> = tasks.iter().filter_map(|t| t["id"].as_str()).collect();
    let mut by_root: HashMap<&str, Vec<&Value>> = HashMap::new();
    for t in &tasks {
        let Some(id) = t["id"].as_str() else {
            continue;
        };
        let mut root = id;
        let mut seen = vec![id];
        while let Some(p) = parent.get(root).filter(|p| known.contains(*p)) {
            // A (malformed) cycle: every member agrees on its smallest id.
            if let Some(at) = seen.iter().position(|s| s == p) {
                root = seen[at..].iter().copied().min().unwrap_or(root);
                break;
            }
            root = p;
            seen.push(p);
        }
        by_root.entry(root).or_default().push(t);
    }
    let mut threads: Vec<Thread<'_>> = by_root
        .into_iter()
        .map(|(root, mut turns)| {
            turns.sort_by_key(|t| {
                (
                    t["created_at"].as_u64().unwrap_or(0),
                    t["id"].as_str().unwrap_or("").to_owned(),
                )
            });
            Thread { root, turns }
        })
        .collect();
    threads.sort_by(|a, b| b.sort_key().cmp(&a.sort_key()).then(b.root.cmp(a.root)));
    threads
}

/// The task plane titles a task "委譲: <objective>" / "継続: <instruction>".
fn strip_title(title: &str) -> &str {
    title
        .strip_prefix("委譲: ")
        .or_else(|| title.strip_prefix("継続: "))
        .unwrap_or(title)
}

fn changed_files(t: &Value) -> usize {
    t["result"]["files_changed"].as_array().map_or(0, Vec::len)
}

/// `(insertions, deletions)` from the summary line of `git diff --stat`.
fn diff_totals(stat: &str) -> Option<(u64, u64)> {
    let summary = stat.lines().rev().find(|l| l.contains("changed"))?;
    let count = |word: &str| {
        summary
            .split(',')
            .find(|part| part.contains(word))
            .and_then(|part| part.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
    };
    Some((count("insertion"), count("deletion")))
}

/// The server's `error` text out of "…: HTTP 400: {"error":"…"}".
fn pretty_error(message: &str) -> String {
    let body = message
        .strip_prefix(AGENT_ERROR_PREFIX)
        .map_or(message, |rest| rest.trim_start_matches([':', ' ']));
    body.find('{')
        .and_then(|at| serde_json::from_str::<Value>(&body[at..]).ok())
        .and_then(|v| v["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| body.to_owned())
}

/// Why a finished thread cannot take a follow-up in the same session.
fn continue_block(thread: &Thread<'_>, executors: &[Value]) -> Option<&'static str> {
    let last = thread.last();
    if thread.worktree_turn().is_some() {
        if thread.applied().is_some() {
            return Some("変更を workspace に反映済みのため、続きは新しいスレッドになります");
        }
        if thread.discarded() {
            return Some("変更を破棄済みのため、続きは新しいスレッドになります");
        }
    }
    let session = last["result"]["session_id"]
        .as_str()
        .or_else(|| last["detail"]["external_session_id"].as_str())
        .unwrap_or("");
    if session.is_empty() {
        return Some("外部セッションが残っていないため、続きは新しいスレッドになります");
    }
    let name = last["detail"]["executor"].as_str().unwrap_or("");
    match executors.iter().find(|e| e["name"] == name) {
        None => Some("この実行者は設定から外れているため、続きは新しいスレッドになります"),
        Some(e) if e["can_resume"].as_bool() == Some(false) => {
            Some("この実行者はセッションを継続できないため、続きは新しいスレッドになります")
        }
        Some(_) => None,
    }
}

fn permission_label(value: &str) -> &str {
    PERMISSIONS
        .iter()
        .find(|(v, _, _)| *v == value)
        .map_or(value, |(_, label, _)| label)
}

fn permission_color(value: &str) -> Color32 {
    match value {
        "read_only" => pal::muted(),
        "autonomous_workspace" => pal::amber(),
        _ => pal::green(),
    }
}

fn lines_of(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// What the composer does with the text.
enum Compose<'a> {
    /// No thread selected: `delegate`.
    New,
    /// Follow-up in the selected thread: `continue` on its last task.
    Continue(&'a Value),
    /// The thread is working; `Some` is the task that can be cancelled.
    Running(Option<&'a Value>),
    /// The thread cannot be continued; sending starts a new one.
    Fork(&'static str),
}

enum Outgoing {
    Send(String),
    Cancel(String),
}

/// What a click in the transcript asks for.
enum Act {
    Cancel(String),
    Feedback(String, &'static str),
    /// Ask before merging (`true`) or dropping (`false`) a branch.
    AskMerge(String, bool),
    Merge(String, bool),
    DismissConfirm,
    Toast(String),
}

pub(crate) struct CodingPanel {
    /// Selected project (task-plane workspace).
    project: Option<String>,
    /// Selected thread (root task id); `None` is the new-thread composer.
    thread: Option<String>,
    /// A thread just created here that the panel may not list yet.
    fresh: Option<(String, Instant)>,
    draft: String,
    criteria: String,
    constraints: String,
    show_advanced: bool,
    permissions: &'static str,
    kind: &'static str,
    target: Target,
    model_filter: String,
    /// Last `models` reply; `None` until fetched.
    models: Option<Value>,
    models_requested: Option<Instant>,
    pending: Option<Pending>,
    /// A branch merge / drop in flight: `(task id, sent at)`.
    merging: Option<(String, Instant)>,
    /// Branch action waiting for a second click: `(task id, apply)`.
    confirm: Option<(String, bool)>,
    /// Full prompts typed in this window, by task id.
    prompts: HashMap<String, String>,
    error: Option<String>,
    toast: Option<String>,
    thread_filter: String,
    collapsed: HashSet<String>,
    focus_input: bool,
    scroll_bottom: bool,
}

impl Default for CodingPanel {
    fn default() -> Self {
        Self {
            project: None,
            thread: None,
            fresh: None,
            draft: String::new(),
            criteria: String::new(),
            constraints: String::new(),
            show_advanced: false,
            permissions: "workspace_write",
            kind: "coding",
            target: Target::Auto,
            model_filter: String::new(),
            models: None,
            models_requested: None,
            pending: None,
            merging: None,
            confirm: None,
            prompts: HashMap::new(),
            error: None,
            toast: None,
            thread_filter: String::new(),
            collapsed: HashSet::new(),
            focus_input: true,
            scroll_bottom: false,
        }
    }
}

impl CodingPanel {
    /// Start composing a new thread, optionally in `project`.
    pub(crate) fn new_thread(&mut self, project: Option<String>) {
        if project.is_some() {
            self.project = project;
        }
        self.thread = None;
        self.fresh = None;
        self.confirm = None;
        self.error = None;
        self.focus_input = true;
    }

    pub(crate) fn focus(&mut self) {
        self.focus_input = true;
    }

    /// Esc: drop a pending confirmation, else leave the thread. Returns
    /// whether anything was dismissed.
    pub(crate) fn dismiss(&mut self) -> bool {
        if self.confirm.take().is_some() {
            return true;
        }
        if !self.thread_filter.is_empty() {
            self.thread_filter.clear();
            return true;
        }
        false
    }

    /// The connection was replaced: in-flight requests will never answer.
    pub(crate) fn reset_connection(&mut self) {
        if let Some(p) = self.pending.take()
            && self.draft.trim().is_empty()
        {
            self.draft = p.prompt;
        }
        self.merging = None;
        self.models = None;
        self.models_requested = None;
    }

    /// Threads that finished with changes still waiting on their branch
    /// (for the mode switch badge).
    pub(crate) fn open_changes(panel: Option<&Value>) -> usize {
        let tasks = panel
            .and_then(|p| p["tasks"].as_array())
            .map_or(&[][..], Vec::as_slice);
        build_threads(tasks)
            .iter()
            .filter(|t| t.has_open_changes())
            .count()
    }

    /// A `/v1/agents` reply. Returns true when it answered a request made
    /// here and nobody else needs to show it.
    pub(crate) fn on_reply(&mut self, reply: &Value) -> bool {
        if reply["models"].is_array() && reply["executors"].is_array() {
            self.models = Some(reply.clone());
            return true;
        }
        if let Some(id) = reply["task_id"].as_str() {
            if reply["status"] == "waiting"
                && let Some(p) = self.pending.take()
            {
                self.prompts.insert(id.to_owned(), p.prompt);
                if p.root.is_none() {
                    self.thread = Some(id.to_owned());
                    self.fresh = Some((id.to_owned(), Instant::now()));
                }
                self.scroll_bottom = true;
                self.error = None;
                if let Some(w) = reply["warnings"].as_array().filter(|w| !w.is_empty()) {
                    self.toast = Some(w.iter().map(text_or_dash).collect::<Vec<_>>().join(" / "));
                }
                return true;
            }
            if reply.get("merged").is_some() && self.merging.as_ref().is_some_and(|(m, _)| m == id)
            {
                self.merging = None;
                self.toast = Some(if reply["merged"].is_string() {
                    "workspace に反映しました".to_owned()
                } else {
                    "変更を破棄しました".to_owned()
                });
            }
        }
        false
    }

    /// An error event from the remote worker. Returns true when it failed
    /// a request made here, which is then reported in this view.
    pub(crate) fn on_error(&mut self, message: &str) -> bool {
        if !message.starts_with(AGENT_ERROR_PREFIX)
            || (self.pending.is_none() && self.merging.is_none())
        {
            return false;
        }
        if let Some(p) = self.pending.take()
            && self.draft.trim().is_empty()
        {
            self.draft = p.prompt;
        }
        self.merging = None;
        self.error = Some(pretty_error(message));
        true
    }

    fn expire(&mut self) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.since.elapsed() > REPLY_TIMEOUT)
        {
            if let Some(p) = self.pending.take()
                && self.draft.trim().is_empty()
            {
                self.draft = p.prompt;
            }
            self.error =
                Some("応答がありません。接続を確認してもう一度送信してください".to_owned());
        }
        if self
            .merging
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > REPLY_TIMEOUT)
        {
            self.merging = None;
        }
    }

    fn ensure_models(&mut self, commands: &Sender<RemoteCommand>, connected: bool) {
        if !connected {
            return;
        }
        let recently = self
            .models_requested
            .is_some_and(|at| at.elapsed() < Duration::from_secs(15));
        let wanted = match &self.models {
            None => true,
            Some(m) => m["discovery_pending"].as_bool() == Some(true),
        };
        if wanted && !recently {
            self.models_requested = Some(Instant::now());
            let _ = commands.send(RemoteCommand::Agents(
                json!({"action": "models", "limit": 200}),
            ));
        }
    }

    fn prompt_of(&self, t: &Value) -> String {
        t["id"]
            .as_str()
            .and_then(|id| self.prompts.get(id))
            .cloned()
            .unwrap_or_else(|| strip_title(t["title"].as_str().unwrap_or("")).to_owned())
    }

    // ── sidebar ─────────────────────────────────────────────────────────

    /// Projects and their threads, for the window's left panel.
    pub(crate) fn sidebar(&mut self, ui: &mut egui::Ui, panel: Option<&Value>, compact: bool) {
        let tasks = panel
            .and_then(|p| p["tasks"].as_array())
            .map_or(&[][..], Vec::as_slice);
        let threads = build_threads(tasks);
        let now = now_unix_secs();
        if compact {
            ui.vertical_centered(|ui| {
                if ui
                    .button("＋")
                    .on_hover_text("新しいスレッド (⌘N)")
                    .clicked()
                {
                    self.new_thread(None);
                }
            });
            ui.add_space(4.0);
            for th in threads.iter().take(14) {
                let last = th.last();
                let title = self.prompt_of(th.first());
                let selected = self.thread.as_deref() == Some(th.root);
                let (rect, resp) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 24.0),
                    egui::Sense::click(),
                );
                if selected || resp.hovered() {
                    ui.painter().rect_filled(rect, 6.0, pal::hover());
                }
                ui.painter().circle_filled(
                    rect.center(),
                    if selected { 5.0 } else { 4.0 },
                    status_color(last["status"].as_str().unwrap_or("")),
                );
                if resp
                    .on_hover_text(format!("{} · {}", th.workspace(), clip(&title, 60)))
                    .clicked()
                {
                    self.select(th);
                }
            }
            return;
        }

        if ui
            .add_sized(
                [ui.available_width(), 30.0],
                egui::Button::new(RichText::new("＋  新しいスレッド").color(pal::text()))
                    .fill(pal::panel_raised())
                    .stroke(Stroke::new(1.0, pal::border())),
            )
            .on_hover_text("⌘N")
            .clicked()
        {
            self.new_thread(None);
        }
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.thread_filter)
                .hint_text("🔍 スレッドを絞り込み…")
                .desired_width(f32::INFINITY),
        );
        ui.add_space(8.0);
        ui.label(
            RichText::new("プロジェクト")
                .small()
                .strong()
                .color(pal::muted()),
        );
        ui.add_space(2.0);

        let mut projects: Vec<(String, String)> =
            panel.map_or_else(Vec::new, |p| workspaces_of(&p["health"]));
        for th in &threads {
            let ws = th.workspace();
            if !ws.is_empty() && !projects.iter().any(|(n, _)| n == ws) {
                projects.push((ws.to_owned(), String::new()));
            }
        }
        let needle = self.thread_filter.trim().to_lowercase();
        let mut select: Option<&Thread<'_>> = None;
        let mut start_in: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("coding-projects")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if panel.is_none() {
                    ui.label(RichText::new("読み込み中…").small().color(pal::muted()));
                } else if projects.is_empty() {
                    ui.label(
                        RichText::new("workspace が設定されていません")
                            .small()
                            .color(pal::muted()),
                    );
                }
                for (name, description) in &projects {
                    let mine: Vec<&Thread<'_>> = threads
                        .iter()
                        .filter(|t| t.workspace() == name)
                        .filter(|t| {
                            needle.is_empty()
                                || t.turns.iter().any(|turn| {
                                    self.prompt_of(turn).to_lowercase().contains(&needle)
                                        || turn["id"]
                                            .as_str()
                                            .is_some_and(|id| id.to_lowercase().contains(&needle))
                                })
                        })
                        .collect();
                    let open = !self.collapsed.contains(name);
                    let current =
                        self.project.as_deref() == Some(name.as_str()) && self.thread.is_none();
                    let (toggle, add) =
                        project_row(ui, name, description, mine.len(), open, current);
                    if toggle {
                        if open {
                            self.collapsed.insert(name.clone());
                        } else {
                            self.collapsed.remove(name);
                        }
                    }
                    if add {
                        start_in = Some(name.clone());
                    }
                    if open {
                        if mine.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(26.0);
                                ui.label(
                                    RichText::new(if needle.is_empty() {
                                        "スレッドはまだありません"
                                    } else {
                                        "一致するスレッドはありません"
                                    })
                                    .small()
                                    .color(pal::muted()),
                                );
                            });
                        }
                        for th in mine {
                            let last = th.last();
                            let title = self.prompt_of(th.first());
                            let age = fmt_relative_age_at(
                                last["updated_at"]
                                    .as_u64()
                                    .or_else(|| last["created_at"].as_u64())
                                    .unwrap_or(0),
                                now,
                                None,
                            );
                            let resp = thread_row(
                                ui,
                                &title,
                                status_color(last["status"].as_str().unwrap_or("")),
                                age.trim_end_matches('前'),
                                self.thread.as_deref() == Some(th.root),
                                th.has_open_changes(),
                                th.is_running(),
                            );
                            if resp
                                .on_hover_text(format!(
                                    "{} · {} ターン · {}",
                                    status_label(last["status"].as_str().unwrap_or("")),
                                    th.turns.len(),
                                    text_or_dash(&last["detail"]["executor"]),
                                ))
                                .clicked()
                            {
                                select = Some(th);
                            }
                        }
                    }
                    ui.add_space(4.0);
                }
            });
        if let Some(th) = select {
            self.select(th);
        }
        if let Some(project) = start_in {
            self.new_thread(Some(project));
        }
    }

    fn select(&mut self, thread: &Thread<'_>) {
        self.thread = Some(thread.root.to_owned());
        self.fresh = None;
        self.confirm = None;
        self.error = None;
        self.scroll_bottom = true;
        self.focus_input = true;
        if !thread.workspace().is_empty() {
            self.project = Some(thread.workspace().to_owned());
        }
    }

    // ── main view ───────────────────────────────────────────────────────

    /// The thread (or the new-thread composer). Returns a toast message.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        panel: Option<&Value>,
        absent: bool,
        commands: &Sender<RemoteCommand>,
        connected: bool,
        send_on_enter: bool,
    ) -> Option<String> {
        self.expire();
        if absent {
            notice(
                ui,
                "この node には Task Plane がありません",
                "Coding モードは外部エージェントの実行基盤（task plane）を持つ node、またはその peer に接続しているときに使えます。",
            );
            return self.toast.take();
        }
        let Some(panel) = panel else {
            notice(
                ui,
                if connected {
                    "読み込み中…"
                } else {
                    "未接続"
                },
                if connected {
                    ""
                } else {
                    "常駐個体に接続すると、プロジェクトとスレッドが表示されます (⌘R)。"
                },
            );
            return self.toast.take();
        };
        self.ensure_models(commands, connected);

        let health = &panel["health"];
        let workspaces = workspaces_of(health);
        let executors = health["executors"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let tasks = panel["tasks"].as_array().map_or(&[][..], Vec::as_slice);
        let threads = build_threads(tasks);

        let root = self.thread.clone();
        let selected = root
            .as_deref()
            .and_then(|r| threads.iter().find(|t| t.root == r));
        // A thread created a moment ago may not be in the panel yet.
        let starting = selected.is_none()
            && self
                .fresh
                .as_ref()
                .is_some_and(|(id, at)| root.as_deref() == Some(id) && at.elapsed() < FRESH_GRACE);
        if selected.is_some() {
            self.fresh = None;
        } else if root.is_some() && !starting {
            self.thread = None;
            self.fresh = None;
        }
        match selected {
            Some(th) if !th.workspace().is_empty() => {
                if self.project.as_deref() != Some(th.workspace()) {
                    self.project = Some(th.workspace().to_owned());
                }
            }
            _ => {
                let valid = self
                    .project
                    .as_ref()
                    .is_some_and(|p| workspaces.iter().any(|(n, _)| n == p));
                if !valid {
                    self.project = threads
                        .first()
                        .map(|t| t.workspace().to_owned())
                        .filter(|w| workspaces.iter().any(|(n, _)| n == w))
                        .or_else(|| workspaces.first().map(|(n, _)| n.clone()));
                }
            }
        }

        let compose = match selected {
            None if starting => Compose::Running(None),
            None => Compose::New,
            Some(th) if th.is_running() => {
                Compose::Running(th.turns.iter().rev().find(|t| is_active(t)).copied())
            }
            Some(th) => match continue_block(th, executors) {
                None => Compose::Continue(th.last()),
                Some(reason) => Compose::Fork(reason),
            },
        };

        let mut acts: Vec<Act> = Vec::new();
        let outgoing = egui::TopBottomPanel::bottom("coding-composer")
            .frame(
                egui::Frame::new()
                    .fill(pal::bg())
                    .inner_margin(egui::Margin {
                        left: 0,
                        right: 0,
                        top: 8,
                        bottom: 0,
                    }),
            )
            .show_separator_line(false)
            .show_inside(ui, |ui| {
                column(ui, |ui| {
                    self.composer(
                        ui,
                        ctx,
                        &compose,
                        &workspaces,
                        executors,
                        connected,
                        send_on_enter,
                    )
                })
            })
            .inner;

        match selected {
            Some(th) => {
                self.thread_header(ui, th, &mut acts);
                ui.add_space(6.0);
                let scroll_bottom = std::mem::take(&mut self.scroll_bottom);
                let now = now_unix_secs();
                egui::ScrollArea::vertical()
                    .id_salt(("coding-thread", th.root))
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        column(ui, |ui| {
                            let last_idx = th.turns.len() - 1;
                            for (idx, t) in th.turns.iter().enumerate() {
                                let prompt = self.prompt_of(t);
                                turn_view(ui, t, &prompt, idx == last_idx, now, &mut acts);
                                ui.add_space(10.0);
                            }
                            let merging = self.merging.as_ref().is_some_and(|(id, _)| {
                                th.turns.iter().any(|t| t["id"] == id.as_str())
                            });
                            let confirm = self.confirm.as_ref().and_then(|(id, apply)| {
                                th.turns
                                    .iter()
                                    .any(|t| t["id"] == id.as_str())
                                    .then_some(*apply)
                            });
                            change_bar(ui, th, confirm, merging, &mut acts);
                            if let Some(p) = self
                                .pending
                                .as_ref()
                                .filter(|p| p.root.as_deref() == Some(th.root))
                            {
                                prompt_bubble(ui, &p.prompt, "あなた", None);
                                ui.add_space(6.0);
                                working_line(ui, "送信しています…");
                            }
                            ui.add_space(8.0);
                            if scroll_bottom {
                                let (_, end) =
                                    ui.allocate_space(egui::vec2(ui.available_width(), 1.0));
                                ui.scroll_to_rect(end, Some(egui::Align::BOTTOM));
                            }
                        });
                    });
            }
            None if starting => {
                egui::ScrollArea::vertical()
                    .id_salt("coding-starting")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        column(ui, |ui| {
                            ui.add_space(12.0);
                            let prompt = root
                                .as_deref()
                                .and_then(|id| self.prompts.get(id))
                                .cloned()
                                .unwrap_or_default();
                            prompt_bubble(ui, &prompt, "あなた", None);
                            ui.add_space(8.0);
                            working_line(ui, "スレッドを開始しています…");
                        });
                    });
            }
            None => {
                // Measured outside the scroll area, whose own height is unbounded.
                let top = (ui.available_height() * 0.14).clamp(12.0, 96.0);
                egui::ScrollArea::vertical()
                    .id_salt("coding-hero")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        column(ui, |ui| self.hero(ui, top, health, &workspaces));
                    });
            }
        }

        match outgoing {
            Some(Outgoing::Send(text)) => self.send(commands, &compose, selected, text),
            Some(Outgoing::Cancel(id)) => acts.push(Act::Cancel(id)),
            None => {}
        }
        for act in acts {
            let body = match act {
                Act::Cancel(id) => Some(json!({"action": "cancel", "id": id})),
                Act::Feedback(id, verdict) => {
                    Some(json!({"action": "feedback", "id": id, "verdict": verdict}))
                }
                Act::AskMerge(id, apply) => {
                    self.confirm = Some((id, apply));
                    None
                }
                Act::Merge(id, apply) => {
                    self.confirm = None;
                    self.error = None;
                    self.merging = Some((id.clone(), Instant::now()));
                    Some(json!({"action": if apply { "apply" } else { "discard" }, "id": id}))
                }
                Act::DismissConfirm => {
                    self.confirm = None;
                    None
                }
                Act::Toast(message) => {
                    self.toast = Some(message);
                    None
                }
            };
            if let Some(body) = body
                && commands.send(RemoteCommand::Agents(body)).is_err()
            {
                self.merging = None;
                self.error = Some("通信ワーカーが停止しています。".to_owned());
            }
        }
        self.toast.take()
    }

    fn send(
        &mut self,
        commands: &Sender<RemoteCommand>,
        compose: &Compose<'_>,
        thread: Option<&Thread<'_>>,
        text: String,
    ) {
        let (body, root) = match compose {
            Compose::Continue(last) => (
                json!({"action": "continue", "id": last["id"], "instruction": text}),
                thread.map(|t| t.root.to_owned()),
            ),
            Compose::New | Compose::Fork(_) => {
                let Some(project) = self.project.clone() else {
                    self.error = Some("プロジェクトを選択してください".to_owned());
                    return;
                };
                let mut body = json!({
                    "action": "delegate",
                    "objective": text,
                    "workspace": project,
                    "kind": self.kind,
                    "permissions": self.permissions,
                });
                match &self.target {
                    Target::Auto => {}
                    Target::Executor(name) => body["executor"] = json!(name),
                    Target::Model(reference) => body["model"] = json!(reference),
                }
                let criteria = lines_of(&self.criteria);
                if !criteria.is_empty() {
                    body["success_criteria"] = json!(criteria);
                }
                let constraints = lines_of(&self.constraints);
                if !constraints.is_empty() {
                    body["constraints"] = json!(constraints);
                }
                (body, None)
            }
            Compose::Running(_) => return,
        };
        if commands.send(RemoteCommand::Agents(body)).is_err() {
            self.error = Some("通信ワーカーが停止しています。".to_owned());
            return;
        }
        self.pending = Some(Pending {
            prompt: text,
            root,
            since: Instant::now(),
        });
        self.draft.clear();
        self.error = None;
        self.scroll_bottom = true;
        self.focus_input = true;
    }

    fn thread_header(&self, ui: &mut egui::Ui, th: &Thread<'_>, acts: &mut Vec<Act>) {
        let first = th.first();
        let last = th.last();
        let status = last["status"].as_str().unwrap_or("");
        ui.horizontal(|ui| {
            chip(ui, th.workspace(), pal::blue());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(active) = th.turns.iter().rev().find(|t| is_active(t))
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new("■ 停止").small().color(pal::on_accent()),
                            )
                            .fill(pal::red()),
                        )
                        .on_hover_text("実行中のタスクを取り消します")
                        .clicked()
                {
                    acts.push(Act::Cancel(active["id"].as_str().unwrap_or("").to_owned()));
                }
                chip(ui, status_label(status), status_color(status));
                let permissions = first["detail"]["permissions"].as_str().unwrap_or("");
                if !permissions.is_empty() {
                    chip(
                        ui,
                        permission_label(permissions),
                        permission_color(permissions),
                    );
                }
                ui.label(
                    RichText::new(format!("{} ターン", th.turns.len()))
                        .small()
                        .color(pal::muted()),
                );
                // Whatever is left belongs to the title.
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(clip(&one_line(&self.prompt_of(first)), 120))
                                .strong()
                                .size(15.5)
                                .color(pal::text()),
                        )
                        .truncate(),
                    );
                });
            });
        });
    }

    fn hero(
        &mut self,
        ui: &mut egui::Ui,
        top: f32,
        health: &Value,
        workspaces: &[(String, String)],
    ) {
        ui.add_space(top);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("</>").monospace().size(26.0).color(pal::blue()));
            ui.add_space(6.0);
            let title = match &self.project {
                Some(p) => format!("{p} で何を進めますか？"),
                None => "何を進めますか？".to_owned(),
            };
            ui.label(RichText::new(title).size(22.0).color(pal::text()));
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "外部エージェントがプロジェクトの隔離 worktree で作業します。結果と差分を確認してから workspace に反映できます。",
                )
                .color(pal::muted()),
            );
            ui.add_space(4.0);
            let executors = health["executors"].as_array().map_or(&[][..], Vec::as_slice);
            let ok = executors.iter().filter(|e| executor_state(e).0 == "OK").count();
            ui.label(
                RichText::new(format!(
                    "実行者 {ok}/{} OK · 実行中 {}/{} · 経路 {}",
                    executors.len(),
                    text_or_dash(&health["running"]),
                    text_or_dash(&health["max_concurrent"]),
                    text_or_dash(&health["routing_mode"]),
                ))
                .small()
                .color(if ok == 0 { pal::amber() } else { pal::muted() }),
            );
            if let Some(e) = health["config_error"].as_str().filter(|e| !e.is_empty()) {
                ui.label(RichText::new(format!("設定エラー: {e}")).small().color(pal::red()));
            }
            if workspaces.is_empty() {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("task plane に workspace が設定されていないため、スレッドを開始できません。")
                        .color(pal::amber()),
                );
                return;
            }
            ui.add_space(18.0);
            ui.label(RichText::new("例から始める").small().color(pal::muted()));
            ui.add_space(6.0);
        });
        if workspaces.is_empty() {
            return;
        }
        for (prompt, kind, permissions) in SUGGESTIONS {
            let kind_label = KINDS
                .iter()
                .find(|(k, _)| *k == kind)
                .map_or(kind, |(_, l)| l);
            let resp = egui::Frame::new()
                .fill(pal::panel())
                .stroke(Stroke::new(1.0, pal::border()))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(prompt).color(pal::text()));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            chip(
                                ui,
                                permission_label(permissions),
                                permission_color(permissions),
                            );
                            chip(ui, kind_label, pal::violet());
                        });
                    });
                })
                .response
                .interact(egui::Sense::click())
                .on_hover_text("入力欄に挿入し、種類と権限を合わせます");
            if resp.clicked() {
                self.draft = prompt.to_owned();
                self.kind = kind;
                self.permissions = permissions;
                self.focus_input = true;
            }
            ui.add_space(2.0);
        }
    }

    // ── composer ────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn composer(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        compose: &Compose<'_>,
        workspaces: &[(String, String)],
        executors: &[Value],
        connected: bool,
        send_on_enter: bool,
    ) -> Option<Outgoing> {
        let mut outgoing = None;
        if let Some(error) = self.error.clone() {
            let mut clear = false;
            egui::Frame::new()
                .fill(pal::danger())
                .stroke(Stroke::new(1.0, pal::danger_stroke()))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        if ui.small_button("×").on_hover_text("閉じる").clicked() {
                            clear = true;
                        }
                        ui.add(
                            egui::Label::new(RichText::new(&error).color(pal::danger_text()))
                                .wrap()
                                .selectable(true),
                        );
                    });
                });
            if clear {
                self.error = None;
            }
            ui.add_space(6.0);
        }

        let sending = self.pending.is_some();
        let chars = self.draft.trim().chars().count();
        let over = chars > OBJECTIVE_CHARS;
        let writable = matches!(
            compose,
            Compose::New | Compose::Continue(_) | Compose::Fork(_)
        );
        let needs_project = matches!(compose, Compose::New | Compose::Fork(_));
        let can_send = connected
            && writable
            && !sending
            && chars > 0
            && !over
            && (!needs_project || self.project.is_some());

        egui::Frame::new()
            .fill(pal::panel_raised())
            .stroke(Stroke::new(1.0, pal::border()))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let hint = if !connected {
                    "未接続（下書きのみ可能 — ⌘R で接続）"
                } else {
                    match compose {
                        Compose::New => {
                            "依頼を入力…  例: 「設定画面にダークモードの切り替えを追加して」"
                        }
                        Compose::Continue(_) => "同じセッションで続けて依頼…",
                        Compose::Running(_) => {
                            "実行中です。完了後に続けて依頼できます（下書きは可能）"
                        }
                        Compose::Fork(_) => "新しいスレッドとして依頼…",
                    }
                };
                let input_id = ui.make_persistent_id("coding-input");
                if ctx.memory(|m| m.focused() == Some(input_id)) {
                    ctx.input_mut(|i| {
                        let cmd = i.modifiers.ctrl || i.modifiers.command;
                        let pressed = if i.key_pressed(egui::Key::Enter) && cmd {
                            i.consume_key(i.modifiers, egui::Key::Enter);
                            true
                        } else {
                            send_on_enter
                                && !i.modifiers.shift
                                && !i.modifiers.alt
                                && i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                        };
                        if pressed && can_send {
                            outgoing = Some(Outgoing::Send(self.draft.trim().to_owned()));
                        }
                    });
                }
                let response = ui.add(
                    egui::TextEdit::multiline(&mut self.draft)
                        .id(input_id)
                        .hint_text(hint)
                        .frame(false)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                if std::mem::take(&mut self.focus_input) {
                    response.request_focus();
                }

                if needs_project && self.show_advanced {
                    ui.add_space(4.0);
                    ui.columns(2, |cols| {
                        for (col, label, hint, text) in [
                            (
                                0,
                                "成功条件",
                                "1 行に 1 つ（例: cargo test が通る）",
                                &mut self.criteria,
                            ),
                            (
                                1,
                                "制約",
                                "1 行に 1 つ（例: 公開 API は変えない）",
                                &mut self.constraints,
                            ),
                        ] {
                            cols[col].label(RichText::new(label).small().color(pal::muted()));
                            cols[col].add(
                                egui::TextEdit::multiline(text)
                                    .hint_text(hint)
                                    .desired_rows(2)
                                    .desired_width(f32::INFINITY),
                            );
                        }
                    });
                }

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| match compose {
                    Compose::New | Compose::Fork(_) => {
                        if matches!(compose, Compose::New) {
                            self.project_picker(ui, workspaces);
                        } else if let Some(p) = &self.project {
                            chip(ui, p, pal::blue());
                        }
                        self.permission_picker(ui);
                        self.kind_picker(ui);
                        self.target_picker(ui, executors);
                        let extra =
                            lines_of(&self.criteria).len() + lines_of(&self.constraints).len();
                        let label = if extra > 0 {
                            format!("条件 ({extra})")
                        } else {
                            "条件".to_owned()
                        };
                        if ui
                            .selectable_label(self.show_advanced, RichText::new(label).small())
                            .on_hover_text("成功条件と制約を添える")
                            .clicked()
                        {
                            self.show_advanced = !self.show_advanced;
                        }
                    }
                    Compose::Continue(last) => {
                        let d = &last["detail"];
                        chip(ui, "同じセッションで継続", pal::green());
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                text_or_dash(&d["executor"]),
                                text_or_dash(&d["model"]),
                            ))
                            .small()
                            .color(pal::muted()),
                        );
                        let permissions = d["permissions"].as_str().unwrap_or("");
                        if !permissions.is_empty() {
                            chip(
                                ui,
                                permission_label(permissions),
                                permission_color(permissions),
                            );
                        }
                    }
                    Compose::Running(active) => {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(
                            RichText::new("エージェントが作業中…")
                                .small()
                                .color(pal::muted()),
                        );
                        if let Some(id) = active.and_then(|t| t["id"].as_str())
                            && ui
                                .small_button(RichText::new("■ 停止").color(pal::red()))
                                .on_hover_text("実行中のタスクを取り消します")
                                .clicked()
                        {
                            outgoing = Some(Outgoing::Cancel(id.to_owned()));
                        }
                    }
                });
                if let Compose::Fork(reason) = compose {
                    ui.label(RichText::new(*reason).small().color(pal::amber()));
                }

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{chars} / {OBJECTIVE_CHARS} 字"))
                            .small()
                            .color(if over { pal::red() } else { pal::muted() }),
                    );
                    ui.label(
                        RichText::new(if send_on_enter {
                            "Enter: 送信 / Shift+Enter: 改行"
                        } else {
                            "⌘+Enter: 送信"
                        })
                        .small()
                        .color(pal::muted()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = match compose {
                            Compose::New => "開始 →",
                            Compose::Fork(_) => "新しいスレッドで開始 →",
                            _ => "送信 →",
                        };
                        if ui
                            .add_enabled(
                                can_send,
                                egui::Button::new(
                                    RichText::new(label).strong().color(pal::on_accent()),
                                )
                                .fill(pal::blue()),
                            )
                            .clicked()
                        {
                            outgoing = Some(Outgoing::Send(self.draft.trim().to_owned()));
                        }
                        if sending {
                            ui.add(egui::Spinner::new().size(12.0));
                            ui.label(RichText::new("送信中…").small().color(pal::muted()));
                        } else if !self.draft.is_empty() && ui.button("クリア").clicked() {
                            self.draft.clear();
                        }
                    });
                });
            });
        outgoing
    }

    fn project_picker(&mut self, ui: &mut egui::Ui, workspaces: &[(String, String)]) {
        let label = self
            .project
            .clone()
            .unwrap_or_else(|| "プロジェクト".to_owned());
        egui::ComboBox::from_id_salt("coding-project")
            .selected_text(RichText::new(format!("▣ {}", clip(&label, 22))).small())
            .width(150.0)
            .show_ui(ui, |ui| {
                for (name, description) in workspaces {
                    let chosen = self.project.as_deref() == Some(name.as_str());
                    let mut resp = ui.selectable_label(chosen, name);
                    if !description.is_empty() {
                        resp = resp.on_hover_text(description);
                    }
                    if resp.clicked() {
                        self.project = Some(name.clone());
                    }
                }
            })
            .response
            .on_hover_text("作業するプロジェクト（task plane の workspace）");
    }

    fn permission_picker(&mut self, ui: &mut egui::Ui) {
        let color = permission_color(self.permissions);
        egui::ComboBox::from_id_salt("coding-permissions")
            .selected_text(
                RichText::new(permission_label(self.permissions))
                    .small()
                    .color(color),
            )
            .width(128.0)
            .show_ui(ui, |ui| {
                for (value, label, about) in PERMISSIONS {
                    ui.selectable_value(&mut self.permissions, value, label)
                        .on_hover_text(about);
                }
            })
            .response
            .on_hover_text("エージェントに許す操作");
    }

    fn kind_picker(&mut self, ui: &mut egui::Ui) {
        let label = KINDS
            .iter()
            .find(|(k, _)| *k == self.kind)
            .map_or(self.kind, |(_, l)| l);
        egui::ComboBox::from_id_salt("coding-kind")
            .selected_text(RichText::new(label).small())
            .width(84.0)
            .show_ui(ui, |ui| {
                for (value, label) in KINDS {
                    ui.selectable_value(&mut self.kind, value, label);
                }
            })
            .response
            .on_hover_text("タスクの種類（経路選択と実績の集計に使われます）");
    }

    fn target_picker(&mut self, ui: &mut egui::Ui, executors: &[Value]) {
        let label = match &self.target {
            Target::Auto => "モデル: 自動".to_owned(),
            Target::Executor(name) => name.clone(),
            Target::Model(reference) => reference.clone(),
        };
        let mut refresh = false;
        egui::ComboBox::from_id_salt("coding-target")
            .selected_text(RichText::new(clip(&label, 26)).small())
            .width(176.0)
            .height(380.0)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                ui.set_min_width(320.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.model_filter)
                            .hint_text("🔍 実行者・モデルを絞り込み…")
                            .desired_width(250.0),
                    );
                    if ui
                        .small_button("↻")
                        .on_hover_text("モデル一覧を再取得")
                        .clicked()
                    {
                        refresh = true;
                    }
                });
                let needle = self.model_filter.trim().to_lowercase();
                if ui
                    .selectable_label(
                        self.target == Target::Auto,
                        "自動選択（task plane の経路選択）",
                    )
                    .clicked()
                {
                    self.target = Target::Auto;
                    ui.close();
                }
                ui.separator();
                ui.label(
                    RichText::new("実行者（既定モデル）")
                        .small()
                        .strong()
                        .weak(),
                );
                for e in executors {
                    let name = e["name"].as_str().unwrap_or("");
                    if name.is_empty()
                        || !(needle.is_empty() || name.to_lowercase().contains(&needle))
                    {
                        continue;
                    }
                    let (state, color) = executor_state(e);
                    let chosen = self.target == Target::Executor(name.to_owned());
                    let text = format!(
                        "{name}  ·  {}",
                        e["default_model"].as_str().unwrap_or("harness 既定"),
                    );
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("●").small().color(color))
                            .on_hover_text(state);
                        if ui.selectable_label(chosen, text).clicked() {
                            self.target = Target::Executor(name.to_owned());
                            ui.close();
                        }
                    });
                }
                ui.separator();
                ui.label(RichText::new("モデル").small().strong().weak());
                match &self.models {
                    None => {
                        ui.label(RichText::new("モデル一覧を取得中…").small().weak());
                    }
                    Some(doc) => {
                        let models = doc["models"].as_array().map_or(&[][..], Vec::as_slice);
                        let mut shown = 0usize;
                        let mut picked: Option<String> = None;
                        for m in models {
                            let reference = m["ref"].as_str().unwrap_or("");
                            let hay = format!(
                                "{reference} {} {}",
                                m["label"].as_str().unwrap_or(""),
                                m["aliases"],
                            )
                            .to_lowercase();
                            if reference.is_empty() || !(needle.is_empty() || hay.contains(&needle))
                            {
                                continue;
                            }
                            shown += 1;
                            let available = m["available"].as_bool() != Some(false);
                            let chosen = self.target == Target::Model(reference.to_owned());
                            let mut text = RichText::new(format!(
                                "{reference}  ·  {}",
                                text_or_dash(&m["billing"]),
                            ));
                            if !available {
                                text = text.weak();
                            }
                            let resp = ui.selectable_label(chosen, text).on_hover_text(format!(
                                "{}\ncontext {} · {}{}",
                                m["label"].as_str().unwrap_or(reference),
                                text_or_dash(&m["context_tokens"]),
                                m["capabilities"]
                                    .as_array()
                                    .map(|c| {
                                        c.iter().map(text_or_dash).collect::<Vec<_>>().join(", ")
                                    })
                                    .unwrap_or_default(),
                                if available {
                                    ""
                                } else {
                                    "\n（現在利用不可）"
                                },
                            ));
                            if resp.clicked() {
                                picked = Some(reference.to_owned());
                            }
                        }
                        if let Some(reference) = picked {
                            self.target = Target::Model(reference);
                            ui.close();
                        }
                        if shown == 0 {
                            ui.label(RichText::new("一致するモデルはありません").small().weak());
                        }
                        if doc["truncated"].as_bool() == Some(true) {
                            ui.label(
                                RichText::new(format!(
                                    "全 {} 件のうち先頭 {} 件を表示",
                                    text_or_dash(&doc["matched"]),
                                    models.len(),
                                ))
                                .small()
                                .weak(),
                            );
                        }
                        if doc["discovery_pending"].as_bool() == Some(true) {
                            ui.label(
                                RichText::new("一部の実行者はモデル一覧を取得中…")
                                    .small()
                                    .weak(),
                            );
                        }
                    }
                }
            })
            .response
            .on_hover_text("実行するハーネスとモデル。metered / unknown は自動選択されません");
        if refresh {
            self.models = None;
            self.models_requested = None;
        }
    }
}

// ── pieces ─────────────────────────────────────────────────────────────────

/// A small disclosure triangle (fonts here lack the ▸ / ▾ glyphs).
fn disclosure(painter: &egui::Painter, center: egui::Pos2, open: bool, color: Color32) {
    let r = 3.6;
    let points = if open {
        vec![
            egui::pos2(center.x - r, center.y - r * 0.55),
            egui::pos2(center.x + r, center.y - r * 0.55),
            egui::pos2(center.x, center.y + r * 0.85),
        ]
    } else {
        vec![
            egui::pos2(center.x - r * 0.55, center.y - r),
            egui::pos2(center.x + r * 0.85, center.y),
            egui::pos2(center.x - r * 0.55, center.y + r),
        ]
    };
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

fn workspaces_of(health: &Value) -> Vec<(String, String)> {
    health["workspaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            Some((
                w["name"].as_str()?.to_owned(),
                w["description"].as_str().unwrap_or("").to_owned(),
            ))
        })
        .collect()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A centered reading column.
fn column<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let avail = ui.available_width();
    let width = avail.min(COLUMN_W);
    let pad = ((avail - width) * 0.5).floor().max(0.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(pad);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.set_width(width);
            add(ui)
        })
        .inner
    })
    .inner
}

fn notice(ui: &mut egui::Ui, title: &str, body: &str) {
    ui.add_space(72.0);
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new("</>")
                .monospace()
                .size(24.0)
                .color(pal::muted()),
        );
        ui.add_space(6.0);
        ui.label(RichText::new(title).size(18.0).color(pal::text()));
        if !body.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new(body).color(pal::muted()));
        }
    });
}

fn working_line(ui: &mut egui::Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add(egui::Spinner::new().size(13.0));
        ui.label(RichText::new(text).small().color(pal::muted()));
    });
}

/// Returns `(collapse toggled, new thread requested)`.
fn project_row(
    ui: &mut egui::Ui,
    name: &str,
    description: &str,
    threads: usize,
    open: bool,
    current: bool,
) -> (bool, bool) {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 28.0), egui::Sense::click());
    let add_rect = egui::Rect::from_min_max(egui::pos2(rect.right() - 26.0, rect.top()), rect.max);
    let add = ui
        .interact(
            add_rect,
            egui::Id::new(("coding-project-add", name)),
            egui::Sense::click(),
        )
        .on_hover_text("このプロジェクトで新しいスレッド");
    let painter = ui.painter();
    if current {
        painter.rect(
            rect,
            6.0,
            pal::selected(),
            Stroke::new(1.0, pal::selected_stroke()),
            egui::StrokeKind::Inside,
        );
    } else if resp.hovered() || add.hovered() {
        painter.rect_filled(rect, 6.0, pal::hover());
    }
    let cy = rect.center().y;
    disclosure(
        painter,
        egui::pos2(rect.left() + 12.0, cy),
        open,
        pal::muted(),
    );
    let clip_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 24.0, rect.top()),
        egui::pos2(rect.right() - 52.0, rect.bottom()),
    );
    let galley = painter.layout_no_wrap(
        name.to_owned(),
        egui::FontId::proportional(13.5),
        pal::text(),
    );
    ui.painter_at(clip_rect).galley(
        egui::pos2(clip_rect.left(), cy - galley.size().y * 0.5),
        galley,
        pal::text(),
    );
    if threads > 0 {
        painter.text(
            egui::pos2(rect.right() - 32.0, cy),
            egui::Align2::RIGHT_CENTER,
            threads.to_string(),
            egui::FontId::proportional(11.0),
            pal::muted(),
        );
    }
    painter.text(
        add_rect.center(),
        egui::Align2::CENTER_CENTER,
        "＋",
        egui::FontId::proportional(13.0),
        if add.hovered() {
            pal::text()
        } else {
            pal::muted()
        },
    );
    let added = add.clicked();
    let resp = if description.is_empty() {
        resp
    } else {
        resp.on_hover_text(description)
    };
    (resp.clicked() && !added, added)
}

fn thread_row(
    ui: &mut egui::Ui,
    title: &str,
    color: Color32,
    age: &str,
    selected: bool,
    open_changes: bool,
    running: bool,
) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 28.0), egui::Sense::click());
    let painter = ui.painter();
    if selected {
        painter.rect(
            rect,
            6.0,
            pal::selected(),
            Stroke::new(1.0, pal::selected_stroke()),
            egui::StrokeKind::Inside,
        );
    } else if resp.hovered() {
        painter.rect_filled(rect, 6.0, pal::hover());
    }
    let cy = rect.center().y;
    let radius = if running {
        let phase = ui.input(|i| i.time * 3.0).sin() as f32;
        3.6 + phase * 0.9
    } else {
        3.4
    };
    painter.circle_filled(egui::pos2(rect.left() + 30.0, cy), radius, color);
    let age_galley = painter.layout_no_wrap(
        age.to_owned(),
        egui::FontId::proportional(11.0),
        pal::muted(),
    );
    let mut right = rect.right() - age_galley.size().x - 8.0;
    painter.galley(
        egui::pos2(right, cy - age_galley.size().y * 0.5),
        age_galley,
        pal::muted(),
    );
    if open_changes {
        right -= 6.0;
        painter.text(
            egui::pos2(right, cy),
            egui::Align2::RIGHT_CENTER,
            "±",
            egui::FontId::proportional(12.5),
            pal::amber(),
        );
        right -= 10.0;
    }
    let text_color = if selected || resp.hovered() {
        pal::text()
    } else {
        pal::muted()
    };
    let clip_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 42.0, rect.top()),
        egui::pos2(right - 6.0, rect.bottom()),
    );
    let galley = painter.layout_no_wrap(
        one_line(title),
        egui::FontId::proportional(13.0),
        text_color,
    );
    ui.painter_at(clip_rect).galley(
        egui::pos2(clip_rect.left(), cy - galley.size().y * 0.5),
        galley,
        text_color,
    );
    resp
}

fn prompt_bubble(ui: &mut egui::Ui, text: &str, who: &str, at: Option<&str>) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
        egui::Frame::new()
            .fill(pal::bubble())
            .stroke(Stroke::new(1.0, pal::bubble_stroke()))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_max_width((ui.available_width() * 0.86).min(700.0));
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(who)
                                .small()
                                .strong()
                                .color(pal::bubble_label()),
                        );
                        if let Some(at) = at {
                            ui.label(
                                RichText::new(fmt_ts_compact(at))
                                    .small()
                                    .color(pal::muted()),
                            )
                            .on_hover_text(at.replace('T', " "));
                        }
                    });
                    ui.add(
                        egui::Label::new(RichText::new(text).color(pal::text()))
                            .wrap()
                            .selectable(true),
                    );
                });
            });
    });
}

/// One turn: the prompt and what the agent did with it.
fn turn_view(
    ui: &mut egui::Ui,
    t: &Value,
    prompt: &str,
    is_last: bool,
    now: u64,
    acts: &mut Vec<Act>,
) {
    let id = t["id"].as_str().unwrap_or("");
    let status = t["status"].as_str().unwrap_or("");
    let color = status_color(status);
    let d = &t["detail"];
    let result = &t["result"];
    let who = match t["owner"].as_str() {
        Some("operator") | None => "あなた",
        Some("mio") => "澪（委譲）",
        Some(other) => other,
    };
    prompt_bubble(ui, prompt, who, t["created"].as_str());
    ui.add_space(6.0);

    egui::Frame::new()
        .fill(pal::panel())
        .stroke(Stroke::new(1.0, pal::border()))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("◆").color(color));
                ui.label(
                    RichText::new(text_or_dash(&d["executor"]))
                        .strong()
                        .color(pal::text()),
                );
                ui.label(
                    RichText::new(text_or_dash(&d["model"]))
                        .small()
                        .color(pal::muted()),
                );
                chip(ui, status_label(status), color);
                let elapsed = if is_active(t) {
                    t["created_at"]
                        .as_u64()
                        .map(|c| now.saturating_sub(c) as f64)
                } else {
                    t["duration_secs"].as_f64()
                };
                ui.label(
                    RichText::new(fmt_duration(elapsed))
                        .small()
                        .color(pal::muted()),
                );
                if let Some(n) = d["tool_calls"].as_u64().filter(|n| *n > 0) {
                    ui.label(
                        RichText::new(format!("ツール {n}"))
                            .small()
                            .color(pal::muted()),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(id).small().monospace().color(pal::muted()))
                            .selectable(true),
                    )
                    .on_hover_text(format!("経路: {}", text_or_dash(&d["routing"])));
                });
            });
            for w in d["warnings"].as_array().into_iter().flatten() {
                ui.label(
                    RichText::new(format!("⚠ {}", text_or_dash(w)))
                        .small()
                        .color(pal::amber()),
                );
            }

            if is_active(t) {
                ui.add_space(6.0);
                working_line(
                    ui,
                    if status == "waiting" {
                        "実行枠を待っています…"
                    } else {
                        "作業しています…"
                    },
                );
                for n in t["notes"].as_array().into_iter().flatten() {
                    ui.label(
                        RichText::new(format!("  {}", n["text"].as_str().unwrap_or("")))
                            .small()
                            .monospace()
                            .color(pal::muted()),
                    );
                }
                return;
            }

            ui.add_space(6.0);
            if result["read_only_violation"].as_bool() == Some(true) {
                ui.label(
                    RichText::new("⚠ workspace 本体が変更されました（隔離違反）")
                        .strong()
                        .color(pal::red()),
                );
            }
            if let Some(e) = result["error"].as_str().filter(|e| !e.is_empty()) {
                ui.add(
                    egui::Label::new(RichText::new(format!("エラー: {e}")).color(pal::red()))
                        .wrap()
                        .selectable(true),
                );
                ui.add_space(4.0);
            }
            let summary = result["summary"].as_str().unwrap_or("");
            if !summary.is_empty() {
                if let Some(message) = render_markdown(ui, ("coding-md", id), summary) {
                    acts.push(Act::Toast(message));
                }
            } else if !result.is_object() {
                // A task cut before its result was written still has notes.
                let note = t["notes"]
                    .as_array()
                    .and_then(|n| n.last())
                    .and_then(|n| n["text"].as_str())
                    .unwrap_or("結果は記録されていません");
                ui.label(RichText::new(note).color(pal::muted()));
            }

            let files: Vec<&str> = result["files_changed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if !files.is_empty() {
                ui.add_space(6.0);
                let stat = result["diff_stat"].as_str().unwrap_or("");
                let totals = diff_totals(stat)
                    .map(|(add, del)| format!("  +{add} −{del}"))
                    .unwrap_or_default();
                egui::CollapsingHeader::new(
                    RichText::new(format!("変更 {} ファイル{totals}", files.len()))
                        .small()
                        .strong()
                        .color(pal::text()),
                )
                .id_salt(("coding-files", id))
                .default_open(is_last)
                .show(ui, |ui| {
                    egui::Frame::new()
                        .fill(pal::bg())
                        .stroke(Stroke::new(1.0, pal::border()))
                        .corner_radius(egui::CornerRadius::same(7))
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            egui::ScrollArea::horizontal()
                                .id_salt(("coding-stat", id))
                                .show(ui, |ui| {
                                    if stat.is_empty() {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(files.join("\n"))
                                                    .small()
                                                    .monospace()
                                                    .color(pal::text()),
                                            )
                                            .selectable(true),
                                        );
                                    } else {
                                        ui.add(
                                            egui::Label::new(diff_stat_job(stat)).selectable(true),
                                        );
                                    }
                                });
                        });
                });
            }
            let tools: Vec<String> = result["tool_activity"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text_or_dash)
                .collect();
            if !tools.is_empty() {
                egui::CollapsingHeader::new(
                    RichText::new(format!("ツール活動 {}", tools.len()))
                        .small()
                        .color(pal::muted()),
                )
                .id_salt(("coding-tools", id))
                .show(ui, |ui| {
                    for tool in &tools {
                        ui.add(
                            egui::Label::new(
                                RichText::new(clip(tool, 200))
                                    .small()
                                    .monospace()
                                    .color(pal::muted()),
                            )
                            .wrap(),
                        );
                    }
                });
            }

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let current = result["feedback"].as_str();
                for (verdict, label, tone) in [
                    ("accept", "採用", pal::green()),
                    ("reject", "不採用", pal::red()),
                ] {
                    let chosen = current == Some(verdict);
                    let text = if chosen {
                        RichText::new(format!("✔ {label}"))
                            .small()
                            .color(pal::on_bright())
                    } else {
                        RichText::new(label).small().color(tone)
                    };
                    let mut button = egui::Button::new(text).stroke(Stroke::new(1.0, tone));
                    if chosen {
                        button = button.fill(tone);
                    }
                    if ui
                        .add(button)
                        .on_hover_text("結果の採否。経路選択の実績に反映されます")
                        .clicked()
                    {
                        acts.push(Act::Feedback(id.to_owned(), verdict));
                    }
                }
                let (label, tone) = review_label(&d["review"]);
                chip(ui, &label, tone);
                if !summary.is_empty()
                    && ui
                        .small_button(RichText::new("📋").small().color(pal::muted()))
                        .on_hover_text("要約をコピー")
                        .clicked()
                {
                    ui.ctx().copy_text(summary.to_owned());
                    acts.push(Act::Toast("要約をコピーしました".to_owned()));
                }
                let cost = &result["cost"];
                let price = if cost["reported_usd"].is_number() {
                    format!("報告 {}", fmt_usd(&cost["reported_usd"]))
                } else if cost["estimated_usd"].is_number() {
                    format!("推定 {}", fmt_usd(&cost["estimated_usd"]))
                } else {
                    format!("費用 {}", fmt_usd(&Value::Null))
                };
                ui.label(
                    RichText::new(format!(
                        "{} · {price} · {}",
                        fmt_usage(&result["usage"]),
                        text_or_dash(&d["billing"]),
                    ))
                    .small()
                    .color(pal::muted()),
                )
                .on_hover_text("外部エージェントの報告であり、確定した事実ではありません");
            });
            if let Some(note) = d["review"]["note"].as_str().filter(|n| !n.is_empty()) {
                ui.label(
                    RichText::new(format!("澪: {note}"))
                        .small()
                        .color(pal::muted()),
                );
            }
        });
}

/// The thread's isolated branch: merge it, drop it, or what became of it.
fn change_bar(
    ui: &mut egui::Ui,
    th: &Thread<'_>,
    confirm: Option<bool>,
    merging: bool,
    acts: &mut Vec<Act>,
) {
    let Some(turn) = th.worktree_turn() else {
        return;
    };
    let id = turn["id"].as_str().unwrap_or("");
    let branch = turn["detail"]["branch"].as_str().unwrap_or("");
    let tone = if th.applied().is_some() {
        pal::green()
    } else if th.discarded() {
        pal::muted()
    } else {
        pal::amber()
    };
    egui::Frame::new()
        .fill(pal::panel_raised())
        .stroke(Stroke::new(1.0, tone.gamma_multiply(0.7)))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(commit) = th.applied() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("✔ workspace に反映済み").strong().color(pal::green()));
                    ui.label(
                        RichText::new(commit.chars().take(12).collect::<String>())
                            .small()
                            .monospace()
                            .color(pal::muted()),
                    );
                });
                return;
            }
            if th.discarded() {
                ui.label(RichText::new("✕ 変更は破棄されました").color(pal::muted()));
                return;
            }
            let files = changed_files(th.last()).max(changed_files(turn));
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("ブランチ").small().strong().color(tone));
                ui.add(
                    egui::Label::new(RichText::new(branch).small().monospace().color(pal::text()))
                        .selectable(true),
                );
                ui.label(
                    RichText::new(if th.is_running() {
                        "で作業中".to_owned()
                    } else if files == 0 {
                        "· 変更なし".to_owned()
                    } else {
                        format!("· {files} ファイルの変更が未反映")
                    })
                    .small()
                    .color(pal::muted()),
                );
            });
            if th.is_running() {
                return;
            }
            if merging {
                working_line(ui, "処理しています…");
                return;
            }
            match confirm {
                Some(apply) => {
                    ui.label(
                        RichText::new(if apply {
                            format!(
                                "「{}」の workspace へ merge（--no-ff）します。workspace に未コミットの変更があると中止されます。",
                                th.workspace()
                            )
                        } else {
                            "worktree とブランチを削除します。元に戻せません（patch は証跡に残ります）。".to_owned()
                        })
                        .small()
                        .color(pal::text()),
                    );
                    ui.horizontal(|ui| {
                        let (label, fill) = if apply { ("反映する", pal::green()) } else { ("破棄する", pal::red()) };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(label).strong().color(if apply {
                                        pal::on_bright()
                                    } else {
                                        pal::on_accent()
                                    }),
                                )
                                .fill(fill),
                            )
                            .clicked()
                        {
                            acts.push(Act::Merge(id.to_owned(), apply));
                        }
                        if ui.button("やめる (Esc)").clicked() {
                            acts.push(Act::DismissConfirm);
                        }
                    });
                }
                None => {
                    ui.horizontal(|ui| {
                        if files > 0
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("workspace に反映…").color(pal::on_bright()),
                                    )
                                    .fill(pal::green()),
                                )
                                .on_hover_text("このブランチを workspace へ merge します（確認あり）")
                                .clicked()
                        {
                            acts.push(Act::AskMerge(id.to_owned(), true));
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new("破棄…").color(pal::red()))
                                    .stroke(Stroke::new(1.0, pal::red())),
                            )
                            .on_hover_text("worktree とブランチを削除します（確認あり）")
                            .clicked()
                        {
                            acts.push(Act::AskMerge(id.to_owned(), false));
                        }
                    });
                }
            }
        });
}

/// `git diff --stat` with its `+` / `-` bars colored.
fn diff_stat_job(stat: &str) -> egui::text::LayoutJob {
    fn push(job: &mut egui::text::LayoutJob, text: &str, color: Color32) {
        job.append(
            text,
            0.0,
            egui::TextFormat {
                font_id: egui::FontId::monospace(12.0),
                color,
                ..Default::default()
            },
        );
    }
    let mut job = egui::text::LayoutJob::default();
    for (n, line) in stat.lines().enumerate() {
        if n > 0 {
            push(&mut job, "\n", pal::muted());
        }
        let Some((path, rest)) = line.split_once('|') else {
            push(&mut job, line, pal::muted());
            continue;
        };
        push(&mut job, path, pal::text());
        push(&mut job, "|", pal::muted());
        let mut run = String::new();
        let mut run_color = pal::muted();
        for ch in rest.chars() {
            let color = match ch {
                '+' => pal::green(),
                '-' => pal::red(),
                _ => pal::muted(),
            };
            if color != run_color && !run.is_empty() {
                push(&mut job, &run, run_color);
                run.clear();
            }
            run_color = color;
            run.push(ch);
        }
        if !run.is_empty() {
            push(&mut job, &run, run_color);
        }
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, created: u64, continues: Option<&str>, status: &str) -> Value {
        json!({
            "id": id, "title": format!("委譲: {id}"), "status": status,
            "created_at": created, "owner": "operator",
            "detail": {"workspace": "repo", "executor": "codex", "continues": continues},
        })
    }

    #[test]
    fn continuations_join_their_thread_and_recent_threads_come_first() {
        let tasks = vec![
            task("t3", 30, Some("t1"), "in_progress"),
            task("t2", 20, None, "done"),
            task("t1", 10, None, "done"),
            task("t4", 40, Some("t3"), "waiting"),
        ];
        let threads = build_threads(&tasks);
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].root, "t1");
        let ids: Vec<&str> = threads[0]
            .turns
            .iter()
            .map(|t| t["id"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(ids, ["t1", "t3", "t4"]);
        assert!(threads[0].is_running());
        assert_eq!(threads[1].root, "t2");
        assert!(!threads[1].is_running());
    }

    #[test]
    fn a_continuation_whose_origin_expired_starts_its_own_thread() {
        let tasks = vec![task("t9", 90, Some("gone"), "done")];
        let threads = build_threads(&tasks);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].root, "t9");
    }

    #[test]
    fn cycles_and_evaluation_runs_do_not_break_grouping() {
        let mut eval = task("e1", 5, None, "done");
        eval["detail"]["eval"] = json!({"run_id": "r", "case": "c"});
        let tasks = vec![
            task("a", 1, Some("b"), "done"),
            task("b", 2, Some("a"), "done"),
            eval,
        ];
        let threads = build_threads(&tasks);
        assert_eq!(threads.len(), 1, "one cyclic thread, no eval thread");
        assert_eq!(threads[0].turns.len(), 2);
    }

    #[test]
    fn open_changes_need_a_finished_unmerged_branch_with_files() {
        let mut t = task("w1", 1, None, "done");
        t["detail"]["worktree"] = json!("/wt/w1");
        t["detail"]["branch"] = json!("kamimusuhi/task/w1");
        t["result"] = json!({"files_changed": ["a.rs"], "session_id": "s1"});
        let tasks = vec![t.clone()];
        let threads = build_threads(&tasks);
        assert!(threads[0].has_open_changes());
        let executors = vec![json!({"name": "codex", "can_resume": true})];
        assert_eq!(continue_block(&threads[0], &executors), None);

        let mut applied = t.clone();
        applied["detail"]["applied"] = json!("abc123");
        applied["detail"]["discarded"] = json!(false);
        let tasks = vec![applied];
        let threads = build_threads(&tasks);
        assert!(!threads[0].has_open_changes());
        assert_eq!(threads[0].applied(), Some("abc123"));
        assert!(continue_block(&threads[0], &executors).is_some());

        let mut running = t;
        running["status"] = json!("in_progress");
        let tasks = vec![running];
        assert!(!build_threads(&tasks)[0].has_open_changes());
    }

    #[test]
    fn a_thread_without_a_resumable_session_forks() {
        let mut t = task("r1", 1, None, "done");
        let tasks = vec![t.clone()];
        let executors = vec![json!({"name": "codex", "can_resume": true})];
        assert!(continue_block(&build_threads(&tasks)[0], &executors).is_some());
        t["detail"]["external_session_id"] = json!("s9");
        let tasks = vec![t];
        let threads = build_threads(&tasks);
        assert_eq!(continue_block(&threads[0], &executors), None);
        let fixed = vec![json!({"name": "codex", "can_resume": false})];
        assert!(continue_block(&threads[0], &fixed).is_some());
        assert!(continue_block(&threads[0], &[]).is_some());
    }

    #[test]
    fn titles_errors_and_diff_totals_are_read_from_the_wire_shapes() {
        assert_eq!(strip_title("委譲: テストを直す"), "テストを直す");
        assert_eq!(strip_title("継続: もう一度"), "もう一度");
        assert_eq!(strip_title("手動タスク"), "手動タスク");
        assert_eq!(
            pretty_error(
                "外部エージェント操作に失敗しました: HTTP 400: {\"error\":\"workspace x は許可されていない（repo）\"}"
            ),
            "workspace x は許可されていない（repo）"
        );
        assert_eq!(
            pretty_error("外部エージェント操作に失敗しました: connection refused"),
            "connection refused"
        );
        let stat = " src/a.rs | 12 +++++++-----\n src/b.rs |  3 +++\n 2 files changed, 10 insertions(+), 5 deletions(-)";
        assert_eq!(diff_totals(stat), Some((10, 5)));
        assert_eq!(
            diff_totals(" a | 1 +\n 1 file changed, 1 insertion(+)"),
            Some((1, 0))
        );
        assert_eq!(diff_totals(""), None);
        assert_eq!(lines_of(" a \n\n b"), ["a", "b"]);
    }

    #[test]
    fn replies_are_claimed_only_when_they_answer_this_panel() {
        let mut panel = CodingPanel::default();
        // Someone else's delegate reply (no request pending here).
        assert!(!panel.on_reply(&json!({"task_id": "t1", "status": "waiting"})));
        assert!(panel.thread.is_none());

        panel.pending = Some(Pending {
            prompt: "全文の依頼".to_owned(),
            root: None,
            since: Instant::now(),
        });
        assert!(panel.on_reply(&json!({"task_id": "t2", "status": "waiting"})));
        assert_eq!(panel.thread.as_deref(), Some("t2"));
        assert_eq!(
            panel.prompts.get("t2").map(String::as_str),
            Some("全文の依頼")
        );

        // A follow-up keeps the selected thread.
        panel.pending = Some(Pending {
            prompt: "続き".to_owned(),
            root: Some("t2".to_owned()),
            since: Instant::now(),
        });
        assert!(panel.on_reply(&json!({"task_id": "t3", "status": "waiting"})));
        assert_eq!(panel.thread.as_deref(), Some("t2"));

        // A failed send gives the text back.
        panel.pending = Some(Pending {
            prompt: "失敗する依頼".to_owned(),
            root: None,
            since: Instant::now(),
        });
        assert!(!panel.on_error("状態を取得できません: timeout"));
        assert!(
            panel.on_error("外部エージェント操作に失敗しました: HTTP 400: {\"error\":\"だめ\"}")
        );
        assert_eq!(panel.draft, "失敗する依頼");
        assert_eq!(panel.error.as_deref(), Some("だめ"));

        assert!(panel.on_reply(&json!({"models": [], "executors": []})));
        assert!(panel.models.is_some());
    }
}
