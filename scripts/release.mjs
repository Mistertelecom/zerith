#!/usr/bin/env node
// Unified release helper for Zerith.
// Uses only Node.js built-in modules.
//
// Commands:
//   node scripts/release.mjs --check
//   node scripts/release.mjs --notes <X.Y.Z>
//   node scripts/release.mjs <X.Y.Z> [--dry-run] [--no-tag] [--skip-checks]

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const VERSION_FILES = [
  {
    path: "Cargo.toml",
    read: (s) => {
      const m = s.match(/\[workspace\.package\]\r?\nversion = "([^"]+)"/);
      return m?.[1] ?? null;
    },
    write: (s, v) =>
      s.replace(
        /(\[workspace\.package\]\r?\nversion = ")([^"]+)(")/,
        `$1${v}$3`,
      ),
  },
  {
    path: "README.md",
    read: (s) => {
      const m = s.match(/Release v(\d+\.\d+\.\d+)/);
      return m?.[1] ?? null;
    },
    write: (s, v) =>
      s
        .replace(/Release v\d+\.\d+\.\d+/g, `Release v${v}`)
        .replace(/(version|release)-v\d+\.\d+\.\d+-/g, `$1-v${v}-`),
  },
  {
    path: "crates/zerith-desktop/frontend/package.json",
    read: (s) => JSON.parse(s).version ?? null,
    write: (s, v) => s.replace(/("version":\s*")([^"]+)(")/, `$1${v}$3`),
  },
  {
    path: "crates/zerith-desktop/tauri.conf.json",
    read: (s) => JSON.parse(s).version ?? null,
    write: (s, v) => s.replace(/("version":\s*")([^"]+)(")/, `$1${v}$3`),
  },
  {
    path: "plugins/zerith-dev/.claude-plugin/plugin.json",
    read: (s) => JSON.parse(s).version ?? null,
    write: (s, v) => s.replace(/("version":\s*")([^"]+)(")/, `$1${v}$3`),
  },
  {
    path: "plugins/zerith-infra/.claude-plugin/plugin.json",
    read: (s) => JSON.parse(s).version ?? null,
    write: (s, v) => s.replace(/("version":\s*")([^"]+)(")/, `$1${v}$3`),
  },
];

function cargoBin() {
  const home = process.env.HOME || process.env.USERPROFILE || "";
  const candidate = path.join(home, ".cargo", "bin", process.platform === "win32" ? "cargo.exe" : "cargo");
  if (home && fs.existsSync(candidate)) {
    return candidate;
  }
  return "cargo";
}

function run(cmd, args, opts = {}) {
  return execFileSync(cmd, args, {
    cwd: ROOT,
    encoding: "utf8",
    maxBuffer: opts.maxBuffer ?? 32 * 1024 * 1024,
    stdio: opts.capture ? ["ignore", "pipe", "pipe"] : "inherit",
  });
}

function workspaceCrates() {
  const toml = fs.readFileSync(path.join(ROOT, "Cargo.toml"), "utf8");
  const m = toml.match(/members = \[([\s\S]*?)\]/);
  if (!m) return [];
  return [...m[1].matchAll(/"crates\/([^"]+)"/g)].map((x) => x[1]);
}

function checkCargoLock(expectedVersion) {
  const lock = fs.readFileSync(path.join(ROOT, "Cargo.lock"), "utf8");
  const mismatches = [];
  for (const name of workspaceCrates()) {
    const re = new RegExp(`name = "${name}"\\r?\\nversion = "([^"]+)"`);
    const m = lock.match(re);
    if (!m) {
      mismatches.push(`${name}: missing in Cargo.lock`);
    } else if (m[1] !== expectedVersion) {
      mismatches.push(`${name}: ${m[1]} (expected ${expectedVersion})`);
    }
  }
  return mismatches;
}

function checkVersions() {
  const found = VERSION_FILES.map((entry) => {
    const raw = fs.readFileSync(path.join(ROOT, entry.path), "utf8");
    return { path: entry.path, version: entry.read(raw) };
  });
  const versions = new Set(found.map((f) => f.version));
  if (versions.size !== 1 || found.some((f) => !f.version)) {
    console.error("Version mismatch across manifest files:");
    for (const f of found) {
      console.error(`  ${f.path}: ${f.version}`);
    }
    process.exit(1);
  }
  const [ver] = versions;
  if (!/^\d+\.\d+\.\d+$/.test(ver)) {
    console.error(`Invalid version '${ver}' (expected X.Y.Z).`);
    process.exit(1);
  }
  const lockIssues = checkCargoLock(ver);
  if (lockIssues.length > 0) {
    console.error("Cargo.lock workspace version mismatch:");
    for (const issue of lockIssues) console.error(`  ${issue}`);
    process.exit(1);
  }
  return ver;
}

/** The notes of a version in CHANGELOG.md: the same points in Portuguese and
 * English. A version without them is not released. */
function releaseNotes(version) {
  const log = fs.readFileSync(path.join(ROOT, "CHANGELOG.md"), "utf8").replace(/\r\n/g, "\n");
  const part = log.split(/^## /m).find((p) => p.split("\n", 1)[0].trim() === version);
  const count = (lang) =>
    part
      ?.split(/^### /m)
      .find((p) => p.split("\n", 1)[0].trim() === lang)
      ?.match(/^- .+$/gm)?.length ?? 0;
  const [pt, en] = [count("Português"), count("English")];
  if (!pt || pt !== en) {
    console.error(
      `CHANGELOG.md: "## ${version}" needs the same points under "### Português" (${pt}) and "### English" (${en}).`,
    );
    process.exit(1);
  }
  return part.slice(part.indexOf("\n") + 1).trim();
}

function cmdCheck() {
  const ver = checkVersions();
  releaseNotes(ver);
  run(cargoBin(), ["fmt", "--all", "--check"]);
  console.log(`OK: all manifests, Cargo.lock, and rustfmt match v${ver}.`);
}

function ensureCleanTree() {
  const status = run("git", ["status", "--porcelain"], { capture: true });
  const dirty = status
    .split(/\r?\n/)
    .filter(Boolean)
    .filter((line) => !line.endsWith(" .claude/") && !line.endsWith(" .claude"));
  if (dirty.length > 0) {
    console.error("Working tree has uncommitted changes:");
    for (const line of dirty) console.error(`  ${line}`);
    process.exit(1);
  }
}

function cmdRelease(version, flags) {
  if (!/^\d+\.\d+\.\d+$/.test(version)) {
    console.error(`Invalid version '${version}' (expected X.Y.Z).`);
    process.exit(1);
  }
  const tag = `zerith-v${version}`;
  if (!flags.dryRun) {
    ensureCleanTree();
  }
  releaseNotes(version);
  const existingTag = run("git", ["tag", "--list", tag], { capture: true }).trim();
  if (existingTag && !flags.noTag) {
    console.error(`Tag '${tag}' already exists locally.`);
    process.exit(1);
  }

  console.log(`${flags.dryRun ? "[dry-run] " : ""}Preparing release ${tag}...`);
  for (const entry of VERSION_FILES) {
    const abs = path.join(ROOT, entry.path);
    const before = fs.readFileSync(abs, "utf8");
    const after = entry.write(before, version);
    if (entry.read(after) !== version) {
      console.error(`Failed to update version in ${entry.path}`);
      process.exit(1);
    }
    if (!flags.dryRun) {
      fs.writeFileSync(abs, after, "utf8");
    }
    console.log(`  updated ${entry.path} -> ${version}`);
  }

  if (flags.dryRun) {
    console.log("[dry-run] Would sync Cargo.lock, run checks, commit, and tag.");
    return;
  }

  run(cargoBin(), ["update", "--workspace"], { capture: true });
  checkVersions();

  if (!flags.skipChecks) {
    run(cargoBin(), ["fmt", "--all", "--check"]);
    run(cargoBin(), ["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"]);
  }

  const files = [...VERSION_FILES.map((f) => f.path), "Cargo.lock"];
  run("git", ["add", ...files]);
  run("git", ["commit", "-m", `chore(release): bump version to v${version}`]);
  if (!flags.noTag) {
    run("git", ["tag", "-a", tag, "-m", `Zerith v${version}`]);
  }

  console.log(`\nRelease ${tag} ready locally. Next steps:`);
  console.log(`  git push origin main ${tag}`);
  console.log(
    `  & "C:\\Users\\Joao\\bin\\gh.exe" release edit ${tag} -R Mistertelecom/zerith --draft=false --latest`,
  );
}

const args = process.argv.slice(2);
if (args.length === 0 || args.includes("-h") || args.includes("--help")) {
  console.log("Usage:");
  console.log("  node scripts/release.mjs --check");
  console.log("  node scripts/release.mjs --notes <X.Y.Z>");
  console.log("  node scripts/release.mjs <X.Y.Z> [--dry-run] [--no-tag] [--skip-checks]");
  process.exit(0);
}

if (args.includes("--check")) {
  cmdCheck();
} else if (args[0] === "--notes") {
  console.log(releaseNotes(args[1] ?? ""));
} else {
  const version = args.find((a) => !a.startsWith("-"));
  if (!version) {
    console.error("Missing version argument <X.Y.Z>.");
    process.exit(1);
  }
  cmdRelease(version, {
    dryRun: args.includes("--dry-run"),
    noTag: args.includes("--no-tag"),
    skipChecks: args.includes("--skip-checks"),
  });
}
