use std::process::ExitCode;

use usage_rs::{Args, RunWith};

use crate::cli::RunContext;
use crate::error::{McpError, Result};

/// Generate or install shell completion scripts.
#[derive(Debug, Args)]
#[usage(effect = "read")]
pub struct Completion {
    #[usage(flatten)]
    pub inner: usage_rs::completion::Completion,
}

impl RunWith<&RunContext> for Completion {
    type Output = Result<ExitCode>;

    fn run_with(self, _ctx: &RunContext) -> Self::Output {
        let mut stdout = std::io::stdout().lock();
        let mut stderr = std::io::stderr().lock();
        self.inner
            .run_split("mcp-cli", &mut stdout, &mut stderr)
            .map_err(|e| McpError::CompletionFailed {
                detail: e.to_string(),
            })?;
        Ok(ExitCode::SUCCESS)
    }
}
