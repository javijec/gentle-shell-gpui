//! Undo of the last update of a component: a pinned install of the version it had before.
//!
//! - Gentle Shell: `npm install -g gentle-pi@<previous>`. Gentle Design ships inside it, so its undo is Gentle
//!   Shell's.
//! - Packages: `pi install npm:<name>@<previous>` for each package whose version moved.
//! - gentle-ai (Windows, where it is a `go install`) and gga: the install command, pinned to the previous version.
//! - Everything else cannot go back: Dots rewrites the shell configuration, the app updates itself, and
//!   Engram, the skills and git clones have no pinned install.

use std::collections::BTreeMap;
use std::path::Path;

use gentle_core::ecosystem_updates::{Component, Verdict, commands_for, verdict};

use super::exec::run_lines;
use super::history::{self, Entry};
use super::probe;

/// The history key an undo of `component` works on: Gentle Design is updated, and so undone, with Gentle Shell.
pub fn history_key(component: &Component) -> String {
    match component {
        Component::GentleDesign => Component::GentleShell.id(),
        other => other.id(),
    }
}

/// Whether an update of `component` could ever be undone (a history entry is also needed: see `can_undo`).
pub fn supports(component: &Component, windows: bool) -> bool {
    match component {
        Component::GentleShell
        | Component::GentleDesign
        | Component::Packages(_)
        | Component::Gga => true,
        Component::GentleAi => windows,
        Component::Engram
        | Component::Skills
        | Component::Git { .. }
        | Component::Dots
        | Component::Gpui => false,
    }
}

/// The command lines that put `component` back to what `entry` (its last update) started from. `current` is the
/// installed version of each package in the entry's snapshot (packages only).
pub fn commands(
    component: &Component,
    entry: &Entry,
    current: &BTreeMap<String, String>,
    windows: bool,
) -> Result<Vec<String>, String> {
    let previous = || {
        entry
            .from
            .as_deref()
            .ok_or_else(|| "no se guardó la versión anterior".to_string())
            .and_then(|version| {
                if safe_version(version) {
                    Ok(version)
                } else {
                    Err("la versión guardada no es válida".into())
                }
            })
    };
    match component {
        Component::GentleShell | Component::GentleDesign => {
            Ok(vec![format!("npm install -g gentle-pi@{}", previous()?)])
        }
        Component::Packages(_) => {
            if entry
                .snapshot
                .iter()
                .any(|(name, version)| !safe_package_name(name) || !safe_version(version))
            {
                return Err("el nombre o la versión guardada del paquete no es válido".into());
            }
            let lines: Vec<String> = entry
                .snapshot
                .iter()
                .filter(|(name, version)| current.get(*name) != Some(*version))
                .map(|(name, version)| format!("pi install npm:{name}@{version}"))
                .collect();
            if entry.snapshot.is_empty() {
                Err("no se guardaron las versiones anteriores de los paquetes".into())
            } else if lines.is_empty() {
                Err("los paquetes ya tienen las versiones anteriores".into())
            } else {
                Ok(lines)
            }
        }
        Component::GentleAi if windows => Ok(commands_for(component, Some(previous()?))),
        Component::Gga => Ok(commands_for(component, Some(previous()?))),
        Component::GentleAi => {
            Err("gentle-ai solo se puede volver a una versión anterior en Windows".into())
        }
        Component::Dots => Err(
            "Gentleman.Dots no se puede deshacer: reescribe la configuración de tu shell".into(),
        ),
        Component::Gpui => Err(
            "la propia app no se puede deshacer: instalá la versión anterior desde sus releases"
                .into(),
        ),
        Component::Engram | Component::Skills | Component::Git { .. } => Err(format!(
            "{} no tiene una instalación de una versión fija: no se puede deshacer",
            super::component_name(component)
        )),
    }
}

/// What the undo measures: the packages as `name@version` pairs, everything else its installed version.
fn measure(component: &Component, names: &[String]) -> Option<String> {
    match component {
        Component::Packages(_) => probe::join_versions(&probe::package_versions(names)),
        Component::GentleDesign => probe::installed_of(&Component::GentleShell),
        other => probe::installed_of(other),
    }
}

/// Runs the undo of `component`'s last update recorded in `path`, streaming its output to `progress`. The
/// verdict verifies the saved state and a clean exit; only a verified restoration marks the entry undone.
pub fn undo_at(
    path: &Path,
    component: &Component,
    progress: &mut dyn FnMut(String),
) -> Result<Verdict, String> {
    let key = history_key(component);
    let history = history::load(path);
    let entry = history::undoable(&history, &key)
        .ok_or("no hay una actualización para deshacer")?
        .clone();
    let names: Vec<String> = entry.snapshot.keys().cloned().collect();
    let current = match component {
        Component::Packages(_) => probe::package_versions(&names),
        _ => BTreeMap::new(),
    };
    let lines = commands(component, &entry, &current, cfg!(windows))?;
    let before = measure(component, &names);
    let code = run_lines(&lines, progress)?;
    if let Some(code) = code.filter(|code| *code != 0) {
        progress(format!("(código de salida {code})"));
    }
    let after = measure(component, &names);
    let result = undo_verdict(&entry, before.as_deref(), after.as_deref(), code);
    if matches!(result, Verdict::Updated { .. }) {
        let now = super::now_ms();
        history::update(path, |h| {
            history::mark_undone(h, &key, now);
            if key == Component::GentleShell.id() {
                history::mark_undone(h, &Component::GentleDesign.id(), now);
            }
        })
        .map_err(|e| e.to_string())?;
    }
    Ok(result)
}

fn undo_verdict(
    entry: &Entry,
    before: Option<&str>,
    after: Option<&str>,
    code: Option<i32>,
) -> Verdict {
    let expected = if entry.snapshot.is_empty() {
        entry.from.clone()
    } else {
        probe::join_versions(&entry.snapshot)
    };
    if code != Some(0) || expected.is_none() || after != expected.as_deref() {
        return Verdict::Failed;
    }
    verdict(before, after, expected.as_deref())
}

/// History is persisted input, not shell syntax. Accept only a version token, never flags or expansions.
fn safe_version(version: &str) -> bool {
    let bare = version.strip_prefix('v').unwrap_or(version);
    bare.starts_with(|c: char| c.is_ascii_digit())
        && bare
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
}

fn safe_package_name(name: &str) -> bool {
    let part = |value: &str| {
        !value.is_empty()
            && value != "."
            && value != ".."
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    if let Some(scoped) = name.strip_prefix('@') {
        scoped
            .split_once('/')
            .is_some_and(|(scope, name)| part(scope) && part(name))
    } else {
        part(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::ecosystem_updates::history::Outcome;

    fn entry(from: Option<&str>, snapshot: &[(&str, &str)]) -> Entry {
        Entry {
            at: 1,
            from: from.map(str::to_string),
            to: Some("9.9.9".into()),
            outcome: Outcome::Updated,
            snapshot: snapshot
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            undone_at: None,
        }
    }

    fn pick(component: &Component, e: &Entry, windows: bool) -> Result<Vec<String>, String> {
        commands(component, e, &BTreeMap::new(), windows)
    }

    #[test]
    fn undo_requires_a_clean_exit_and_the_exact_saved_version() {
        let e = entry(Some("1.0.0"), &[]);
        assert_eq!(
            undo_verdict(&e, Some("2.0.0"), Some("1.5.0"), Some(0)),
            Verdict::Failed
        );
        assert_eq!(
            undo_verdict(&e, Some("2.0.0"), Some("1.0.0"), Some(3)),
            Verdict::Failed
        );
        assert_eq!(
            undo_verdict(&e, Some("2.0.0"), Some("1.0.0"), None),
            Verdict::Failed
        );
        assert!(matches!(
            undo_verdict(&e, Some("2.0.0"), Some("1.0.0"), Some(0)),
            Verdict::Updated { .. }
        ));
        assert_eq!(
            undo_verdict(&e, Some("2.0.0"), None, Some(0)),
            Verdict::Failed
        );
        let packages = entry(None, &[("a", "1.0.0"), ("b", "2.0.0")]);
        assert_eq!(
            undo_verdict(
                &packages,
                Some("a@3.0.0, b@3.0.0"),
                Some("a@1.0.0"),
                Some(0)
            ),
            Verdict::Failed
        );
        assert!(matches!(
            undo_verdict(
                &packages,
                Some("a@3.0.0, b@3.0.0"),
                Some("a@1.0.0, b@2.0.0"),
                Some(0)
            ),
            Verdict::Updated { .. }
        ));
    }

    #[test]
    fn undo_rejects_shell_syntax_in_saved_versions_and_package_names() {
        assert!(
            pick(
                &Component::GentleShell,
                &entry(Some("1.0.0; echo injected"), &[]),
                true
            )
            .is_err()
        );
        assert!(
            pick(
                &Component::Gga,
                &entry(Some("1.0.0$(echo injected)"), &[]),
                true
            )
            .is_err()
        );
        assert!(
            pick(
                &Component::Packages(vec![]),
                &entry(None, &[("a;echo injected", "1.0.0")]),
                true
            )
            .is_err()
        );
        assert!(
            pick(
                &Component::Packages(vec![]),
                &entry(None, &[("a", "1.0.0&echo injected")]),
                true
            )
            .is_err()
        );
        assert!(
            pick(
                &Component::Packages(vec![]),
                &entry(None, &[("@scope/pkg", "1.2.3")]),
                true
            )
            .is_ok()
        );
    }

    #[test]
    fn shell_and_design_share_one_pinned_install() {
        let e = entry(Some("5.0.2"), &[]);
        let expected = Ok(vec!["npm install -g gentle-pi@5.0.2".to_string()]);
        assert_eq!(pick(&Component::GentleShell, &e, true), expected);
        assert_eq!(pick(&Component::GentleDesign, &e, false), expected);
        assert_eq!(history_key(&Component::GentleDesign), "gentle-shell");
        assert!(pick(&Component::GentleShell, &entry(None, &[]), true).is_err());
    }

    #[test]
    fn packages_give_back_only_the_versions_that_moved() {
        let e = entry(None, &[("a", "1.0.0"), ("b", "2.0.0")]);
        let current = BTreeMap::from([
            ("a".to_string(), "1.1.0".to_string()),
            ("b".to_string(), "2.0.0".to_string()),
        ]);
        assert_eq!(
            commands(&Component::Packages(vec![]), &e, &current, true),
            Ok(vec!["pi install npm:a@1.0.0".to_string()])
        );
        let unchanged = BTreeMap::from([
            ("a".to_string(), "1.0.0".to_string()),
            ("b".to_string(), "2.0.0".to_string()),
        ]);
        assert!(commands(&Component::Packages(vec![]), &e, &unchanged, true).is_err());
        assert!(pick(&Component::Packages(vec![]), &entry(None, &[]), true).is_err());
    }

    #[test]
    fn gga_and_windows_gentle_ai_reinstall_the_previous_tag() {
        let gga = pick(&Component::Gga, &entry(Some("1.2.0"), &[]), true).unwrap();
        assert!(gga.iter().any(|l| l.contains("--branch v1.2.0")), "{gga:?}");
        let ai = pick(&Component::GentleAi, &entry(Some("5.1.2"), &[]), true).unwrap();
        assert_eq!(
            ai,
            vec![
                "go install -v github.com/gentleman-programming/gentle-ai/v5/cmd/gentle-ai@v5.1.2"
            ]
        );
        assert!(pick(&Component::GentleAi, &entry(Some("5.1.2"), &[]), false).is_err());
    }

    #[test]
    fn what_cannot_go_back_says_so() {
        let e = entry(Some("1.0.0"), &[]);
        let git = Component::Git {
            name: "x".into(),
            path: "p".into(),
            ahead: 0,
        };
        for component in [
            Component::Dots,
            Component::Gpui,
            Component::Engram,
            Component::Skills,
            git,
        ] {
            let why = pick(&component, &e, true).unwrap_err();
            assert!(why.contains("no se puede"), "{component:?}: {why}");
            assert!(!supports(&component, true));
        }
        assert!(supports(&Component::GentleShell, false));
        assert!(supports(&Component::GentleAi, true));
        assert!(!supports(&Component::GentleAi, false));
    }
}
