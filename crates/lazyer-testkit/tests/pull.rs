//! `git pull` on one fixture; on its twin the split the lazygit fork makes:
//! `lazyer-pull-check`, git's own fetch, `lazyer-pull-finish`, and `git pull`
//! whenever the engine declines. Both repositories have to end up in the same
//! state, and the cases the engine is meant to take must not fall back.

use lazyer_core::Native;
use lazyer_testkit::differential::compared_worktrees;
use lazyer_testkit::git::{git, run};
use lazyer_testkit::snapshot::{differences, fsck, snapshot};
use lazyer_testkit::{Fixture, Profile};
use std::path::Path;

/// What the engine is expected to do with a case.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Expect {
    /// Completes the pull itself.
    Native,
    /// Declines before the fetch: the whole pull is git's.
    GitBefore,
    /// Agrees, then declines after the fetch.
    GitAfter,
}

fn s(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| p.to_string()).collect()
}

/// Give the fixture a remote: a bare repository with the remote-tracking
/// branches, `main` being where the local one is.
fn add_origin(fx: &Fixture) {
    run(&fx.root, &["init", "-q", "--bare", "origin.git"]).unwrap();
    // Relative, so that the message of a merge commit does not name the
    // fixture's own directory.
    run(&fx.repo, &["config", "remote.origin.url", "../origin.git"]).unwrap();
    run(&fx.repo, &["push", "-q", "origin", "refs/remotes/origin/*:refs/heads/*"]).unwrap();
    run(&fx.repo, &["push", "-q", "--force", "origin", "main:main"]).unwrap();
}

/// New commits on the remote's `main`, made in a clone of it: each changes
/// `files` tracked files. With `rewrite`, the last two commits of `main` are
/// dropped first, so the result is not a descendant of what was there.
/// Returns the changed files.
fn advance_origin(fx: &Fixture, commits: usize, files: usize, rewrite: bool) -> Vec<String> {
    let work = fx.root.join("origin-work");
    run(&fx.root, &["clone", "-q", "--branch", "main", "origin.git", "origin-work"]).unwrap();
    if rewrite {
        run(&work, &["reset", "-q", "--hard", "HEAD~2"]).unwrap();
    }
    let tracked: Vec<String> = run(&work, &["ls-files", "--", "*.java", "*.ts", "*.md", "*.xml", "*.json"]).unwrap().lines().map(str::to_string).collect();
    let touched: Vec<String> = tracked.into_iter().take(files).collect();
    assert_eq!(touched.len(), files, "the fixture has too few files for this case");
    for n in 0..commits {
        for f in &touched {
            let mut text = std::fs::read_to_string(work.join(f)).unwrap();
            text.push_str(&format!("upstream change {n}\n"));
            std::fs::write(work.join(f), text).unwrap();
        }
        std::fs::write(work.join(format!("upstream-new-{n}.txt")), format!("new upstream file {n}\n")).unwrap();
        run(&work, &["add", "-A"]).unwrap();
        run(&work, &["commit", "-q", "-m", &format!("upstream commit {n}")]).unwrap();
    }
    run(&work, &["push", "-q", "--force", "origin", "main"]).unwrap();
    touched
}

type Setup = fn(&Fixture);

fn unrelated_local_changes(fx: &Fixture) {
    advance_origin(fx, 3, 2, false);
    let untouched = run(&fx.repo, &["ls-files", "--", "*.properties", "*.yaml", "*.sql", "*.kt"]).unwrap();
    let mut untouched = untouched.lines();
    let (a, b) = (untouched.next().unwrap(), untouched.next().unwrap());
    std::fs::write(fx.repo.join(a), "changed, not staged\n").unwrap();
    std::fs::write(fx.repo.join(b), "changed and staged\n").unwrap();
    std::fs::write(fx.repo.join("local-new.txt"), "staged new file\n").unwrap();
    run(&fx.repo, &["add", "--", b, "local-new.txt"]).unwrap();
}

fn local_commit(fx: &Fixture) {
    std::fs::write(fx.repo.join("local-commit.txt"), "local\n").unwrap();
    run(&fx.repo, &["add", "--", "local-commit.txt"]).unwrap();
    run(&fx.repo, &["commit", "-q", "-m", "local commit"]).unwrap();
}

fn cases() -> Vec<(&'static str, Setup, Vec<String>, Expect)> {
    let plain = || s(&["--no-edit"]);
    vec![
        ("fast-forward", |fx| drop(advance_origin(fx, 3, 2, false)), plain(), Expect::Native),
        // More objects than git unpacks: they arrive as a pack.
        ("fast-forward, objects arrive as a pack", |fx| drop(advance_origin(fx, 4, 60, false)), plain(), Expect::Native),
        ("fast-forward past unrelated local changes", unrelated_local_changes, plain(), Expect::Native),
        ("already up to date", |_| {}, plain(), Expect::Native),
        (
            "fast-forward only, remote and branch named",
            |fx| drop(advance_origin(fx, 2, 2, false)),
            s(&["--no-edit", "--ff-only", "origin", "refs/heads/main"]),
            Expect::Native,
        ),
        (
            "rebasing pull that is a fast-forward",
            |fx| {
                advance_origin(fx, 2, 2, false);
                run(&fx.repo, &["config", "pull.rebase", "true"]).unwrap();
            },
            plain(),
            Expect::Native,
        ),
        (
            "rebasing pull with a changed file",
            |fx| {
                unrelated_local_changes(fx);
                run(&fx.repo, &["config", "pull.rebase", "true"]).unwrap();
            },
            plain(),
            Expect::GitBefore,
        ),
        (
            "local commits, merge",
            |fx| {
                advance_origin(fx, 2, 2, false);
                local_commit(fx);
                run(&fx.repo, &["config", "pull.rebase", "false"]).unwrap();
            },
            plain(),
            Expect::GitBefore,
        ),
        (
            "local commits, rebase",
            |fx| {
                advance_origin(fx, 2, 2, false);
                local_commit(fx);
                run(&fx.repo, &["config", "pull.rebase", "true"]).unwrap();
            },
            plain(),
            Expect::GitBefore,
        ),
        (
            "merge commit asked for",
            |fx| {
                advance_origin(fx, 2, 2, false);
                run(&fx.repo, &["config", "pull.ff", "false"]).unwrap();
                run(&fx.repo, &["config", "pull.rebase", "false"]).unwrap();
            },
            plain(),
            Expect::GitBefore,
        ),
        (
            "post-merge hook",
            |fx| {
                use std::os::unix::fs::PermissionsExt;
                advance_origin(fx, 2, 2, false);
                let hook = fx.repo.join(".git/hooks/post-merge");
                std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
                std::fs::write(&hook, "#!/bin/sh\necho merged > hook-ran.txt\n").unwrap();
                std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            },
            plain(),
            Expect::GitBefore,
        ),
        (
            "a local change is in the way",
            |fx| {
                let touched = advance_origin(fx, 2, 2, false);
                std::fs::write(fx.repo.join(&touched[0]), "local edit of a file the pull changes\n").unwrap();
            },
            plain(),
            Expect::GitAfter,
        ),
        (
            "an untracked file is in the way",
            |fx| {
                advance_origin(fx, 2, 2, false);
                std::fs::write(fx.repo.join("upstream-new-0.txt"), "already here, untracked\n").unwrap();
            },
            plain(),
            Expect::GitAfter,
        ),
        ("the upstream was rewritten", |fx| drop(advance_origin(fx, 1, 2, true)), plain(), Expect::GitAfter),
        ("the upstream was rewritten, fast-forward only", |fx| drop(advance_origin(fx, 1, 2, true)), s(&["--no-edit", "--ff-only"]), Expect::GitAfter),
    ]
}

fn git_pull(wt: &Path, pull_args: &[String]) -> bool {
    git(wt).arg("pull").args(pull_args).stdin(std::process::Stdio::null()).output().unwrap().status.success()
}

/// What a pull leaves behind beyond the snapshot: ORIG_HEAD and the newest
/// reflog entries of HEAD and of the branch.
fn traces(wt: &Path) -> String {
    let orig = std::fs::read_to_string(wt.join(".git/ORIG_HEAD")).unwrap_or_default();
    let head_log = run(wt, &["reflog", "-1", "--format=%H %gs"]).unwrap();
    let branch_log = run(wt, &["reflog", "show", "-1", "--format=%H %gs", "main"]).unwrap();
    format!("ORIG_HEAD {}\nHEAD reflog: {head_log}\nmain reflog: {branch_log}", orig.trim())
}

fn check(name: &str, setup: Setup, pull_args: &[String], expect: Expect, narrow: bool) -> Option<String> {
    let profile = Profile::small();
    let (fa, fb) = (Fixture::temp(&profile).unwrap(), Fixture::temp(&profile).unwrap());
    for fx in [&fa, &fb] {
        add_origin(fx);
        setup(fx);
    }
    let reference_ok = git_pull(&fa.repo, pull_args);

    // The candidate: what `SyncCommands.Pull` of the fork does.
    let native = Native::isolated();
    let with = |first: &[&str]| -> Vec<String> { first.iter().map(|a| a.to_string()).chain(pull_args.iter().cloned()).collect() };
    let remote_args: Vec<&str> = pull_args.iter().map(String::as_str).filter(|a| !a.starts_with("--")).collect();
    let (took, candidate_ok) = match native.emulate(&fb.repo, &with(&["lazyer-pull-check"])) {
        Some(answer) if answer.code == 0 => {
            let reply = String::from_utf8(answer.stdout).unwrap();
            let mut lines = reply.lines();
            let head = lines.next().unwrap().to_string();
            // With `narrow`, fetch only the branch the check names.
            let named: Vec<&str> = lines.collect();
            let remote_args = if narrow && named.len() == 2 { named } else { remote_args };
            let fetched = git(&fb.repo).args(["fetch", "--update-head-ok"]).args(&remote_args).stdin(std::process::Stdio::null()).output().unwrap();
            assert!(fetched.status.success(), "{name}: the fetch failed: {}", String::from_utf8_lossy(&fetched.stderr));
            match native.emulate(&fb.repo, &with(&["lazyer-pull-finish", &head])) {
                Some(answer) if answer.code == 0 => (Expect::Native, true),
                _ => (Expect::GitAfter, git_pull(&fb.repo, pull_args)),
            }
        }
        _ => (Expect::GitBefore, git_pull(&fb.repo, pull_args)),
    };

    let mut problems = Vec::new();
    if took != expect {
        problems.push(format!("expected {expect:?}, was {took:?}"));
    }
    if reference_ok != candidate_ok {
        problems.push(format!("git pull succeeded: {reference_ok}, the split: {candidate_ok}"));
    }
    let a = snapshot(&fa.repo, &compared_worktrees(&profile, &fa)).unwrap();
    let b = snapshot(&fb.repo, &compared_worktrees(&profile, &fb)).unwrap();
    problems.extend(differences(&a, &b));
    if traces(&fa.repo) != traces(&fb.repo) {
        problems.push(format!("reference:\n{}\ncandidate:\n{}", traces(&fa.repo), traces(&fb.repo)));
    }
    if let Err(e) = fsck(&fb.repo) {
        problems.push(format!("git fsck: {e:#}"));
    }
    (!problems.is_empty())
        .then(|| format!("{name}{}: git pull {}\n  {}", if narrow { " (narrow fetch)" } else { "" }, pull_args.join(" "), problems.join("\n  ")))
}

#[test]
fn a_split_pull_leaves_the_state_git_pull_leaves() {
    let mut failures = Vec::new();
    let all = cases();
    for chunk in all.chunks(8) {
        std::thread::scope(|sc| {
            // Every case twice: fetching what `git pull` fetches, and
            // fetching only the branch that is pulled. Nothing else moves on
            // the remote in these cases, so both have to end like git's pull.
            for narrow in [false, true] {
                let handles: Vec<_> = chunk.iter().map(|(name, setup, args, expect)| sc.spawn(move || check(name, *setup, args, *expect, narrow))).collect();
                for h in handles {
                    failures.extend(h.join().unwrap());
                }
            }
        });
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// Pull command lines other than the ones understood are never split.
#[test]
fn other_pull_forms_are_left_to_git() {
    let fx = Fixture::temp(&Profile::small()).unwrap();
    add_origin(&fx);
    let native = Native::isolated();
    assert!(native.emulate(&fx.repo, &s(&["lazyer-pull-check", "--no-edit"])).is_some());
    for args in [
        s(&["lazyer-pull-check"]),
        s(&["lazyer-pull-check", "--rebase"]),
        s(&["lazyer-pull-check", "--no-edit", "--rebase"]),
        s(&["lazyer-pull-check", "--no-edit", "origin"]),
        s(&["lazyer-pull-check", "--no-edit", "origin", "main"]),
        s(&["lazyer-pull-check", "--no-edit", ".", "refs/heads/main"]),
        s(&["lazyer-pull-finish"]),
        s(&["lazyer-pull-finish", "0000000000000000000000000000000000000000", "--no-edit"]),
    ] {
        assert!(native.emulate(&fx.repo, &args).is_none(), "{args:?} was answered");
    }
}

/// What the narrow fetch gives up, and nothing more: a remote branch that
/// moved, other than the pulled one, keeps its old remote-tracking branch.
#[test]
fn a_narrow_fetch_leaves_other_remote_branches_for_later() {
    let profile = Profile::small();
    let fx = Fixture::temp(&profile).unwrap();
    add_origin(&fx);
    advance_origin(&fx, 2, 2, false);
    // Another branch moves on the remote as well.
    let other = run(&fx.repo, &["for-each-ref", "--count=1", "--format=%(refname:lstrip=3)", "refs/remotes/origin/feature"]).unwrap();
    let before = run(&fx.repo, &["rev-parse", &format!("refs/remotes/origin/{other}")]).unwrap();
    run(&fx.root.join("origin.git"), &["update-ref", &format!("refs/heads/{other}"), "refs/heads/main"]).unwrap();

    let native = Native::isolated();
    let reply = String::from_utf8(native.emulate(&fx.repo, &s(&["lazyer-pull-check", "--no-edit"])).unwrap().stdout).unwrap();
    let lines: Vec<&str> = reply.lines().collect();
    assert_eq!(&lines[1..], ["origin", "refs/heads/main"], "the check names what the pull merges");
    run(&fx.repo, &["fetch", "--update-head-ok", lines[1], lines[2]]).unwrap();
    assert!(native.emulate(&fx.repo, &s(&["lazyer-pull-finish", lines[0], "--no-edit"])).is_some_and(|e| e.code == 0));

    let remote_main = run(&fx.root.join("origin.git"), &["rev-parse", "refs/heads/main"]).unwrap();
    assert_eq!(run(&fx.repo, &["rev-parse", "HEAD"]).unwrap(), remote_main, "the branch is where the remote's is");
    assert_eq!(run(&fx.repo, &["rev-parse", "refs/remotes/origin/main"]).unwrap(), remote_main);
    assert_eq!(run(&fx.repo, &["rev-parse", &format!("refs/remotes/origin/{other}")]).unwrap(), before, "the other branch was not fetched");
    assert_eq!(run(&fx.repo, &["status", "--porcelain", "--untracked-files=no"]).unwrap(), "");
}
