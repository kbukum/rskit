//! Caller-controlled values must never reach git as options.

mod helpers;

use rskit_errors::{AppResult, ErrorCode};
use rskit_git::cli::GitCli;
use rskit_git::types::ResetMode;
use rskit_git::{
    CheckoutManager, CheckoutOptions, CherryPicker, ConfigReader, FetchOptions, Inspector, Merger,
    PushOptions, Rebaser, RefManager, RemoteManager, Resetter,
};

#[track_caller]
fn rejected<T>(result: AppResult<T>) {
    match result {
        Ok(_) => panic!("option-like operand was accepted"),
        Err(error) => assert_eq!(error.code(), ErrorCode::InvalidInput, "{error}"),
    }
}

#[test]
fn option_like_operands_are_rejected_without_side_effects() {
    let repo = helpers::TestRepo::init();
    let cli = GitCli::new(repo.path().to_path_buf());
    let marker = repo.path().join("injected");
    let output = format!("--output={}", marker.display());
    let touch = format!("touch {}", marker.display());
    let exec = format!("--exec={touch}");
    let pager = format!("-O{touch}");
    let upload = format!("--upload-pack={touch}");
    let receive = format!("--receive-pack={touch}");

    rejected(cli.rev_parse(&output));
    rejected(cli.show(&output));
    rejected(cli.grep("README", &pager, None));
    rejected(cli.rebase(&exec, None));
    rejected(cli.cherry_pick(&output, None));
    rejected(cli.reset("--hard", ResetMode::Soft));
    rejected(cli.merge("--abort", None));
    rejected(cli.checkout("--orphan=x", None));
    rejected(cli.checkout(
        "HEAD",
        Some(&CheckoutOptions {
            create_branch: Some("--force".to_string()),
            ..Default::default()
        }),
    ));
    rejected(cli.fetch(&upload, None));
    rejected(cli.fetch(
        "origin",
        Some(&FetchOptions {
            refspecs: vec![upload.clone()],
            ..Default::default()
        }),
    ));
    rejected(cli.push(&receive, None));
    rejected(cli.push(
        "origin",
        Some(&PushOptions {
            refspecs: vec![receive],
            ..Default::default()
        }),
    ));
    rejected(cli.create_branch("-D", "HEAD"));
    rejected(cli.create_tag("v1", "--force", None));
    rejected(cli.config_get_all("--list"));
    rejected(cli.config_set("--global", "core.pager"));

    assert!(!marker.exists(), "an injected option ran");
}
