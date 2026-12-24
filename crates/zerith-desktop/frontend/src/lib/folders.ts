/** A folder of the sidebar. It only groups the list: removing one never
 *  touches the conversations in it. Mirrors `zerith_sessions::folders`. */
export interface Folder {
  id: string;
  name: string;
  open: boolean;
  sessions: string[];
}

export const NAME_MAX = 60;
const clean = (name: string) => name.trim().slice(0, NAME_MAX);

/** Puts a conversation in one folder, or in none (`null`). */
export function moveTo(all: Folder[], session: string, folder: string | null): Folder[] {
  return all.map((f) => {
    const rest = f.sessions.filter((s) => s !== session);
    return f.id === folder ? { ...f, open: true, sessions: [session, ...rest] } : { ...f, sessions: rest };
  });
}

export function addFolder(all: Folder[], id: string, name: string, session?: string): Folder[] {
  if (!clean(name)) return all;
  const next = [...all, { id, name: clean(name), open: true, sessions: [] }];
  return session ? moveTo(next, session, id) : next;
}

export function renameFolder(all: Folder[], id: string, name: string): Folder[] {
  return clean(name) ? all.map((f) => (f.id === id ? { ...f, name: clean(name) } : f)) : all;
}

export const removeFolder = (all: Folder[], id: string) => all.filter((f) => f.id !== id);
export const toggleFolder = (all: Folder[], id: string) =>
  all.map((f) => (f.id === id ? { ...f, open: !f.open } : f));
export const folderOf = (all: Folder[], session: string) =>
  all.find((f) => f.sessions.includes(session))?.id ?? null;
