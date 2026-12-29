//! The update radar of the Gentleman ecosystem: engine and native [`ui`]. Which components are behind (probes), the last check
//! (cache), running an update step and deciding what it did, the history of runs and the undo of the last one.
//!
//! Pure rules (versions, status, the ordered plan, the verdict, the indicator) are `gentle_core::ecosystem_updates`.
//! The engine functions return owned data and block; [`ui`] calls them from a background thread:
//!
//! - [`check`] / [`cached`]: the rows, from the six-hour cache or probed now.
//! - [`run_step`]: one step of `gentle_core::ecosystem_updates::plan_all`, in order. The step for which
//!   `Step::is_self_update()` holds is NOT run here: the view hands it to `app_update` (whose `app-update.json`
//!   cache this module reads for the Gentle Shell GPUI row).
//! - [`undo`] / [`can_undo`] / [`last_result`]: the last update of a component, and "última ejecución: from → to".
//! - [`pending_notice`]: the line for the pending-updates notice.

pub mod ui;

mod cache;
mod exec;
mod history;
mod probe;
mod undo;

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use gentle_core::ecosystem_updates::{Component, Row, Step, Verdict, pending_rows};

pub use cache::Snapshot;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The cached check when this build wrote it, of any age (`Snapshot::is_fresh` tells whether it is still
/// trusted): lets the indicator paint at once while a check runs.
pub fn cached() -> Option<Snapshot> {
    cache::read(&cache::default_path()?, &cache::exe_identity())
}

/// The rows to show: the cached check while it is fresh, else every component probed now (and cached).
/// `force` skips the cache ("Buscar ahora"). Blocking; a probe that fails leaves its row `Unknown`.
pub fn check(force: bool) -> Snapshot {
    let path = cache::default_path();
    let exe = cache::exe_identity();
    if !force
        && let Some(snapshot) = path.as_deref().and_then(|p| cache::read(p, &exe))
        && snapshot.is_fresh(now_ms())
    {
        return snapshot;
    }
    let snapshot = Snapshot {
        rows: probe::probe_all(),
        checked_at_ms: now_ms(),
    };
    if let Some(path) = &path {
        let _ = cache::write(path, &exe, &snapshot);
    }
    snapshot
}

/// Runs one step of the plan and returns, per covered component, what it did: the installed version is read
/// before and after (not the exit code) and decided with core's `verdict` against the latest in `rows`. Every run
/// is recorded in the history. `progress` receives each output line. Blocking; a self-update step yields nothing.
pub fn run_step(
    step: &Step,
    rows: &[Row],
    progress: &mut dyn FnMut(String),
) -> Vec<(Component, Verdict)> {
    let names = package_names(step);
    let packages_before = probe::package_versions(&names);
    let ran = exec::run(step, rows, &probe::installed_of, progress);
    let packages_after = probe::package_versions(&names);
    if let Some(path) = history::default_path() {
        let entries = entries_for(&ran, &packages_before, &packages_after, now_ms());
        let _ = history::update(&path, |h| {
            for (id, entry) in entries {
                history::record(h, &id, entry);
            }
        });
    }
    ran.into_iter().map(|r| (r.component, r.verdict)).collect()
}

fn package_names(step: &Step) -> Vec<String> {
    step.components
        .iter()
        .filter_map(|c| match c {
            Component::Packages(rows) => Some(rows.iter().map(|p| p.name.clone())),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The history entry of each run. Packages are described by their `name@version` list and keep the versions
/// before the run as their snapshot (what undo gives back).
fn entries_for(
    ran: &[exec::Ran],
    packages_before: &BTreeMap<String, String>,
    packages_after: &BTreeMap<String, String>,
    now: u64,
) -> Vec<(String, history::Entry)> {
    ran.iter()
        .map(|r| {
            let (from, to, snapshot) = if matches!(r.component, Component::Packages(_)) {
                (
                    probe::join_versions(packages_before),
                    probe::join_versions(packages_after),
                    packages_before.clone(),
                )
            } else {
                (r.before.clone(), r.after.clone(), BTreeMap::new())
            };
            let entry = history::Entry {
                at: now,
                from,
                to,
                outcome: history::Outcome::of(&r.verdict),
                snapshot,
                undone_at: None,
            };
            (r.component.id(), entry)
        })
        .collect()
}

/// Whether the last update of `component` can be undone (see [`undo`]).
pub fn can_undo(component: &Component) -> bool {
    undo::supports(component, cfg!(windows))
        && history::default_path().is_some_and(|p| {
            history::undoable(&history::load(&p), &undo::history_key(component)).is_some()
        })
}

/// Undoes the LAST update of `component` with a pinned install of the version it had before; `progress` receives
/// the output lines. The verdict says whether the installed version moved. Gentle Design's undo is Gentle Shell's;
/// Dots, the app itself, Engram, the skills and git clones return an error that says why.
pub fn undo(component: &Component, progress: &mut dyn FnMut(String)) -> Result<Verdict, String> {
    let path = history::default_path().ok_or("esta computadora no tiene carpeta de datos")?;
    undo::undo_at(&path, component, progress)
}

/// "última ejecución: 1.2.0 → 1.3.0": what the latest run of `component` did, if it ever ran from the app.
pub fn last_result(component: &Component) -> Option<String> {
    history::last_result(
        &history::load(&history::default_path()?),
        &undo::history_key(component),
    )
}

/// How the radar names a component.
pub fn component_name(component: &Component) -> String {
    match component {
        Component::GentleShell => "Gentle Shell".into(),
        Component::Packages(_) => "Paquetes".into(),
        Component::Git { name, .. } => format!("{name} (git)"),
        Component::GentleDesign => "Gentle Design".into(),
        Component::GentleAi => "gentle-ai".into(),
        Component::Skills => "Skills de gentle-ai".into(),
        Component::Engram => "Engram".into(),
        Component::Gga => "gga".into(),
        Component::Dots => "Gentleman.Dots".into(),
        Component::Gpui => "Gentle Shell GPUI".into(),
    }
}

/// "5 actualizaciones pendientes: Gentle Shell, gentle-ai, …" for the pending-updates notice; `None` when nothing
/// is pending. Gentleman.Dots is never counted (see core's `pending_rows`).
pub fn pending_notice(rows: &[Row]) -> Option<String> {
    let names: Vec<String> = pending_rows(rows)
        .iter()
        .map(|r| component_name(&r.component))
        .collect();
    notice(&names)
}

fn notice(names: &[String]) -> Option<String> {
    match names {
        [] => None,
        [one] => Some(format!("1 actualización pendiente: {one}")),
        many => Some(format!(
            "{} actualizaciones pendientes: {}",
            many.len(),
            many.join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A fresh empty folder under the system's temp dir; the caller removes it.
    pub(super) fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gentle-shell-gpui-eco-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_notice_lists_pending_components_and_never_counts_dots() {
        let rows = vec![
            Row::new(Component::GentleShell, Some("5.0.0"), Some("5.1.0")),
            Row::new(Component::GentleAi, None, Some("1.0.0")),
            Row::new(Component::Gga, Some("1.0.0"), Some("1.0.0")),
            Row::with_status(
                Component::Dots,
                None,
                None,
                gentle_core::ecosystem_updates::Status::Outdated,
            ),
        ];
        assert_eq!(
            pending_notice(&rows).as_deref(),
            Some("2 actualizaciones pendientes: Gentle Shell, gentle-ai")
        );
        assert_eq!(
            notice(&["Engram".to_string()]).as_deref(),
            Some("1 actualización pendiente: Engram")
        );
        assert_eq!(pending_notice(&rows[2..]), None);
    }

    #[test]
    fn history_entries_snapshot_packages_and_use_versions_for_the_rest() {
        let ran = vec![
            exec::Ran {
                component: Component::Gga,
                before: Some("1.0.0".into()),
                after: Some("1.1.0".into()),
                verdict: Verdict::Updated {
                    from: Some("1.0.0".into()),
                    to: "1.1.0".into(),
                },
            },
            exec::Ran {
                component: Component::Packages(vec![]),
                before: None,
                after: None,
                verdict: Verdict::NoChange,
            },
        ];
        let before = BTreeMap::from([("a".to_string(), "1".to_string())]);
        let after = BTreeMap::from([("a".to_string(), "2".to_string())]);
        let entries = entries_for(&ran, &before, &after, 5);
        assert_eq!(entries[0].0, "gga");
        assert_eq!(entries[0].1.from.as_deref(), Some("1.0.0"));
        assert!(entries[0].1.snapshot.is_empty());
        assert_eq!(entries[1].0, "packages");
        assert_eq!(entries[1].1.from.as_deref(), Some("a@1"));
        assert_eq!(entries[1].1.to.as_deref(), Some("a@2"));
        assert_eq!(entries[1].1.snapshot, before);
    }
}
