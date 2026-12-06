//! The git module must never start a program, whatever a repository (or the user's own configuration) asks for.
//!
//! The test builds a repository whose configuration, attributes and hooks name a program at every place Git would run
//! one, puts a fake `git` (and `ssh`, an editor, a pager, a credential helper...) first in `PATH`, points the
//! environment variables Git reads at the same program, and then looks files up. Every program that is started
//! leaves a line in a log file; the test fails when the log exists.
//!
//! To check the same with the system calls themselves (the container check in docs/git.md):
//!   NN_GIT_FIXTURE_BUILD_ONLY=/some/dir cargo test --test git_no_spawn
//!   NN_GIT_FIXTURE_USE=/some/dir strace -f -e trace=execve,execveat -o log <the test binary>
//! and `log` holds the one `execve` of the test binary and nothing else.
#![cfg(unix)]

use nimble_core::git::{FileState, GitCache, MarkKind};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn script(path: &Path, log: &Path) {
    fs::write(
        path,
        format!("#!/bin/sh\necho \"$0 $*\" >> '{}'\nexit 1\n", log.display()),
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn git(dir: &Path, home: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .env("GIT_CONFIG_GLOBAL", home.join("none"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .expect("git is needed to build the fixture");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Builds the fixture under `base`: `bin/` (fake programs), `home/`, `repo/` and the log path. Returns the log path.
fn build(base: &Path) -> PathBuf {
    let log = base.join("PROGRAM-WAS-STARTED.log");
    let bin = base.join("bin");
    let home = base.join("home");
    let repo = base.join("repo");
    for d in [&bin, &home, &repo, &base.join("hooks")] {
        fs::create_dir_all(d).unwrap();
    }
    for name in [
        "git", "ssh", "editor", "pager", "askpass", "helper", "gpg", "monitor", "filter", "diff",
        "hook",
    ] {
        script(&bin.join(name), &log);
    }
    let prog = |n: &str| bin.join(n).display().to_string();

    git(&repo, &home, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    git(&repo, &home, &["add", "-A"]);
    git(
        &repo,
        &home,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "first"],
    );

    // Everything that names a program, in the repository's own configuration.
    let extra = base.join("extra.cfg");
    fs::write(
        &extra,
        format!(
            "[core]\n\tfsmonitor = {}\n\tsshCommand = {}\n",
            prog("monitor"),
            prog("ssh")
        ),
    )
    .unwrap();
    let config = format!(
        "{existing}\n[core]\n\tfsmonitor = {mon}\n\thooksPath = {hooks}\n\tsshCommand = {ssh}\n\tpager = {pager}\n\teditor = {editor}\n\taskPass = {ask}\n\
         [diff]\n\texternal = {diff}\n\ttool = x\n[difftool \"x\"]\n\tcmd = {diff}\n[merge]\n\ttool = x\n\
         [filter \"x\"]\n\tclean = {filter}\n\tsmudge = {filter}\n\tprocess = {filter}\n\trequired = true\n\
         [credential]\n\thelper = !{helper}\n[gpg]\n\tprogram = {gpg}\n[gpg \"ssh\"]\n\tprogram = {gpg}\n[commit]\n\tgpgsign = true\n\
         [uploadpack]\n\tpackObjectsHook = {hook}\n[protocol \"ext\"]\n\tallow = always\n\
         [remote \"origin\"]\n\turl = ext::{ssh} foo\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\
         [branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n\
         [include]\n\tpath = {extra}\n[includeIf \"gitdir:**\"]\n\tpath = {extra}\n\
         [alias]\n\tst = !{hook}\n[url \"ext::{ssh} \"]\n\tinsteadOf = https://example.invalid/\n\
         [maintenance]\n\tauto = true\n[gc]\n\tauto = 1\n",
        existing = fs::read_to_string(repo.join(".git/config")).unwrap(),
        mon = prog("monitor"),
        hooks = base.join("hooks").display(),
        ssh = prog("ssh"),
        pager = prog("pager"),
        editor = prog("editor"),
        ask = prog("askpass"),
        diff = prog("diff"),
        filter = prog("filter"),
        helper = prog("helper"),
        gpg = prog("gpg"),
        hook = prog("hook"),
        extra = extra.display(),
    );
    fs::write(repo.join(".git/config"), &config).unwrap();
    // The same in the user's configuration, and in a configuration in the repository's `info` folder and attributes.
    fs::write(home.join(".gitconfig"), &config).unwrap();
    fs::create_dir_all(home.join(".config/git")).unwrap();
    fs::write(home.join(".config/git/config"), &config).unwrap();
    fs::write(
        repo.join(".gitattributes"),
        "* filter=x diff=x merge=x text eol=crlf\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join(".git/info")).unwrap();
    fs::write(repo.join(".git/info/attributes"), "* filter=x diff=x\n").unwrap();
    // Hooks that Git would run on a checkout, commit, reference update...
    for h in [
        "post-checkout",
        "post-commit",
        "reference-transaction",
        "pre-commit",
        "fsmonitor-watchman",
        "post-index-change",
    ] {
        for dir in [repo.join(".git/hooks"), base.join("hooks")] {
            fs::create_dir_all(&dir).unwrap();
            script(&dir.join(h), &log);
        }
    }
    // A change in the working tree, so there is something to mark.
    fs::write(repo.join("a.txt"), "one\nTWO\nthree\nfour\n").unwrap();
    log
}

#[test]
fn nothing_is_started_whatever_the_repository_or_the_environment_says() {
    if let Ok(dir) = std::env::var("NN_GIT_FIXTURE_BUILD_ONLY") {
        build(Path::new(&dir));
        return;
    }
    let (_tmp, base, log) = match std::env::var("NN_GIT_FIXTURE_USE") {
        Ok(dir) => {
            let base = PathBuf::from(dir);
            let log = base.join("PROGRAM-WAS-STARTED.log");
            (None, base, log)
        }
        Err(_) => {
            let tmp = tempfile::tempdir().unwrap();
            let base = tmp.path().to_path_buf();
            let log = build(&base);
            (Some(tmp), base, log)
        }
    };
    let (bin, home, repo) = (base.join("bin"), base.join("home"), base.join("repo"));
    let prog = |n: &str| bin.join(n).display().to_string();

    // A fake git first in PATH (the real one would be found after it), and every variable that makes a program run.
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{}", bin.display(), path));
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::set_var("GIT_EXEC_PATH", &bin);
    std::env::set_var("GIT_SSH", prog("ssh"));
    std::env::set_var("GIT_SSH_COMMAND", prog("ssh"));
    std::env::set_var("GIT_EDITOR", prog("editor"));
    std::env::set_var("EDITOR", prog("editor"));
    std::env::set_var("VISUAL", prog("editor"));
    std::env::set_var("GIT_PAGER", prog("pager"));
    std::env::set_var("PAGER", prog("pager"));
    std::env::set_var("GIT_ASKPASS", prog("askpass"));
    std::env::set_var("SSH_ASKPASS", prog("askpass"));
    std::env::set_var("GIT_EXTERNAL_DIFF", prog("diff"));
    std::env::set_var("GIT_CONFIG_COUNT", "2");
    std::env::set_var("GIT_CONFIG_KEY_0", "core.fsmonitor");
    std::env::set_var("GIT_CONFIG_VALUE_0", prog("monitor"));
    std::env::set_var("GIT_CONFIG_KEY_1", "core.hooksPath");
    std::env::set_var("GIT_CONFIG_VALUE_1", base.join("hooks"));
    std::env::set_var("GIT_CONFIG_GLOBAL", home.join(".gitconfig"));
    // Variables that make Git look somewhere else: they must be ignored.
    std::env::set_var("GIT_DIR", base.join("elsewhere"));
    std::env::set_var("GIT_WORK_TREE", base.join("elsewhere"));
    std::env::set_var("GIT_OBJECT_DIRECTORY", base.join("elsewhere"));
    std::env::set_var("GIT_ALTERNATE_OBJECT_DIRECTORIES", base.join("elsewhere"));

    let cache = GitCache::default();
    for round in 0..3 {
        let file = repo.join("a.txt");
        let status = cache.refresh(&file, "UTF-8");
        assert_eq!(
            status.state,
            FileState::Tracked,
            "round {round}: {status:?}"
        );
        assert_eq!(status.branch.as_deref(), Some("main"));
        let m = cache.marks(&file, "one\nTWO\nthree\nfour\n");
        let kinds: Vec<_> = m.marks.iter().map(|m| (m.kind, m.line)).collect();
        assert_eq!(kinds, vec![(MarkKind::Changed, 2), (MarkKind::Added, 4)]);
        // Folders and files that are not in HEAD go through the same code.
        let other = cache.refresh(&repo.join("nothere.txt"), "UTF-8");
        assert_eq!(other.state, FileState::NoRepo); // canonicalize fails: the file does not exist
        fs::write(repo.join("untracked.txt"), "x\n").unwrap();
        assert_eq!(
            cache.refresh(&repo.join("untracked.txt"), "UTF-8").state,
            FileState::Untracked
        );
    }
    assert!(
        !log.exists(),
        "a program was started:\n{}",
        fs::read_to_string(&log).unwrap_or_default()
    );
}
