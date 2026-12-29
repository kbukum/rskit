use std::path::{Path, PathBuf};
use std::time::Duration;

use rskit_errors::AppResult;
use rskit_process::{ProcessConfig, ProcessResult, ProcessSpec};

use crate::core::Executor;
use crate::error::GitError;

pub(crate) const SIGNING_TIMEOUT: Duration = Duration::from_secs(30);

/// Variables that point git at a repository, such as those git exports to hooks. Remove them when running git for an explicit directory.
///
/// This is `git rev-parse --local-env-vars` without the `-c` configuration carriers (`GIT_CONFIG_COUNT`, `GIT_CONFIG_PARAMETERS`), which git itself also keeps when it enters another repository.
pub const REPOSITORY_ENV_VARS: [&str; 13] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];

/// Git CLI command runner rooted at a repository.
pub struct GitCli {
    root: PathBuf,
}

impl GitCli {
    /// Creates a Git CLI runner rooted at the repository path.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Returns the repository root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn run(&self, args: &[&str]) -> AppResult<Vec<u8>> {
        let output = self.run_result(args)?;
        if output.success() && !output.stdout_truncated && !output.stderr_truncated {
            Ok(output.stdout_bytes)
        } else {
            Err(Self::command_failed(args, output))
        }
    }

    pub(crate) fn run_result(&self, args: &[&str]) -> AppResult<ProcessResult> {
        self.run_result_with_timeout(args, None)
    }

    pub(crate) fn run_result_with_timeout(
        &self,
        args: &[&str],
        timeout: Option<Duration>,
    ) -> AppResult<ProcessResult> {
        let command = REPOSITORY_ENV_VARS.iter().fold(
            ProcessSpec::new("git")
                .args(args.iter().copied())
                .dir(&self.root)
                .env("GIT_TERMINAL_PROMPT", "0"),
            |spec, var| spec.env_remove(*var),
        );
        let config = ProcessConfig::default().with_timeout(timeout);
        rskit_process::run(&command, &config)
    }

    #[allow(dead_code)]
    pub(crate) fn not_implemented<T>(&self, operation: &'static str) -> AppResult<T> {
        Err(GitError::NotImplemented { operation }.into())
    }

    pub(crate) fn command_failed(args: &[&str], output: ProcessResult) -> rskit_errors::AppError {
        GitError::CommandFailed {
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            exit_code: output.exit_code,
            stdout: output.stdout.trim().to_string(),
            stderr: output.stderr.trim().to_string(),
            stdout_truncated: output.stdout_truncated,
            stderr_truncated: output.stderr_truncated,
        }
        .into()
    }
}

impl Executor for GitCli {
    fn exec(&self, args: &[&str]) -> AppResult<Vec<u8>> {
        self.run(args)
    }
}
