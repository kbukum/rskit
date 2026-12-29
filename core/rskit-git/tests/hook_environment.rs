//! Git run for an explicit directory must ignore the repository variables git exports to hooks,
//! or tests run from a hook rewrite the repository that is being committed or pushed.

mod helpers;

use std::path::Path;
use std::process::Command;

use helpers::TestRepo;
use rskit_git::Executor;
use rskit_git::cli::GitCli;

const CHILD: &str = "RSKIT_GIT_HOOK_ENV_CHILD";

fn snapshot(git_dir: &Path) -> Vec<Vec<u8>> {
    ["config", "HEAD", "index"]
        .iter()
        .map(|file| std::fs::read(git_dir.join(file)).expect("read sentinel file"))
        .collect()
}

#[test]
fn explicit_directory_operations_leave_the_hook_repository_untouched() {
    if std::env::var_os(CHILD).is_some() {
        let repo = TestRepo::init();
        repo.commit_file("a.txt", "a", "second commit");
        let cli = GitCli::new(repo.path().to_path_buf());
        cli.exec(&["config", "user.name", "Inside"])
            .expect("configure through GitCli");
        let head = cli.exec(&["rev-parse", "HEAD"]).expect("resolve HEAD");
        assert_eq!(
            String::from_utf8_lossy(&head).trim(),
            repo.rev_parse("HEAD")
        );
        return;
    }

    let sentinel = TestRepo::init();
    let git_dir = sentinel.path().join(".git");
    let head = sentinel.rev_parse("HEAD");
    let before = snapshot(&git_dir);

    let status = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "explicit_directory_operations_leave_the_hook_repository_untouched",
        ])
        .env(CHILD, "1")
        .env("GIT_DIR", &git_dir)
        .env("GIT_WORK_TREE", sentinel.path())
        .env("GIT_INDEX_FILE", git_dir.join("index"))
        .status()
        .expect("run child test");

    assert!(
        snapshot(&git_dir) == before,
        "the sentinel repository changed"
    );
    assert_eq!(sentinel.rev_parse("HEAD"), head);
    assert!(status.success());
}
