# What lazygit still waits for git on

Measured with `scripts/lazygit_coverage.py` on the `work` fixture, lazygit
v0.68.0, Linux, 2 cores, median of 3. Each action is driven through lazygit
twice: as stock lazygit (`LAZYER=0`) and with the daemon. "Left to git" lists
the git processes that still ran with the daemon, with their summed run time.

How to read the times:

- They run from the last key until lazygit is idle, and land on steps of
  about 180 ms (183, 365, 545, 727, ...), so two actions one step apart may
  differ by much less. The git times in the last column are exact.
- A command that "streams into the view" feeds the main view, is read only
  as far as the view shows and never finishes. For "select next branch" and
  "select next tag" the time is how long the script took to notice that, not
  what a person waits for.

| action | stock ms | fork ms | left to git |
|---|---|---|---|
| select next file (diff) | 19 | 19 | diff ×1 12ms |
| select next commit (show) | 48 | 46 | show ×1 32ms |
| open a commit's files | 28 | 21 | diff ×1 5ms |
| select next branch (log) | 238 | 439 | log ×1 (streams into the view) |
| open a branch's commits | 250 | 115 | show ×1 29ms |
| select next stash (show) | 19 | 20 | stash ×1 10ms |
| select next tag | 720 | 731 | cat-file ×1 2ms, log ×1 (streams into the view) |
| discard a file's changes | 252 | 282 | diff ×2 26ms |
| stash all changes | 725 | 545 | stash ×1 445ms, diff ×2 14ms |
| apply a stash | 365 | 365 | stash ×2 380ms, diff ×1 1ms |
| pop a stash | 370 | 365 | stash ×2 395ms, diff ×1 2ms |
| new branch | 1093 | 218 | log ×3 (streams into the view) |
| delete a branch | 718 | 183 | log ×2 19ms, branch ×1 11ms |
| rename a branch | 281 | 205 | log ×3 (streams into the view), branch ×1 7ms |
| merge a branch | 728 | 736 | merge ×1 182ms, log ×3 (streams into the view) |
| rebase onto a branch | 907 | 727 | rebase ×1 425ms, log ×4 (streams into the view) |
| fetch | 640 | 366 | fetch ×1 207ms, log ×1 17ms |
| check out a commit | 556 | 442 | log ×3 (streams into the view), checkout ×1 116ms, branch ×1 4ms, symbolic-ref ×1 1ms |
| reword HEAD | 728 | 365 | commit ×1 181ms, show ×2 70ms, log ×2 (streams into the view) |
| reword commit 3 below | 1267 | 1101 | rebase ×2 630ms, commit ×1 144ms, show ×2 67ms, log ×1 18ms |
| drop commit 3 below | 911 | 727 | rebase ×1 503ms, show ×2 91ms, log ×1 17ms |
| fixup commit into the one below | 1088 | 740 | rebase ×1 557ms, show ×2 55ms, log ×1 28ms |
| squash commit into the one below | 1087 | 907 | rebase ×1 671ms, show ×2 83ms, log ×2 (streams into the view) |
| move commit down | 909 | 727 | rebase ×1 489ms, log ×1 27ms, show ×1 20ms |
| revert a commit | 546 | 365 | revert ×1 108ms, show ×2 85ms, log ×1 29ms |
| cherry-pick a commit | 555 | 364 | cherry-pick ×1 128ms, show ×2 63ms, log ×1 35ms |
| reset to a commit (mixed) | 545 | 195 | show ×2 60ms, log ×2 (streams into the view) |
| create a tag | 374 | 188 | show ×2 72ms, log ×1 18ms, show-ref ×1 2ms |
| undo a commit | 368 | 366 | diff ×2 69ms, log ×2 (streams into the view) |

The actions the daemon already performs (commit, amend, stage, switch, pull,
move a patch out of a commit) are in `scripts/lazygit_e2e.py`.

## What is left, largest first

1. **Rewriting older commits: reword, drop, fixup, squash, move.** Each is an
   interactive rebase costing 430 to 670 ms of git here, and it grows with the
   distance from HEAD because git checks out every commit on the way. The
   engine already rewrites history on trees alone for "amend older" and "move
   patch out" (`replay` in `ops.rs`); these five are the same operation with a
   different first step. This is the largest gap and the closest to existing
   code.
2. **Stash: push, apply, pop.** 380 to 445 ms of git per action. Nothing of it
   is in the engine yet: a stash is two or three commits plus a reset of the
   worktree, and applying one is a three-way merge of trees into worktree and
   index.
3. **Rebase onto a branch and merge a branch.** 425 ms and 182 ms. When
   nothing conflicts, the rebase is again a replay of commits onto another
   base, and the merge is either a fast-forward (the code the pull uses) or a
   tree merge plus one commit. Conflicts have to stay git's.
4. **Reword HEAD.** 181 ms for `git commit --amend` with a new message. The
   engine's amend keeps the message; taking a new one is a small addition.
5. **Check out a commit** (detached HEAD), 116 ms. The branch switch does
   everything needed except writing a commit id into HEAD.
6. **Revert and cherry-pick.** 108 and 128 ms: one tree merge and one commit
   each, when they apply cleanly.
7. **What the main view shows for the selection**: `git diff`, `git show`,
   `git stash show`, `git log --graph`. 10 to 30 ms each, but run on every
   move of the cursor, so they are the most frequent git processes left.
   Answering them means producing git's patch and graph output byte for byte,
   colours and pager included. Much work for little time per call.
8. **After every action**, lazygit 0.68 lets one `git log` run on for the
   commits beyond the first 300 (the daemon serves the first page). It does
   not hold up the display.

Fetch and push are the network's (see the README).

## Not measured

Submodules, bisect, creating and removing worktrees, remotes, filtering the
log by path or author, blame, the diffing mode, custom patch actions other
than "move out into index", and anything that stops for a conflict.
