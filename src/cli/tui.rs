use std::process::ExitCode;

use usage_rs::{Args, RunWith};

use crate::cli::RunContext;
use crate::env;
use crate::error::Result;
use crate::tui::{TuiOptions, run_tui_with_scope};

/// Open the interactive Ratatui MCP dashboard.
#[derive(Debug, Args)]
#[usage(effect = "write")]
pub struct Tui {
    /// Start in offline mode (skip remote HTTP/SSE probes)
    #[usage(long)]
    pub offline: bool,
}

impl RunWith<&RunContext> for Tui {
    type Output = Result<ExitCode>;

    fn run_with(self, ctx: &RunContext) -> Self::Output {
        let global_dir = env::global_mcp_dir();
        run_tui_with_scope(
            &ctx.project_dir,
            &global_dir,
            ctx.scope,
            TuiOptions {
                offline: self.offline || *env::MCP_OFFLINE,
                no_color: ctx.no_color,
            },
        )?;
        Ok(ExitCode::SUCCESS)
    }
}
