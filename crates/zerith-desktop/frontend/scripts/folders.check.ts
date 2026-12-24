// Self-check for sidebar folders: node --experimental-strip-types scripts/folders.check.ts
import assert from "node:assert/strict";
import { addFolder, folderOf, moveTo, removeFolder, renameFolder, toggleFolder } from "../src/lib/folders.ts";

let f = addFolder([], "a", "  Clientes ", "s1");
f = addFolder(f, "b", "Casa");
assert.equal(addFolder(f, "c", "   "), f, "no name, no folder");
assert.deepEqual([f[0].name, f[0].sessions, folderOf(f, "s1")], ["Clientes", ["s1"], "a"]);
f = toggleFolder(f, "b");
assert.equal(f[1].open, false);
f = moveTo(f, "s1", "b");
assert.deepEqual([f[0].sessions, f[1].sessions, f[1].open], [[], ["s1"], true]);
assert.deepEqual(moveTo(f, "s1", "b")[1].sessions, ["s1"], "not twice");
assert.equal(folderOf(moveTo(f, "s1", null), "s1"), null);
assert.equal(renameFolder(f, "b", " ")[1].name, "Casa");
assert.equal(renameFolder(f, "b", "Lar")[1].name, "Lar");
assert.deepEqual(removeFolder(f, "a").map((x) => x.id), ["b"]);
console.log("folders ok");
