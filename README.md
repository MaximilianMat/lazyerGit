# lazyerGit

A fast replacement for lazygit's hot paths: commit, amend (HEAD and older
commits), reword, drop, fixup, squash and move of commits, cherry-pick,
revert, merging and rebasing onto a branch, moving a patch out of a commit
into the index, the stash, switching branches, checking out a commit,
switching worktrees and the local half of a fast-forward pull.

The engine performs these operations in-process on the repository files.
Anything it does not handle itself is declined and handed to real git, so the
result is always what git would have produced.

## Install

    ./install.sh

builds everything and installs two files, `lazygit` (the fork) and `lazyer`
(the daemon), into `~/bin` (or `--prefix DIR`). If that directory is not ahead
of the stock lazygit on your PATH, one marked line is added to your shell
profile. The stock lazygit is not touched. `./install.sh --uninstall` removes
the two files and that line again. Needs Go and Rust.

To try a build without installing:

    fork/build.sh
    LAZYER_BIN=$PWD/target/release/lazyer target/lazygit-lazyer -p <worktree>

`lazygit-lazyer` is lazygit v0.68.0 with a small patch: before it starts a git
process it asks the `lazyer` daemon whether it can answer that exact command
line. The daemon starts on first use, keeps running (it ends itself after
eight idle hours) and serves every repository through
`~/.cache/lazyer/daemon.sock`. `LAZYER=0` switches the fork back to plain
lazygit behaviour; `lazyer status` and `lazyer stop` inspect and end the
daemon. With `LAZYER_TRACE=1` in the daemon's environment it logs every
request and whether it answered it.

## Layout

- `crates/lazyer-core`: the engine. `api.rs` is the contract; `native/` the
  implementation.
- `crates/lazyer-testkit`: synthetic repositories, the real-git reference
  backend, end-state snapshots, and the scenarios every backend must pass.
- `crates/lazyer`: the daemon and a small command-line client.
- `crates/lazyer-bench`: benchmarks over the same scenarios.
- `fork/`: the lazygit patch and `build.sh`; `fork/lazygit` is a local clone,
  not committed here.
- `scripts/probe.sh`: measures the shape and git/lazygit timings of a real
  repository (numbers only) so a synthetic one can be built to match.
- `scripts/lazygit_e2e.py`: end-to-end latency of lazygit itself on a fixture.
- `scripts/lazygit_coverage.py`: which lazygit actions still run git, and for
  how long.

## Acceptance

A scenario prepares a state with real git on two identical fixtures, runs the
operation with git on one and with the candidate on the other, and compares
refs, HEAD, commit ids, index entries, every file in the worktree,
`git status` and `git fsck`.

    cargo test                       # unit tests + differential tests

`tests/native.rs` lists the scenarios the engine must handle itself; falling
back to git on one of those fails the test. `tests/emulate.rs` runs every git
command line the daemon answers through real git as well and requires the
same bytes on stdout and the same exit code.

## Pull and push

Both are mostly the remote's and the network's time, which nothing here
changes. What is left on this side, measured on the `work` fixture against a
remote on the same disk (lazygit, key press until idle, Linux):

| | stock lazygit | fork, pull left to git | fork |
|---|---|---|---|
| pull, 1 commit behind | 667 ms | 443 ms | 390 ms |
| pull, 20 commits (116 files) | 786 ms | 521 ms | 367 ms |
| pull, 200 commits (1350 files) | 1376 ms | 1468 ms | 450 ms |
| push, 2 commits | 632 ms | | 510 ms |

- **Pull** is a fetch followed by a merge or rebase. The fetch stays git's
  (credentials, protocol, hooks). When the branch has no commits of its own,
  what follows is a fast-forward, and the fork has the daemon do it instead of
  `git merge`: `lazyer-pull-check`, then `git fetch --update-head-ok`, then
  `lazyer-pull-finish` (see `native/pull.rs`). The check declines up front
  whenever the pull could be more than that (local commits, `pull.ff=false`,
  a `post-merge` hook, submodules, ...) and `git pull` runs as before. If the
  daemon declines after the fetch (the upstream was rewritten, a local change
  is in the way), `git pull` runs too and fetches a second time. The command
  log shows a summary line instead of git's diffstat.
- **Push** has nothing left to take: of the 345 ms `git push` needs here,
  about 75 ms are the client's (reading refs, `pack-objects`); the rest is
  the remote listing its refs and receiving the pack. The gain over stock
  lazygit is the refresh afterwards, which the daemon already answered.
- Optional, off by default: `LAZYER_PULL_NARROW=1` makes a pull fetch only
  the branch it merges instead of everything the remote has (here, with 9000
  remote branches: 410 ms instead of 520 ms for a pull). The price: the other
  remote-tracking branches are not updated by the pull, only by the next
  fetch. The checked-out branch ends up the same either way.

- Optional, off by default: `LAZYER_SSH_REUSE=1` lets ssh keep its connection
  open (for two minutes after its last use, under `~/.cache/lazyer/`) and use
  it again for the next fetch, pull or push. Against GitHub a fetch that
  brings nothing took 0.6 s instead of 1.65 s from the second one on. It only
  applies when ssh is git's default: with `GIT_SSH`, `GIT_SSH_COMMAND`,
  `core.sshCommand` or `ssh.variant` set, nothing changes. Remotes over https
  are not affected.

`tests/pull.rs` runs `git pull` on one fixture and the split on its twin and
compares the end states, ORIG_HEAD and the reflog.

## What is not covered yet

`scripts/lazygit_coverage.py` drives lazygit through about thirty everyday
actions, as stock lazygit and with the daemon, and lists the git processes
that still ran. The results and what they suggest doing next are in
[docs/coverage.md](docs/coverage.md). In short: what is left is the diff,
show and log output of the main view, and whatever the engine declines because
it needs git's content merge.

## Benchmarks

    cargo build --release -p lazyer-bench
    target/release/lazyer-bench fixture work          # ~1 min, ~750 MB under target/fixtures
    target/release/lazyer-bench run --backends git,native [--filter switch] [--tuned]
    python3 scripts/lazygit_e2e.py                    # what lazygit itself takes
    LAZYER_BIN=$PWD/target/release/lazyer python3 scripts/lazygit_e2e.py --bin target/lazygit-lazyer

The `pull_*` and `push_*` rows of `lazygit_e2e.py` create a bare `origin.git`
next to the fixture on first use.

`LAZYER_TRACE=1` prints phase timings of the native engine.
