use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ratatui::layout::Rect;

use crate::env;
use crate::mcp::adapters::McpClientRoots;
use crate::mcp::config::validate_mcp_server;
use crate::mcp::parse_key_value_pairs;
use crate::mcp::types::{
    InstallScope, McpClient, McpListReport, McpManifest, McpProbeResult, McpServerConfig,
    McpServerSummary, McpSyncActionKind, McpSyncReport, McpTransport,
};

use super::TuiOptions;
use super::theme::Theme;
use super::worker::{
    McpSnapshot, WorkerEvent, WorkerHandle, WorkerOutcome, WorkerRequest, collect_snapshot,
    spawn_worker,
};

pub(crate) const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TextInput {
    pub(crate) value: String,
    pub(crate) cursor: usize,
}

impl TextInput {
    pub(crate) fn with_value(val: impl Into<String>) -> Self {
        let value = val.into();
        let cursor = value.chars().count();
        Self { value, cursor }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    pub(crate) fn insert_char(&mut self, ch: char) {
        let byte_idx = self.char_to_byte(self.cursor);
        self.value.insert(byte_idx, ch);
        self.cursor += 1;
    }

    pub(crate) fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let end = self.char_to_byte(self.cursor);
        let start = self.char_to_byte(self.cursor - 1);
        self.value.replace_range(start..end, "");
        self.cursor -= 1;
        true
    }

    pub(crate) fn delete_char(&mut self) -> bool {
        let count = self.value.chars().count();
        if self.cursor >= count {
            return false;
        }
        let start = self.char_to_byte(self.cursor);
        let end = self.char_to_byte(self.cursor + 1);
        self.value.replace_range(start..end, "");
        true
    }

    pub(crate) fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub(crate) fn move_right(&mut self) {
        let count = self.value.chars().count();
        if self.cursor < count {
            self.cursor += 1;
        }
    }

    pub(crate) fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub(crate) fn move_end(&mut self) {
        self.cursor = self.value.chars().count();
    }

    fn char_to_byte(&self, char_idx: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_idx)
            .map_or(self.value.len(), |(b, _)| b)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum McpField {
    Scope,
    Name,
    Transport,
    CommandOrUrl,
    Args,
    EnvOrHeaders,
    Targets,
    Description,
}

impl McpField {
    pub(crate) fn ordered(is_edit: bool, transport: McpTransport) -> Vec<Self> {
        let mut fields = Vec::new();
        if !is_edit {
            fields.push(Self::Scope);
        }
        fields.push(Self::Name);
        fields.push(Self::Transport);
        fields.push(Self::CommandOrUrl);
        if transport == McpTransport::Stdio {
            fields.push(Self::Args);
        }
        fields.push(Self::EnvOrHeaders);
        fields.push(Self::Targets);
        fields.push(Self::Description);
        fields
    }

    pub(crate) fn next(self, is_edit: bool, transport: McpTransport) -> Self {
        let fields = Self::ordered(is_edit, transport);
        let idx = fields.iter().position(|&f| f == self).unwrap_or(0);
        fields[(idx + 1) % fields.len()]
    }

    pub(crate) fn prev(self, is_edit: bool, transport: McpTransport) -> Self {
        let fields = Self::ordered(is_edit, transport);
        let idx = fields.iter().position(|&f| f == self).unwrap_or(0);
        fields[(idx + fields.len() - 1) % fields.len()]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpFormMode {
    Add,
    Edit { original_name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpForm {
    pub(crate) mode: McpFormMode,
    pub(crate) target_scope: InstallScope,
    pub(crate) transport: McpTransport,
    pub(crate) name: TextInput,
    pub(crate) command: TextInput,
    pub(crate) args: TextInput,
    pub(crate) url: TextInput,
    pub(crate) env_or_headers: TextInput,
    pub(crate) targets: TextInput,
    pub(crate) description: TextInput,
    pub(crate) enabled: bool,
    pub(crate) active_field: McpField,
    pub(crate) submitting: bool,
    pub(crate) inline_error: Option<String>,
}

impl McpForm {
    pub(crate) fn for_add(scope: InstallScope) -> Self {
        Self {
            mode: McpFormMode::Add,
            target_scope: scope,
            transport: McpTransport::Stdio,
            name: TextInput::default(),
            command: TextInput::default(),
            args: TextInput::default(),
            url: TextInput::default(),
            env_or_headers: TextInput::default(),
            targets: TextInput::default(),
            description: TextInput::default(),
            enabled: true,
            active_field: McpField::Name,
            submitting: false,
            inline_error: None,
        }
    }

    pub(crate) fn for_edit(scope: InstallScope, name: &str, cfg: &McpServerConfig) -> Self {
        let transport = cfg.inferred_transport().unwrap_or(McpTransport::Stdio);
        let env_or_headers = if transport == McpTransport::Stdio {
            cfg.env
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            cfg.headers
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let targets = cfg
            .targets
            .as_ref()
            .map(|ts| {
                ts.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        Self {
            mode: McpFormMode::Edit {
                original_name: name.to_string(),
            },
            target_scope: scope,
            transport,
            name: TextInput::with_value(name),
            command: TextInput::with_value(cfg.command.as_deref().unwrap_or("")),
            args: TextInput::with_value(cfg.args.join(" ")),
            url: TextInput::with_value(cfg.url.as_deref().unwrap_or("")),
            env_or_headers: TextInput::with_value(env_or_headers),
            targets: TextInput::with_value(targets),
            description: TextInput::with_value(cfg.description.as_deref().unwrap_or("")),
            enabled: cfg.enabled,
            active_field: McpField::CommandOrUrl,
            submitting: false,
            inline_error: None,
        }
    }

    pub(crate) fn is_edit(&self) -> bool {
        matches!(self.mode, McpFormMode::Edit { .. })
    }

    pub(crate) fn active_input_mut(&mut self) -> Option<&mut TextInput> {
        match self.active_field {
            McpField::Scope | McpField::Transport => None,
            McpField::Name => Some(&mut self.name),
            McpField::CommandOrUrl => {
                if self.transport == McpTransport::Stdio {
                    Some(&mut self.command)
                } else {
                    Some(&mut self.url)
                }
            }
            McpField::Args => Some(&mut self.args),
            McpField::EnvOrHeaders => Some(&mut self.env_or_headers),
            McpField::Targets => Some(&mut self.targets),
            McpField::Description => Some(&mut self.description),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum ModalState {
    #[default]
    None,
    Help,
    ConfirmRemove {
        name: String,
    },
    McpForm(Box<McpForm>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HitAction {
    FocusSearch,
    SetScope(InstallScope),
    SelectServer(usize),
    AddMcp,
    ProbeSelected,
    SyncMcps,
    ConfirmYes,
    ConfirmNo,
    SelectField(McpField),
    SetFormScope(InstallScope),
    SetFormTransport(McpTransport),
    CloseModal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HitTarget {
    pub(crate) rect: Rect,
    pub(crate) action: HitAction,
}

pub(crate) struct McpApp {
    pub(crate) project_dir: PathBuf,
    pub(crate) global_dir: PathBuf,
    pub(crate) active_scope: InstallScope,
    pub(crate) cwd: PathBuf,
    pub(crate) roots: McpClientRoots,
    pub(crate) theme: Theme,
    pub(crate) offline_mode: bool,
    pub(crate) search_focused: bool,
    pub(crate) filter: TextInput,
    pub(crate) manifest: McpManifest,
    pub(crate) report: McpListReport,
    pub(crate) selected: usize,
    pub(crate) inspector_scroll: u16,
    pub(crate) max_inspector_scroll: u16,
    pub(crate) inspector_pane_rect: Rect,
    pub(crate) probing_server: Option<String>,
    pub(crate) probe_request_id: u64,
    pub(crate) probe_results: BTreeMap<String, McpProbeResult>,
    pub(crate) busy_label: Option<String>,
    pub(crate) spinner_tick: usize,
    pub(crate) status_message: String,
    pub(crate) status_is_error: bool,
    pub(crate) modal: ModalState,
    pub(crate) targets: Vec<HitTarget>,
    pub(crate) modal_targets: Vec<HitTarget>,
    pub(crate) modal_outer: Option<Rect>,
    pub(crate) hovered_target: Option<usize>,
    pub(crate) should_quit: bool,
    next_probe_id: u64,
    worker: WorkerHandle,
}

fn amp_rejection(report: &McpSyncReport) -> Option<&str> {
    report
        .actions
        .iter()
        .find(|action| {
            action.client == McpClient::Amp && action.action == McpSyncActionKind::Skipped
        })
        .and_then(|action| action.detail.as_deref())
}

impl McpApp {
    #[cfg(test)]
    pub(crate) fn load(cwd: &Path, options: TuiOptions) -> Self {
        let global_dir = cwd.join(".test-global-mcp");
        Self::load_with_scope(cwd, &global_dir, InstallScope::Project, options)
    }

    pub(crate) fn load_with_scope(
        project_dir: &Path,
        global_dir: &Path,
        initial_scope: InstallScope,
        options: TuiOptions,
    ) -> Self {
        let no_color = options.no_color || *env::NO_COLOR;
        #[cfg(test)]
        let roots = McpClientRoots::for_test(project_dir);
        #[cfg(not(test))]
        let roots = McpClientRoots::from_env();
        let cwd = match initial_scope {
            InstallScope::Project => project_dir.to_path_buf(),
            InstallScope::Global => global_dir.to_path_buf(),
        };
        let mut app = Self {
            project_dir: project_dir.to_path_buf(),
            global_dir: global_dir.to_path_buf(),
            active_scope: initial_scope,
            cwd,
            roots,
            theme: Theme::new(no_color),
            offline_mode: options.offline,
            search_focused: false,
            filter: TextInput::default(),
            manifest: McpManifest::default(),
            report: McpListReport {
                scope: initial_scope,
                manifest_path: String::new(),
                default_targets: Vec::new(),
                servers: Vec::new(),
            },
            selected: 0,
            inspector_scroll: 0,
            max_inspector_scroll: 0,
            inspector_pane_rect: Rect::default(),
            probing_server: None,
            probe_request_id: 0,
            probe_results: BTreeMap::new(),
            busy_label: None,
            spinner_tick: 0,
            status_message: "Ready — press [a] to add an MCP server or [?] for help".to_string(),
            status_is_error: false,
            modal: ModalState::None,
            targets: Vec::new(),
            modal_targets: Vec::new(),
            modal_outer: None,
            hovered_target: None,
            should_quit: false,
            next_probe_id: 0,
            worker: spawn_worker(),
        };
        app.refresh_sync();
        app
    }

    pub(crate) fn dir_for_scope(&self, scope: InstallScope) -> &Path {
        match scope {
            InstallScope::Project => &self.project_dir,
            InstallScope::Global => &self.global_dir,
        }
    }

    pub(crate) fn filtered_servers(&self) -> Vec<&McpServerSummary> {
        let q = self.filter.value.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.report.servers.iter().collect();
        }
        self.report
            .servers
            .iter()
            .filter(|s| {
                s.name.to_ascii_lowercase().contains(&q)
                    || s.transport.label().contains(&q)
                    || s.command
                        .as_deref()
                        .is_some_and(|c| c.to_ascii_lowercase().contains(&q))
                    || s.url
                        .as_deref()
                        .is_some_and(|u| u.to_ascii_lowercase().contains(&q))
                    || s.description
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    pub(crate) fn selected_server(&self) -> Option<&McpServerSummary> {
        let filtered = self.filtered_servers();
        filtered.get(self.selected).copied()
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.busy_label.is_some() || self.probing_server.is_some()
    }

    pub(crate) fn tick_spinner(&mut self) {
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
    }

    pub(crate) fn spinner_frame(&self) -> &'static str {
        SPINNER_FRAMES[self.spinner_tick % SPINNER_FRAMES.len()]
    }

    pub(crate) fn refresh_sync(&mut self) {
        match collect_snapshot(&self.cwd, self.active_scope, &self.roots) {
            Ok(snap) => {
                self.apply_snapshot(snap);
                self.status_is_error = false;
                self.status_message = if self.report.servers.is_empty() {
                    format!(
                        "{} scope ({}) — no MCP servers configured yet",
                        self.active_scope.label(),
                        self.report.manifest_path
                    )
                } else {
                    format!(
                        "{} scope — {} MCP server(s) loaded",
                        self.active_scope.label(),
                        self.report.servers.len()
                    )
                };
            }
            Err(err) => {
                self.status_is_error = true;
                self.status_message = err;
            }
        }
    }

    fn apply_snapshot(&mut self, snapshot: McpSnapshot) {
        self.manifest = snapshot.manifest;
        self.report = snapshot.report;
        let len = self.filtered_servers().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub(crate) fn switch_scope(&mut self, scope: InstallScope) {
        if self.active_scope == scope {
            return;
        }
        self.active_scope = scope;
        self.cwd = self.dir_for_scope(scope).to_path_buf();
        self.probing_server = None;
        self.probe_results.clear();
        self.inspector_scroll = 0;
        self.refresh_sync();
    }

    pub(crate) fn toggle_scope(&mut self) {
        self.switch_scope(self.active_scope.toggle());
    }

    pub(crate) fn move_selection(&mut self, delta: isize) {
        let count = self.filtered_servers().len();
        if count == 0 {
            self.selected = 0;
            return;
        }
        let next = if delta >= 0 {
            self.selected
                .saturating_add(delta.unsigned_abs())
                .min(count - 1)
        } else {
            self.selected.saturating_sub(delta.unsigned_abs())
        };
        if next != self.selected {
            self.selected = next;
            self.inspector_scroll = 0;
        }
    }

    pub(crate) fn select_index(&mut self, idx: usize) {
        let count = self.filtered_servers().len();
        if count == 0 {
            self.selected = 0;
            return;
        }
        let clamped = idx.min(count - 1);
        if clamped != self.selected {
            self.selected = clamped;
            self.inspector_scroll = 0;
        }
    }

    pub(crate) fn scroll_inspector(&mut self, delta: isize) {
        if delta >= 0 {
            self.inspector_scroll = self
                .inspector_scroll
                .saturating_add(u16::try_from(delta).unwrap_or(u16::MAX))
                .min(self.max_inspector_scroll);
        } else {
            self.inspector_scroll = self
                .inspector_scroll
                .saturating_sub(u16::try_from(delta.unsigned_abs()).unwrap_or(u16::MAX));
        }
    }

    pub(crate) fn open_add_modal(&mut self) {
        self.search_focused = false;
        self.modal = ModalState::McpForm(Box::new(McpForm::for_add(self.active_scope)));
    }

    pub(crate) fn open_edit_modal(&mut self) {
        self.search_focused = false;
        let Some(selected) = self.selected_server() else {
            self.status_is_error = false;
            self.status_message = "No MCP server selected to edit".to_string();
            return;
        };
        let name = selected.name.clone();
        let Some(cfg) = self.manifest.servers.get(&name).cloned() else {
            return;
        };
        self.modal =
            ModalState::McpForm(Box::new(McpForm::for_edit(self.active_scope, &name, &cfg)));
    }

    pub(crate) fn open_remove_modal(&mut self) {
        let Some(selected) = self.selected_server() else {
            self.status_is_error = false;
            self.status_message = "No MCP server selected to remove".to_string();
            return;
        };
        self.modal = ModalState::ConfirmRemove {
            name: selected.name.clone(),
        };
    }

    pub(crate) fn confirm_remove(&mut self) {
        let ModalState::ConfirmRemove { name } = self.modal.clone() else {
            return;
        };
        self.modal = ModalState::None;
        self.busy_label = Some(format!("Removing MCP server {name}..."));
        let _ = self.worker.send(WorkerRequest::RemoveMcp {
            cwd: self.cwd.clone(),
            scope: self.active_scope,
            roots: self.roots.clone(),
            name,
        });
    }

    pub(crate) fn toggle_selected_enabled(&mut self) {
        let Some(selected) = self.selected_server() else {
            self.status_is_error = false;
            self.status_message = "No MCP server selected".to_string();
            return;
        };
        let name = selected.name.clone();
        let next_enabled = !selected.enabled;
        let verb = if next_enabled {
            "Enabling"
        } else {
            "Disabling"
        };
        self.busy_label = Some(format!("{verb} MCP server {name}..."));
        let _ = self.worker.send(WorkerRequest::SetMcpEnabled {
            cwd: self.cwd.clone(),
            scope: self.active_scope,
            roots: self.roots.clone(),
            name,
            enabled: next_enabled,
        });
    }

    pub(crate) fn sync_targets(&mut self, force: bool) {
        self.busy_label = Some(format!("Syncing MCP servers ({})...", self.active_scope));
        let _ = self.worker.send(WorkerRequest::SyncMcps {
            cwd: self.cwd.clone(),
            scope: self.active_scope,
            roots: self.roots.clone(),
            force,
        });
    }

    pub(crate) fn probe_selected(&mut self) {
        let Some(selected) = self.selected_server() else {
            self.status_is_error = false;
            self.status_message = "No MCP server selected to probe".to_string();
            return;
        };
        let name = selected.name.clone();
        let Some(config) = self.manifest.servers.get(&name).cloned() else {
            return;
        };
        self.next_probe_id = self.next_probe_id.wrapping_add(1);
        let request_id = self.next_probe_id;
        self.probe_request_id = request_id;
        self.probing_server = Some(name.clone());
        self.busy_label = Some(format!("Probing MCP server {name}..."));
        let _ = self.worker.send(WorkerRequest::ProbeMcp {
            request_id,
            cwd: self.cwd.clone(),
            name,
            config,
            offline: self.offline_mode,
        });
    }

    pub(crate) fn submit_form(&mut self) {
        let parsed = {
            let ModalState::McpForm(form) = &mut self.modal else {
                return;
            };
            if form.submitting {
                return;
            }
            let name = form.name.value.trim().to_string();
            if name.is_empty() {
                form.inline_error = Some("Server name is required".to_string());
                form.active_field = McpField::Name;
                return;
            }
            let transport = form.transport;
            let (command, args, url, env, headers) = if transport == McpTransport::Stdio {
                let cmd = form.command.value.trim().to_string();
                if cmd.is_empty() {
                    form.inline_error = Some("Command is required for stdio servers".to_string());
                    form.active_field = McpField::CommandOrUrl;
                    return;
                }
                let args: Vec<String> = form
                    .args
                    .value
                    .split_whitespace()
                    .map(ToString::to_string)
                    .collect();
                let env_items: Vec<String> = form
                    .env_or_headers
                    .value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                let env = match parse_key_value_pairs("env", &env_items, '=') {
                    Ok(m) => m,
                    Err(e) => {
                        form.inline_error = Some(e.to_string());
                        form.active_field = McpField::EnvOrHeaders;
                        return;
                    }
                };
                (Some(cmd), args, None, env, BTreeMap::new())
            } else {
                let raw_url = form.url.value.trim().to_string();
                if raw_url.is_empty() {
                    form.inline_error = Some("URL is required for HTTP/SSE servers".to_string());
                    form.active_field = McpField::CommandOrUrl;
                    return;
                }
                let header_items: Vec<String> = form
                    .env_or_headers
                    .value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                let headers = match parse_key_value_pairs("header", &header_items, ':') {
                    Ok(m) => m,
                    Err(e) => {
                        form.inline_error = Some(e.to_string());
                        form.active_field = McpField::EnvOrHeaders;
                        return;
                    }
                };
                (None, Vec::new(), Some(raw_url), BTreeMap::new(), headers)
            };

            let target_tokens: Vec<&str> = form
                .targets
                .value
                .split([',', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let mut parsed_targets = Vec::new();
            for tok in target_tokens {
                match tok.parse::<McpClient>() {
                    Ok(c) => parsed_targets.push(c),
                    Err(_) => {
                        form.inline_error = Some(format!(
                            "Unknown client \"{tok}\" (claude, cursor, pi, codex, opencode, vscode, antigravity, amp)"
                        ));
                        form.active_field = McpField::Targets;
                        return;
                    }
                }
            }
            let targets = (!parsed_targets.is_empty()).then_some(parsed_targets);
            let description = {
                let d = form.description.value.trim();
                (!d.is_empty()).then(|| d.to_string())
            };
            let config = McpServerConfig {
                transport: Some(transport),
                command,
                args,
                cwd: None,
                url,
                headers,
                env,
                enabled: form.enabled,
                targets,
                description,
            };
            if let Err(err) = validate_mcp_server(&name, &config) {
                form.inline_error = Some(err.to_string());
                return;
            }
            form.submitting = true;
            form.inline_error = None;
            (form.mode.clone(), form.target_scope, name, config)
        };

        let (mode, target_scope, name, config) = parsed;
        match mode {
            McpFormMode::Add => {
                self.busy_label = Some(format!("Adding MCP server {name}..."));
                let _ = self.worker.send(WorkerRequest::AddMcp {
                    cwd: self.dir_for_scope(target_scope).to_path_buf(),
                    refresh_cwd: self.cwd.clone(),
                    scope: target_scope,
                    refresh_scope: self.active_scope,
                    roots: self.roots.clone(),
                    name,
                    config,
                });
            }
            McpFormMode::Edit { original_name } => {
                self.busy_label = Some(format!("Updating MCP server {name}..."));
                let _ = self.worker.send(WorkerRequest::UpdateMcp {
                    cwd: self.cwd.clone(),
                    scope: self.active_scope,
                    roots: self.roots.clone(),
                    original_name,
                    new_name: name,
                    config,
                });
            }
        }
    }

    pub(crate) fn poll_worker(&mut self) -> bool {
        let mut updated = false;
        while let Ok(WorkerEvent::Finished(outcome)) = self.worker.try_recv() {
            updated = true;
            self.busy_label = None;
            match *outcome {
                WorkerOutcome::Mutated {
                    summary,
                    scope,
                    snapshot,
                    sync_report,
                } => {
                    if matches!(self.modal, ModalState::McpForm(_)) {
                        self.modal = ModalState::None;
                    }
                    if scope == self.active_scope {
                        self.apply_snapshot(snapshot);
                    }
                    let failed = sync_report.as_ref().filter(|report| !report.ok);
                    self.status_is_error = failed.is_some();
                    self.status_message = if let Some(report) = failed {
                        let detail = amp_rejection(report).unwrap_or("client sync needs attention");
                        format!("{summary}; {detail}")
                    } else {
                        summary
                    };
                }
                WorkerOutcome::Synced { report, snapshot } => {
                    if report.scope == self.active_scope {
                        self.apply_snapshot(snapshot);
                    }
                    let changed = report
                        .actions
                        .iter()
                        .filter(|a| {
                            matches!(
                                a.action,
                                McpSyncActionKind::Created
                                    | McpSyncActionKind::Updated
                                    | McpSyncActionKind::Pruned
                            )
                        })
                        .count();
                    let conflicts = report
                        .actions
                        .iter()
                        .filter(|a| {
                            matches!(
                                a.action,
                                McpSyncActionKind::Collision | McpSyncActionKind::Drifted
                            )
                        })
                        .count();
                    self.status_is_error = !report.ok;
                    self.status_message = if let Some(detail) = amp_rejection(&report) {
                        format!("MCP sync: {changed} change(s); {detail}")
                    } else if conflicts > 0 {
                        format!("MCP sync: {changed} change(s), {conflicts} conflict(s)")
                    } else if report.targets.is_empty() {
                        "MCP sync: no target clients detected or configured".to_string()
                    } else {
                        format!(
                            "Synced {changed} MCP change(s) across {} client(s)",
                            report.targets.len()
                        )
                    };
                }
                WorkerOutcome::Probed {
                    request_id,
                    name,
                    result,
                } => {
                    if request_id == self.probe_request_id {
                        self.probing_server = None;
                    }
                    self.status_is_error = !result.ok;
                    self.status_message = if result.ok {
                        format!(
                            "Probe OK for \"{name}\" ({} tools, {}ms)",
                            result.tools.len(),
                            result.latency_ms
                        )
                    } else {
                        format!(
                            "Probe failed for \"{name}\": {}",
                            result.error.as_deref().unwrap_or("unknown error")
                        )
                    };
                    self.probe_results.insert(name, result);
                }
                WorkerOutcome::Failed { for_form, message } => {
                    if for_form && let ModalState::McpForm(form) = &mut self.modal {
                        form.submitting = false;
                        form.inline_error = Some(message.clone());
                    }
                    self.status_is_error = true;
                    self.status_message = message;
                }
            }
        }
        updated
    }

    pub(crate) fn execute_hit(&mut self, action: HitAction) {
        match action {
            HitAction::FocusSearch => self.search_focused = true,
            HitAction::SetScope(scope) => {
                self.search_focused = false;
                self.switch_scope(scope);
            }
            HitAction::SelectServer(idx) => {
                self.search_focused = false;
                self.select_index(idx);
            }
            HitAction::AddMcp => self.open_add_modal(),
            HitAction::ProbeSelected => self.probe_selected(),
            HitAction::SyncMcps => self.sync_targets(false),
            HitAction::ConfirmYes => self.confirm_remove(),
            HitAction::ConfirmNo => {
                self.modal = ModalState::None;
                self.status_is_error = false;
                self.status_message = "Removal cancelled".to_string();
            }
            HitAction::SelectField(field) => {
                if let ModalState::McpForm(form) = &mut self.modal
                    && !form.submitting
                {
                    form.active_field = field;
                }
            }
            HitAction::SetFormScope(scope) => {
                if let ModalState::McpForm(form) = &mut self.modal
                    && !form.submitting
                    && !form.is_edit()
                {
                    form.active_field = McpField::Scope;
                    form.target_scope = scope;
                    form.inline_error = None;
                }
            }
            HitAction::SetFormTransport(transport) => {
                if let ModalState::McpForm(form) = &mut self.modal
                    && !form.submitting
                {
                    form.active_field = McpField::Transport;
                    form.transport = transport;
                    form.inline_error = None;
                }
            }
            HitAction::CloseModal => {
                let can_close = match &self.modal {
                    ModalState::McpForm(f) => !f.submitting,
                    _ => true,
                };
                if can_close {
                    self.modal = ModalState::None;
                }
            }
        }
    }
}
