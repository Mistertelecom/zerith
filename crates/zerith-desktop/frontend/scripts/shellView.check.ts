// node scripts/shellView.check.ts — which device and commands a call shows.
import assert from "node:assert";
import { devicesOf, shellView, termsOf } from "../src/lib/shellView.ts";
import type { Block, ToolRow } from "../src/lib/turn.ts";

const row = (name: string, args: object, preview?: string): ToolRow => ({ id: name, name, args: JSON.stringify(args), ok: true, preview });
const open = (n: number, device: string, vendor: string) =>
  row("net_connect", { device }, `term-${n} conectado via ssh a ${device} (192.0.2.${n}, vendor=${vendor}, role=core)\nR#`);
const chat = (...tools: ToolRow[]): Block[] => [{ kind: "assistant", text: "", reasoning: "", tools, streaming: false }];

const terms = termsOf(chat(open(1, "acme/core", "cisco_iosxe"), open(2, "lab/x", "generic")));
assert.deepEqual(terms.get("term-1"), { id: "term-1", device: "acme/core", vendor: "cisco_iosxe" });
assert.equal(terms.get("term-2")?.vendor, null, "an unknown vendor has no logo");

const batch = row("terminal_batch", { id: "term-1", commands: ["show version", " ", { cmd: "show clock" }] });
assert.deepEqual(shellView(batch, terms), {
  term: "term-1",
  device: "acme/core",
  vendor: "cisco_iosxe",
  commands: ["show version", "show clock"],
});
// a session opened before what the screen still holds keeps its id
assert.equal(shellView(row("terminal_send", { id: "term-9", input: "?" }), terms).device, "term-9");
// a local shell has no device; broken arguments never throw
assert.equal(shellView(row("bash", { command: "ls" }), terms).device, null);
assert.deepEqual(shellView({ id: "x", name: "bash", args: '{"comm' }, terms).commands, []);
// ids start over with the app: the newest owner of `term-1` is the one shown
assert.equal(termsOf([...chat(open(1, "a", "linux")), ...chat(open(1, "b", "linux"))]).get("term-1")?.device, "b");
assert.deepEqual(
  devicesOf([open(1, "acme/core", "cisco_iosxe"), batch, row("bash", { command: "ls" })], terms).map((d) => d.device),
  ["acme/core"],
);
console.log("shellView ok");
