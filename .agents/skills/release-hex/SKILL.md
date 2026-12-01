---
name: release-hex
description: Sync this Hex fork with upstream anomalyco/hex dev (if new commits exist), verify, build and notarize Slippy Hex on macOS, publish to the team release feed, and handle rollback.
---

# Release Slippy Hex to the Team

Work in `/Users/aakashdwa/Documents/ChatGPT/slippy-hex` on this Apple Silicon Mac.
Never hardcode private hostnames, bucket names, account IDs, or credentials in git.
Runtime release config lives outside the repo in `~/.config/hex/team-release.env`;
secrets live in macOS Keychain (`hex-notary` for Apple notarization), `~/.aws/credentials`
(profile `hex-r2`), and 1Password (`slippy-production` vault).

## 1. Sync with upstream (when running scheduled or syncing)

1. Confirm `origin` is `balaji-dwa/hex` and `upstream` is `anomalyco/hex`.
   Leave user edits intact; if the primary checkout is dirty or an unresolved
   upstream-sync PR is open, stop and report the blocker instead of resetting or stashing.
2. Acquire an exclusive lock with `mkdir .git/hex-release.lock` (remove only your own lock
   on exit; report an existing lock and stop).
3. Fetch `origin dev` and `upstream dev`.
4. If `upstream/dev` is not yet an ancestor of `origin/dev`:
   - Create a temporary worktree on a new branch `codex/upstream-sync-<timestamp>` from `origin/dev`.
   - Merge the fetched `upstream/dev` SHA without force-pushing or dropping fork changes
     (Planner, Team sign-in, Slippy, and team release tooling).
   - If the merge hits conflicts or post-merge compile, lint, code-shape, or test failures,
     work through and resolve them cleanly in the temporary worktree. Regenerate
     `site/src/labs.json` if needed (`HEX_UPDATE_LABS_JSON=1 scripts/check labs::web`), and
     keep upstream Linux golden PNGs when running on macOS where Linux goldens cannot render.
   - Run `scripts/check`, `scripts/test-app-identity.sh`, `python3 -m unittest discover -s scripts/team-release -p 'test_*.py'`,
     `node --test packaging/team-release-worker/worker.test.mjs`, and `git diff --check`.
   - Only if a conflict or check failure remains genuinely unresolvable after working through it:
     push the review branch (or fetched `upstream/dev` if aborted), open a fork PR with the
     conflicting files or failing command output, leave `dev` and the live team feed untouched,
     and report the blocker.
   - On pass: push the tested candidate, open a fork PR recording the SHAs and checks,
     fast-forward `origin/dev` to the exact tested commit, then fast-forward local `dev`, and
     clean up the temporary worktree and sync branch.

## 2. Decide whether a new team release is needed

Compare `git rev-parse HEAD` on clean `dev` against the latest published commit in
`<HEX_RELEASE_ORIGIN>/hex/files/dev-notes.json` (first entry of `builds[0].commit`).
The release host is protected by Cloudflare Zero Trust; source `~/.config/hex/team-release.env`
and pass `-H "CF-Access-Client-Id: $HEX_RELEASE_CF_ACCESS_CLIENT_ID"` and
`-H "CF-Access-Client-Secret: $HEX_RELEASE_CF_ACCESS_CLIENT_SECRET"` when fetching
`dev-notes.json`.
- If `HEAD` matches the already-published commit (and this is a scheduled check), report
  that the team feed is already up to date and exit without rebuilding.
- If `HEAD` is newer (either from a fresh upstream merge or your own new commits on `dev`),
  proceed to publish.

## 3. Build, sign, notarize, and publish

Run from a clean `dev` checkout:

```sh
scripts/team-release/release.sh
```

What this script does automatically:
- Loads `~/.config/hex/team-release.env` (`HEX_TEAM_ID`, `HEX_APP_NAME="Slippy Hex"`,
  `HEX_NOTARY_PROFILE`, `HEX_RELEASE_ORIGIN`, `HEX_R2_BUCKET`, `HEX_R2_ENDPOINT`,
  `HEX_R2_AWS_PROFILE`).
- Runs `scripts/test-app-identity.sh` and `scripts/check updater:: dev_build:: labs:: app_paths::`.
- Builds `Slippy Hex.app` with `HEX_BUILD_CHANNEL=dev`, `HEX_UPDATE_TEAM_ID=$HEX_TEAM_ID`,
  and compile-time release origin/notes URLs.
- Validates the bundle with `scripts/validate-app.sh`.
- Notarizes and staples `Slippy Hex.app` and `Hex.dmg` via `scripts/notarize-app.sh`,
  packs the stapled `Slippy Hex.app` into `Hex.zip`, and verifies `codesign -R` and `spctl`.
- Uploads immutable `hex/files/<sha256>/Hex.zip` and `Hex.dmg` to R2, verifies remote byte
  sizes over HTTPS, uploads `dev-notes.json`, and updates `hex/desktop/dev.json` last.
- Verifies live `GET /hex/desktop/dev.json` and `HEAD /download` redirect.
- Archives each published manifest under `~/.local/share/hex-team-releases/history/<version>.json`.

## 4. Update the local personal app (`/Applications/Hex Local.app`)

After syncing `dev` and publishing (or whenever `/Applications/Hex Local.app` is behind
clean `dev` `HEAD`), update the local personal macOS app on this Mac:

```sh
HEX_TEAM_ID="$(bash -c 'source ~/.config/hex/team-release.env && printf %s "$HEX_TEAM_ID"')" \
  scripts/install-personal-macos.sh
```

What to verify after install:
- Check whether `/Applications/Hex Local.app` already matches `git rev-parse --short=12 HEAD`
  before rebuilding an identical commit.
- Confirm the live API PID runs `/Applications/Hex Local.app/Contents/MacOS/hex` with the
  newly installed binary's hash and commit, and repeat after a normal quit and relaunch.
- Confirm `"/Applications/Hex Local.app/Contents/MacOS/hex" status --json` reports healthy
  running state and readable settings/history.
- If an active recording refuses quit, leave the running app intact and report that cleanly
  rather than force-killing it.

## 5. Dry run (local check without publishing)

```sh
scripts/team-release/release.sh --dry-run --skip-notarize --allow-dirty
```

(`--skip-notarize` is rejected unless `--dry-run` is set so unnotarized builds can never be published.)

## 6. Roll back a bad release

Hex's updater follows whatever release is current in `dev.json` without comparing versions.
To roll every teammate back to a previous release in seconds:

```sh
scripts/team-release/release.sh --rollback ~/.local/share/hex-team-releases/history/<version>.json
```

This verifies the previous `Hex.zip` and `Hex.dmg` are still present on the release host,
bumps `sequence`, and repoints `dev.json` and `/download` back to that release.

## 7. First-time teammate install

Send teammates the single permanent download URL: `<HEX_RELEASE_ORIGIN>/download`.
They open `Hex.dmg`, drag `Slippy Hex.app` into `/Applications`, and launch it.
Subsequent updates download automatically in the background and install on Restart to update.
