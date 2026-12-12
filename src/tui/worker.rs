use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::mcp::adapters::{McpClientRoots, SyncMcpOptions, sync_mcps_with_roots};
use crate::mcp::probe::{ProbeOptions, probe_mcp_server};
use crate::mcp::types::{
    DEFAULT_PROBE_TIMEOUT_SECS, InstallScope, McpListReport, McpManifest, McpProbeResult,
    McpServerConfig, McpSyncReport,
};
use crate::mcp::{
    add_mcp_with_roots, list_mcps_with_roots, load_mcp_manifest_or_default, remove_mcp_with_roots,
    set_mcp_enabled_with_roots, update_mcp_with_roots,
};

#[derive(Debug, Clone)]
pub(crate) struct McpSnapshot {
    pub(crate) manifest: McpManifest,
    pub(crate) report: McpListReport,
}

#[derive(Debug, Clone)]
pub(crate) enum WorkerRequest {
    AddMcp {
        cwd: PathBuf,
        refresh_cwd: PathBuf,
        scope: InstallScope,
        refresh_scope: InstallScope,
        roots: McpClientRoots,
        name: String,
        config: McpServerConfig,
    },
    UpdateMcp {
        cwd: PathBuf,
        scope: InstallScope,
        roots: McpClientRoots,
        original_name: String,
        new_name: String,
        config: McpServerConfig,
    },
    RemoveMcp {
        cwd: PathBuf,
        scope: InstallScope,
        roots: McpClientRoots,
        name: String,
    },
    SetMcpEnabled {
        cwd: PathBuf,
        scope: InstallScope,
        roots: McpClientRoots,
        name: String,
        enabled: bool,
    },
    SyncMcps {
        cwd: PathBuf,
        scope: InstallScope,
        roots: McpClientRoots,
        force: bool,
    },
    ProbeMcp {
        request_id: u64,
        cwd: PathBuf,
        name: String,
        config: McpServerConfig,
        offline: bool,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum WorkerOutcome {
    Mutated {
        summary: String,
        scope: InstallScope,
        snapshot: McpSnapshot,
        sync_report: Option<McpSyncReport>,
    },
    Synced {
        report: McpSyncReport,
        snapshot: McpSnapshot,
    },
    Probed {
        request_id: u64,
        name: String,
        result: McpProbeResult,
    },
    Failed {
        for_form: bool,
        message: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum WorkerEvent {
    Finished(Box<WorkerOutcome>),
}

pub(crate) fn collect_snapshot(
    cwd: &Path,
    scope: InstallScope,
    roots: &McpClientRoots,
) -> Result<McpSnapshot, String> {
    let manifest = load_mcp_manifest_or_default(cwd).map_err(|e| e.to_string())?;
    let report = list_mcps_with_roots(cwd, scope, roots).map_err(|e| e.to_string())?;
    Ok(McpSnapshot { manifest, report })
}

pub(crate) struct WorkerHandle {
    tx: Option<Sender<WorkerRequest>>,
    rx: Receiver<WorkerEvent>,
    join: Option<JoinHandle<()>>,
}

impl WorkerHandle {
    pub(crate) fn send(&self, req: WorkerRequest) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(req).is_ok())
    }

    pub(crate) fn try_recv(&self) -> Result<WorkerEvent, TryRecvError> {
        self.rx.try_recv()
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn spawn_worker() -> WorkerHandle {
    let (req_tx, req_rx) = mpsc::channel::<WorkerRequest>();
    let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();

    let join = thread::spawn(move || {
        while let Ok(req) = req_rx.recv() {
            let outcome = handle_request(req);
            if evt_tx
                .send(WorkerEvent::Finished(Box::new(outcome)))
                .is_err()
            {
                break;
            }
        }
    });

    WorkerHandle {
        tx: Some(req_tx),
        rx: evt_rx,
        join: Some(join),
    }
}

fn handle_request(req: WorkerRequest) -> WorkerOutcome {
    match req {
        WorkerRequest::AddMcp {
            cwd,
            refresh_cwd,
            scope,
            refresh_scope,
            roots,
            name,
            config,
        } => match add_mcp_with_roots(&cwd, scope, &name, config, true, &roots) {
            Ok(result) => match collect_snapshot(&refresh_cwd, refresh_scope, &roots) {
                Ok(snapshot) => WorkerOutcome::Mutated {
                    summary: format!("Added MCP server \"{name}\" ({scope})"),
                    scope: refresh_scope,
                    snapshot,
                    sync_report: result.sync_report,
                },
                Err(message) => WorkerOutcome::Failed {
                    for_form: true,
                    message,
                },
            },
            Err(err) => WorkerOutcome::Failed {
                for_form: true,
                message: err.to_string(),
            },
        },
        WorkerRequest::UpdateMcp {
            cwd,
            scope,
            roots,
            original_name,
            new_name,
            config,
        } => match update_mcp_with_roots(
            &cwd,
            scope,
            &original_name,
            &new_name,
            config,
            true,
            &roots,
        ) {
            Ok(result) => match collect_snapshot(&cwd, scope, &roots) {
                Ok(snapshot) => WorkerOutcome::Mutated {
                    summary: format!("Updated MCP server \"{new_name}\" ({scope})"),
                    scope,
                    snapshot,
                    sync_report: result.sync_report,
                },
                Err(message) => WorkerOutcome::Failed {
                    for_form: true,
                    message,
                },
            },
            Err(err) => WorkerOutcome::Failed {
                for_form: true,
                message: err.to_string(),
            },
        },
        WorkerRequest::RemoveMcp {
            cwd,
            scope,
            roots,
            name,
        } => match remove_mcp_with_roots(&cwd, scope, &name, true, &roots) {
            Ok(result) => match collect_snapshot(&cwd, scope, &roots) {
                Ok(snapshot) => WorkerOutcome::Mutated {
                    summary: format!("Removed MCP server \"{name}\" ({scope})"),
                    scope,
                    snapshot,
                    sync_report: result.sync_report,
                },
                Err(message) => WorkerOutcome::Failed {
                    for_form: false,
                    message,
                },
            },
            Err(err) => WorkerOutcome::Failed {
                for_form: false,
                message: err.to_string(),
            },
        },
        WorkerRequest::SetMcpEnabled {
            cwd,
            scope,
            roots,
            name,
            enabled,
        } => match set_mcp_enabled_with_roots(&cwd, scope, &name, enabled, true, &roots) {
            Ok(result) => match collect_snapshot(&cwd, scope, &roots) {
                Ok(snapshot) => {
                    let verb = if enabled { "Enabled" } else { "Disabled" };
                    WorkerOutcome::Mutated {
                        summary: format!("{verb} MCP server \"{name}\""),
                        scope,
                        snapshot,
                        sync_report: result.sync_report,
                    }
                }
                Err(message) => WorkerOutcome::Failed {
                    for_form: false,
                    message,
                },
            },
            Err(err) => WorkerOutcome::Failed {
                for_form: false,
                message: err.to_string(),
            },
        },
        WorkerRequest::SyncMcps {
            cwd,
            scope,
            roots,
            force,
        } => match sync_mcps_with_roots(
            &cwd,
            scope,
            &roots,
            SyncMcpOptions {
                targets: Vec::new(),
                dry_run: false,
                force,
            },
        ) {
            Ok(report) => match collect_snapshot(&cwd, scope, &roots) {
                Ok(snapshot) => WorkerOutcome::Synced { report, snapshot },
                Err(message) => WorkerOutcome::Failed {
                    for_form: false,
                    message,
                },
            },
            Err(err) => WorkerOutcome::Failed {
                for_form: false,
                message: err.to_string(),
            },
        },
        WorkerRequest::ProbeMcp {
            request_id,
            cwd,
            name,
            config,
            offline,
        } => {
            let result = probe_mcp_server(
                &name,
                &config,
                &cwd,
                ProbeOptions {
                    timeout: Duration::from_secs(DEFAULT_PROBE_TIMEOUT_SECS),
                    offline,
                },
            );
            WorkerOutcome::Probed {
                request_id,
                name,
                result,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::write_mcp_manifest;
    use crate::mcp::types::McpClient;

    #[test]
    fn mutation_keeps_snapshot_and_failed_amp_sync_report() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().to_path_buf();
        let mut manifest = McpManifest {
            targets: vec![McpClient::Amp],
            ..Default::default()
        };
        manifest.servers.insert(
            "invalid".into(),
            McpServerConfig {
                command: Some("echo".into()),
                cwd: Some("/tmp".into()),
                ..Default::default()
            },
        );
        write_mcp_manifest(&cwd, &manifest).unwrap();
        let roots = McpClientRoots::for_test(&cwd);
        let outcome = handle_request(WorkerRequest::AddMcp {
            refresh_cwd: cwd.clone(),
            cwd,
            scope: InstallScope::Project,
            refresh_scope: InstallScope::Project,
            roots,
            name: "valid".into(),
            config: McpServerConfig {
                command: Some("echo".into()),
                ..Default::default()
            },
        });
        let WorkerOutcome::Mutated {
            snapshot,
            sync_report: Some(report),
            ..
        } = outcome
        else {
            panic!("expected the committed mutation and its sync report");
        };
        assert!(snapshot.manifest.servers.contains_key("valid"));
        assert!(!report.ok);
        assert!(report.actions.iter().any(|action| {
            action.server == "invalid"
                && action
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("cwd"))
        }));
    }
}
