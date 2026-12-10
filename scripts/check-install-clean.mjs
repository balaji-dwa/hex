#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

const overrideEnv = "HEX_ALLOW_UNMERGED_INSTALL";
const devRef = "refs/remotes/origin/dev";
const remediation =
  "Land your branch through Repo Merger Hex (node scripts/train-land.mjs <branch>), "
  + "ship train to origin/dev, switch to a clean origin/dev checkout, and retry. "
  + `Emergency override: ${overrideEnv}=1 <command>`;

function git(args, cwd) {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
}

function gitFailure(code, command, error) {
  const detail = error?.stderr?.trim() || (error instanceof Error ? error.message : String(error));
  return {
    ok: false,
    code,
    message: `Cannot verify install checkout. ${command} failed: ${detail}\n${remediation}`,
    details: { command, error: detail },
  };
}

export function evaluateInstallGuard({
  cwd,
  env = process.env,
  skipFetch = false,
  runGit = git,
}) {
  if (env[overrideEnv] === "1") {
    return { ok: true, reason: "override", overrideEnv };
  }

  let command = "git status --porcelain";
  try {
    const status = runGit(
      ["status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none"],
      cwd,
    ).trimEnd();
    if (status) {
      return {
        ok: false,
        code: "dirty_working_tree",
        message: `Install/release requires a clean working tree. Commit or remove local changes.\n${remediation}`,
        details: { status },
      };
    }

    if (!skipFetch) {
      command = "git fetch origin dev";
      runGit(["fetch", "origin", "dev", "--quiet", `--refmap=+refs/heads/dev:${devRef}`], cwd);
    }

    command = "git rev-parse HEAD origin/dev";
    const [head, originDev] = runGit(["rev-parse", "HEAD", devRef], cwd).trim().split("\n");
    if (head === originDev) {
      return { ok: true, reason: "clean_origin_dev", head, originDev };
    }

    command = "git rev-list HEAD...origin/dev";
    const [ahead, behind] = runGit(["rev-list", "--left-right", "--count", `${head}...${originDev}`], cwd)
      .trim()
      .split(/\s+/)
      .map(Number);
    return {
      ok: false,
      code: "not_on_origin_dev",
      message:
        `Install/release requires HEAD (${head.slice(0, 12)}) to match origin/dev (${originDev.slice(0, 12)}). `
        + `This checkout is ${ahead} ahead and ${behind} behind origin/dev.\n${remediation}`,
      details: { head, originDev, ahead, behind },
    };
  } catch (error) {
    return gitFailure(
      command === "git fetch origin dev" ? "fetch_failed" : "git_error",
      command,
      error,
    );
  }
}

export function assertInstallClean(options = {}) {
  const result = evaluateInstallGuard({ cwd: process.cwd(), env: process.env, ...options });
  if (!result.ok) throw new Error(result.message);
  if (result.reason === "override") {
    console.warn(`WARNING: ${result.overrideEnv}=1 bypasses the origin/dev install guard.`);
  }
  return result;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const { values } = parseArgs({
      args: process.argv.slice(2),
      options: {
        cwd: { type: "string" },
        "skip-fetch": { type: "boolean", default: false },
        json: { type: "boolean", default: false },
      },
    });
    const result = evaluateInstallGuard({
      cwd: values.cwd || process.cwd(),
      env: process.env,
      skipFetch: values["skip-fetch"],
    });
    if (values.json) {
      console.log(JSON.stringify(result));
    } else if (!result.ok) {
      console.error(result.message);
    } else if (result.reason === "override") {
      console.warn(`WARNING: ${result.overrideEnv}=1 bypasses the origin/dev install guard.`);
    }
    if (!result.ok) process.exitCode = 1;
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 2;
  }
}
