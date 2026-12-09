//! The skills and plugins that ship with Zerith, prepared in a data root.
//!
//! Both hosts call [`seed`] when they start, the desktop window and the CLI,
//! so a machine that only runs the CLI gets the official plugins too, and
//! gets them refreshed after an update (before, only opening the window did
//! that, and a CLI-only install kept the skills of the version it first met).

use std::path::Path;

/// Plugins merged into `zerith-infra` in 0.3.7; left installed they would
/// duplicate its skills.
const MERGED_PLUGINS: [&str; 5] = [
    "zerith-netops",
    "zerith-proxmox",
    "zerith-noc-observability",
    "zerith-ftth-olt",
    "zerith-linux-devops",
];

/// Seeds `root` from the shipped folders:
///
/// - skills in `skills` arrive installed and disabled, once each (a skill the
///   user removed stays removed);
/// - plugins in `plugins` arrive installed and enabled, and an enabled one is
///   refreshed in place when the bundle carries another version or more
///   skills, keeping its status and trust.
///
/// Returns one line per problem for the host to report: a failure here never
/// stops the app.
pub fn seed(root: &Path, skills: Option<&Path>, plugins: Option<&Path>) -> Vec<String> {
    let mut problems = Vec::new();
    if let Some(bundle) = skills {
        match zerith_skills::Library::open(root.join("skills"))
            .and_then(|l| l.seed_disabled(bundle))
        {
            Ok((_, failed)) => problems.extend(
                failed
                    .into_iter()
                    .map(|f| format!("skill embutida ignorada: {f}")),
            ),
            Err(e) => problems.push(format!("não consegui preparar as skills embutidas: {e}")),
        }
    }
    if let Some(bundle) = plugins {
        match zerith_plugins::Library::open(&root.join("plugins")) {
            Ok(lib) => {
                for old in MERGED_PLUGINS {
                    let _ = lib.remove(old);
                }
                match lib.seed_enabled(bundle) {
                    Ok((_, failed)) => problems.extend(
                        failed
                            .into_iter()
                            .map(|f| format!("plugin embutido ignorado: {f}")),
                    ),
                    Err(e) => {
                        problems.push(format!("não consegui preparar os plugins embutidos: {e}"))
                    }
                }
            }
            Err(e) => problems.push(format!("não consegui preparar os plugins embutidos: {e}")),
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(bundle: &Path, name: &str, version: &str, skills: &[&str]) {
        let dir = bundle.join(name);
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::write(
            dir.join(".claude-plugin").join("plugin.json"),
            format!(r#"{{"name":"{name}","version":"{version}","description":"d"}}"#),
        )
        .unwrap();
        for s in skills {
            let sd = dir.join("skills").join(s);
            std::fs::create_dir_all(&sd).unwrap();
            std::fs::write(
                sd.join("SKILL.md"),
                format!("---\nname: {s}\ndescription: the {s} skill\n---\n\nBody.\n"),
            )
            .unwrap();
        }
    }

    fn skills_of(root: &Path, name: &str) -> Vec<String> {
        let lib = zerith_plugins::Library::open(&root.join("plugins")).unwrap();
        let p = lib.get(name).unwrap();
        p.manifest
            .skills
            .iter()
            .map(|s| s.rsplit('/').next().unwrap_or(s).to_string())
            .collect()
    }

    #[test]
    fn a_newer_bundle_refreshes_the_plugin_and_a_removed_one_stays_removed() {
        let t = tempfile::tempdir().unwrap();
        let (root, old, new) = (
            t.path().join("home"),
            t.path().join("v1"),
            t.path().join("v2"),
        );
        plugin(&old, "zerith-dev", "1.0.0", &["gui-engineering"]);
        plugin(
            &new,
            "zerith-dev",
            "1.1.0",
            &["gui-engineering", "chart-design"],
        );
        plugin(&new, "zerith-extra", "1.1.0", &["extra"]);

        assert!(seed(&root, None, Some(&old)).is_empty());
        assert_eq!(skills_of(&root, "zerith-dev"), ["gui-engineering"]);

        // The update brings a new skill: the next start installs it.
        assert!(seed(&root, None, Some(&new)).is_empty());
        let mut got = skills_of(&root, "zerith-dev");
        got.sort();
        assert_eq!(got, ["chart-design", "gui-engineering"]);

        // A bundled plugin the user removed is not put back.
        zerith_plugins::Library::open(&root.join("plugins"))
            .unwrap()
            .remove("zerith-extra")
            .unwrap();
        assert!(seed(&root, None, Some(&new)).is_empty());
        let lib = zerith_plugins::Library::open(&root.join("plugins")).unwrap();
        assert!(lib.get("zerith-extra").is_err());
    }
}
