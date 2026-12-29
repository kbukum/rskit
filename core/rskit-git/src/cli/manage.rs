//! Management operations for the Git CLI runner.

use std::time::{Duration, UNIX_EPOCH};

use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_process::ProcessResult;

use crate::error::GitError;
use crate::manage::{ConfigReader, Maintainer, RefManager, RemoteManager};
use crate::options::{CleanOptions, FetchOptions, PushOptions, SignOptions};
use crate::types::{Branch, BranchFilter, Remote, Signature, Tag};

use super::GitCli;
use super::operand::operand;
use super::runner::SIGNING_TIMEOUT;

impl GitCli {
    /// Preflight that a signing key is configured before a signed git operation.
    ///
    /// Returns [`GitError::SigningKeyMissing`] when `key` is unset or blank so
    /// the caller fails with an actionable configuration error instead of a raw
    /// gpg/ssh signer failure surfaced by `git`.
    fn require_signing_key(&self, key: &str) -> AppResult<()> {
        match self.config_get(key) {
            Ok(value) if !value.trim().is_empty() => Ok(()),
            Ok(_) => Err(GitError::SigningKeyMissing {
                key: key.to_string(),
            }
            .into()),
            Err(error) if error.code() == ErrorCode::NotFound => Err(GitError::SigningKeyMissing {
                key: key.to_string(),
            }
            .into()),
            Err(error) => Err(error),
        }
    }
}

impl RefManager for GitCli {
    fn list_branches(&self, filter: BranchFilter) -> AppResult<Vec<Branch>> {
        let mut args = vec![
            "for-each-ref".to_string(),
            "--format=%(refname:short)%00%(objectname)%00%(upstream:short)".to_string(),
        ];
        match filter {
            BranchFilter::Local => args.push("refs/heads".to_string()),
            BranchFilter::Remote => args.push("refs/remotes".to_string()),
            BranchFilter::All => {
                args.push("refs/heads".to_string());
                args.push("refs/remotes".to_string());
            }
        }

        let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
        let output = self.run(&refs)?;
        String::from_utf8_lossy(&output)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(parse_branch)
            .collect::<AppResult<Vec<_>>>()
    }

    fn list_tags(&self) -> AppResult<Vec<Tag>> {
        let output = self.run(&[
            "for-each-ref",
            "-z",
            "refs/tags",
            "--format=%(refname:short)%00%(objecttype)%00%(objectname)%00%(*objectname)%00%(taggername)%00%(taggeremail)%00%(taggerdate:unix)%00%(contents)",
        ])?;
        parse_tags(&output)
    }

    fn create_branch(&self, name: &str, target: &str) -> AppResult<()> {
        self.run(&[
            "branch",
            "--",
            operand("branch", name)?,
            operand("revision", target)?,
        ])?;
        Ok(())
    }

    fn delete_branch(&self, name: &str) -> AppResult<()> {
        let args = ["branch", "-d", "--", operand("branch", name)?];
        let output = self.run_result(&args)?;
        if output.success() {
            return Ok(());
        }
        map_delete_ref_failure(name, &output).map_or_else(
            || Err(GitCli::command_failed(&args, output)),
            |error| Err(error.into()),
        )
    }

    fn create_tag(&self, name: &str, target: &str, message: Option<&str>) -> AppResult<()> {
        let name = operand("tag", name)?;
        let target = operand("revision", target)?;
        if let Some(message) = message {
            self.run(&["tag", "-a", "-m", message, "--", name, target])?;
        } else {
            self.run(&["tag", "--", name, target])?;
        }
        Ok(())
    }

    /// Creates a signed annotated tag with `git tag -s`.
    ///
    /// Explicit `SignOptions` values are passed as `-c gpg.format=...` and `-c user.signingkey=...`; unset fields inherit git config. A blank explicit key is rejected, and an inherited key must exist in `user.signingkey` before the signer runs.
    fn create_signed_tag(
        &self,
        name: &str,
        target: &str,
        message: &str,
        opts: &SignOptions,
    ) -> AppResult<()> {
        // Preflight the effective signing key: an explicit key is trusted as-is,
        // otherwise require a configured `user.signingkey` so we fail with an
        // actionable error instead of a raw signer failure.
        match opts.key.as_deref() {
            Some(key) if !key.trim().is_empty() => {}
            Some(_) => {
                return Err(GitError::SigningKeyMissing {
                    key: "user.signingkey".to_string(),
                }
                .into());
            }
            None => self.require_signing_key("user.signingkey")?,
        }

        let mut args: Vec<String> = Vec::new();
        if let Some(format) = opts.format {
            args.push("-c".to_string());
            args.push(format!("gpg.format={}", format.as_git_config()));
        }
        if let Some(key) = opts.key.as_deref() {
            args.push("-c".to_string());
            args.push(format!("user.signingkey={key}"));
        }
        args.extend([
            "tag".to_string(),
            "-s".to_string(),
            "-m".to_string(),
            message.to_string(),
            "--".to_string(),
            operand("tag", name)?.to_string(),
            operand("revision", target)?.to_string(),
        ]);
        let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
        let output = self.run_result_with_timeout(&refs, Some(SIGNING_TIMEOUT))?;
        if output.success() && !output.stdout_truncated && !output.stderr_truncated {
            return Ok(());
        }
        Err(Self::command_failed(&refs, output))
    }

    fn delete_tag(&self, name: &str) -> AppResult<()> {
        let args = ["tag", "-d", "--", operand("tag", name)?];
        let output = self.run_result(&args)?;
        if output.success() {
            return Ok(());
        }
        map_delete_ref_failure(name, &output).map_or_else(
            || Err(GitCli::command_failed(&args, output)),
            |error| Err(error.into()),
        )
    }
}

fn map_delete_ref_failure(name: &str, output: &ProcessResult) -> Option<GitError> {
    let stderr = output.stderr.to_ascii_lowercase();
    let stdout = output.stdout.to_ascii_lowercase();
    let diagnostic = if stderr.is_empty() { &stdout } else { &stderr };
    if diagnostic.contains("not found")
        || diagnostic.contains("no such branch")
        || diagnostic.contains("no such tag")
    {
        Some(GitError::RefNotFound {
            refname: name.to_string(),
        })
    } else {
        None
    }
}

#[cfg(test)]
mod delete_ref_tests {
    use std::time::Duration;

    use rskit_process::ProcessResult;

    use super::map_delete_ref_failure;
    use crate::error::GitError;

    fn failed(stderr: &[u8]) -> ProcessResult {
        ProcessResult::completed(
            Some(1),
            Vec::new(),
            stderr.to_vec(),
            false,
            false,
            Duration::ZERO,
            false,
            false,
        )
    }

    #[test]
    fn delete_ref_maps_missing_branch_diagnostic() {
        let error =
            map_delete_ref_failure("missing", &failed(b"error: branch 'missing' not found."))
                .expect("missing ref should map");

        assert!(matches!(error, GitError::RefNotFound { refname } if refname == "missing"));
    }

    #[test]
    fn delete_ref_leaves_unrelated_command_failure_unmapped() {
        let output = failed(b"error: branch 'main' is not fully merged");

        assert!(map_delete_ref_failure("main", &output).is_none());
    }
}

impl RemoteManager for GitCli {
    fn list_remotes(&self) -> AppResult<Vec<Remote>> {
        let output = self.run(&["remote", "-v"])?;
        let text = String::from_utf8_lossy(&output);
        let mut remotes = Vec::new();
        let mut seen = std::collections::BTreeSet::new();

        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let Some((name, rest)) = line.split_once('\t') else {
                continue;
            };
            if !seen.insert(name.to_string()) {
                continue;
            }
            let url = rest.rsplit_once(" (").map_or(rest, |(u, _)| u).to_string();
            remotes.push(Remote {
                name: name.to_string(),
                url,
                fetch_specs: self.config_get_all(&format!("remote.{name}.fetch"))?,
                push_specs: self.config_get_all(&format!("remote.{name}.push"))?,
            });
        }

        Ok(remotes)
    }

    fn fetch(&self, remote: &str, opts: Option<&FetchOptions>) -> AppResult<()> {
        let opts = opts.cloned().unwrap_or_default();
        let mut args = vec!["fetch".to_string()];
        if opts.prune {
            args.push("--prune".to_string());
        }
        if let Some(depth) = opts.depth {
            args.push("--depth".to_string());
            args.push(depth.to_string());
        }
        push_remote_operands(&mut args, remote, &opts.refspecs)?;

        let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
        self.run(&refs)?;
        Ok(())
    }

    fn push(&self, remote: &str, opts: Option<&PushOptions>) -> AppResult<()> {
        let opts = opts.cloned().unwrap_or_default();
        let mut args = vec!["push".to_string()];
        if opts.force {
            args.push("--force".to_string());
        }
        push_remote_operands(&mut args, remote, &opts.refspecs)?;

        let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
        self.run(&refs)?;
        Ok(())
    }

    fn tracking_branch(&self, branch: &str) -> AppResult<String> {
        let remote = self.config_get(&format!("branch.{branch}.remote"))?;
        let merge = self.config_get(&format!("branch.{branch}.merge"))?;
        let short = merge.trim_start_matches("refs/heads/");
        Ok(format!("{remote}/{short}"))
    }
}

impl ConfigReader for GitCli {
    fn config_get(&self, key: &str) -> AppResult<String> {
        let args = ["config", "--get", "--", key];
        let output = self.run_result(&args)?;

        if output.success() && !output.stdout_truncated && !output.stderr_truncated {
            Ok(output.stdout.trim().to_string())
        } else if output.exit_code == Some(1) {
            Err(GitError::ConfigNotFound {
                key: key.to_string(),
            }
            .into())
        } else {
            Err(GitCli::command_failed(&args, output))
        }
    }

    fn config_get_all(&self, key: &str) -> AppResult<Vec<String>> {
        let output = run_allow_empty(self, &["config", "--get-all", operand("key", key)?])?;
        Ok(String::from_utf8_lossy(&output)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_string)
            .collect())
    }

    fn config_set(&self, key: &str, value: &str) -> AppResult<()> {
        // Git stops parsing options at the key, so the value may start with '-'.
        self.run(&["config", operand("key", key)?, value])?;
        Ok(())
    }
}

impl Maintainer for GitCli {
    fn gc(&self) -> AppResult<()> {
        self.run(&["gc"])?;
        Ok(())
    }

    fn prune(&self) -> AppResult<()> {
        self.run(&["prune"])?;
        Ok(())
    }

    fn fsck(&self) -> AppResult<()> {
        self.run(&["fsck"])?;
        Ok(())
    }

    fn clean(&self, opts: Option<&CleanOptions>) -> AppResult<Vec<String>> {
        let opts = opts.cloned().unwrap_or_default();
        let mut args = vec!["clean".to_string()];
        if opts.directories {
            args.push("-d".to_string());
        }
        if opts.ignored {
            args.push("-x".to_string());
        }
        if opts.force {
            args.push("-f".to_string());
        } else {
            args.push("-n".to_string());
        }

        let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
        let output = self.run(&refs)?;
        Ok(String::from_utf8_lossy(&output)
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                line.strip_prefix("Removing ")
                    .or_else(|| line.strip_prefix("Would remove "))
                    .map(str::to_string)
            })
            .collect())
    }
}

fn push_remote_operands(
    args: &mut Vec<String>,
    remote: &str,
    refspecs: &[String],
) -> AppResult<()> {
    args.push(operand("remote", remote)?.to_string());
    for refspec in refspecs {
        args.push(operand("refspec", refspec)?.to_string());
    }
    Ok(())
}

fn run_allow_empty(backend: &GitCli, args: &[&str]) -> AppResult<Vec<u8>> {
    let output = backend.run_result(args)?;
    if (output.success() || output.exit_code == Some(1))
        && !output.stdout_truncated
        && !output.stderr_truncated
    {
        Ok(output.stdout_bytes)
    } else {
        Err(GitCli::command_failed(args, output))
    }
}

fn parse_branch(line: &str) -> AppResult<Branch> {
    let mut parts = line.split('\0');
    let name = parts.next().unwrap_or_default().to_string();
    let target = super::parse_oid(parts.next().unwrap_or_default())?;
    let upstream = parts
        .next()
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    Ok(Branch {
        name,
        target,
        upstream,
    })
}

fn parse_tags(output: &[u8]) -> AppResult<Vec<Tag>> {
    let text = String::from_utf8_lossy(output);
    let fields = text.split_terminator('\0').collect::<Vec<_>>();
    let chunks = fields.chunks_exact(8);
    if !chunks.remainder().is_empty() {
        return Err(AppError::invalid_format(
            "tag list",
            "records with 8 NUL-separated fields",
        ));
    }

    chunks.map(parse_tag).collect()
}

fn parse_tag(fields: &[&str]) -> AppResult<Tag> {
    let &[
        name,
        object_type,
        object_oid,
        peeled_oid,
        tagger_name,
        tagger_email,
        tagger_date,
        message,
    ] = fields
    else {
        return Err(AppError::invalid_format("tag", "8 NUL-separated fields"));
    };
    let target = if object_type == "tag" && !peeled_oid.is_empty() {
        super::parse_oid(peeled_oid)?
    } else {
        super::parse_oid(object_oid)?
    };
    let tagger = if !tagger_name.is_empty() {
        let when = tagger_date
            .trim()
            .parse::<i64>()
            .ok()
            .and_then(|secs| {
                if secs >= 0 {
                    UNIX_EPOCH.checked_add(Duration::from_secs(secs as u64))
                } else {
                    UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs()))
                }
            })
            .unwrap_or(UNIX_EPOCH);
        Some(Signature {
            name: (*tagger_name).to_string(),
            email: tagger_email
                .trim_matches(|c| c == '<' || c == '>')
                .to_string(),
            when,
        })
    } else {
        None
    };
    Ok(Tag {
        name: (*name).to_string(),
        target,
        tagger,
        message: if object_type == "tag" {
            message.trim_end_matches('\n').to_string()
        } else {
            String::new()
        },
    })
}

#[cfg(test)]
mod tests {
    use super::{parse_branch, parse_tags};

    #[test]
    fn parse_tags_preserves_multiline_contents() {
        let output = concat!(
            "v0.2.0\0",
            "tag\0",
            "0000000000000000000000000000000000000000\0",
            "1111111111111111111111111111111111111111\0",
            "Test User\0",
            "test@example.com\0",
            "1700000000\0",
            "release\nnotes\0"
        )
        .as_bytes();
        let tags = parse_tags(output).unwrap();

        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "v0.2.0");
        assert_eq!(tags[0].message, "release\nnotes");
        assert_eq!(
            tags[0].target.to_string(),
            "1111111111111111111111111111111111111111"
        );
    }

    #[test]
    fn parse_tags_rejects_partial_records_and_accepts_lightweight_tags() {
        assert!(parse_tags(b"v1\0commit\0").is_err());

        let output = concat!(
            "v0.1.0\0",
            "commit\0",
            "2222222222222222222222222222222222222222\0",
            "\0",
            "\0",
            "\0",
            "\0",
            "\0"
        )
        .as_bytes();
        let tags = parse_tags(output).unwrap();

        assert_eq!(tags[0].message, "");
        assert!(tags[0].tagger.is_none());
        assert_eq!(
            tags[0].target.to_string(),
            "2222222222222222222222222222222222222222"
        );
    }

    #[test]
    fn parse_branch_handles_optional_upstream_and_invalid_oid() {
        let branch = parse_branch(concat!(
            "main\0",
            "1234567890123456789012345678901234567890\0",
            "origin/main"
        ))
        .unwrap();
        assert_eq!(branch.name, "main");
        assert_eq!(branch.upstream.as_deref(), Some("origin/main"));

        assert!(parse_branch("bad\0not-an-oid\0").is_err());
    }
}
