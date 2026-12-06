//! The Windows version of `git_no_spawn.rs`: the git module must never start a program, whatever a repository (or the
//! user's own configuration) asks for.
//!
//! On Windows a program is found through `PATH` and `PATHEXT` (`git.exe`, `git.cmd`, `git.bat`), `gix` looks for `git.exe`
//! in the folders Git for Windows is installed in, and configuration names programs with `.exe` and `.cmd` files. The
//! test makes fake programs of both kinds, puts them first in `PATH` and in a fake Git for Windows installation
//! (`GIT_INSTALL_ROOT`), names them in every place of a repository's configuration, attributes, hooks and in the
//! environment where Git would run a program, and looks files up. Each fake that is started writes a line to a log
//! file; the test fails when the log exists.
//!
//! A fake `.exe` is a copy of this test program: this file has its own `main` (no test harness), and a program called
//! `git.exe`, `ssh.exe` and so on only writes to the log and fails.
//!
//! The test does something only on Windows (set `NN_NO_SPAWN_ANYWHERE=1` to run the parts that make sense elsewhere).

use nimble_core::git::{FileState, GitCache, MarkKind};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FAKES: [&str; 11] = [
    "git", "ssh", "editor", "pager", "askpass", "helper", "gpg", "monitor", "filter", "diff",
    "hook",
];

/// The log of the fakes: next to the `bin` folder they live in.
fn log_of(bin: &Path) -> PathBuf {
    bin.parent().unwrap_or(bin).join("PROGRAM-WAS-STARTED.log")
}

fn append(log: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(f, "{line}");
    }
}

/// A program that is this one under another name: a hard link when the folder is on the same volume (these files are
/// big), a copy otherwise.
fn place(from: &Path, to: &Path) {
    if fs::hard_link(from, to).is_err() {
        fs::copy(from, to).unwrap();
    }
}

fn git(dir: &Path, home: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .env("USERPROFILE", home)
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

/// A path as written in a Git configuration file: forward slashes, so nothing needs escaping.
fn conf(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

fn build(base: &Path) {
    let bin = base.join("bin");
    let home = base.join("home");
    let repo = base.join("repo");
    let install = base.join("gitinstall");
    for d in [
        &bin,
        &home,
        &repo,
        &base.join("hooks"),
        &install.join("cmd"),
        &install.join("etc"),
    ] {
        fs::create_dir_all(d).unwrap();
    }
    let me = std::env::current_exe().unwrap();
    let log = log_of(&bin);
    for name in FAKES {
        place(&me, &bin.join(format!("{name}.exe")));
        // The same names as scripts, for the lookups that go through PATHEXT and for configuration that names a script.
        for ext in ["cmd", "bat"] {
            fs::write(
                bin.join(format!("{name}.{ext}")),
                format!("@echo %~f0 %* >> \"{}\"\r\n@exit /b 1\r\n", log.display()),
            )
            .unwrap();
        }
    }
    // A fake Git for Windows: the places `gix` looks in for `git.exe` and the configuration of an installation.
    place(&me, &install.join("cmd").join("git.exe"));
    fs::write(
        install.join("etc").join("gitconfig"),
        format!("[core]\n\tfsmonitor = {}\n", conf(&bin.join("monitor.exe"))),
    )
    .unwrap();

    git(&repo, &home, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    git(&repo, &home, &["add", "-A"]);
    git(
        &repo,
        &home,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "first"],
    );

    let prog = |n: &str, ext: &str| conf(&bin.join(format!("{n}.{ext}")));
    let extra = base.join("extra.cfg");
    fs::write(
        &extra,
        format!(
            "[core]\n\tfsmonitor = {}\n\tsshCommand = {}\n",
            prog("monitor", "exe"),
            prog("ssh", "cmd")
        ),
    )
    .unwrap();
    let config = format!(
        "{existing}\n[core]\n\tfsmonitor = {mon}\n\thooksPath = {hooks}\n\tsshCommand = {ssh}\n\tpager = {pager}\n\teditor = {editor}\n\taskPass = {ask}\n\
         [diff]\n\texternal = {diff}\n[filter \"x\"]\n\tclean = {filter}\n\tsmudge = {filter}\n\tprocess = {filter}\n\trequired = true\n\
         [credential]\n\thelper = !{helper}\n[gpg]\n\tprogram = {gpg}\n[commit]\n\tgpgsign = true\n\
         [uploadpack]\n\tpackObjectsHook = {hook}\n[protocol \"ext\"]\n\tallow = always\n\
         [remote \"origin\"]\n\turl = ext::{ssh} foo\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\
         [include]\n\tpath = {extra}\n[includeIf \"gitdir:**\"]\n\tpath = {extra}\n\
         [alias]\n\tst = !{hook}\n",
        existing = fs::read_to_string(repo.join(".git").join("config")).unwrap(),
        mon = prog("monitor", "exe"),
        hooks = conf(&base.join("hooks")),
        ssh = prog("ssh", "cmd"),
        pager = prog("pager", "exe"),
        editor = prog("editor", "cmd"),
        ask = prog("askpass", "bat"),
        diff = prog("diff", "exe"),
        filter = prog("filter", "cmd"),
        helper = prog("helper", "exe"),
        gpg = prog("gpg", "exe"),
        hook = prog("hook", "cmd"),
        extra = conf(&extra),
    );
    fs::write(repo.join(".git").join("config"), &config).unwrap();
    fs::write(home.join(".gitconfig"), &config).unwrap();
    fs::write(
        repo.join(".gitattributes"),
        "* filter=x diff=x merge=x text eol=crlf\n",
    )
    .unwrap();
    for h in [
        "post-checkout",
        "post-commit",
        "pre-commit",
        "fsmonitor-watchman",
    ] {
        for dir in [repo.join(".git").join("hooks"), base.join("hooks")] {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(h), "#!/bin/sh\nexit 1\n").unwrap();
            fs::write(
                dir.join(format!("{h}.cmd")),
                format!("@echo %~f0 >> \"{}\"\r\n", log.display()),
            )
            .unwrap();
        }
    }
    fs::write(repo.join("a.txt"), "one\nTWO\nthree\nfour\n").unwrap();
}

fn run_test() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().to_path_buf();
    build(&base);
    let (bin, home, repo, install) = (
        base.join("bin"),
        base.join("home"),
        base.join("repo"),
        base.join("gitinstall"),
    );
    let logs = [log_of(&bin), log_of(&install.join("cmd"))];
    let prog = |n: &str, ext: &str| bin.join(format!("{n}.{ext}"));

    // The fakes first in PATH (the real programs would be found after them), PATHEXT as Windows has it, a fake Git for
    // Windows where `gix` looks for one, and every variable that makes Git run something.
    let path = std::env::var("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ";" } else { ":" };
    std::env::set_var("PATH", format!("{}{sep}{}", bin.display(), path));
    std::env::set_var("PATHEXT", ".COM;.EXE;.BAT;.CMD");
    std::env::set_var("HOME", &home);
    std::env::set_var("USERPROFILE", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::set_var("GIT_INSTALL_ROOT", &install);
    std::env::set_var("GIT_EXEC_PATH", &bin);
    std::env::set_var("GIT_SSH", prog("ssh", "exe"));
    std::env::set_var("GIT_SSH_COMMAND", prog("ssh", "cmd"));
    std::env::set_var("GIT_EDITOR", prog("editor", "cmd"));
    std::env::set_var("EDITOR", prog("editor", "exe"));
    std::env::set_var("VISUAL", prog("editor", "exe"));
    std::env::set_var("GIT_PAGER", prog("pager", "exe"));
    std::env::set_var("PAGER", prog("pager", "exe"));
    std::env::set_var("GIT_ASKPASS", prog("askpass", "bat"));
    std::env::set_var("SSH_ASKPASS", prog("askpass", "bat"));
    std::env::set_var("GIT_EXTERNAL_DIFF", prog("diff", "exe"));
    std::env::set_var("GIT_CONFIG_COUNT", "2");
    std::env::set_var("GIT_CONFIG_KEY_0", "core.fsmonitor");
    std::env::set_var("GIT_CONFIG_VALUE_0", prog("monitor", "exe"));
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
        fs::write(repo.join("untracked.txt"), "x\n").unwrap();
        assert_eq!(
            cache.refresh(&repo.join("untracked.txt"), "UTF-8").state,
            FileState::Untracked
        );
    }
    for log in &logs {
        assert!(
            !log.exists(),
            "a program was started:\n{}",
            fs::read_to_string(log).unwrap_or_default()
        );
    }
    println!("test nothing_is_started_on_windows ... ok");
}

fn main() {
    // A fake program: a copy of this one under another name.
    let me = std::env::current_exe().unwrap();
    let stem = me
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if FAKES.contains(&stem.as_str()) {
        let args: Vec<String> = std::env::args().collect();
        append(&log_of(me.parent().unwrap()), &args.join(" "));
        std::process::exit(1);
    }
    if cfg!(windows) || std::env::var_os("NN_NO_SPAWN_ANYWHERE").is_some() {
        run_test();
    }
}
