//! `ecosystem-update-history.json`: every update run (component, from, to, verdict, time), kept in the app's data
//! folder. The latest three runs of a component keep a snapshot (what undo needs: the package versions before),
//! older ones are only history. Only the last update of a component can be undone.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gentle_core::ecosystem_updates::Verdict;
use serde::{Deserialize, Serialize};

/// Runs of a component that keep their snapshot.
const KEEP: usize = 3;
/// Runs of a component kept at all.
const MAX_ENTRIES: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Updated,
    NoChange,
    Failed,
}

impl Outcome {
    pub fn of(verdict: &Verdict) -> Self {
        match verdict {
            Verdict::Updated { .. } => Outcome::Updated,
            Verdict::NoChange => Outcome::NoChange,
            Verdict::Failed => Outcome::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// When the run ended, epoch milliseconds.
    pub at: u64,
    pub from: Option<String>,
    pub to: Option<String>,
    pub outcome: Outcome,
    /// Package versions before the run (the packages component only): what undo gives back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub snapshot: BTreeMap<String, String>,
    #[serde(default)]
    pub undone_at: Option<u64>,
}

/// Component id → its runs, oldest first.
pub type History = BTreeMap<String, Vec<Entry>>;

pub fn default_path() -> Option<PathBuf> {
    crate::shared::data_dir::app().map(|dir| dir.join("ecosystem-update-history.json"))
}

pub fn load(path: &Path) -> History {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Serializes the read-modify-write of the file: a step and an undo may finish together.
static LOCK: Mutex<()> = Mutex::new(());

/// Loads the history, lets `change` edit it and saves it.
pub fn update(path: &Path, change: impl FnOnce(&mut History)) -> io::Result<()> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut history = load(path);
    change(&mut history);
    save(path, &history)
}

fn save(path: &Path, history: &History) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(history)? + "\n")?;
    fs::rename(&tmp, path)
}

/// Adds a run of `id`, keeps the snapshots of the last [`KEEP`] and drops what is beyond [`MAX_ENTRIES`].
pub fn record(history: &mut History, id: &str, entry: Entry) {
    let list = history.entry(id.to_string()).or_default();
    list.push(entry);
    if list.len() > MAX_ENTRIES {
        list.remove(0);
    }
    let old = list.len().saturating_sub(KEEP);
    for entry in &mut list[..old] {
        entry.snapshot.clear();
    }
}

/// The run that undo would take back: the latest one that changed or may have changed something (a run that
/// found nothing to do is skipped), when it updated and has not been undone.
pub fn undoable<'a>(history: &'a History, id: &str) -> Option<&'a Entry> {
    history
        .get(id)?
        .iter()
        .rev()
        .find(|e| e.outcome != Outcome::NoChange)
        .filter(|e| e.outcome == Outcome::Updated && e.undone_at.is_none())
}

/// Marks the run [`undoable`] returns as undone. False when there is none.
pub fn mark_undone(history: &mut History, id: &str, now: u64) -> bool {
    let Some(list) = history.get_mut(id) else {
        return false;
    };
    match list
        .iter_mut()
        .rev()
        .find(|e| e.outcome != Outcome::NoChange)
        .filter(|e| e.outcome == Outcome::Updated && e.undone_at.is_none())
    {
        Some(entry) => {
            entry.undone_at = Some(now);
            true
        }
        None => false,
    }
}

/// "última ejecución: 1.2.0 → 1.3.0": what the latest run of `id` did.
pub fn last_result(history: &History, id: &str) -> Option<String> {
    let entry = history.get(id)?.last()?;
    let shown = |v: &Option<String>| v.clone().unwrap_or_else(|| "?".into());
    Some(match entry.outcome {
        Outcome::Updated if entry.undone_at.is_some() => format!(
            "última ejecución: {} → {} (deshecha)",
            shown(&entry.from),
            shown(&entry.to)
        ),
        Outcome::Updated => format!(
            "última ejecución: {} → {}",
            shown(&entry.from),
            shown(&entry.to)
        ),
        Outcome::NoChange => format!("última ejecución: sin cambios ({})", shown(&entry.to)),
        Outcome::Failed => "última ejecución: falló".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::ecosystem_updates::tests::temp_dir;

    fn entry(at: u64, from: &str, to: &str, outcome: Outcome) -> Entry {
        Entry {
            at,
            from: Some(from.into()),
            to: Some(to.into()),
            outcome,
            snapshot: BTreeMap::from([("p".to_string(), from.to_string())]),
            undone_at: None,
        }
    }

    #[test]
    fn a_run_is_recorded_and_reported() {
        let mut h = History::new();
        assert_eq!(last_result(&h, "gga"), None);
        record(&mut h, "gga", entry(1, "1.0.0", "1.1.0", Outcome::Updated));
        assert_eq!(
            last_result(&h, "gga").as_deref(),
            Some("última ejecución: 1.0.0 → 1.1.0")
        );
        record(&mut h, "gga", entry(2, "1.1.0", "1.1.0", Outcome::NoChange));
        assert_eq!(
            last_result(&h, "gga").as_deref(),
            Some("última ejecución: sin cambios (1.1.0)")
        );
        record(&mut h, "gga", entry(3, "1.1.0", "1.1.0", Outcome::Failed));
        assert_eq!(
            last_result(&h, "gga").as_deref(),
            Some("última ejecución: falló")
        );
    }

    #[test]
    fn only_the_last_three_keep_a_snapshot_and_the_list_is_capped() {
        let mut h = History::new();
        for i in 0..25u64 {
            record(&mut h, "packages", entry(i, "1", "2", Outcome::Updated));
        }
        let list = &h["packages"];
        assert_eq!(list.len(), MAX_ENTRIES);
        assert_eq!(list.iter().filter(|e| !e.snapshot.is_empty()).count(), KEEP);
        assert!(
            list[MAX_ENTRIES - KEEP..]
                .iter()
                .all(|e| !e.snapshot.is_empty())
        );
        assert_eq!(list.last().unwrap().at, 24);
    }

    #[test]
    fn undo_takes_back_the_last_update_only() {
        let mut h = History::new();
        record(&mut h, "gga", entry(1, "1.0.0", "1.1.0", Outcome::Updated));
        record(&mut h, "gga", entry(2, "1.1.0", "1.2.0", Outcome::Updated));
        assert_eq!(undoable(&h, "gga").unwrap().at, 2);
        // A run that found nothing to do does not hide the update before it.
        record(&mut h, "gga", entry(3, "1.2.0", "1.2.0", Outcome::NoChange));
        assert_eq!(undoable(&h, "gga").unwrap().at, 2);
        assert!(mark_undone(&mut h, "gga", 10));
        // Once undone, the one before is not offered: only the last update.
        assert!(undoable(&h, "gga").is_none());
        assert!(!mark_undone(&mut h, "gga", 11));
        record(&mut h, "x", entry(1, "1", "2", Outcome::Updated));
        mark_undone(&mut h, "x", 2);
        assert!(last_result(&h, "x").unwrap().ends_with("(deshecha)"));
    }

    #[test]
    fn a_failed_run_after_an_update_blocks_its_undo() {
        let mut h = History::new();
        record(&mut h, "gga", entry(1, "1.0.0", "1.1.0", Outcome::Updated));
        record(&mut h, "gga", entry(2, "1.1.0", "1.1.0", Outcome::Failed));
        assert!(undoable(&h, "gga").is_none());
    }

    #[test]
    fn history_survives_a_round_trip() {
        let dir = temp_dir("history-roundtrip");
        let path = dir.join("ecosystem-update-history.json");
        assert!(load(&path).is_empty());
        let mut h = History::new();
        record(&mut h, "packages", entry(7, "1", "2", Outcome::Updated));
        update(&path, |stored| *stored = h.clone()).unwrap();
        assert_eq!(load(&path), h);
        update(&path, |stored| {
            record(stored, "gga", entry(8, "1", "2", Outcome::Updated))
        })
        .unwrap();
        assert_eq!(load(&path).len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn outcome_follows_the_verdict() {
        assert_eq!(
            Outcome::of(&Verdict::Updated {
                from: None,
                to: "1".into()
            }),
            Outcome::Updated
        );
        assert_eq!(Outcome::of(&Verdict::NoChange), Outcome::NoChange);
        assert_eq!(Outcome::of(&Verdict::Failed), Outcome::Failed);
    }
}
