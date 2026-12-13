//! Cherry-pick, revert, merge, rebase onto a branch and checking out a
//! commit: the git command lazygit runs on one fixture, the engine on its
//! twin. Both have to end in the same state, with the same commit ids.

use lazyer_core::{Ident, Native, Unsupported};
use lazyer_testkit::differential::compared_worktrees;
use lazyer_testkit::git::{git, output, run, TEST_EMAIL, TEST_NAME, TEST_TIME};
use lazyer_testkit::snapshot::{differences, fsck, snapshot};
use lazyer_testkit::{Fixture, Profile};
use std::path::Path;

/// The identity and time the test environment gives git.
fn who() -> Ident {
    Ident::new(TEST_NAME, TEST_EMAIL, TEST_TIME)
}

fn java_files(wt: &Path) -> Vec<String> {
    run(wt, &["ls-files", "--", "*.java"]).unwrap().lines().take(30).map(str::to_string).collect()
}

fn commit_on(wt: &Path, files: &[String], label: &str) {
    for f in files {
        let text = std::fs::read_to_string(wt.join(f)).unwrap();
        std::fs::write(wt.join(f), format!("{label}\n{text}")).unwrap();
    }
    run(wt, &["add", "--", "*.java"]).unwrap();
    run(wt, &["commit", "-q", "-m", label]).unwrap();
}

/// `scenario/work` with three commits (files 0..9) and, forked from where it
/// started, `scenario/side` with two commits (files 9..15). `scenario/work`
/// is checked out. `side-2` also adds a file.
fn two_branches(fx: &Fixture) {
    let wt = &fx.repo;
    let files = java_files(wt);
    run(wt, &["checkout", "-q", "-b", "scenario/side"]).unwrap();
    commit_on(wt, &files[9..12], "side 1");
    std::fs::write(wt.join("side-new.java"), "class SideNew {}\n").unwrap();
    commit_on(wt, &files[12..15], "side 2");
    run(wt, &["checkout", "-q", "-b", "scenario/work", "main"]).unwrap();
    for k in 0..3 {
        commit_on(wt, &files[k * 3..k * 3 + 3], &format!("work {k}"));
    }
}

fn unstaged(fx: &Fixture) {
    let file = run(&fx.repo, &["ls-files", "--", "*.ts"]).unwrap().lines().next().unwrap().to_string();
    std::fs::write(fx.repo.join(file), "unstaged work in progress\n").unwrap();
}

fn rev(wt: &Path, name: &str) -> String {
    run(wt, &["rev-parse", name]).unwrap()
}

type Engine = fn(&Native, &Path) -> lazyer_core::Result<()>;

struct Case {
    name: &'static str,
    prepare: fn(&Fixture),
    /// The git command line, after `git`. `{name}` is resolved with rev-parse.
    git: &'static [&'static str],
    engine: Engine,
    /// Git does it (or stops with a conflict), the engine has to decline.
    declined: bool,
}

fn resolve(wt: &Path, args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.strip_prefix('{').and_then(|n| n.strip_suffix('}')).map(|n| rev(wt, n)).unwrap_or_else(|| a.to_string())).collect()
}

const PICK: [&str; 3] = ["--allow-empty", "--empty=keep", "--keep-redundant-commits"];
const REBASE: [&str; 6] = ["rebase", "--interactive", "--autostash", "--keep-empty", "--no-autosquash", "--rebase-merges"];

fn cases() -> Vec<Case> {
    let ok = |name, prepare, git, engine| Case { name, prepare, git, engine, declined: false };
    let no = |name, prepare, engine| Case { name, prepare, git: &[], engine, declined: true };
    vec![
        ok("check out a commit", two_branches, &["checkout", "{HEAD~2}"], |n, wt| {
            n.emulate(wt, &["checkout".to_string(), rev(wt, "HEAD~2")]).map(|_| ()).ok_or_else(|| anyhow::anyhow!("not handled"))
        }),
        ok(
            "check out a commit past unstaged changes",
            |fx| {
                two_branches(fx);
                unstaged(fx);
            },
            &["checkout", "{scenario/side}"],
            |n, wt| n.emulate(wt, &["checkout".to_string(), rev(wt, "scenario/side")]).map(|_| ()).ok_or_else(|| anyhow::anyhow!("not handled")),
        ),
        ok("cherry-pick two commits", two_branches, &["cherry-pick", PICK[0], PICK[1], PICK[2], "{scenario/side~1}", "{scenario/side}"], |n, wt| {
            n.cherry_pick(wt, &[rev(wt, "scenario/side~1"), rev(wt, "scenario/side")], &who())
        }),
        ok("cherry-pick a commit that is already there", two_branches, &["cherry-pick", PICK[0], PICK[1], PICK[2], "{HEAD~1}"], |n, wt| {
            n.cherry_pick(wt, &[rev(wt, "HEAD~1")], &who())
        }),
        ok("revert a commit", two_branches, &["revert", "{HEAD~1}"], |n, wt| n.revert(wt, &[rev(wt, "HEAD~1")], &who())),
        ok(
            "revert two commits with unstaged changes elsewhere",
            |fx| {
                two_branches(fx);
                unstaged(fx);
            },
            &["revert", "{HEAD}", "{HEAD~2}"],
            |n, wt| n.revert(wt, &[rev(wt, "HEAD"), rev(wt, "HEAD~2")], &who()),
        ),
        ok("merge a diverged branch", two_branches, &["merge", "--no-edit", "scenario/side"], |n, wt| n.merge_branch(wt, "scenario/side", &who()).map(|_| ())),
        ok(
            "merge a diverged branch into main",
            |fx| {
                two_branches(fx);
                run(&fx.repo, &["checkout", "-q", "main"]).unwrap();
                run(&fx.repo, &["reset", "-q", "--hard", "scenario/work"]).unwrap();
            },
            &["merge", "--no-edit", "scenario/side"],
            |n, wt| n.merge_branch(wt, "scenario/side", &who()).map(|_| ()),
        ),
        ok(
            "merge by fast-forward",
            |fx| {
                two_branches(fx);
                run(&fx.repo, &["checkout", "-q", "-b", "scenario/behind", "scenario/work~2"]).unwrap();
            },
            &["merge", "--no-edit", "scenario/work"],
            |n, wt| n.merge_branch(wt, "scenario/work", &who()).map(|_| ()),
        ),
        ok(
            "merge a branch that is already contained",
            |fx| {
                two_branches(fx);
                run(&fx.repo, &["branch", "scenario/old", "HEAD~2"]).unwrap();
            },
            &["merge", "--no-edit", "scenario/old"],
            |n, wt| n.merge_branch(wt, "scenario/old", &who()).map(|_| ()),
        ),
        ok("rebase onto a branch", two_branches, &[REBASE[0], REBASE[1], REBASE[2], REBASE[3], REBASE[4], REBASE[5], "scenario/side"], |n, wt| {
            n.rebase_onto(wt, &rev(wt, "scenario/side"), &who())
        }),
        ok(
            "rebase onto a branch with unstaged changes",
            |fx| {
                two_branches(fx);
                unstaged(fx);
            },
            &[REBASE[0], REBASE[1], REBASE[2], REBASE[3], REBASE[4], REBASE[5], "scenario/side"],
            |n, wt| n.rebase_onto(wt, &rev(wt, "scenario/side"), &who()),
        ),
        no(
            "rebase onto a branch that has one of the commits already",
            |fx| {
                two_branches(fx);
                let wt = &fx.repo;
                let picked = rev(wt, "scenario/work~1");
                run(wt, &["checkout", "-q", "scenario/side"]).unwrap();
                run(wt, &["cherry-pick", &picked]).unwrap();
                run(wt, &["checkout", "-q", "scenario/work"]).unwrap();
            },
            |n, wt| n.rebase_onto(wt, &rev(wt, "scenario/side"), &who()),
        ),
        no(
            "merge a branch that changed the same file",
            |fx| {
                two_branches(fx);
                let wt = &fx.repo;
                let files = java_files(wt);
                run(wt, &["checkout", "-q", "scenario/side"]).unwrap();
                commit_on(wt, &files[0..1], "side touches a file of work");
                run(wt, &["checkout", "-q", "scenario/work"]).unwrap();
            },
            |n, wt| n.merge_branch(wt, "scenario/side", &who()).map(|_| ()),
        ),
        no(
            "revert a commit a later one builds on",
            |fx| {
                two_branches(fx);
                let files = java_files(&fx.repo);
                commit_on(&fx.repo, &files[3..4], "work 1 again");
            },
            |n, wt| n.revert(wt, &[rev(wt, "HEAD~2")], &who()),
        ),
        no(
            "cherry-pick onto staged changes",
            |fx| {
                two_branches(fx);
                std::fs::write(fx.repo.join("staged-new.txt"), "staged\n").unwrap();
                run(&fx.repo, &["add", "--", "staged-new.txt"]).unwrap();
            },
            |n, wt| n.cherry_pick(wt, &[rev(wt, "scenario/side")], &who()),
        ),
    ]
}

fn traces(wt: &Path) -> String {
    let orig = std::fs::read_to_string(wt.join(".git/ORIG_HEAD")).unwrap_or_default();
    format!("ORIG_HEAD {}\nHEAD reflog: {}", orig.trim(), run(wt, &["reflog", "-1", "--format=%H %gs"]).unwrap())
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
            Err(e) if unchanged.is_empty() => Some(format!("{}: failed instead of declining: {e:#}", case.name)),
            Err(_) => Some(format!("{}: declined, but changed the repository: {unchanged:?}", case.name)),
            Ok(()) => Some(format!("{}: was expected to decline", case.name)),
        };
    }
    if let Err(e) = ours {
        return Some(format!("{}: the engine did not do it: {e:#}", case.name));
    }
    let argv = resolve(&fa.repo, case.git);
    if let Err(e) = output(git(&fa.repo).env("GIT_SEQUENCE_EDITOR", "true").env("GIT_EDITOR", "true").args(&argv)) {
        return Some(format!("{}: the case is broken, git failed: {e:#}", case.name));
    }
    let a = snapshot(&fa.repo, &compared_worktrees(&profile, &fa)).unwrap();
    let b = snapshot(&fb.repo, &compared_worktrees(&profile, &fb)).unwrap();
    let mut problems = differences(&a, &b);
    // A rebase writes more reflog entries than we do; its last one and
    // ORIG_HEAD are what has to agree for the others.
    if case.git[0] != "rebase" && traces(&fa.repo) != traces(&fb.repo) {
        problems.push(format!("git:\n{}\nengine:\n{}", traces(&fa.repo), traces(&fb.repo)));
    }
    if let Err(e) = fsck(&fb.repo) {
        problems.push(format!("git fsck: {e:#}"));
    }
    (!problems.is_empty()).then(|| format!("{}: git {}\n  {}", case.name, case.git.join(" "), problems.join("\n  ")))
}

#[test]
fn combining_commits_matches_git() {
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
