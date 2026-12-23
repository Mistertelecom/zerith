// Release notes: CHANGELOG.md, one section per version, the same points in
// Portuguese and English. scripts/release.mjs checks the same format.
// Self-check: scripts/changelog.check.ts.

export interface NoteGroup {
  title: string;
  items: string[];
}

/** The section of one version, without its heading. */
export function versionNotes(changelog: string, version: string): string {
  const parts = changelog.replace(/\r\n/g, "\n").split(/^## /m);
  const mine = parts.find((p) => p.split("\n", 1)[0].trim() === version);
  return mine ? mine.slice(mine.indexOf("\n") + 1).trim() : "";
}

/** The points of one language. Empty when the text is not in this format
 * (releases up to 0.5.30 listed commits). */
export function noteGroups(notes: string, portuguese: boolean): NoteGroup[] {
  const want = portuguese ? "Português" : "English";
  const part = notes
    .replace(/\r\n/g, "\n")
    .split(/^### /m)
    .find((p) => p.split("\n", 1)[0].trim() === want);
  const out: NoteGroup[] = [];
  for (const line of part?.split("\n").slice(1) ?? []) {
    const title = /^\*\*(.+)\*\*\s*$/.exec(line)?.[1];
    const item = /^- (.+)$/.exec(line)?.[1];
    if (title) out.push({ title, items: [] });
    else if (item) out[out.length - 1]?.items.push(item);
  }
  return out.filter((g) => g.items.length);
}
