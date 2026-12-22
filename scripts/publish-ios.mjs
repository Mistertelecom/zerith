#!/usr/bin/env node
// Attaches an IPA to a release and points apps/ios/source.json at it.
//
//   node scripts/publish-ios.mjs <zerith-vX.Y.Z> <path/to.ipa> "<o que mudou>"
//
// Version and build come from apps/ios/project.yml. Commit source.json after.

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SOURCE = path.join(ROOT, "apps/ios/source.json");

const [tag, ipa, description] = process.argv.slice(2);
if (!/^zerith-v\d+\.\d+\.\d+$/.test(tag ?? "") || !ipa?.endsWith(".ipa") || !description) {
  console.error('usage: node scripts/publish-ios.mjs <zerith-vX.Y.Z> <file.ipa> "<o que mudou>"');
  process.exit(1);
}

const project = fs.readFileSync(path.join(ROOT, "apps/ios/project.yml"), "utf8");
const setting = (name) => {
  const found = project.match(new RegExp(`${name}: "([^"]+)"`));
  if (!found) throw new Error(`${name} not found in project.yml`);
  return found[1];
};
const version = setting("MARKETING_VERSION");
const buildVersion = setting("CURRENT_PROJECT_VERSION");

const raw = fs.readFileSync(SOURCE, "utf8");
const data = JSON.parse(raw);
const app = data.apps.find((a) => a.bundleIdentifier === "com.zerith.mobile");
if (app.versions.some((v) => v.buildVersion === buildVersion)) {
  console.error(`build ${buildVersion} is already in source.json: bump apps/ios/project.yml`);
  process.exit(1);
}

const size = fs.statSync(ipa).size;
const repo = data.website.replace(/\/$/, "");
const downloadURL = `${repo}/releases/download/${tag}/${path.basename(ipa)}`;
const date = new Date().toISOString().slice(0, 10);

execFileSync("gh", ["release", "upload", tag, ipa], { cwd: ROOT, stdio: "inherit" });

Object.assign(app, { version, versionDate: date, versionDescription: description, downloadURL, size });
app.versions.unshift({
  version,
  buildVersion,
  date,
  localizedDescription: description,
  downloadURL,
  size,
  minOSVersion: app.versions[0]?.minOSVersion ?? "16.0",
});
const newline = raw.includes("\r\n") ? "\r\n" : "\n";
fs.writeFileSync(SOURCE, `${JSON.stringify(data, null, 2)}\n`.replace(/\n/g, newline));
console.log(`source.json -> ${version} (build ${buildVersion}), ${size} bytes`);
