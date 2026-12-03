//! Native `/connect` and `/models` for OpenCode. Authentication is a client
//! operation, not an LLM prompt; nothing entered here enters chat history.
mod client;

use gpui::{App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, IntoElement, Render, SharedString, Task, Window, div, prelude::*, px};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

use super::session::{Session, State};
use crate::{
    acp::Launch,
    assets::Icon,
    editor::{Cancel, Editor, Newline},
    theme::Theme,
    ui::{HoverFill as _, icon_button, icon_el, input_box, modal_panel, text_button, tooltip_view},
};
use client::{Attempt, Client, Integration, Model, segment};

pub enum ConnectEvent {
    Dismissed,
    Done,
}

#[derive(Clone, PartialEq)]
enum Stage {
    Providers,
    Provider,
    Form,
    Waiting,
    Models,
    Rename(String),
    Delete(String),
}

#[derive(Clone)]
enum Action {
    Provider(usize),
    Method(Value),
    Models,
    Activate(String),
    Rename(String),
    Delete(String),
    Model(Model),
    Info(String),
}

struct Row {
    name: String,
    detail: String,
    action: Action,
    section: Option<&'static str>,
}

impl Row {
    fn new(name: impl Into<String>, detail: impl Into<String>, action: Action) -> Self {
        Self { name: name.into(), detail: detail.into(), action, section: None }
    }

    fn section(mut self, section: &'static str) -> Self {
        self.section = Some(section);
        self
    }
}

struct Field {
    schema: Value,
    input: Entity<Editor>,
}

pub struct ConnectDialog {
    session: Entity<Session>,
    launch: Launch,
    client: Option<Arc<Client>>,
    integrations: Vec<Integration>,
    models: Vec<Model>,
    provider: Option<usize>,
    method: Value,
    stage: Stage,
    search: Entity<Editor>,
    input: Entity<Editor>,
    label: Entity<Editor>,
    fields: Vec<Field>,
    selected: usize,
    busy: bool,
    error: Option<String>,
    message: Option<String>,
    attempt: Option<Arc<Attempt>>,
    task: Option<Task<()>>,
    polling: Option<Task<()>>,
    focus: FocusHandle,
    focus_next: bool,
    scroll: gpui::ScrollHandle,
}

impl EventEmitter<ConnectEvent> for ConnectDialog {}

impl ConnectDialog {
    pub fn new(session: Entity<Session>, launch: Launch, models: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| Editor::single_line("Search providers or models…", cx));
        let input = cx.new(|cx| Editor::single_line("", cx));
        let label = cx.new(|cx| Editor::single_line("Account label (optional)", cx));
        window.focus(&search.focus_handle(cx));
        cx.observe(&search, |this: &mut Self, _, cx| {
            this.selected = 0;
            this.scroll.scroll_to_item(0);
            cx.notify();
        })
        .detach();
        let mut this = Self {
            session,
            launch,
            client: None,
            integrations: Vec::new(),
            models: Vec::new(),
            provider: None,
            method: Value::Null,
            stage: if models { Stage::Models } else { Stage::Providers },
            search,
            input,
            label,
            fields: Vec::new(),
            selected: 0,
            busy: false,
            error: None,
            message: None,
            attempt: None,
            task: None,
            polling: None,
            focus: cx.focus_handle(),
            focus_next: false,
            scroll: gpui::ScrollHandle::new(),
        };
        this.load(models, cx);
        this
    }

    fn load(&mut self, models: bool, cx: &mut Context<Self>) {
        let launch = self.launch.clone();
        self.run(
            move || {
                let client = Arc::new(Client::connect(launch)?);
                let integrations = client.integrations()?;
                let list = if models { client.models(None)? } else { Vec::new() };
                Ok((client, integrations, list))
            },
            |this, (client, integrations, models), cx| {
                this.client = Some(client);
                this.integrations = integrations;
                this.models = models;
                cx.notify();
            },
            cx,
        );
    }

    fn run<T: Send + 'static>(
        &mut self,
        job: impl FnOnce() -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { job() }).await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(value) => done(this, value, cx),
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn provider(&self) -> Option<&Integration> {
        self.provider.and_then(|i| self.integrations.get(i))
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.client.is_none() {
            self.load(self.stage == Stage::Models, cx);
        } else if self.stage == Stage::Models {
            self.show_models(cx);
        } else {
            self.reload(cx);
        }
    }

    fn rows(&self, cx: &App) -> Vec<Row> {
        let query = self.search.read(cx).text(cx).to_lowercase();
        let mut rows = Vec::new();
        match self.stage {
            Stage::Providers => {
                let mut providers: Vec<_> = self.integrations.iter().enumerate().collect();
                providers.sort_by_key(|(_, p)| (p.connections.is_empty(), p.name.to_lowercase()));
                for (i, p) in providers {
                    if !format!("{} {}", p.name, p.id).to_lowercase().contains(&query) {
                        continue;
                    }
                    let detail = if p.connections.is_empty() { p.id.clone() } else { format!("Connected · {} account(s)", p.connections.len()) };
                    rows.push(Row::new(p.name.clone(), detail, Action::Provider(i)));
                }
            }
            Stage::Provider => {
                if let Some(provider) = self.provider() {
                    rows = provider_rows(provider);
                    rows.retain(|row| format!("{} {}", row.name, row.detail).to_lowercase().contains(&query));
                }
            }
            Stage::Models => {
                for model in &self.models {
                    if !format!("{} {} {}", model.name, model.id, model.provider_id).to_lowercase().contains(&query) {
                        continue;
                    }
                    // Providers and integrations need not have the same ID.
                    rows.push(Row::new(model.name.clone(), format!("{} · {}", model.provider_id, model.model_id), Action::Model(model.clone())));
                }
            }
            _ => {}
        }
        rows
    }

    fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.error = None;
        self.message = None;
        match action {
            Action::Provider(i) => {
                self.provider = Some(i);
                self.stage = Stage::Provider;
                self.clear_search(window, cx);
            }
            Action::Method(method) => {
                self.method = method;
                self.fields = self.method["form"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|schema| {
                        let input = cx.new(|cx| Editor::single_line(schema["placeholder"].as_str().unwrap_or_default().to_string(), cx));
                        input.update(cx, |e, cx| {
                            e.set_masked(schema["hidden"].as_bool() == Some(true), cx);
                            if let Some(value) = schema.get("default") {
                                let value = if let Some(values) = value.as_array() {
                                    values.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
                                } else {
                                    value.as_str().map(str::to_string).unwrap_or_else(|| value.to_string())
                                };
                                e.set_text(&value, cx);
                            }
                        });
                        cx.observe(&input, |_: &mut Self, _, cx| cx.notify()).detach();
                        Field { schema: schema.clone(), input }
                    })
                    .collect();
                self.stage = Stage::Form;
                let key = self.method["type"] == "key";
                self.input.update(cx, |e, cx| {
                    e.set_text("", cx);
                    e.set_masked(key, cx);
                });
                self.label.update(cx, |e, cx| e.set_text("", cx));
                let focus = self.form_focuses(cx).into_iter().next().unwrap_or_else(|| self.label.focus_handle(cx));
                window.focus(&focus);
            }
            Action::Models => self.show_models(cx),
            Action::Activate(id) => {
                let Some(client) = self.client.clone() else { return };
                self.run(
                    move || client.request("POST", &format!("/api/credential/{}/activate", segment(&id)), json!({})),
                    |this, _, cx| {
                        this.reopen_session(cx);
                        this.show_models(cx);
                    },
                    cx,
                );
            }
            Action::Rename(id) => {
                let label = self
                    .provider()
                    .and_then(|p| p.connections.iter().find(|c| c["id"].as_str() == Some(&id)))
                    .and_then(|c| c["label"].as_str())
                    .unwrap_or_default()
                    .to_string();
                self.stage = Stage::Rename(id);
                self.input.update(cx, |e, cx| {
                    e.set_masked(false, cx);
                    e.set_text(&label, cx);
                    e.select_range(0..label.len(), cx);
                });
                window.focus(&self.input.focus_handle(cx));
            }
            Action::Delete(id) => {
                self.stage = Stage::Delete(id);
                window.focus(&self.focus);
            }
            Action::Model(model) => self.choose_model(model, cx),
            Action::Info(message) => self.message = Some(message),
        }
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = 0;
        self.search.update(cx, |e, cx| e.set_text("", cx));
        window.focus(&self.search.focus_handle(cx));
    }

    fn show_models(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        self.stage = Stage::Models;
        self.focus_next = true;
        self.search.update(cx, |e, cx| e.set_text("", cx));
        self.selected = 0;
        let provider = self.provider().map(|p| p.id.clone());
        self.run(
            move || client.models(provider.as_deref()),
            |this, models, _| {
                this.models = models;
            },
            cx,
        );
    }

    fn reopen_session(&self, cx: &mut Context<Self>) {
        self.session.update(cx, |s, cx| {
            if matches!(s.state, State::NeedsAuth | State::Failed(_)) {
                s.signed_in(cx);
            } else {
                s.start(cx);
            }
        });
    }

    fn choose_model(&mut self, model: Model, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        if session.state.busy() {
            self.error = Some("Wait for the current turn or connection to finish before changing models.".into());
            return;
        }
        let Some(id) = session.acp_session().map(str::to_string) else {
            self.reopen_session(cx);
            self.error = Some("The conversation is starting. Choose the model again once it is ready.".into());
            return;
        };
        let Some(client) = self.client.clone() else { return };
        let selected = format!("{}/{}", model.provider_id, model.id);
        self.run(
            move || {
                client.request(
                    "POST",
                    &format!("/api/session/{}/model", segment(&id)),
                    json!({ "model": { "id": model.id, "providerID": model.provider_id } }),
                )
            },
            move |this, _, cx| {
                this.session.update(cx, |s, cx| {
                    s.confirm_opencode_model(crate::settings::AgentModel { model: selected.clone(), effort: None }, cx);
                });
                cx.emit(ConnectEvent::Done);
            },
            cx,
        );
    }

    fn submit(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match self.stage.clone() {
            Stage::Providers | Stage::Provider | Stage::Models => {
                if let Some(row) = self.rows(cx).get(self.selected) {
                    self.act(row.action.clone(), window, cx);
                }
            }
            Stage::Form => self.authenticate(cx),
            Stage::Waiting => self.complete_code(cx),
            Stage::Rename(id) => {
                let label = self.input.read(cx).text(cx).trim().to_string();
                if label.is_empty() {
                    self.error = Some("Enter an account label.".into());
                    cx.notify();
                    return;
                }
                let Some(client) = self.client.clone() else { return };
                self.run(
                    move || client.request("PATCH", &format!("/api/credential/{}", segment(&id)), json!({ "label": label })),
                    |this, _, cx| this.reload(cx),
                    cx,
                );
                self.input.update(cx, |e, cx| e.set_text("", cx));
            }
            Stage::Delete(id) => {
                let Some(client) = self.client.clone() else { return };
                self.run(move || client.request("DELETE", &format!("/api/credential/{}", segment(&id)), Value::Null), |this, _, cx| this.reload(cx), cx);
            }
        }
    }

    fn authenticate(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let Some(provider) = self.provider() else { return };
        let provider = provider.id.clone();
        let kind = self.method["type"].as_str().unwrap_or_default().to_string();
        let mut answer = serde_json::Map::new();
        for field in &self.fields {
            if !visible(&field.schema, &answer) {
                continue;
            }
            let text = field.input.read(cx).text(cx);
            match field_value(&field.schema, &text) {
                Ok(Some(value)) => {
                    answer.insert(field.schema["key"].as_str().unwrap_or_default().into(), value);
                }
                Ok(None) => {}
                Err(error) => {
                    self.error = Some(error);
                    cx.notify();
                    return;
                }
            }
        }
        let key = self.input.read(cx).text(cx);
        if kind == "key" && key.trim().is_empty() {
            self.error = Some("Enter an API key.".into());
            cx.notify();
            return;
        }
        let mut body = json!({ "label": self.label.read(cx).text(cx), "answer": answer });
        if kind == "key" {
            body["key"] = Value::String(key);
        } else {
            body["methodID"] = self.method["id"].clone();
        }
        if body["label"].as_str().is_some_and(|s| s.trim().is_empty()) {
            body.as_object_mut().unwrap().remove("label");
        }
        // Drop editor buffers as soon as they're handed to the HTTP worker.
        self.input.update(cx, |e, cx| e.set_text("", cx));
        for field in &self.fields {
            field.input.update(cx, |e, cx| e.set_text("", cx));
        }
        self.run(
            move || {
                let path = format!("/api/integration/{}/connect/{kind}", segment(&provider));
                let reply = client.request("POST", &path, body)?;
                if kind == "oauth" || kind == "command" {
                    let id = reply["data"]["attemptID"].as_str().ok_or("OpenCode didn't return a login attempt")?;
                    Ok(Some(Arc::new(Attempt { client, path: format!("{path}/{}", segment(id)), details: reply["data"].clone() })))
                } else {
                    Ok(None)
                }
            },
            |this, attempt, cx| match attempt {
                Some(attempt) => {
                    this.stage = Stage::Waiting;
                    this.focus_next = true;
                    this.attempt = Some(attempt);
                    this.input.update(cx, |e, cx| e.set_masked(true, cx));
                    this.poll(cx);
                }
                None => {
                    this.reopen_session(cx);
                    this.show_models(cx);
                }
            },
            cx,
        );
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let Some(attempt) = self.attempt.clone() else { return };
        self.polling = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let attempt = attempt.clone();
                let status = cx.background_executor().spawn(async move { attempt.client.request("GET", &attempt.path, Value::Null) }).await;
                let mut pending = false;
                if this
                    .update(cx, |this, cx| {
                        match status {
                            Ok(value) => match value["data"]["status"].as_str() {
                                Some("pending") => {
                                    pending = true;
                                    if let Some(message) = value["data"]["message"].as_str() {
                                        this.message = Some(message.chars().take(8192).collect());
                                    }
                                }
                                Some("complete") => {
                                    this.attempt = None;
                                    this.reopen_session(cx);
                                    this.show_models(cx);
                                }
                                Some("expired") => {
                                    this.error = Some("The login expired. Go back and try again.".into());
                                    this.attempt = None;
                                }
                                _ => {
                                    this.error = Some("Authentication failed. Go back and try again.".into());
                                    this.attempt = None;
                                }
                            },
                            Err(error) => {
                                this.error = Some(error);
                                this.attempt = None;
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                    || !pending
                {
                    return;
                }
            }
        }));
    }

    fn complete_code(&mut self, cx: &mut Context<Self>) {
        let Some(attempt) = self.attempt.clone() else { return };
        if attempt.details["mode"] != "code" && attempt.details["paste"] != true {
            return;
        }
        let code = self.input.read(cx).text(cx).trim().to_string();
        if code.is_empty() {
            self.error = Some("Paste the authorization code or redirect URL.".into());
            cx.notify();
            return;
        }
        self.input.update(cx, |e, cx| e.set_text("", cx));
        self.run(
            move || attempt.client.request("POST", &format!("{}/complete", attempt.path), json!({ "code": code })),
            |this, _, _| {
                this.message = Some("Authorization submitted. Waiting for OpenCode…".into());
            },
            cx,
        );
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let id = self.provider().map(|p| p.id.clone());
        self.run(
            move || client.integrations(),
            move |this, list, cx| {
                this.provider = id.and_then(|id| list.iter().position(|p| p.id == id));
                this.integrations = list;
                this.stage = if this.provider.is_some() { Stage::Provider } else { Stage::Providers };
                this.search.update(cx, |e, cx| e.set_text("", cx));
            },
            cx,
        );
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.polling = None;
        self.attempt = None;
        self.fields.clear();
        self.input.update(cx, |e, cx| e.set_text("", cx));
        self.error = None;
        self.message = None;
        match self.stage {
            Stage::Providers => {
                cx.emit(ConnectEvent::Dismissed);
                return;
            }
            Stage::Provider | Stage::Models => {
                self.provider = None;
                self.stage = Stage::Providers;
                self.reload(cx);
            }
            _ => self.stage = Stage::Provider,
        }
        self.clear_search(window, cx);
        cx.notify();
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(ConnectEvent::Dismissed);
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        let len = rows.len();
        if len == 0 {
            return;
        }
        self.selected = (self.selected as isize + delta).rem_euclid(len as isize) as usize;
        self.scroll.scroll_to_item(row_item_index(&rows, self.selected));
        cx.notify();
    }

    fn tab_field(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        let fields = self.form_focuses(cx);
        let at = fields.iter().position(|f| f.is_focused(window)).unwrap_or(0);
        let at = if backwards { (at + fields.len() - 1) % fields.len() } else { (at + 1) % fields.len() };
        window.focus(&fields[at]);
    }

    fn form_focuses(&self, cx: &App) -> Vec<FocusHandle> {
        let mut fields = Vec::new();
        let mut answer = serde_json::Map::new();
        for field in &self.fields {
            if !visible(&field.schema, &answer) {
                continue;
            }
            if field.schema["type"] == "external" {
                continue;
            }
            if let Ok(Some(value)) = field_value(&field.schema, &field.input.read(cx).text(cx)) {
                answer.insert(field.schema["key"].as_str().unwrap_or_default().into(), value);
            }
            fields.push(field.input.focus_handle(cx));
        }
        if self.method["type"] == "key" {
            fields.push(self.input.focus_handle(cx));
        }
        fields.push(self.label.focus_handle(cx));
        fields
    }
}

impl Focusable for ConnectDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ConnectDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        if self.focus_next {
            self.focus_next = false;
            let focus = if matches!(self.stage, Stage::Models | Stage::Providers | Stage::Provider) {
                self.search.focus_handle(cx)
            } else if self.stage == Stage::Waiting && self.attempt.as_ref().is_some_and(|a| a.details["mode"] == "code" || a.details["paste"] == true) {
                self.input.focus_handle(cx)
            } else {
                self.focus.clone()
            };
            window.focus(&focus);
        }
        let title = match self.stage {
            Stage::Providers => "Connect a provider".to_string(),
            Stage::Provider => self.provider().map(|p| p.name.clone()).unwrap_or_default(),
            Stage::Models => "Choose a model".into(),
            Stage::Rename(_) => "Rename account".into(),
            Stage::Delete(_) => "Remove this saved account?".into(),
            _ => format!("Connect · {}", self.provider().map(|p| p.name.as_str()).unwrap_or("OpenCode")),
        };
        let list_stage = matches!(self.stage, Stage::Providers | Stage::Provider | Stage::Models);
        let rows = self.rows(cx);
        let mut panel = modal_panel(cx)
            .key_context("InputDialog")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::cancel))
            .capture_action(cx.listener(|this, _: &crate::editor::MoveUp, _, cx| {
                if matches!(this.stage, Stage::Providers | Stage::Provider | Stage::Models) {
                    this.move_selection(-1, cx);
                } else {
                    cx.propagate();
                }
            }))
            .capture_action(cx.listener(|this, _: &crate::editor::MoveDown, _, cx| {
                if matches!(this.stage, Stage::Providers | Stage::Provider | Stage::Models) {
                    this.move_selection(1, cx);
                } else {
                    cx.propagate();
                }
            }))
            .capture_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, window, cx| {
                if this.stage == Stage::Form && e.keystroke.key == "tab" {
                    this.tab_field(e.keystroke.modifiers.shift, window, cx);
                    cx.stop_propagation();
                } else if this.stage == Stage::Provider
                    && !this.busy
                    && (e.keystroke.key == "f2" || e.keystroke.key == "delete" && this.search.read(cx).text(cx).is_empty())
                    && let Some(Row { action: Action::Activate(id), .. }) = this.rows(cx).get(this.selected)
                {
                    let action = if e.keystroke.key == "f2" { Action::Rename(id.clone()) } else { Action::Delete(id.clone()) };
                    this.act(action, window, cx);
                    cx.stop_propagation();
                }
            }))
            .w(px(560.))
            .max_w(window.viewport_size().width - px(48.))
            .p_3()
            .gap_2()
            .child(
                div().flex().items_center().justify_between().child(div().font_weight(FontWeight::SEMIBOLD).child(title)).child(
                    div()
                        .flex()
                        .gap_2()
                        .when(list_stage, |el| {
                            el.child(
                                icon_button("connect-refresh", Icon::Refresh, theme.text_dim.into(), cx)
                                    .tooltip(|_, cx| tooltip_view("Refresh", cx))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                            )
                        })
                        .child(
                            icon_button("connect-close", Icon::X, theme.text_dim.into(), cx)
                                .tooltip(|_, cx| tooltip_view("Close", cx))
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(ConnectEvent::Dismissed))),
                        ),
                ),
            )
            .child(div().text_size(px(12.)).text_color(theme.text_muted).child("OpenCode manages credentials. Keys and codes are never sent to the agent."));
        if list_stage {
            panel = panel.child(input_box(&self.search, None, window, cx));
            let mut list = div().id("connect-choices").track_scroll(&self.scroll).max_h(px(340.)).overflow_y_scroll().flex().flex_col().gap_1();
            let mut previous_section = None;
            for (i, Row { name, detail, action, section }) in rows.into_iter().enumerate() {
                if section != previous_section
                    && let Some(section) = section
                {
                    list =
                        list.child(div().px_2().pt_2().pb_1().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(theme.text_dim).child(section));
                }
                previous_section = section;
                let account = match &action {
                    Action::Activate(id) => Some(id.clone()),
                    _ => None,
                };
                let icon = match &action {
                    Action::Activate(_) => Icon::Key,
                    Action::Method(_) => Icon::Plus,
                    Action::Models | Action::Model(_) => Icon::Sparkle,
                    _ => Icon::Cloud,
                };
                let chevron = matches!(action, Action::Provider(_) | Action::Models);
                let group = SharedString::from(format!("connect-row-{i}"));
                list = list.child(
                    div()
                        .id(("connect-choice", i))
                        .group(group.clone())
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1p5()
                        .rounded(px(8.))
                        .cursor_pointer()
                        .when(i == self.selected, |el| el.bg(theme.accent_soft))
                        .row_hover(theme.hover)
                        .on_click(cx.listener(move |this, _, window, cx| this.act(action.clone(), window, cx)))
                        .child(icon_el(icon, px(14.), theme.text_muted.into()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().text_size(px(13.)).truncate().child(name))
                                .when(!detail.is_empty(), |el| el.child(div().text_size(px(11.)).truncate().text_color(theme.text_dim).child(detail))),
                        )
                        .when_some(account, |el, id| {
                            let remove = id.clone();
                            el.child(
                                div()
                                    .flex()
                                    .flex_shrink_0()
                                    .gap_0p5()
                                    .when(i != self.selected, |el| el.invisible().group_hover(group, |s| s.visible()))
                                    .child(
                                        icon_button(("connect-account-rename", i), Icon::Pencil, theme.text_dim.into(), cx)
                                            .tooltip(|_, cx| tooltip_view("Rename Account", cx))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.act(Action::Rename(id.clone()), window, cx);
                                            })),
                                    )
                                    .child(
                                        icon_button(("connect-account-remove", i), Icon::Trash, theme.text_dim.into(), cx)
                                            .tooltip(|_, cx| tooltip_view("Remove Account…", cx))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.act(Action::Delete(remove.clone()), window, cx);
                                            })),
                                    ),
                            )
                        })
                        .when(chevron, |el| el.child(icon_el(Icon::ChevronRight, px(13.), theme.text_dim.into()))),
                );
            }
            if self.rows(cx).is_empty() && !self.busy {
                let empty = if self.error.is_some() {
                    "Couldn't load the list. Refresh to try again."
                } else if !self.search.read(cx).text(cx).is_empty() {
                    "No matching providers or models."
                } else if self.stage == Stage::Providers {
                    "OpenCode hasn't returned any providers for this project. Refresh to try again."
                } else {
                    "No available chat models or accounts. Connect a provider, then refresh."
                };
                list = list.child(div().p_2().text_color(theme.text_muted).child(empty));
            }
            panel = panel.child(list);
        }
        if self.stage == Stage::Form {
            if self.method["type"] == "command" {
                let command = self.method["command"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                panel = panel.child(div().text_size(px(12.)).child(format!("OpenCode will run: {command}")));
            }
            let mut form = div().id("connect-form").max_h(px(300.)).overflow_y_scroll().flex().flex_col().gap_2();
            let mut answer = serde_json::Map::new();
            for field in &self.fields {
                if !visible(&field.schema, &answer) {
                    continue;
                }
                if let Ok(Some(value)) = field_value(&field.schema, &field.input.read(cx).text(cx)) {
                    answer.insert(field.schema["key"].as_str().unwrap_or_default().into(), value);
                }
                let title = field.schema["title"].as_str().or(field.schema["key"].as_str()).unwrap_or_default();
                if field.schema["type"] == "external" {
                    let url = field.schema["url"].as_str().unwrap_or_default().to_string();
                    if browser_url(&url) {
                        form = form.child(
                            div()
                                .id(SharedString::from(format!("connect-external-{title}")))
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(theme.accent)
                                .child(title.to_string())
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        );
                    }
                    continue;
                }
                form = form.child(div().text_size(px(12.)).child(title.to_string())).child(input_box(&field.input, None, window, cx));
                if let Some(description) = field.schema["description"].as_str() {
                    form = form.child(div().text_size(px(11.)).text_color(theme.text_muted).child(description.to_string()));
                }
                let boolean_options = vec![json!({"value": "true", "label": "Yes"}), json!({"value": "false", "label": "No"})];
                let options = if field.schema["type"] == "boolean" { Some(&boolean_options) } else { field.schema["options"].as_array() };
                if let Some(options) = options {
                    for (i, option) in options.iter().enumerate() {
                        let value = option["value"].as_str().unwrap_or_default().to_string();
                        let label = option["label"].as_str().unwrap_or(&value).to_string();
                        let input = field.input.clone();
                        let key = field.schema["key"].as_str().unwrap_or_default().to_string();
                        let multiple = field.schema["type"] == "multiselect";
                        form = form.child(
                            div()
                                .id(SharedString::from(format!("connect-option-{key}-{i}")))
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(theme.accent)
                                .child(label)
                                .on_click(move |_, _, cx| {
                                    input.update(cx, |e, cx| {
                                        if multiple {
                                            let text = e.text(cx);
                                            let mut values: Vec<_> = text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
                                            if values.contains(&value) {
                                                values.retain(|v| v != &value);
                                            } else {
                                                values.push(value.clone());
                                            }
                                            e.set_text(&values.join(", "), cx);
                                        } else {
                                            e.set_text(&value, cx);
                                        }
                                    })
                                }),
                        );
                    }
                }
            }
            if self.method["type"] == "key" {
                form = form.child(div().text_size(px(12.)).child("API key")).child(input_box(&self.input, None, window, cx));
            }
            form = form.child(input_box(&self.label, None, window, cx));
            panel = panel.child(form);
        }
        if self.stage == Stage::Waiting
            && let Some(attempt) = &self.attempt
        {
            let instructions =
                attempt.details["instructions"].as_str().or(self.message.as_deref()).unwrap_or("Follow the authentication command to sign in.").to_string();
            let url = attempt.details["url"].as_str().unwrap_or_default().to_string();
            panel = panel.child(div().text_size(px(12.)).child(instructions.clone()));
            if browser_url(&url) {
                panel = panel.child(text_button("connect-browser", "Open browser", true, cx).on_click(move |_, _, cx| cx.open_url(&url)));
            }
            panel = panel.child(
                text_button("connect-copy", "Copy instructions", false, cx)
                    .on_click(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(instructions.clone()))),
            );
            if attempt.details["mode"] == "code" || attempt.details["paste"] == true {
                panel = panel
                    .child(div().text_size(px(12.)).child("Paste authorization code or redirect URL"))
                    .child(input_box(&self.input, None, window, cx))
                    .child(text_button("connect-code", "Continue", true, cx).on_click(cx.listener(|this, _, window, cx| this.submit(&Newline, window, cx))));
            } else {
                panel = panel.child(div().text_size(px(12.)).child("Waiting for authorization…"));
            }
        }
        if matches!(self.stage, Stage::Rename(_)) {
            panel = panel.child(input_box(&self.input, None, window, cx));
        }
        if matches!(self.stage, Stage::Delete(_)) {
            panel = panel.child(
                div()
                    .text_size(px(12.))
                    .child("This removes the account from OpenCode, including for its other clients. Environment credentials are unaffected."),
            );
        }
        if self.busy {
            panel = panel.child(div().text_size(px(12.)).text_color(theme.text_muted).child("Contacting OpenCode…"));
        }
        if let Some(error) = &self.error {
            panel = panel.child(div().text_size(px(12.)).text_color(theme.error).child(error.clone()));
        }
        if let Some(message) = &self.message {
            panel = panel.child(div().text_size(px(12.)).text_color(theme.text_muted).child(message.clone()));
        }
        panel.child(
            div().flex().gap_2().child(text_button("connect-back", "Back", false, cx).on_click(cx.listener(|this, _, window, cx| this.back(window, cx)))).when(
                matches!(self.stage, Stage::Form | Stage::Rename(_) | Stage::Delete(_)),
                |el| {
                    el.child(
                        text_button("connect-submit", if matches!(self.stage, Stage::Delete(_)) { "Remove account" } else { "Continue" }, true, cx)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(&Newline, window, cx))),
                    )
                },
            ),
        )
    }
}

/// One navigable row per account; editing is secondary, never an activation.
fn provider_rows(provider: &Integration) -> Vec<Row> {
    let mut rows = Vec::new();
    if !provider.connections.is_empty() {
        rows.push(Row::new("Choose a model", "Use this provider in the current conversation", Action::Models).section("Conversation"));
    }
    for account in &provider.connections {
        if let Some(id) = account["id"].as_str() {
            let method = match account["method"].as_str() {
                Some("oauth") => "OAuth account",
                Some("key") => "API key",
                Some("external") => "External credentials",
                _ => "Click to use this account",
            };
            rows.push(
                Row::new(account["label"].as_str().unwrap_or("Account"), account["status"]["message"].as_str().unwrap_or(method), Action::Activate(id.into()))
                    .section("Accounts"),
            );
        } else {
            rows.push(
                Row::new(
                    "Environment connection",
                    account["name"].as_str().unwrap_or_default(),
                    Action::Info("Environment credentials are managed on the OpenCode service, not in Kuana.".into()),
                )
                .section("Accounts"),
            );
        }
    }
    for method in &provider.methods {
        let kind = method["type"].as_str().unwrap_or_default();
        let fallback = match kind {
            "key" => "API key",
            "oauth" => "Sign in with browser",
            "command" => "Run authentication command",
            "external" => "External credentials",
            _ => "Environment variables",
        };
        let action = if kind == "env" {
            let names = method["names"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            Action::Info(format!("Configure {names} on the OpenCode service. Kuana does not change the service environment."))
        } else {
            Action::Method(method.clone())
        };
        rows.push(Row::new(method["label"].as_str().unwrap_or(fallback), "", action).section("Connect another account"));
    }
    rows
}

/// Section labels are list children, but not keyboard-selectable choices.
fn row_item_index(rows: &[Row], selected: usize) -> usize {
    let mut previous = None;
    let mut headers = 0;
    for row in rows.iter().take(selected + 1) {
        if row.section.is_some() && row.section != previous {
            headers += 1;
        }
        previous = row.section;
    }
    selected + headers
}

fn browser_url(s: &str) -> bool {
    url::Url::parse(s).is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

fn visible(field: &Value, answer: &serde_json::Map<String, Value>) -> bool {
    field["when"].as_array().is_none_or(|conditions| {
        conditions.iter().all(|c| {
            let equal = answer.get(c["key"].as_str().unwrap_or_default()) == c.get("value");
            if c["op"] == "neq" { !equal } else { equal }
        })
    })
}

fn field_value(field: &Value, text: &str) -> Result<Option<Value>, String> {
    if field["type"] == "external" {
        return Ok(None);
    }
    let title = field["title"].as_str().or(field["key"].as_str()).unwrap_or("Field");
    if text.is_empty() {
        return if field["required"] == true { Err(format!("{title} is required.")) } else { Ok(None) };
    }
    let bad = || format!("Check the value for {title}.");
    let value = match field["type"].as_str() {
        Some("string") => {
            let len = text.chars().count() as u64;
            if field["minLength"].as_u64().is_some_and(|min| len < min) || field["maxLength"].as_u64().is_some_and(|max| len > max) {
                return Err(bad());
            }
            if let Some(pattern) = field["pattern"].as_str()
                && let Ok(pattern) = regex::Regex::new(pattern)
                && !pattern.is_match(text)
            {
                return Err(bad());
            }
            Value::String(text.into())
        }
        Some("boolean") => match text.trim().to_lowercase().as_str() {
            "true" | "yes" => json!(true),
            "false" | "no" => json!(false),
            _ => return Err(format!("{title}: enter true or false.")),
        },
        Some("integer") => json!(text.trim().parse::<i64>().map_err(|_| bad())?),
        Some("number") => {
            let n = text.trim().parse::<f64>().map_err(|_| bad())?;
            if !n.is_finite() {
                return Err(bad());
            }
            json!(n)
        }
        Some("multiselect") => json!(text.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>()),
        _ => return Err(format!("{title}: this provider form field isn't supported yet.")),
    };
    if let Some(n) = value.as_f64()
        && (field["minimum"].as_f64().is_some_and(|min| n < min) || field["maximum"].as_f64().is_some_and(|max| n > max))
    {
        return Err(bad());
    }
    if let Some(values) = value.as_array()
        && (field["minItems"].as_u64().is_some_and(|min| (values.len() as u64) < min)
            || field["maxItems"].as_u64().is_some_and(|max| (values.len() as u64) > max))
    {
        return Err(bad());
    }
    if let Some(options) = field["options"].as_array()
        && field["custom"] != true
    {
        let allowed = |value: &Value| options.iter().any(|o| &o["value"] == value);
        if value.as_array().map_or_else(|| !allowed(&value), |values| values.iter().any(|v| !allowed(v))) {
            return Err(bad());
        }
    }
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_management_is_grouped_without_duplicate_menu_entries() {
        let provider: Integration = serde_json::from_value(json!({
            "id": "openai", "name": "OpenAI",
            "connections": [
                { "id": "work", "label": "Zaion", "method": "oauth" },
                { "id": "other", "label": "Dydu", "method": "key" }
            ],
            "methods": [{ "type": "oauth", "id": "browser", "label": "Browser" }, { "type": "key" }]
        }))
        .unwrap();
        let rows = provider_rows(&provider);
        assert_eq!(rows.len(), 5, "one model action, two accounts and two connection methods");
        assert_eq!((&rows[1].name, &rows[2].name), (&"Zaion".to_string(), &"Dydu".to_string()));
        assert_eq!(rows[1].section, Some("Accounts"));
        assert_eq!(rows[2].section, Some("Accounts"));
        assert_eq!(rows[3].section, Some("Connect another account"));
        assert!(matches!(&rows[1].action, Action::Activate(id) if id == "work"));
        assert!(!rows.iter().any(|row| matches!(row.action, Action::Rename(_) | Action::Delete(_))));
        assert_eq!((0..rows.len()).map(|i| row_item_index(&rows, i)).collect::<Vec<_>>(), vec![1, 3, 4, 6, 7]);
        let filtered: Vec<_> = rows.into_iter().filter(|row| row.name == "Dydu").collect();
        assert_eq!(row_item_index(&filtered, 0), 1, "a filtered section label is still skipped");
    }

    #[test]
    fn authentication_fields_validate_without_echoing_secrets() {
        let field = json!({"key": "secret", "title": "Secret", "type": "string", "required": true, "minLength": 8});
        assert!(field_value(&field, "").is_err());
        assert!(!field_value(&field, "token").unwrap_err().contains("token"));
        assert_eq!(field_value(&field, "  abcdefgh  ").unwrap(), Some(json!("  abcdefgh  ")));
        assert_eq!(field_value(&json!({"type": "boolean"}), "false").unwrap(), Some(json!(false)));
        assert!(field_value(&json!({"type": "integer"}), "1.5").is_err());
    }

    #[test]
    fn form_conditions_follow_previous_answers() {
        let field = json!({"when": [{"key": "enterprise", "op": "eq", "value": true}]});
        let mut answer = serde_json::Map::new();
        assert!(!visible(&field, &answer));
        answer.insert("enterprise".into(), json!(true));
        assert!(visible(&field, &answer));
    }

    #[test]
    fn browser_links_cannot_execute_local_commands() {
        assert!(browser_url("https://example.com/oauth"));
        assert!(!browser_url("file:///etc/passwd"));
        assert!(!browser_url("javascript:alert(1)"));
    }
}
