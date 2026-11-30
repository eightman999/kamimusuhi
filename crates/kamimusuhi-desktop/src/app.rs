use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use eframe::egui::{self, Color32, FontDefinitions, FontFamily, RichText, Stroke, TextStyle};
use eframe::{App, CreationContext, Frame, NativeOptions};
use kamimusuhi_core::persona::ConversationRole;
use kamimusuhi_runtime::llm_jev::{
    ConversationCoreState, ConversationTrace, GeneratedLanguageCandidate,
};

use crate::palette as pal;
use crate::ui_helpers::{
    Toast, apply_theme_base, handle_zoom_shortcuts, nav_item, render_markdown, show_toast,
};
use crate::worker::{ConnectionSummary, ReadyState, WorkerCommand, WorkerEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Chat,
    Status,
    Trace,
    Connections,
}

#[derive(Debug, Clone)]
struct UiMessage {
    role: ConversationRole,
    text: String,
}

struct GenerationReport {
    candidates: Vec<GeneratedLanguageCandidate>,
    elapsed_ms: u64,
}

pub fn run(
    commands: Sender<WorkerCommand>,
    events: Receiver<WorkerEvent>,
    theme: egui::ThemePreference,
) -> Result<(), String> {
    let options = NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([980.0, 640.0])
            .with_title("Kamimusuhi / 澪 (Mio)"),
        ..Default::default()
    };
    eframe::run_native(
        "Kamimusuhi",
        options,
        Box::new(move |cc| Ok(Box::new(NativeApp::new(cc, commands, events, theme)))),
    )
    .map_err(|error| error.to_string())
}

struct NativeApp {
    commands: Sender<WorkerCommand>,
    events: Receiver<WorkerEvent>,
    messages: Vec<UiMessage>,
    input: String,
    view: View,
    busy: bool,
    send_on_enter: bool,
    ui_zoom: f32,
    focus_input: bool,
    toast: Option<Toast>,
    next_request_id: u64,
    last_error: Option<String>,
    session_id: String,
    individual_id: String,
    subject: String,
    connection: Option<ConnectionSummary>,
    trace: Option<ConversationTrace>,
    generation_report: Option<GenerationReport>,
    core_state: Option<ConversationCoreState>,
    turn_count: u64,
    history_messages: usize,
    last_elapsed_ms: Option<u128>,
    new_provider_id: String,
    new_provider_base_url: String,
    new_provider_model: String,
    new_provider_auth_env: String,
    closed: bool,
}

impl NativeApp {
    fn new(
        cc: &CreationContext<'_>,
        commands: Sender<WorkerCommand>,
        events: Receiver<WorkerEvent>,
        theme: egui::ThemePreference,
    ) -> Self {
        configure_theme(&cc.egui_ctx, theme);
        Self::with_channels(commands, events)
    }

    fn with_channels(commands: Sender<WorkerCommand>, events: Receiver<WorkerEvent>) -> Self {
        Self {
            commands,
            events,
            messages: Vec::new(),
            input: String::new(),
            view: View::Chat,
            busy: false,
            send_on_enter: false,
            ui_zoom: 1.0,
            focus_input: true,
            toast: None,
            next_request_id: 1,
            last_error: None,
            session_id: "起動中…".to_owned(),
            individual_id: "—".to_owned(),
            subject: "local-user".to_owned(),
            connection: None,
            trace: None,
            generation_report: None,
            core_state: None,
            turn_count: 0,
            history_messages: 0,
            last_elapsed_ms: None,
            new_provider_id: "assistant-2".to_owned(),
            new_provider_base_url: "http://127.0.0.1:11434/v1".to_owned(),
            new_provider_model: String::new(),
            new_provider_auth_env: String::new(),
            closed: false,
        }
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                WorkerEvent::Ready(ready) => self.apply_ready(ready),
                WorkerEvent::GenerationReport {
                    candidates,
                    elapsed_ms,
                } => {
                    self.generation_report = Some(GenerationReport {
                        candidates,
                        elapsed_ms,
                    });
                }
                WorkerEvent::Reply {
                    response,
                    trace,
                    elapsed_ms,
                    history_messages,
                    core_state,
                } => {
                    self.busy = false;
                    self.last_error = None;
                    self.messages.push(UiMessage {
                        role: ConversationRole::Assistant,
                        text: response,
                    });
                    self.trace = trace.map(|trace| *trace);
                    self.core_state = core_state;
                    self.turn_count = self.turn_count.saturating_add(1);
                    self.history_messages = history_messages;
                    self.last_elapsed_ms = Some(elapsed_ms);
                }
                WorkerEvent::Error { message } => {
                    self.busy = false;
                    self.last_error = Some(message);
                }
                WorkerEvent::ProvidersUpdated(providers) => {
                    if let Some(connection) = &mut self.connection {
                        connection.language_providers = providers;
                        self.last_error = None;
                        self.new_provider_id.clear();
                        self.new_provider_base_url.clear();
                        self.new_provider_model.clear();
                        self.new_provider_auth_env.clear();
                    }
                }
                WorkerEvent::Stopped => self.closed = true,
            }
        }
        if self.busy || self.connection.is_none() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    fn apply_ready(&mut self, ready: ReadyState) {
        self.individual_id = ready.individual_id;
        self.session_id = ready.session_id;
        self.subject = ready.subject;
        self.connection = Some(ready.connection);
        self.history_messages = ready.history.len();
        self.messages = ready
            .history
            .into_iter()
            .map(|message| UiMessage {
                role: message.role,
                text: message.text,
            })
            .collect();
    }

    fn add_provider_from_form(&mut self) {
        if self.busy || self.connection.is_none() {
            return;
        }
        let id = self.new_provider_id.trim().to_owned();
        let base_url = self.new_provider_base_url.trim().to_owned();
        let model = self.new_provider_model.trim().to_owned();
        let auth_env = self.new_provider_auth_env.trim().to_owned();
        if id.is_empty() || base_url.is_empty() || model.is_empty() {
            self.last_error = Some("API ID・Base URL・モデルを入力してください。".to_owned());
            return;
        }
        if self
            .commands
            .send(WorkerCommand::AddLanguageProvider {
                id,
                base_url,
                model,
                auth_env: (!auth_env.is_empty()).then_some(auth_env),
            })
            .is_err()
        {
            self.last_error = Some("対話ワーカーへ接続できません。".to_owned());
        }
    }

    fn remove_provider(&mut self, id: &str) {
        if self.busy {
            return;
        }
        if self
            .commands
            .send(WorkerCommand::RemoveLanguageProvider { id: id.to_owned() })
            .is_err()
        {
            self.last_error = Some("対話ワーカーへ接続できません。".to_owned());
        }
    }

    fn send_current(&mut self) {
        if self.busy || self.connection.is_none() {
            return;
        }
        if self.busy {
            return;
        }
        let text = self.input.trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.trace = None;
        self.generation_report = None;
        self.last_elapsed_ms = None;
        if text.len() > kamimusuhi_runtime::dialogue::MAX_INPUT_BYTES {
            self.last_error = Some("入力が8,192 UTF-8 bytesを超えています。".to_owned());
            return;
        }
        let request_id = self.next_request_id;
        self.next_request_id = self.next_request_id.saturating_add(1);
        self.messages.push(UiMessage {
            role: ConversationRole::User,
            text: text.clone(),
        });
        self.input.clear();
        self.last_error = None;
        self.busy = true;
        self.focus_input = true;
        if self
            .commands
            .send(WorkerCommand::Send { request_id, text })
            .is_err()
        {
            self.busy = false;
            self.last_error = Some("対話ワーカーへ接続できません。".to_owned());
        }
    }

    fn top_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("澪").strong().size(19.0).color(pal::text()));
            ui.label(RichText::new("会話側 K-CORE").small().color(pal::muted()));
            ui.add_space(16.0);
            ui.label(
                RichText::new(format!("subject: {}", self.subject))
                    .small()
                    .color(pal::muted()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (label, color) = if self.busy {
                    ("処理中", pal::amber())
                } else if self.connection.is_some() {
                    ("● オンライン", pal::green())
                } else {
                    ("○ 起動待ち", pal::muted())
                };
                ui.label(RichText::new(label).small().color(color));
            });
        });
    }

    fn nav(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.label(
            RichText::new("KAMIMUSUHI")
                .small()
                .strong()
                .color(pal::muted()),
        );
        ui.label(
            RichText::new("対話と状態の観測面")
                .small()
                .color(pal::muted()),
        );
        ui.add_space(20.0);
        for (icon, label, shortcut, view) in [
            ("▣", "チャット", "⌘1", View::Chat),
            ("◌", "状態", "⌘2", View::Status),
            ("⌁", "内部トレース", "⌘3", View::Trace),
            ("⚙", "接続設定", "⌘4", View::Connections),
        ] {
            if nav_item(ui, icon, label, None, shortcut, self.view == view, false) {
                self.view = view;
                if view == View::Chat {
                    self.focus_input = true;
                }
            }
        }
        ui.add_space(12.0);
        ui.separator();
        ui.add_space(10.0);
        ui.label(RichText::new("会話").small().color(pal::muted()));
        ui.label(RichText::new("現在のセッション").color(pal::text()));
        ui.label(
            RichText::new(format!("{} turn", self.turn_count))
                .small()
                .color(pal::muted()),
        );
        ui.add_space(16.0);
        ui.label(RichText::new("準備中").small().color(pal::muted()));
        for label in ["メモリ", "エージェント", "音声入出力"] {
            ui.add_enabled(
                false,
                egui::Button::new(RichText::new(format!("○  {label}"))),
            );
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.separator();
            ui.add_space(8.0);
            ui.label(
                RichText::new("Runtime / SQLite")
                    .small()
                    .color(pal::muted()),
            );
            ui.label(
                RichText::new(short_id(&self.individual_id))
                    .small()
                    .color(pal::text()),
            );
        });
    }

    fn chat_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("対話").heading().color(pal::text()));
            ui.label(
                RichText::new(format!("session {}", short_id(&self.session_id)))
                    .small()
                    .color(pal::muted()),
            );
        });
        ui.separator();
        // Reserve the bottom composer before the scroll viewport so multiline
        // input and dismissible error banners never clip messages or overflow.
        let mut do_send = false;
        egui::TopBottomPanel::bottom("local-chat-composer")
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
            .show_inside(ui, |ui| {
                if let Some(error) = self.last_error.clone() {
                    let mut clear_err = false;
                    egui::Frame::new()
                        .fill(pal::danger())
                        .stroke(Stroke::new(1.0, pal::danger_stroke()))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(&error).color(pal::danger_text()));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("✕").clicked() {
                                            clear_err = true;
                                        }
                                    },
                                );
                            });
                        });
                    if clear_err {
                        self.last_error = None;
                    }
                    ui.add_space(6.0);
                }

                egui::Frame::new()
                    .fill(pal::panel_raised())
                    .stroke(Stroke::new(1.0, pal::border()))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        let limit = kamimusuhi_runtime::dialogue::MAX_INPUT_BYTES;
                        let bytes = self.input.trim().len();
                        let over = bytes > limit;
                        let can_send = !self.busy && !self.input.trim().is_empty() && !over;
                        let hint = if self.busy {
                            "応答待ち中… 次のメッセージを下書きできます"
                        } else if self.send_on_enter {
                            "メッセージを入力…  (Enter で送信 / Shift+Enter で改行)"
                        } else {
                            "メッセージを入力…  (Ctrl / Cmd + Enter で送信)"
                        };

                        let input_id = ui.make_persistent_id("local-chat-input");
                        let focused = ctx.memory(|m| m.focused() == Some(input_id));
                        if focused {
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
                                    && can_send
                                {
                                    do_send = true;
                                }
                            });
                        }

                        let text_edit = egui::TextEdit::multiline(&mut self.input)
                            .id(input_id)
                            .hint_text(hint)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY);
                        let response = ui.add(text_edit);
                        if std::mem::take(&mut self.focus_input) {
                            response.request_focus();
                        }
                        ui.horizontal(|ui| {
                            let mode_label = if self.send_on_enter {
                                "Enter: 送信 / Shift+Enter: 改行"
                            } else {
                                "⌘/Ctrl+Enter: 送信 / Enter: 改行"
                            };
                            if ui
                                .small_button(RichText::new(mode_label).small().color(pal::muted()))
                                .on_hover_text("クリックで送信キーを切り替え")
                                .clicked()
                            {
                                self.send_on_enter = !self.send_on_enter;
                            }
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!("{bytes} / {limit} B"))
                                    .small()
                                    .color(if over { pal::red() } else { pal::muted() }),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(
                                            can_send,
                                            egui::Button::new(
                                                RichText::new("送信  ➤")
                                                    .strong()
                                                    .color(pal::on_accent()),
                                            )
                                            .fill(pal::blue()),
                                        )
                                        .clicked()
                                    {
                                        do_send = true;
                                    }
                                    if !self.input.is_empty() && ui.button("クリア").clicked() {
                                        self.input.clear();
                                    }
                                },
                            );
                        });
                    });
            });

        if do_send {
            self.send_current();
        }

        let mut copied_msg: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("chat-scroll")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.messages.is_empty() {
                    ui.add_space(90.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("まだ会話はありません")
                                .size(20.0)
                                .color(pal::text()),
                        );
                        ui.label(
                            RichText::new("下の入力欄から日本語で話しかけてください")
                                .color(pal::muted()),
                        );
                    });
                }
                for (idx, message) in self.messages.iter().enumerate() {
                    if let Some(msg) = message_bubble(ui, idx, message) {
                        copied_msg = Some(msg);
                    }
                    ui.add_space(10.0);
                }
                if self.busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(
                                "発話・記憶・不足情報の判定 → 言語器官race → 匿名候補の品質判定",
                            )
                            .small()
                            .color(pal::muted()),
                        );
                    });
                }
            });
        if let Some(msg) = copied_msg {
            self.toast = Some(Toast::info(msg));
        }
    }

    fn status_view(&self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("使用量・状態").color(pal::text()));
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            stat_card(
                ui,
                "TURN",
                &self.turn_count.to_string(),
                "会話側K-CORE",
                pal::blue(),
            );
            stat_card(
                ui,
                "履歴",
                &self.history_messages.to_string(),
                "subject-scoped",
                pal::green(),
            );
            stat_card(
                ui,
                "遅延",
                &self
                    .last_elapsed_ms
                    .map_or_else(|| "—".to_owned(), |value| format!("{value} ms")),
                "直近の成功ターン",
                pal::amber(),
            );
        });
        ui.add_space(16.0);
        card(ui, "会話用 K-CORE state", |ui| {
            if let Some(state) = &self.core_state {
                key_value(ui, "turn", &state.turn.to_string());
                key_value(ui, "speech act", &state.speech_act);
                key_value(ui, "goal", state.active_goal.as_deref().unwrap_or("—"));
                key_value(ui, "attention", &state.attention.join(" / "));
                key_value(ui, "uncertainty", &format!("{:.2}", state.uncertainty));
                key_value(ui, "arousal", &format!("{:.2}", state.arousal));
                key_value(
                    ui,
                    "last action",
                    state.last_action.as_deref().unwrap_or("—"),
                );
            } else {
                ui.label(RichText::new("最初の対話を待っています。").color(pal::muted()));
            }
        });
    }

    fn trace_view(&self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("内部トレース").color(pal::text()));
        ui.label(
            RichText::new(
                "モデルの内部思考ではなく、公開された境界イベントとtyped choiceだけを表示します。",
            )
            .small()
            .color(pal::muted()),
        );
        ui.separator();
        if self.busy {
            ui.label(
                RichText::new("処理中。生成レポートはターン終了時にまとめて表示します。")
                    .small()
                    .color(pal::muted()),
            );
        }
        if let Some(error) = &self.last_error {
            ui.label(RichText::new(error).color(pal::amber()));
        }
        if let Some(trace) = &self.trace {
            gate_card(
                ui,
                "invocation_gate",
                trace.invocation_gate.decision.as_str(),
                trace.invocation_gate.confidence,
                trace.invocation_gate.fallback,
                trace.invocation_gate.latency_ms,
            );
            ui.add_space(8.0);
        }
        if let Some((candidates, elapsed_ms)) = self.generation_details() {
            generated_candidates_card(ui, candidates, elapsed_ms, self.trace.as_ref());
            ui.add_space(8.0);
        }
        if let Some(trace) = &self.trace {
            card(ui, "response_candidate / 生成後の応答選択", |ui| {
                key_value(ui, "selected id", &trace.language_provider_id);
                key_value(ui, "provider", &trace.language_provider);
                key_value(ui, "model", &trace.language_model);
                key_value(
                    ui,
                    "selected generation",
                    &format!("{} ms", trace.language_latency_ms),
                );
                key_value(ui, "retry count", &trace.retry_count.to_string());
                if let Some(selection) = &trace.provider_selection {
                    key_value(ui, "decision provider", &selection.provider);
                    key_value(ui, "response_candidate", &selection.provider_id);
                    key_value(
                        ui,
                        "assessment latency (final batch)",
                        &format!("{} ms", selection.latency_ms),
                    );
                    key_value(
                        ui,
                        "selection confidence",
                        &format!("{:.2}", selection.confidence),
                    );
                }
                if let Some(telemetry) = trace.provider_telemetry.get(&trace.language_provider_id) {
                    key_value(
                        ui,
                        "session EWMA",
                        &telemetry
                            .ewma_latency_ms
                            .map_or_else(|| "unknown".to_owned(), |value| format!("{value} ms")),
                    );
                    key_value(
                        ui,
                        "session success rate",
                        &telemetry.success_rate.map_or_else(
                            || "unknown".to_owned(),
                            |value| format!("{:.0}%", value * 100.0),
                        ),
                    );
                }
            });
            ui.add_space(8.0);
            gate_card(
                ui,
                "response_gate",
                trace.response_gate.decision.as_str(),
                trace.response_gate.confidence,
                trace.response_gate.fallback,
                trace.response_gate.latency_ms,
            );
            ui.label(
                RichText::new("Jevの選択とresponse gateは同じ一括判定です。遅延は合算しません。confidenceは元のJev判定の分布由来の値で、実効判定の正答率ではありません。")
                    .small()
                    .color(pal::muted()),
            );
            if let Some(assessment) = trace.assessments.last() {
                card(ui, "候補の根拠確認", |ui| {
                    key_value(ui, "根拠", &format!("{:?}", assessment.grounding));
                    key_value(
                        ui,
                        "自己・他者の帰属",
                        &format!("{:?}", assessment.attribution),
                    );
                    key_value(ui, "依頼への適合", &format!("{:?}", assessment.task_fit));
                    key_value(ui, "修正理由", assessment.repair_reason.as_str());
                    key_value(ui, "Jevの元の判定", assessment.raw_gate.as_str());
                });
            }
            ui.add_space(12.0);
            egui::CollapsingHeader::new("構造化trace JSON").show(ui, |ui| {
                let mut json =
                    serde_json::to_string_pretty(trace).unwrap_or_else(|_| "{}".to_owned());
                ui.add(egui::TextEdit::multiline(&mut json).font(egui::TextStyle::Monospace));
            });
        } else if self.generation_report.is_some() {
            ui.label(
                RichText::new("成功トレースなし。生成レポートのみ表示し、採用マークは付けません。")
                    .small()
                    .color(pal::muted()),
            );
        } else if !self.busy {
            ui.label(RichText::new("このターンのトレースはありません。").color(pal::muted()));
        }
    }

    fn generation_details(&self) -> Option<(&[GeneratedLanguageCandidate], u64)> {
        self.trace
            .as_ref()
            .map(|trace| {
                (
                    trace.generated_candidates.as_slice(),
                    trace.generation_latency_ms,
                )
            })
            .or_else(|| {
                self.generation_report
                    .as_ref()
                    .map(|report| (report.candidates.as_slice(), report.elapsed_ms))
            })
    }

    fn connections_view(&self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("接続設定").color(pal::text()));
        ui.label(
            RichText::new("認証値は表示・保存せず、プロセス環境からのみ読み取ります。")
                .small()
                .color(pal::muted()),
        );
        ui.separator();
        if let Some(connection) = &self.connection {
            provider_card(
                ui,
                "Jev / TypeSafe System One",
                &connection.jev_model,
                &connection.jev_base_url,
                connection.jev_configured,
                "TYPESAFE_API_KEY",
            );
            ui.add_space(10.0);
            provider_card(
                ui,
                "primary 言語器官",
                &connection.llm_model,
                &connection.llm_base_url,
                !matches!(connection.llm_provider.as_str(), "mock" | "in-process"),
                &connection.auth_variables.join(" / "),
            );
            ui.add_space(14.0);
            card(ui, "経路", |ui| {
                ui.label(RichText::new("DialogueSession").color(pal::text()));
                ui.label(RichText::new("↓ 会話用 K-CORE state").color(pal::muted()));
                ui.label(
                    RichText::new("↓ Jev : 発話・記憶・不足情報を一括判定").color(pal::blue()),
                );
                ui.label(
                    RichText::new("↓ 全対象器官 /chat/completions をrace開始").color(pal::green()),
                );
                ui.label(
                    RichText::new("↓ 最速候補 + 同着1件までを匿名化して判定").color(pal::muted()),
                );
                ui.label(
                    RichText::new("↓ Jev : 候補選択・根拠・帰属・適合・gateを一括判定")
                        .color(pal::blue()),
                );
            });
            ui.add_space(10.0);
            card(ui, "生成・選択のルール", |ui| {
                for note in [
                    "primaryを含め、有効・privacy許可・必要な認証が設定済みの全器官を同時に開始します。provider数にハード上限はありません。",
                    "最初の有効完了を10msの共通graceで受け、Jevへ送るactive poolは最大2候補です。ACCEPTなら遅い器官を待たずに返します。",
                    "Jevへはcandidate-Nの匿名IDだけを渡し、provider名・model名は見せません。空の応答と16 KiB超の応答を除外し、有効な応答の全文を評価します。",
                    "RETRY/REJECTなら次に完了した候補batchを再判定し、全候補を使ってもACCEPTがなければ最初のRETRY候補だけを1回修復します。",
                    "設定済みJevの失敗を自動ACCEPTに置き換えません。Jevのキーが未設定ならrule-basedで動作し、Mockにも対応します。",
                    "遅延は各呼出しの計測値、統計はこのセッション内だけの観測値です。実運用のスループットやtokens/sを示す値ではありません。",
                ] {
                    ui.label(RichText::new(note).small().color(pal::muted()));
                    ui.add_space(4.0);
                }
            });
            if !connection.language_providers.is_empty() {
                ui.add_space(10.0);
                card(ui, "登録済み追加API", |ui| {
                    for provider in &connection.language_providers {
                        key_value(
                            ui,
                            &provider.id,
                            &format!(
                                "{} / {} / {}",
                                provider.provider, provider.model, provider.base_url
                            ),
                        );
                    }
                });
            }
        } else {
            ui.label(RichText::new("ワーカーを起動しています…").color(pal::muted()));
        }
    }
}

impl App for NativeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut Frame) {
        pal::sync(ctx);
        self.poll_events(ctx);
        if let Some(msg) = handle_zoom_shortcuts(ctx, &mut self.ui_zoom) {
            self.toast = Some(Toast::info(msg));
        }
        ctx.input(|i| {
            let cmd = i.modifiers.ctrl || i.modifiers.command;
            if (cmd && i.key_pressed(egui::Key::Num1)) || i.key_pressed(egui::Key::F1) {
                self.view = View::Chat;
                self.focus_input = true;
            } else if (cmd && i.key_pressed(egui::Key::Num2)) || i.key_pressed(egui::Key::F2) {
                self.view = View::Status;
            } else if (cmd && i.key_pressed(egui::Key::Num3)) || i.key_pressed(egui::Key::F3) {
                self.view = View::Trace;
            } else if (cmd && i.key_pressed(egui::Key::Num4)) || i.key_pressed(egui::Key::F4) {
                self.view = View::Connections;
            }
        });
        egui::TopBottomPanel::top("topbar")
            .frame(egui::Frame::new().fill(pal::panel()).inner_margin(12.0))
            .show(ctx, |ui| self.top_bar(ui));
        egui::SidePanel::left("navigation")
            .frame(egui::Frame::new().fill(pal::bg()).inner_margin(12.0))
            .resizable(false)
            .exact_width(214.0)
            .show(ctx, |ui| self.nav(ui));
        egui::SidePanel::right("inspector")
            .frame(egui::Frame::new().fill(pal::bg()).inner_margin(10.0))
            .default_width(320.0)
            .min_width(270.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("inspector-scroll")
                    .show(ui, |ui| self.inspector(ui));
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal::bg()).inner_margin(16.0))
            .show(ctx, |ui| match self.view {
                View::Chat => self.chat_view(ui, ctx),
                View::Status => self.status_view(ui),
                View::Trace => {
                    egui::ScrollArea::vertical()
                        .id_salt("trace-scroll")
                        .show(ui, |ui| self.trace_view(ui));
                }
                View::Connections => {
                    egui::ScrollArea::vertical()
                        .id_salt("connections-scroll")
                        .show(ui, |ui| self.connections_view(ui));
                }
            });
        show_toast(ctx, &mut self.toast);
    }
}

impl Drop for NativeApp {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.commands.send(WorkerCommand::Shutdown);
        }
    }
}

pub(crate) fn configure_theme(ctx: &egui::Context, preference: egui::ThemePreference) {
    apply_theme_base(ctx, preference);

    let mut fonts = FontDefinitions::default();
    for (name, path) in [
        (
            "system-japanese",
            "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
        ),
        (
            "system-japanese",
            "/System/Library/Fonts/ヒラギノ角ゴシック W6.ttc",
        ),
        (
            "system-japanese",
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        ),
        (
            "system-japanese",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        ),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_owned(), egui::FontData::from_owned(bytes).into());
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                if let Some(list) = fonts.families.get_mut(&family) {
                    list.insert(0, name.to_owned());
                }
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
    // Sizes and spacing are the same in both themes.
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style
            .text_styles
            .insert(TextStyle::Small, egui::FontId::proportional(12.0));
        style
            .text_styles
            .insert(TextStyle::Body, egui::FontId::proportional(14.0));
        style
            .text_styles
            .insert(TextStyle::Button, egui::FontId::proportional(13.0));
        style
            .text_styles
            .insert(TextStyle::Heading, egui::FontId::proportional(19.0));
        style
            .text_styles
            .insert(TextStyle::Monospace, egui::FontId::monospace(12.5));
    });
}

impl NativeApp {
    fn inspector(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("状態 / SESSION")
                .small()
                .strong()
                .color(pal::muted()),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            stat_card(
                ui,
                "TURN",
                &self.turn_count.to_string(),
                "会話",
                pal::blue(),
            );
            stat_card(
                ui,
                "LATENCY",
                &self
                    .last_elapsed_ms
                    .map_or_else(|| "—".to_owned(), |ms| format!("{ms}ms")),
                "成功ターン",
                pal::amber(),
            );
        });
        ui.add_space(8.0);
        card(ui, "会話側 K-CORE", |ui| {
            if let Some(state) = &self.core_state {
                key_value(
                    ui,
                    "state",
                    &format!("turn {} / {}", state.turn, state.speech_act),
                );
                key_value(ui, "goal", state.active_goal.as_deref().unwrap_or("—"));
                key_value(ui, "uncertainty", &format!("{:.2}", state.uncertainty));
            } else {
                ui.label(RichText::new("未観測").color(pal::muted()));
            }
        });
        ui.add_space(8.0);
        card(ui, "最新トレース", |ui| {
            if let Some(trace) = &self.trace {
                key_value(ui, "invocation", trace.invocation_gate.decision.as_str());
                key_value(ui, "response_candidate", &trace.language_provider_id);
                key_value(ui, "selected model", &trace.language_model);
                key_value(ui, "response", trace.response_gate.decision.as_str());
                key_value(ui, "retry", &trace.retry_count.to_string());
            } else if self.generation_report.is_some() {
                ui.label(RichText::new("成功トレースなし / 生成レポートあり").color(pal::amber()));
            } else {
                ui.label(RichText::new("ターン終了後に表示").color(pal::muted()));
            }
            if let Some((candidates, elapsed_ms)) = self.generation_details() {
                key_value(
                    ui,
                    "生成試行数 (primary・retry含む)",
                    &candidates.len().to_string(),
                );
                key_value(ui, "race-to-quality", &format!("{elapsed_ms} ms"));
                if ui
                    .link("観測済み候補・エラーを内部トレースで見る")
                    .clicked()
                {
                    self.view = View::Trace;
                }
            }
        });
        ui.add_space(8.0);
        card(ui, "Extra LLM API", |ui| {
            ui.label(
                RichText::new("OpenAI-compatible /chat/completions を追加登録")
                    .small()
                    .color(pal::muted()),
            );
            ui.add_enabled_ui(!self.busy, |ui| {
                ui.label(RichText::new("API ID").small().color(pal::muted()));
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_provider_id).hint_text("assistant-2"),
                );
                ui.label(RichText::new("Base URL").small().color(pal::muted()));
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_provider_base_url)
                        .hint_text("http://127.0.0.1:11434/v1"),
                );
                ui.label(RichText::new("モデル").small().color(pal::muted()));
                ui.add(egui::TextEdit::singleline(&mut self.new_provider_model).hint_text("model"));
                ui.label(
                    RichText::new("認証環境変数名（値は入力しない）")
                        .small()
                        .color(pal::muted()),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_provider_auth_env)
                        .hint_text("LLM_API_KEY"),
                );
                if ui
                    .add_enabled(
                        self.connection.is_some(),
                        egui::Button::new(RichText::new("＋ APIを登録").color(pal::on_accent()))
                            .fill(pal::blue()),
                    )
                    .clicked()
                {
                    self.add_provider_from_form();
                }
            });
            ui.add_space(6.0);
            let providers = self
                .connection
                .as_ref()
                .map(|connection| connection.language_providers.clone())
                .unwrap_or_default();
            if providers.is_empty() {
                ui.label(
                    RichText::new("追加登録なし。primaryを使用します。")
                        .small()
                        .color(pal::muted()),
                );
            } else {
                let mut remove_id = None;
                for provider in &providers {
                    ui.horizontal(|ui| {
                        let status = if provider.active {
                            "●"
                        } else {
                            "○ inactive"
                        };
                        ui.label(RichText::new(status).small().color(if provider.active {
                            pal::green()
                        } else {
                            pal::amber()
                        }));
                        ui.vertical(|ui| {
                            ui.label(RichText::new(&provider.id).strong().color(pal::text()));
                            ui.label(
                                RichText::new(format!(
                                    "{} · {} · {} · {}",
                                    provider.provider,
                                    provider.model,
                                    provider.base_url,
                                    provider_telemetry_label(&provider.telemetry),
                                ))
                                .small()
                                .color(pal::muted()),
                            );
                        });
                        if ui
                            .add_enabled(!self.busy, egui::Button::new("削除"))
                            .clicked()
                        {
                            remove_id = Some(provider.id.clone());
                        }
                    });
                }
                if let Some(id) = remove_id {
                    self.remove_provider(&id);
                }
                ui.label(
                    RichText::new(
                        "許可された全APIをrace開始し、最速の十分な品質の応答を採用します。Jevには匿名候補だけを渡し、遅延・成功率は補助情報です。",
                    )
                    .small()
                    .color(pal::muted()),
                );
            }
        });
    }
}

fn message_bubble(ui: &mut egui::Ui, idx: usize, message: &UiMessage) -> Option<String> {
    let mut copied = None;
    let user = message.role == ConversationRole::User;
    let fill = if user {
        pal::bubble()
    } else {
        pal::panel_raised()
    };
    let stroke = if user {
        pal::bubble_stroke()
    } else {
        pal::border()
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
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(12.0)
                .show(ui, |ui| {
                    ui.set_max_width(ui.available_width().min(740.0));
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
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
                            if ui
                                .small_button(
                                    RichText::new("📋 コピー").small().color(pal::muted()),
                                )
                                .on_hover_text("メッセージをクリップボードにコピー")
                                .clicked()
                            {
                                ui.ctx().copy_text(message.text.clone());
                                copied = Some("メッセージをコピーしました".to_owned());
                            }
                        });
                        ui.add_space(4.0);
                        if user {
                            ui.add(
                                egui::Label::new(RichText::new(&message.text).color(pal::text()))
                                    .wrap()
                                    .selectable(true),
                            );
                        } else if let Some(msg) =
                            render_markdown(ui, ("local-md", idx), &message.text)
                        {
                            copied = Some(msg);
                        }
                    });
                });
        },
    );
    copied
}

fn stat_card(ui: &mut egui::Ui, label: &str, value: &str, note: &str, color: Color32) {
    egui::Frame::new()
        .fill(pal::panel_raised())
        .stroke(Stroke::new(1.0, pal::border()))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_min_width(96.0);
                ui.label(RichText::new(label).small().color(pal::muted()));
                ui.label(RichText::new(value).strong().size(20.0).color(color));
                ui.label(RichText::new(note).small().color(pal::muted()));
            });
        });
}

pub(crate) fn card(ui: &mut egui::Ui, title: &str, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(pal::panel())
        .stroke(Stroke::new(1.0, pal::border()))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().color(pal::text()));
            ui.add_space(6.0);
            content(ui);
        });
}

fn selected_candidate_index(
    candidates: &[GeneratedLanguageCandidate],
    trace: Option<&ConversationTrace>,
) -> Option<usize> {
    let trace = trace?;
    // A retry can reuse the ID, or even the same response text. Mark only the
    // latest successful attempt bound to the final accepted ID and digest.
    candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            candidate.id == trace.language_provider_id
                && candidate.response_digest.as_deref() == Some(trace.candidate_digest.as_str())
                && candidate.error_code.is_none()
        })
        .max_by_key(|(_, candidate)| candidate.attempt)
        .map(|(index, _)| index)
}

fn generated_candidates_card(
    ui: &mut egui::Ui,
    candidates: &[GeneratedLanguageCandidate],
    elapsed_ms: u64,
    trace: Option<&ConversationTrace>,
) {
    let selected_index = selected_candidate_index(candidates, trace);
    card(
        ui,
        "観測済み生成候補 / primary・retryを含む",
        |ui| {
            key_value(
                ui,
                "race-to-quality (wall time)",
                &format!("{elapsed_ms} ms"),
            );
            ui.label(
            RichText::new("race開始から採用または候補枯渇までの時間です。途中のJev判定を含み、採用後に遅れて完了した器官やretry生成は含みません。")
                .small()
                .color(pal::muted()),
        );
            if candidates.is_empty() {
                ui.label(RichText::new("生成試行なし（生成前の中断を含む）。").color(pal::muted()));
            }
            for (index, candidate) in candidates.iter().enumerate() {
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&candidate.id).strong().color(pal::text()));
                    ui.label(
                        RichText::new(format!(
                            "attempt={} ({})",
                            candidate.attempt,
                            if candidate.attempt == 0 {
                                "初回"
                            } else {
                                "retry"
                            },
                        ))
                        .small()
                        .color(pal::muted()),
                    );
                    if selected_index == Some(index) {
                        ui.label(RichText::new("✓ 採用").strong().color(pal::green()));
                    }
                });
                key_value(
                    ui,
                    "provider / model",
                    &format!("{} / {}", candidate.provider, candidate.model),
                );
                key_value(
                    ui,
                    "generation latency",
                    &format!("{} ms", candidate.latency_ms),
                );
                key_value(
                    ui,
                    "response bytes (UTF-8)",
                    &candidate
                        .response_bytes
                        .map_or_else(|| "—".to_owned(), |bytes| bytes.to_string()),
                );
                key_value(
                    ui,
                    "error",
                    candidate.error_code.as_deref().unwrap_or("なし"),
                );
                key_value(
                    ui,
                    "session telemetry",
                    &provider_telemetry_label(&candidate.telemetry),
                );
            }
        },
    );
}

fn gate_card(
    ui: &mut egui::Ui,
    title: &str,
    decision: &str,
    confidence: f32,
    fallback: bool,
    latency_ms: u64,
) {
    card(ui, title, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(decision)
                    .strong()
                    .size(17.0)
                    .color(if fallback { pal::amber() } else { pal::green() }),
            );
            ui.label(
                RichText::new(format!("confidence {:.2}", confidence))
                    .small()
                    .color(pal::muted()),
            );
            if fallback {
                ui.label(RichText::new("fallback").small().color(pal::amber()));
            }
        });
        key_value(ui, "call latency", &format!("{latency_ms} ms"));
    });
}

fn provider_card(
    ui: &mut egui::Ui,
    title: &str,
    model: &str,
    base_url: &str,
    configured: bool,
    auth: &str,
) {
    card(ui, title, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if configured { "●" } else { "○" }).color(if configured {
                    pal::green()
                } else {
                    pal::muted()
                }),
            );
            ui.label(
                RichText::new(if configured {
                    "接続設定あり"
                } else {
                    "外部設定なし / ローカル動作"
                })
                .color(if configured {
                    pal::green()
                } else {
                    pal::muted()
                }),
            );
        });
        key_value(ui, "model", model);
        key_value(ui, "base URL", base_url);
        key_value(
            ui,
            "credential",
            if auth.is_empty() {
                "なし"
            } else {
                "環境変数のみ"
            },
        );
    });
}

fn provider_telemetry_label(
    telemetry: &kamimusuhi_runtime::llm_jev::LanguageProviderTelemetrySnapshot,
) -> String {
    let latency = telemetry
        .ewma_latency_ms
        .map_or_else(|| "latency=?".to_owned(), |value| format!("ewma={value}ms"));
    let success = telemetry.success_rate.map_or_else(
        || "success=?".to_owned(),
        |value| format!("success={:.0}%", value * 100.0),
    );
    format!("session calls={}, {latency}, {success}", telemetry.calls)
}

fn key_value(ui: &mut egui::Ui, key: &str, value: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!("{key}: "))
                .small()
                .color(pal::muted()),
        );
        ui.label(RichText::new(value).small().color(pal::text()));
    });
}

fn short_id(value: &str) -> String {
    if value.len() <= 18 {
        value.to_owned()
    } else {
        format!("{}…", &value[..18])
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use kamimusuhi_runtime::llm_jev::{Decision, DecisionResult, LanguageProviderTelemetry};

    use super::*;

    fn candidate(id: &str, attempt: u8, digest: &str) -> GeneratedLanguageCandidate {
        GeneratedLanguageCandidate {
            id: id.to_owned(),
            attempt,
            provider: "mock".to_owned(),
            model: "fixture".to_owned(),
            latency_ms: 10,
            response_bytes: Some(12),
            response_digest: Some(digest.to_owned()),
            error_code: None,
            telemetry: LanguageProviderTelemetry::default().snapshot(),
        }
    }

    fn trace(
        candidates: Vec<GeneratedLanguageCandidate>,
        id: &str,
        digest: &str,
    ) -> ConversationTrace {
        let gate = |decision: Decision| DecisionResult {
            decision,
            confidence: 1.0,
            probabilities: [(decision.as_str().to_owned(), 1.0)].into_iter().collect(),
            provider: "rule-based".to_owned(),
            model: "fixture".to_owned(),
            latency_ms: 0,
            fallback: false,
            fallback_reason: None,
        };
        ConversationTrace {
            core_state_before: ConversationCoreState::default(),
            invocation_gate: gate(Decision::Speak),
            preparation: None,
            assessments: Vec::new(),
            provider_candidates: Vec::new(),
            provider_selection: None,
            provider_telemetry: Default::default(),
            generation_latency_ms: 10,
            total_turn_latency_ms: 20,
            generated_candidates: candidates,
            late_candidates: Vec::new(),
            decision_fallbacks: Vec::new(),
            language_provider_id: id.to_owned(),
            language_provider: "mock".to_owned(),
            language_model: "fixture".to_owned(),
            language_latency_ms: 10,
            response_gate: gate(Decision::Accept),
            candidate_digest: digest.to_owned(),
            retry_count: 0,
            core_state_after: ConversationCoreState::default(),
        }
    }

    #[test]
    fn selection_requires_final_id_digest_and_success() {
        let mut failed = candidate("primary", 1, "final");
        failed.error_code = Some("TIMEOUT".to_owned());
        let mut candidates = vec![
            candidate("primary", 0, "superseded"),
            candidate("other", 0, "final"),
            failed,
        ];
        let accepted = trace(Vec::new(), "primary", "final");
        assert_eq!(selected_candidate_index(&candidates, Some(&accepted)), None);
        candidates.push(candidate("primary", 1, "final"));
        assert_eq!(
            selected_candidate_index(&candidates, Some(&accepted)),
            Some(3)
        );
        assert_eq!(selected_candidate_index(&candidates, None), None);
    }

    #[test]
    fn identical_retry_marks_only_latest_matching_attempt() {
        let candidates = vec![
            candidate("primary", 0, "same"),
            candidate("primary", 1, "same"),
            candidate("other", 0, "same"),
        ];
        let mut accepted = trace(Vec::new(), "primary", "same");
        accepted.retry_count = 1;
        assert_eq!(
            selected_candidate_index(&candidates, Some(&accepted)),
            Some(1)
        );
        // Reselection can choose an unchanged organ instead of the retried one.
        accepted.language_provider_id = "other".to_owned();
        assert_eq!(
            selected_candidate_index(&candidates, Some(&accepted)),
            Some(2)
        );
    }

    #[test]
    fn failed_turn_keeps_its_report_and_clears_previous_success_on_send() {
        let (commands, command_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let mut app = NativeApp::with_channels(commands, events);
        app.apply_ready(ReadyState {
            individual_id: "fixture-individual".to_owned(),
            session_id: "fixture-session".to_owned(),
            subject: "fixture-user".to_owned(),
            history: Vec::new(),
            connection: ConnectionSummary {
                jev_configured: false,
                jev_model: "rule-based".to_owned(),
                jev_base_url: "in-process".to_owned(),
                llm_provider: "mock".to_owned(),
                llm_model: "fixture".to_owned(),
                llm_base_url: "in-process".to_owned(),
                auth_variables: Vec::new(),
                language_providers: Vec::new(),
            },
        });
        let previous = vec![candidate("primary", 0, "previous")];
        event_tx
            .send(WorkerEvent::GenerationReport {
                candidates: previous.clone(),
                elapsed_ms: 10,
            })
            .unwrap();
        event_tx
            .send(WorkerEvent::Reply {
                response: "前の応答".to_owned(),
                trace: Some(Box::new(trace(previous, "primary", "previous"))),
                elapsed_ms: 20,
                history_messages: 2,
                core_state: None,
            })
            .unwrap();
        let ctx = egui::Context::default();
        app.poll_events(&ctx);
        assert!(app.trace.is_some());
        assert_eq!(app.last_elapsed_ms, Some(20));

        app.input = "次の入力".to_owned();
        app.send_current();
        assert!(matches!(
            command_rx.try_recv(),
            Ok(WorkerCommand::Send { .. })
        ));
        assert!(app.trace.is_none());
        assert!(app.generation_report.is_none());
        assert!(app.last_elapsed_ms.is_none());

        let mut failed = candidate("primary", 0, "unused");
        failed.response_bytes = None;
        failed.response_digest = None;
        failed.error_code = Some("TIMEOUT".to_owned());
        event_tx
            .send(WorkerEvent::GenerationReport {
                candidates: vec![failed],
                elapsed_ms: 60_000,
            })
            .unwrap();
        event_tx
            .send(WorkerEvent::ProvidersUpdated(Vec::new()))
            .unwrap();
        event_tx
            .send(WorkerEvent::Error {
                message: "turn failed".to_owned(),
            })
            .unwrap();
        app.poll_events(&ctx);
        let (candidates, elapsed_ms) = app.generation_details().unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].id, "primary");
        assert_eq!(candidates[0].error_code.as_deref(), Some("TIMEOUT"));
        assert_eq!(elapsed_ms, 60_000);
        assert_eq!(
            selected_candidate_index(candidates, app.trace.as_ref()),
            None
        );
        assert!(app.trace.is_none());
        assert!(app.last_elapsed_ms.is_none());
        assert!(!app.busy);
        assert_eq!(app.last_error.as_deref(), Some("turn failed"));
        assert_eq!(app.turn_count, 1);
        assert_eq!(app.messages.len(), 2);

        app.input = "再送".to_owned();
        app.send_current();
        assert!(app.generation_details().is_none());
        assert!(app.last_error.is_none());

        event_tx
            .send(WorkerEvent::Reply {
                response: "再送の応答".to_owned(),
                trace: Some(Box::new(trace(Vec::new(), "primary", "next"))),
                elapsed_ms: 20,
                history_messages: 4,
                core_state: None,
            })
            .unwrap();
        app.poll_events(&ctx);
        assert!(app.trace.is_some());
        // Even a locally rejected Send must not leave the prior success visible.
        app.input = "a".repeat(kamimusuhi_runtime::dialogue::MAX_INPUT_BYTES + 1);
        app.send_current();
        assert!(app.trace.is_none());
        assert!(app.generation_details().is_none());
        assert!(app.last_elapsed_ms.is_none());
        assert!(app.last_error.is_some());
        assert!(!app.busy);
    }
}
