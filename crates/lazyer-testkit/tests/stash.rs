//! `git stash push -m`, `apply`, `pop` and `drop` on one fixture, the engine
//! on its twin: same refs, same stash list (and so the same stash commits),
//! same index, files and status.

use lazyer_core::{Ident, Native, Unsupported};
use lazyer_testkit::differential::compared_worktrees;
use lazyer_testkit::git::{git, output, run, TEST_EMAIL, TEST_NAME, TEST_TIME};
use lazyer_testkit::snapshot::{differences, fsck, snapshot};
use lazyer_testkit::{scenario, Fixture, Profile};
use std::path::Path;

fn who() -> Ident {
    Ident::new(TEST_NAME, TEST_EMAIL, TEST_TIME)
}

/// Staged, unstaged, deleted and untracked files: the `status_dirty` scenario.
fn dirty(fx: &Fixture) {
    let sc = scenario::all().into_iter().find(|s| s.name == "status_dirty").unwrap();
    (sc.prepare)(fx).unwrap();
}

/// A real stash entry of two changed files, made with git; the worktree is
/// clean afterwards.
fn stashed(fx: &Fixture) {
    let wt = &fx.repo;
    let files: Vec<String> = run(wt, &["ls-files", "--", "*.java"]).unwrap().lines().take(3).map(str::to_string).collect();
    std::fs::write(wt.join(&files[0]), "stashed change\n").unwrap();
    std::fs::remove_file(wt.join(&files[1])).unwrap();
    std::fs::write(wt.join("stash-added.txt"), "a file the stash adds\n").unwrap();
    run(wt, &["add", "--", "stash-added.txt"]).unwrap();
    run(wt, &["stash", "push", "-m", "prepared"]).unwrap();
}

fn other_changes(fx: &Fixture) {
    let wt = &fx.repo;
    let files: Vec<String> = run(wt, &["ls-files", "--", "*.ts"]).unwrap().lines().take(2).map(str::to_string).collect();
    std::fs::write(wt.join(&files[0]), "unstaged, unrelated\n").unwrap();
    std::fs::write(wt.join(&files[1]), "staged, unrelated\n").unwrap();
    run(wt, &["add", "--", &files[1]]).unwrap();
}

type Engine = fn(&Native, &Path) -> lazyer_core::Result<()>;

struct Case {
    name: &'static str,
    prepare: fn(&Fixture),
    git: &'static [&'static str],
    engine: Engine,
    declined: bool,
}

fn cases() -> Vec<Case> {
    let ok = |name, prepare, git, engine| Case { name, prepare, git, engine, declined: false };
    let no = |name, prepare, engine| Case { name, prepare, git: &[], engine, declined: true };
    vec![
        ok("stash all changes", dirty, &["stash", "push", "-m", "work in progress"], |n, wt| n.stash_push(wt, "work in progress", &who())),
        ok(
            "stash on a detached HEAD",
            |fx| {
                run(&fx.repo, &["checkout", "-q", "--detach", "HEAD~1"]).unwrap();
                dirty(fx);
            },
            &["stash", "push", "-m", "detached"],
            |n, wt| n.stash_push(wt, "detached", &who()),
        ),
        ok("apply a stash", stashed, &["stash", "apply", "refs/stash@{0}"], |n, wt| n.stash_apply(wt, 0, false)),
        ok("pop a stash", stashed, &["stash", "pop", "refs/stash@{0}"], |n, wt| n.stash_apply(wt, 0, true)),
        ok(
            "apply a stash next to other changes",
            |fx| {
                stashed(fx);
                other_changes(fx);
            },
            &["stash", "apply", "refs/stash@{0}"],
            |n, wt| n.stash_apply(wt, 0, false),
        ),
        ok(
            "pop a stash on another commit",
            |fx| {
                stashed(fx);
                run(&fx.repo, &["checkout", "-q", "-b", "scenario/elsewhere", "HEAD~3"]).unwrap();
            },
            &["stash", "pop", "refs/stash@{0}"],
            |n, wt| n.stash_apply(wt, 0, true),
        ),
        ok("drop the newest stash", stashed, &["stash", "drop", "refs/stash@{0}"], |n, wt| n.stash_drop(wt, 0)),
        ok("drop a stash in the middle", stashed, &["stash", "drop", "refs/stash@{2}"], |n, wt| n.stash_drop(wt, 2)),
        ok("drop the oldest stash", stashed, &["stash", "drop", "refs/stash@{3}"], |n, wt| n.stash_drop(wt, 3)),
        no("stash without changes", |_| {}, |n, wt| n.stash_push(wt, "nothing", &who())),
        no(
            "apply a stash onto a changed file",
            |fx| {
                stashed(fx);
                let file = run(&fx.repo, &["ls-files", "--", "*.java"]).unwrap().lines().next().unwrap().to_string();
                std::fs::write(fx.repo.join(file), "changed since\n").unwrap();
            },
            |n, wt| n.stash_apply(wt, 0, false),
        ),
        no(
            "apply a stash with untracked files",
            |fx| {
                std::fs::write(fx.repo.join("untracked-for-stash.txt"), "x\n").unwrap();
                run(&fx.repo, &["stash", "push", "-u", "-m", "with untracked"]).unwrap();
            },
            |n, wt| n.stash_apply(wt, 0, false),
        ),
    ]
}

fn stash_log(wt: &Path) -> String {
    std::fs::read_to_string(wt.join(".git/logs/refs/stash"))
        .unwrap_or_default()
        .lines()
        .map(|l| l.split('\t').next().unwrap_or("").split(' ').take(2).collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn check(case: &Case) -> Option<String> {
    let profile = Profile::small();
    let (fa, fb) = (Fixture::temp(&profile).unwrap(), Fixture::temp(&profile).unwrap());
    (case.prepare)(&fa);
    (case.prepare)(&fb);
    let before = snapshot(&fb.repo, &compared_worktrees(&profile, &fb)).unwrap();
    let ours = (case.engine)(&Native::isolated(), &fb.repo);
    if case.declined {
        let unchanged = differences(&before, &snapshot(&fb.repo, &compared_worktrees(&profile, &fb)).unwrap());
        return match ours {
            Err(e) if e.downcast_ref::<Unsupported>().is_some() && unchanged.is_empty() => None,
            // Git refuses these as well, in its own words.
            Err(_) if unchanged.is_empty() => None,
            Err(_) => Some(format!("{}: declined, but changed the repository: {unchanged:?}", case.name)),
            Ok(()) => Some(format!("{}: was expected to decline", case.name)),
        };
    }
    if let Err(e) = ours {
        return Some(format!("{}: the engine did not do it: {e:#}", case.name));
    }
    if let Err(e) = output(git(&fa.repo).args(case.git)) {
        return Some(format!("{}: the case is broken, git failed: {e:#}", case.name));
    }
    let a = snapshot(&fa.repo, &compared_worktrees(&profile, &fa)).unwrap();
    let b = snapshot(&fb.repo, &compared_worktrees(&profile, &fb)).unwrap();
    let mut problems = differences(&a, &b);
    // Old and new id of every reflog entry: what a later drop continues from.
    if stash_log(&fa.repo) != stash_log(&fb.repo) {
        problems.push(format!("the stash reflog differs:\ngit:\n{}\nengine:\n{}", stash_log(&fa.repo), stash_log(&fb.repo)));
    }
    if let Err(e) = fsck(&fb.repo) {
        problems.push(format!("git fsck: {e:#}"));
    }
    (!problems.is_empty()).then(|| format!("{}: git {}\n  {}", case.name, case.git.join(" "), problems.join("\n  ")))
}

#[test]
fn the_stash_matches_git() {
    let mut failures = Vec::new();
    let all = cases();
    for chunk in all.chunks(6) {
        std::thread::scope(|sc| {
            let handles: Vec<_> = chunk.iter().map(|case| sc.spawn(move || check(case))).collect();
            for h in handles {
                failures.extend(h.join().unwrap());
            }
        });
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}
