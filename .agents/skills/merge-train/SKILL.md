---
name: merge-train
description: "Single-repo local merge train for the single pinned Repo Merger Hex thread coordinating parallel T3 Code feature threads, upstream anomalyco/hex syncs, team releases, and local macOS installs via scripts/train-land.mjs and scripts/check-install-clean.mjs."
---

# Merge train (slippy-hex)

## Remotes and ownership

- `origin` is `balaji-dwa/hex` (the personal/team fork; default branch `dev`).
- `upstream` is `anomalyco/hex` (canonical upstream; read-only).
- Never open PRs against or push to `upstream`. Always pass `repository: "balaji-dwa/hex"` (or `--repo balaji-dwa/hex`) because T3 Code's default repo binding for this checkout points at `upstream`.
- Use one pinned **Repo Merger Hex** thread in the primary checkout (`/Users/aakashdwa/Documents/ChatGPT/slippy-hex`). It is the sole owner of `train`, `origin/dev`, local `/Applications/Hex Local.app` installs, and team releases.

## Prepare

1. Confirm `git status -sb` is clean on `dev`.
2. Fetch `origin dev`: `git fetch origin dev`.
3. Create local `train` at `origin/dev` if absent. Fast-forward an existing `train` to `origin/dev` only when `git merge-base --is-ancestor train origin/dev` succeeds (`git update-ref refs/heads/train origin/dev`).
4. Keep `train` out of every working tree so `scripts/train-land.mjs` can update its ref atomically.

## Launch

When the user asks for a feature thread, call `t3_thread_launch` with:

```json
{
  "workspaceStrategy": {
    "type": "worktree",
    "baseRef": "train",
    "startFromOrigin": false
  }
}
```

Record its branch and worktree path via `t3_thread_read`.

By default (unless the user explicitly says to skip sharpen), start every launched thread's `message` with:

> Read `/Users/aakashdwa/.gemini/config/plugins/pstack/skills/sharpen/SKILL.md` and
> apply it to the task below. Reply with the four sharpen items and the rewritten
> prompt, then wait for the user before editing code.

Always include this rule in every brief:

> Feature threads never push to `dev`, merge to `dev`, run `scripts/install-personal-macos.sh`,
> or run `scripts/team-release/release.sh`. Report the branch, commit SHA, and verification
> results to **Repo Merger Hex** when ready to land.

## Land

Run `node scripts/train-land.mjs <branch> --json` one ready branch at a time (use `--verify full` before shipping major or upstream-sync changes; default `--verify fast` runs fmt, code-shape, nix pins, clippy `-D warnings`, and app-identity checks while reusing `<repoRoot>/target`).

- **Local-first gate for HUD and keybinding changes:** Before landing or shipping any PR that changes HUD chrome, window focus, or macOS keybindings (for example `⌘W`, `Option+Fn`, or AppKit menus), confirm the change was built and interactively tested locally in `Hex Local.app` with rendered `--snap` PNGs shown inline for visual changes, since Rust unit tests cannot observe macOS AppKit menu interception or real window focus stealing.

- On `ok: true`:
  - Settle the finished feature thread with `t3_thread_organize(action: "settle")` once shipped to `origin/dev` (or immediately if the user only asked to land onto `train`).
  - Match `overlappingWorktrees` to active threads by worktree path, then use `t3_thread_send` to share the new `train` commit and each thread's exact `overlappingFiles`.
- On a conflict or verification failure:
  - `train` stays untouched.
  - Send the owning thread the exact `conflicts` or `verifyOutputTail` via `t3_thread_send` so it can rebase/merge onto `train` and fix the failure.

## Upstream sync (called by the daily sync routine or on demand)

1. Fetch `origin dev` and `upstream dev`.
2. If `upstream/dev` is not yet an ancestor of `train` (or `origin/dev`):
   - Create a temporary branch `codex/upstream-sync-<timestamp>` from `train` in a disposable worktree, merge the exact fetched `upstream/dev` SHA preserving all fork changes (Planner, Team sign-in, Slippy, merge-train scripts, and team release tooling), regenerate `site/src/labs.json` if needed (`HEX_UPDATE_LABS_JSON=1 scripts/check labs::web`), and keep upstream Linux golden PNGs when macOS cannot render Linux goldens.
   - Run full checks (`scripts/check`, `scripts/test-app-identity.sh`, `node --test scripts/test-merge-train.mjs`, `python3 -m unittest discover -s scripts/team-release -p 'test_*.py'`, `node --test packaging/team-release-worker/worker.test.mjs`, `git diff --check`).
   - Land the tested sync branch onto `train` via `node scripts/train-land.mjs <sync-branch> --verify none --json` (already verified) and clean up the disposable worktree.
   - If a conflict or check failure remains genuinely unresolvable, push the review branch to `origin`, open a fork PR in `balaji-dwa/hex` with exact logs, leave `train`, `origin/dev`, and the live app untouched, and notify the user.

## Ship and install

When asked to ship (or after landing a sync/batch):

1. Push `train` to `origin/dev`:
   - Preferred path: push `train` (`git push origin train:refs/heads/train-<shortsha>`), open a fork PR in `balaji-dwa/hex` to `dev` recording the landed commits and checks, and fast-forward `origin/dev` (`git push origin train:refs/heads/dev`), which marks the fork PR merged while preserving commit history.
   - Fallback when GitHub returns 5xx on PR creation: push the already-verified `train` tip directly with a fast-forward push `git push origin train:refs/heads/dev` (never `--force`).
2. Fetch `origin dev` and fast-forward the clean primary checkout's `dev`: `git switch dev && git pull --ff-only origin dev`. Keep `train` synced to `origin/dev` (`git update-ref refs/heads/train origin/dev`).
3. **Team release (when requested or during daily sync):** follow `.agents/skills/release-hex/SKILL.md` steps 2–3 (`scripts/team-release/release.sh` automatically enforces `scripts/check-install-clean.mjs` so only clean `origin/dev` can publish).
4. **Local macOS install:** check whether `/Applications/Hex Local.app` already matches `git rev-parse --short=12 HEAD`. If behind, run:
   ```sh
   HEX_TEAM_ID="$(bash -c 'source ~/.config/hex/team-release.env && printf %s "$HEX_TEAM_ID"')" \
     scripts/install-personal-macos.sh
   ```
   `scripts/install-personal-macos.sh` runs `node scripts/check-install-clean.mjs` before building, blocking any unmerged or stale branch from overwriting `/Applications/Hex Local.app`.
5. Run post-install verification (`/Users/aakashdwa/.codex/skills/hex-post-update/SKILL.md`): confirm live PID runs `/Applications/Hex Local.app/Contents/MacOS/hex` with matching SHA-256 and commit, verify `status --json`, settings, and history, and repeat after a normal relaunch.
