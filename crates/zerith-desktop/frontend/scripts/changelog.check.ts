// node scripts/changelog.check.ts — the notes of a version, per language.
import assert from "node:assert";
import fs from "node:fs";
import { noteGroups, versionNotes } from "../src/lib/changelog.ts";

const log = fs.readFileSync(new URL("../../../../CHANGELOG.md", import.meta.url), "utf8");
const version = JSON.parse(fs.readFileSync(new URL("../package.json", import.meta.url), "utf8")).version;
const notes = versionNotes(log, version);
const pt = noteGroups(notes, true);
const en = noteGroups(notes, false);
assert.ok(pt.length > 0, `CHANGELOG.md has no Portuguese notes for ${version}`);
assert.deepEqual(pt.map((g) => g.items.length), en.map((g) => g.items.length), "both languages carry the same points");
assert.ok(!notes.includes("\n## "), "one version only");
assert.equal(versionNotes(log, "0.0.0"), "");
assert.deepEqual(noteGroups("- feat: x (abc)", true), [], "old releases listed commits");
console.log("changelog ok");
