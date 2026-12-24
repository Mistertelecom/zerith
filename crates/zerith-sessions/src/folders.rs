//! Folders the user makes to keep conversations tidy. They are only a way to
//! show the list: a conversation is in one folder or in none, and removing a
//! folder never touches what was in it.

use crate::store::{Result, Store};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const KEY: &str = "sessions.folders";
const NAME_MAX: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub open: bool,
    /// Conversation ids, in no particular order.
    #[serde(default)]
    pub sessions: Vec<String>,
}

impl Store {
    pub fn folders(&self) -> Result<Vec<Folder>> {
        Ok(self
            .setting(KEY)?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default())
    }

    /// Saves the whole list, put in order first: names trimmed, no folder
    /// without a name or twice, and each conversation in one folder only.
    pub fn save_folders(&self, folders: Vec<Folder>) -> Result<Vec<Folder>> {
        let (mut ids, mut placed) = (HashSet::new(), HashSet::new());
        let clean: Vec<Folder> = folders
            .into_iter()
            .filter_map(|mut f| {
                f.name = f.name.trim().chars().take(NAME_MAX).collect();
                if f.name.is_empty() || f.id.is_empty() || !ids.insert(f.id.clone()) {
                    return None;
                }
                f.sessions.retain(|s| placed.insert(s.clone()));
                Some(f)
            })
            .collect();
        let json = serde_json::to_string(&clean).unwrap_or_else(|_| "[]".into());
        self.set_setting(KEY, &json)?;
        Ok(clean)
    }

    /// Takes a deleted conversation out of its folder.
    pub(crate) fn forget_in_folders(&self, session: &str) -> Result<()> {
        let mut all = self.folders()?;
        if !all.iter().any(|f| f.sessions.iter().any(|s| s == session)) {
            return Ok(());
        }
        for f in &mut all {
            f.sessions.retain(|s| s != session);
        }
        self.save_folders(all).map(|_| ())
    }

    /// Conversations the user chose to keep at hand, pinned or in a folder.
    /// The list shows the most recent ones, and these at any age.
    pub fn kept_sessions(&self) -> Result<Vec<String>> {
        let mut ids = self.pinned_sessions()?;
        ids.extend(self.folders()?.into_iter().flat_map(|f| f.sessions));
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionSource;

    fn folder(id: &str, name: &str, sessions: &[&str]) -> Folder {
        Folder {
            id: id.into(),
            name: name.into(),
            open: true,
            sessions: sessions.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn folders_are_kept_clean_and_a_deleted_chat_leaves_its_folder() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.folders().unwrap().is_empty());
        let a = s.create_session("a", SessionSource::Native).unwrap().id;
        let b = s.create_session("b", SessionSource::Native).unwrap().id;
        let saved = s
            .save_folders(vec![
                folder("1", "  Clientes ", &[&a, &b]),
                folder("2", "Casa", &[&b]),
                folder("3", "   ", &[]),
                folder("1", "Repetida", &[]),
            ])
            .unwrap();
        assert_eq!(
            saved,
            [folder("1", "Clientes", &[&a, &b]), folder("2", "Casa", &[])]
        );
        assert_eq!(s.folders().unwrap(), saved);

        s.set_session_pinned(&b, true).unwrap();
        s.delete_session(&a).unwrap();
        assert_eq!(s.folders().unwrap()[0].sessions, std::slice::from_ref(&b));
        assert_eq!(s.kept_sessions().unwrap(), [b.clone(), b.clone()]);

        // Removing the folder leaves the conversation alone.
        s.save_folders(Vec::new()).unwrap();
        assert!(s.session(&b).unwrap().is_some());
    }

    #[test]
    fn a_damaged_setting_reads_as_no_folders() {
        let s = Store::open_in_memory().unwrap();
        s.set_setting(KEY, "{nope").unwrap();
        assert!(s.folders().unwrap().is_empty());
    }
}
