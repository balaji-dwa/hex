#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import {
  closeSync, existsSync, fstatSync, mkdtempSync, openSync, readSync, realpathSync, rmSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

const modes = ["fast", "full", "none"];
const usage =
  "Usage: node scripts/train-land.mjs <feature-branch> [--target <branch=train>] "
  + "[--base <ref=origin/dev>] [--verify fast|full|none] [--json]";

function run(cwd, command, args, env = process.env) {
  return spawnSync(command, args, { cwd, env, encoding: "utf8", maxBuffer: 16 * 1024 * 1024 });
}

function commandOutput(result) {
  return [result.stdout, result.stderr, result.error?.message].filter(Boolean).join("\n").trim();
}

function git(cwd, args, allowedStatus = [0]) {
  const result = run(cwd, "git", args);
  if (result.error || !allowedStatus.includes(result.status)) {
    throw new Error(`git ${args[0]} failed: ${commandOutput(result) || result.signal || result.status}`);
  }
  return result.stdout;
}

function commitSha(cwd, ref) {
  return git(cwd, ["rev-parse", "--verify", "--quiet", "--end-of-options", `${ref}^{commit}`], [0, 1]).trim();
}

function nulList(output) {
  return output.split("\0").filter(Boolean);
}

function worktrees(repoRoot) {
  return git(repoRoot, ["worktree", "list", "--porcelain", "-z"])
    .split("\0\0")
    .filter(Boolean)
    .map((record) => {
      const [worktree, ...fields] = nulList(record);
      const branch = fields.find((field) => field.startsWith("branch refs/heads/"));
      const head = fields.find((field) => field.startsWith("HEAD "))?.slice("HEAD ".length);
      return {
        path: worktree.slice("worktree ".length),
        branch: branch?.slice("branch refs/heads/".length) ?? null,
        head,
      };
    });
}

export function findOverlappingWorktrees(repoRoot, changedFiles, excludePaths = [], targetRef = "refs/heads/train") {
  if (changedFiles.length === 0) return [];
  const excluded = new Set([repoRoot, ...excludePaths].filter(existsSync).map((path) => realpathSync(path)));
  return worktrees(repoRoot).flatMap(({ path, branch, head }) => {
    if (!existsSync(path) || excluded.has(realpathSync(path))) return [];
    const status = git(path, ["--no-optional-locks", "status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all"]);
    const files = new Set(nulList(status).map((entry) => entry.slice(3)));
    const mergeBase = head && !/^0+$/.test(head) && git(path, ["merge-base", targetRef, head], [0, 1]).trim();
    if (mergeBase) {
      for (const file of nulList(git(path, ["diff", "--name-only", "--no-renames", "-z", mergeBase, head]))) {
        files.add(file);
      }
    }
    const overlappingFiles = changedFiles.filter((file) => files.has(file));
    return overlappingFiles.length ? [{ path, branch, overlappingFiles }] : [];
  });
}

function initialBase(repoRoot, base) {
  const hasOrigin = git(repoRoot, ["remote"]).split("\n").includes("origin");
  if (base.startsWith("origin/") && hasOrigin) {
    git(repoRoot, ["fetch", "--no-tags", "origin", `+refs/heads/${base.slice("origin/".length)}:refs/remotes/${base}`]);
  }
  const sha = commitSha(repoRoot, base);
  if (sha || hasOrigin || base !== "origin/dev") return sha;
  return commitSha(repoRoot, "refs/heads/dev");
}

function assertTargetDetached(repoRoot, target) {
  const checkout = worktrees(repoRoot).find(({ branch }) => branch === target);
  if (checkout) {
    throw new Error(`Target branch ${target} is checked out at ${checkout.path}. Detach it before landing.`);
  }
}

function verify(cwd, mode, cargoTargetDir) {
  const env = {
    ...process.env,
    HEX_NO_AUDIO: "1",
    ...(cargoTargetDir ? { CARGO_TARGET_DIR: cargoTargetDir } : {}),
  };
  const script =
    mode === "full"
      ? "scripts/check && scripts/test-app-identity.sh"
      : [
          "cargo fmt --all --check",
          "python3 scripts/code-shape.py --check",
          "python3 scripts/test-check-nix-git-pins.py",
          "python3 scripts/check-nix-git-pins.py",
          "cargo clippy --locked --bin hex -- -D warnings",
          "scripts/test-app-identity.sh",
        ].join(" && ");
  const log = openSync(join(cwd, "..", "verify.log"), "w+");
  try {
    const result = spawnSync("bash", ["-euo", "pipefail", "-c", script], {
      cwd,
      env,
      stdio: ["ignore", log, log],
    });
    if (result.status === 0 && !result.error) return { ok: true, output: "" };
    const size = fstatSync(log).size;
    const tail = Buffer.alloc(Math.min(size, 8192));
    readSync(log, tail, 0, tail.length, size - tail.length);
    return {
      ok: false,
      output: [tail.toString("utf8"), result.error?.message, result.signal].filter(Boolean).join("\n"),
    };
  } finally {
    closeSync(log);
  }
}

export function landBranchOnTrain({
  repoRoot = process.cwd(),
  featureBranch,
  target = "train",
  base = "origin/dev",
  requestedVerify = "fast",
  runVerify = verify,
}) {
  const context = { target, featureBranch };
  const targetRef = `refs/heads/${target}`;
  const featureRef = `refs/heads/${featureBranch}`;
  try {
    repoRoot = git(repoRoot, ["rev-parse", "--show-toplevel"]).replace(/\n$/, "");
    if (featureBranch === target) throw new Error("The feature branch and target must differ.");
    if (!modes.includes(requestedVerify)) throw new Error(`Unknown verification mode: ${requestedVerify}`);
    git(repoRoot, ["check-ref-format", targetRef]);
    git(repoRoot, ["check-ref-format", featureRef]);
    const featureSha = commitSha(repoRoot, featureRef);
    if (!featureSha) throw new Error(`Unknown feature branch: ${featureBranch}`);
    const oldTargetSha = commitSha(repoRoot, targetRef);
    const baseSha = oldTargetSha || initialBase(repoRoot, base);
    if (!baseSha) throw new Error(`Unknown base ref: ${base}`);
    if (oldTargetSha && !git(repoRoot, ["rev-list", "-1", `${oldTargetSha}..${featureSha}`]).trim()) {
      return {
        ok: true,
        ...context,
        baseSha,
        commit: baseSha,
        alreadyLanded: true,
        verifyMode: "none",
        changedFiles: [],
        overlappingWorktrees: [],
      };
    }
    assertTargetDetached(repoRoot, target);
    const scratch = mkdtempSync(join(realpathSync(tmpdir()), "hex-train-"));
    const checkout = join(scratch, "checkout");
    let landed;
    try {
      git(repoRoot, ["worktree", "add", "--detach", checkout, baseSha]);
      const existing = worktrees(repoRoot);
      const primaryTarget = join(existing[0].path, "target");
      const cargoTargetDir = process.env.CARGO_TARGET_DIR || (existsSync(primaryTarget) ? primaryTarget : undefined);
      const merge = run(checkout, "git", [
        "-c", "rerere.enabled=false", "merge", "--no-ff", "--no-edit", "-m", `Merge branch '${featureBranch}'`, featureSha,
      ]);
      if (merge.status !== 0 || merge.error) {
        const conflicts = nulList(git(checkout, ["diff", "--name-only", "--diff-filter=U", "-z"]));
        return {
          ok: false,
          phase: "conflict",
          ...context,
          conflicts,
          message: commandOutput(merge) || "Git merge failed.",
        };
      }
      const commit = commitSha(checkout, "HEAD");
      const changedFiles = nulList(git(checkout, ["diff", "--name-only", "--no-renames", "-z", baseSha, commit]));
      if (requestedVerify !== "none") {
        let result;
        try {
          result = runVerify(checkout, requestedVerify, cargoTargetDir);
        } catch (error) {
          result = { ok: false, output: error instanceof Error ? error.message : String(error) };
        }
        if (!result.ok) {
          return {
            ok: false,
            phase: "verify",
            ...context,
            verifyMode: requestedVerify,
            message: `${requestedVerify} verification failed.`,
            verifyOutputTail: result.output.trimEnd().split("\n").slice(-24).join("\n").slice(-8192),
          };
        }
      }
      const excludePaths = existing.filter(({ branch }) => branch === featureBranch).map(({ path }) => path);
      const overlappingWorktrees = findOverlappingWorktrees(repoRoot, changedFiles, [...excludePaths, checkout], commit);
      landed = {
        ok: true,
        ...context,
        baseSha,
        commit,
        verifyMode: requestedVerify,
        changedFiles,
        overlappingWorktrees,
      };
    } finally {
      try {
        if (worktrees(repoRoot).some(({ path }) => path === checkout)) {
          git(repoRoot, ["worktree", "remove", "--force", checkout]);
        }
      } finally {
        rmSync(scratch, { recursive: true, force: true });
        git(repoRoot, ["worktree", "prune"]);
      }
    }
    try {
      assertTargetDetached(repoRoot, target);
      git(repoRoot, ["update-ref", "--no-deref", targetRef, landed.commit, oldTargetSha]);
    } catch (error) {
      return { ok: false, phase: "cas", ...context, message: error.message };
    }
    return landed;
  } catch (error) {
    return { ok: false, phase: "preflight", ...context, message: error.message };
  }
}

function main(args) {
  try {
    const { values, positionals } = parseArgs({
      args,
      allowPositionals: true,
      options: {
        target: { type: "string" },
        base: { type: "string" },
        verify: { type: "string" },
        json: { type: "boolean" },
      },
    });
    if (positionals.length !== 1) throw new Error("Provide exactly one feature branch.");
    const result = landBranchOnTrain({
      featureBranch: positionals[0],
      target: values.target,
      base: values.base,
      requestedVerify: values.verify,
    });
    if (values.json) console.log(JSON.stringify(result));
    else if (!result.ok) {
      console.error(`${result.phase}: ${result.message}`);
      if (result.verifyOutputTail) console.error(result.verifyOutputTail);
    } else {
      console.log(
        `${result.target} at ${result.commit}${result.alreadyLanded ? " (already landed)" : ` (${result.verifyMode})`}`,
      );
      for (const { path, overlappingFiles } of result.overlappingWorktrees) {
        console.log(`Overlap at ${path}: ${overlappingFiles.join(", ")}`);
      }
    }
    process.exitCode = result.ok ? 0 : 1;
  } catch (error) {
    console.error(`${error.message}\n${usage}`);
    process.exitCode = 2;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2));
}
