//! `ecosystem-updates.json`: the last check, kept in the app's data folder beside `app-update.json`. It is trusted
//! for six hours and only by the build that wrote it (the running executable's identity is stored with it, so an
//! update of the app throws the rows away: they may carry commands the new build no longer plans).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gentle_core::ecosystem_updates::{Component, PackageRow, Row, Status};
use serde::{Deserialize, Serialize};

/// A check is trusted for six hours.
pub const TTL_MS: u64 = 6 * 60 * 60 * 1000;

/// The rows of a check and when it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub rows: Vec<Row>,
    /// Epoch milliseconds.
    pub checked_at_ms: u64,
}

impl Snapshot {
    pub fn is_fresh(&self, now_ms: u64) -> bool {
        now_ms >= self.checked_at_ms && now_ms - self.checked_at_ms < TTL_MS
    }
}

pub fn default_path() -> Option<PathBuf> {
    crate::shared::data_dir::app().map(|dir| dir.join("ecosystem-updates.json"))
}

/// Identity of the running build: its path, size and modified time change with every install.
pub fn exe_identity() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return String::new();
    };
    let meta = fs::metadata(&exe).ok();
    let modified = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let len = meta.map_or(0, |m| m.len());
    format!("{}|{modified}|{len}", exe.display())
}

/// The snapshot in `path`, when this build (`exe`) wrote it. Of any age: see [`Snapshot::is_fresh`].
pub fn read(path: &Path, exe: &str) -> Option<Snapshot> {
    let store: Store = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    (store.exe == exe).then(|| Snapshot {
        rows: store.rows.into_iter().map(Row::from).collect(),
        checked_at_ms: store.checked_at,
    })
}

pub fn write(path: &Path, exe: &str, snapshot: &Snapshot) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let store = Store {
        checked_at: snapshot.checked_at_ms,
        exe: exe.to_string(),
        rows: snapshot.rows.iter().map(StoredRow::from).collect(),
    };
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(&store)? + "\n")?;
    fs::rename(&tmp, path)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Store {
    checked_at: u64,
    exe: String,
    rows: Vec<StoredRow>,
}

/// Core's `Row` has no serde of its own: this is its stored shape.
#[derive(Serialize, Deserialize)]
struct StoredRow {
    component: StoredComponent,
    installed: Option<String>,
    latest: Option<String>,
    status: StoredStatus,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum StoredComponent {
    GentleShell,
    Packages {
        rows: Vec<StoredPackage>,
    },
    Git {
        name: String,
        path: String,
        ahead: u32,
    },
    GentleDesign,
    GentleAi,
    Skills,
    Engram,
    Gga,
    Dots,
    Gpui,
}

#[derive(Serialize, Deserialize)]
struct StoredPackage {
    name: String,
    pin: Option<String>,
    installed: Option<String>,
    latest: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StoredStatus {
    Current,
    Outdated,
    Missing,
    Unknown,
}

impl From<&Row> for StoredRow {
    fn from(row: &Row) -> Self {
        StoredRow {
            component: match &row.component {
                Component::GentleShell => StoredComponent::GentleShell,
                Component::Packages(rows) => StoredComponent::Packages {
                    rows: rows
                        .iter()
                        .map(|p| StoredPackage {
                            name: p.name.clone(),
                            pin: p.pin.clone(),
                            installed: p.installed.clone(),
                            latest: p.latest.clone(),
                        })
                        .collect(),
                },
                Component::Git { name, path, ahead } => StoredComponent::Git {
                    name: name.clone(),
                    path: path.clone(),
                    ahead: *ahead,
                },
                Component::GentleDesign => StoredComponent::GentleDesign,
                Component::GentleAi => StoredComponent::GentleAi,
                Component::Skills => StoredComponent::Skills,
                Component::Engram => StoredComponent::Engram,
                Component::Gga => StoredComponent::Gga,
                Component::Dots => StoredComponent::Dots,
                Component::Gpui => StoredComponent::Gpui,
            },
            installed: row.installed.clone(),
            latest: row.latest.clone(),
            status: match row.status {
                Status::Current => StoredStatus::Current,
                Status::Outdated => StoredStatus::Outdated,
                Status::Missing => StoredStatus::Missing,
                Status::Unknown => StoredStatus::Unknown,
            },
        }
    }
}

impl From<StoredRow> for Row {
    fn from(row: StoredRow) -> Self {
        let component = match row.component {
            StoredComponent::GentleShell => Component::GentleShell,
            StoredComponent::Packages { rows } => Component::Packages(
                rows.into_iter()
                    .map(|p| PackageRow {
                        name: p.name,
                        pin: p.pin,
                        installed: p.installed,
                        latest: p.latest,
                    })
                    .collect(),
            ),
            StoredComponent::Git { name, path, ahead } => Component::Git { name, path, ahead },
            StoredComponent::GentleDesign => Component::GentleDesign,
            StoredComponent::GentleAi => Component::GentleAi,
            StoredComponent::Skills => Component::Skills,
            StoredComponent::Engram => Component::Engram,
            StoredComponent::Gga => Component::Gga,
            StoredComponent::Dots => Component::Dots,
            StoredComponent::Gpui => Component::Gpui,
        };
        let status = match row.status {
            StoredStatus::Current => Status::Current,
            StoredStatus::Outdated => Status::Outdated,
            StoredStatus::Missing => Status::Missing,
            StoredStatus::Unknown => Status::Unknown,
        };
        Row::with_status(
            component,
            row.installed.as_deref(),
            row.latest.as_deref(),
            status,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::ecosystem_updates::tests::temp_dir;

    fn snapshot(at: u64) -> Snapshot {
        Snapshot {
            rows: vec![
                Row::new(Component::GentleShell, Some("5.0.0"), Some("5.1.0")),
                Row::with_status(
                    Component::Packages(vec![PackageRow {
                        name: "pi-intercom".into(),
                        pin: Some("1.0.0".into()),
                        installed: Some("1.0.0".into()),
                        latest: Some("1.2.0".into()),
                    }]),
                    Some("0"),
                    Some("1"),
                    Status::Outdated,
                ),
                Row::with_status(
                    Component::Git {
                        name: "clone".into(),
                        path: "C:/p/clone".into(),
                        ahead: 2,
                    },
                    Some("abc1234"),
                    Some("def5678"),
                    Status::Outdated,
                ),
                Row::new(Component::Dots, None, None),
            ],
            checked_at_ms: at,
        }
    }

    #[test]
    fn freshness_is_six_hours() {
        let s = snapshot(1_000);
        assert!(s.is_fresh(1_000));
        assert!(s.is_fresh(1_000 + TTL_MS - 1));
        assert!(!s.is_fresh(1_000 + TTL_MS));
        // A clock that went back is not fresh.
        assert!(!s.is_fresh(999));
    }

    #[test]
    fn rows_survive_a_round_trip_and_checked_at_is_exposed() {
        let dir = temp_dir("cache-roundtrip");
        let path = dir.join("ecosystem-updates.json");
        let written = snapshot(42_000);
        write(&path, "exe-a", &written).unwrap();
        assert_eq!(read(&path, "exe-a"), Some(written));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn another_executable_invalidates_the_cache() {
        let dir = temp_dir("cache-exe");
        let path = dir.join("ecosystem-updates.json");
        write(&path, "exe-a", &snapshot(1)).unwrap();
        assert!(read(&path, "exe-b").is_none());
        assert!(read(&path, "exe-a").is_some());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_or_corrupt_file_is_no_cache() {
        let dir = temp_dir("cache-corrupt");
        let path = dir.join("ecosystem-updates.json");
        assert!(read(&path, "x").is_none());
        fs::write(&path, "{not json").unwrap();
        assert!(read(&path, "x").is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_running_executable_has_a_stable_identity() {
        assert!(!exe_identity().is_empty());
        assert_eq!(exe_identity(), exe_identity());
    }
}
