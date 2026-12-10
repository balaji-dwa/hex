import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { evaluateInstallGuard } from "./check-install-clean.mjs";
import { landBranchOnTrain } from "./train-land.mjs";

function git(cwd, args) {
  return execFileSync("git", args, { cwd, encoding: "utf8" }).trim();
}

function makeFixture() {
  const root = mkdtempSync(join(tmpdir(), "hex-merge-train-test-"));
  const remote = join(root, "origin.git");
  const repo = join(root, "repo");
  git(root, ["init", "--bare", "--initial-branch=dev", remote]);
  git(root, ["clone", remote, repo]);
  git(repo, ["config", "user.email", "test@example.com"]);
  git(repo, ["config", "user.name", "Test"]);
  writeFileSync(join(repo, "a.txt"), "base-a\n");
  writeFileSync(join(repo, "b.txt"), "base-b\n");
  git(repo, ["add", "."]);
  git(repo, ["commit", "-m", "base"]);
  git(repo, ["push", "-u", "origin", "dev"]);
  return { root, remote, repo };
}

test("install guard blocks unmerged stale branches and passes on clean origin/dev", () => {
  const { root, repo } = makeFixture();
  try {
    // Simulate a feature branch forked before another fix landed on origin/dev.
    git(repo, ["switch", "-c", "feature/stale"]);
    writeFileSync(join(repo, "b.txt"), "telemetry\n");
    git(repo, ["commit", "-am", "telemetry"]);

    git(repo, ["switch", "dev"]);
    writeFileSync(join(repo, "a.txt"), "option-fix\n");
    git(repo, ["commit", "-am", "option-fix"]);
    git(repo, ["push", "origin", "dev"]);

    const cleanDev = evaluateInstallGuard({ cwd: repo, env: {} });
    assert.equal(cleanDev.ok, true);
    assert.equal(cleanDev.reason, "clean_origin_dev");

    // Switching to the stale feature branch must fail the install guard.
    git(repo, ["switch", "feature/stale"]);
    const stale = evaluateInstallGuard({ cwd: repo, env: {} });
    assert.equal(stale.ok, false);
    assert.equal(stale.code, "not_on_origin_dev");
    assert.match(stale.message, /Repo Merger Hex/);
    assert.equal(stale.details.ahead, 1);
    assert.equal(stale.details.behind, 1);

    // Dirty working tree on origin/dev must also fail.
    git(repo, ["switch", "dev"]);
    writeFileSync(join(repo, "untracked.txt"), "dirty\n");
    const dirty = evaluateInstallGuard({ cwd: repo, env: {} });
    assert.equal(dirty.ok, false);
    assert.equal(dirty.code, "dirty_working_tree");

    // Emergency override bypasses explicitly.
    const override = evaluateInstallGuard({ cwd: repo, env: { HEX_ALLOW_UNMERGED_INSTALL: "1" } });
    assert.equal(override.ok, true);
    assert.equal(override.reason, "override");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("train-land merges independent branches cleanly, rejects conflicts, and reports overlaps", () => {
  const { root, repo } = makeFixture();
  try {
    git(repo, ["switch", "-c", "feat/one"]);
    writeFileSync(join(repo, "a.txt"), "from-one\n");
    git(repo, ["commit", "-am", "one"]);

    git(repo, ["switch", "dev"]);
    git(repo, ["switch", "-c", "feat/two"]);
    writeFileSync(join(repo, "b.txt"), "from-two\n");
    git(repo, ["commit", "-am", "two"]);

    // Add a conflicting branch touching a.txt in its own worktree.
    const conflictWt = join(root, "wt-conflict");
    git(repo, ["worktree", "add", "-b", "feat/conflict", conflictWt, "dev"]);
    writeFileSync(join(conflictWt, "a.txt"), "conflicting\n");
    git(conflictWt, ["commit", "-am", "conflict"]);

    git(repo, ["switch", "dev"]);

    const first = landBranchOnTrain({
      repoRoot: repo,
      featureBranch: "feat/one",
      requestedVerify: "none",
    });
    assert.equal(first.ok, true);
    assert.deepEqual(first.changedFiles, ["a.txt"]);
    assert.equal(first.overlappingWorktrees.length, 1);
    assert.equal(first.overlappingWorktrees[0].branch, "feat/conflict");

    const second = landBranchOnTrain({
      repoRoot: repo,
      featureBranch: "feat/two",
      requestedVerify: "none",
    });
    assert.equal(second.ok, true);
    assert.deepEqual(second.changedFiles, ["b.txt"]);

    // Both changes exist together on train.
    assert.equal(git(repo, ["show", "train:a.txt"]), "from-one");
    assert.equal(git(repo, ["show", "train:b.txt"]), "from-two");

    // Conflicting branch must fail without advancing train.
    const beforeConflict = git(repo, ["rev-parse", "train"]);
    const third = landBranchOnTrain({
      repoRoot: repo,
      featureBranch: "feat/conflict",
      requestedVerify: "none",
    });
    assert.equal(third.ok, false);
    assert.equal(third.phase, "conflict");
    assert.deepEqual(third.conflicts, ["a.txt"]);
    assert.equal(git(repo, ["rev-parse", "train"]), beforeConflict);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
