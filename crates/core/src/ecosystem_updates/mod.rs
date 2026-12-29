//! Update plan of the Gentleman ecosystem (Gentle Shell, its packages, gentle-ai, Engram, gga and Gentle Shell GPUI
//! itself): component list, version comparison, status, the ordered and deduplicated plan, the verdict of a run and
//! the "N pending" indicator. Pure: probes and execution live in the app. Ported from the Gentleman-Terminal
//! `updates.rs` / `updates.ts`.
//!
//! `gentle-ai upgrade` and gentle-ai itself: the reference uses `gentle-ai upgrade` for Engram everywhere and for
//! gentle-ai itself outside Windows (`"gentle-ai" | "engram" => gentle-ai upgrade`), so that command also upgrades
//! gentle-ai. On Windows gentle-ai is installed with `go install`, a different command. Either way gentle-ai goes
//! before skills and Engram in the plan, and steps with an identical command line run once (see `plan_on`).

use std::cmp::Ordering;

const ORG: &str = "https://github.com/Gentleman-Programming";

/// One row of the ecosystem. `Packages` and `Git` carry what their commands need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Component {
    GentleShell,
    Packages(Vec<PackageRow>),
    /// A local git clone listed in the Gentle Shell settings; `ahead` = own commits not on the upstream.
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
    /// Rewrites the user's shell configuration: tracked, never planned.
    Dots,
    /// This app (self-update; it restarts the app, so it goes last).
    Gpui,
}

impl Component {
    pub fn id(&self) -> String {
        match self {
            Component::GentleShell => "gentle-shell".into(),
            Component::Packages(_) => "packages".into(),
            Component::Git { name, .. } => format!("git-{}", name.to_lowercase()),
            Component::GentleDesign => "gentle-design".into(),
            Component::GentleAi => "gentle-ai".into(),
            Component::Skills => "skills".into(),
            Component::Engram => "engram".into(),
            Component::Gga => "gga".into(),
            Component::Dots => "dots".into(),
            Component::Gpui => "gpui".into(),
        }
    }

    /// Position in the update order (dependency order).
    fn rank(&self) -> u8 {
        match self {
            Component::GentleShell => 0,
            Component::Packages(_) => 1,
            Component::Git { .. } => 2,
            Component::GentleDesign => 3,
            Component::GentleAi => 4,
            Component::Skills => 5,
            Component::Engram => 6,
            Component::Gga => 7,
            Component::Dots => 8,
            Component::Gpui => 9,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Current,
    Outdated,
    Missing,
    Unknown,
}

impl Status {
    /// Outdated or missing. `Unknown` (a failed probe) is never pending.
    pub fn is_pending(self) -> bool {
        matches!(self, Status::Outdated | Status::Missing)
    }
}

/// One `npm:` package of the Gentle Shell settings (an optional `@version` after the name is a pin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRow {
    pub name: String,
    pub pin: Option<String>,
    pub installed: Option<String>,
    pub latest: Option<String>,
}

fn package_behind(p: &PackageRow) -> bool {
    matches!((p.installed.as_deref(), p.latest.as_deref()), (Some(i), Some(l)) if compare_versions(i, l) == Some(Ordering::Less))
}

/// The packages row is outdated when any package is behind its latest; never missing.
pub fn packages_status(rows: &[PackageRow]) -> Status {
    if rows.iter().any(package_behind) {
        Status::Outdated
    } else {
        Status::Current
    }
}

/// A local clone is current when it holds the upstream commit (`has_remote`, own commits on top are fine).
pub fn git_status(head: Option<&str>, remote: Option<&str>, has_remote: bool) -> Status {
    match (head, remote) {
        (None, _) => Status::Missing,
        (_, None) => Status::Unknown,
        (Some(h), Some(r)) if h == r || has_remote => Status::Current,
        _ => Status::Outdated,
    }
}

/// A probed component. `installed`/`latest` are display versions (a short commit for git rows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub component: Component,
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub status: Status,
}

impl Row {
    /// Status from the two versions (see `classify`).
    pub fn new(component: Component, installed: Option<&str>, latest: Option<&str>) -> Self {
        let status = classify(installed, latest);
        Self::with_status(component, installed, latest, status)
    }

    /// For rows whose status is not a plain version comparison (git, packages, skills).
    pub fn with_status(
        component: Component,
        installed: Option<&str>,
        latest: Option<&str>,
        status: Status,
    ) -> Self {
        Row {
            component,
            installed: installed.map(str::to_string),
            latest: latest.map(str::to_string),
            status,
        }
    }
}

/// A parsed `X[.Y[.Z...]][-pre][+build]`, tolerant of a `v` prefix.
#[derive(Debug, PartialEq, Eq)]
struct Version {
    nums: Vec<u64>,
    pre: Vec<Ident>,
}

/// Numeric identifiers sort before textual ones (derive order), as in semver.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ident {
    Num(u64),
    Text(String),
}

fn parse(v: &str) -> Option<Version> {
    let v = v.trim();
    let v = v.strip_prefix(['v', 'V']).unwrap_or(v);
    let v = v.split('+').next()?;
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let nums = core
        .split('.')
        .map(|p| {
            if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
                p.parse().ok()
            } else {
                None
            }
        })
        .collect::<Option<Vec<u64>>>()?;
    let pre = pre
        .map(|p| {
            p.split('.')
                .map(|i| {
                    i.parse()
                        .map_or_else(|_| Ident::Text(i.to_string()), Ident::Num)
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Version { nums, pre })
}

/// Semver-ish order (missing parts count 0, a pre-release is below its release). `None` when either side is not a
/// version (e.g. a commit hash), so garbage is never ordered.
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (a, b) = (parse(a)?, parse(b)?);
    for i in 0..a.nums.len().max(b.nums.len()) {
        let o = a.nums.get(i).unwrap_or(&0).cmp(b.nums.get(i).unwrap_or(&0));
        if o != Ordering::Equal {
            return Some(o);
        }
    }
    Some(match (a.pre.is_empty(), b.pre.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => a.pre.cmp(&b.pre),
    })
}

/// Same version: identical text, or equal as versions (`v1.0` = `1.0.0`).
fn same_version(a: &str, b: &str) -> bool {
    a.trim() == b.trim() || compare_versions(a, b) == Some(Ordering::Equal)
}

fn present(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|v| !v.is_empty())
}

/// No latest -> Unknown (probe failure); no installed -> Missing; installed below latest -> Outdated.
/// Two versions that cannot be ordered are Unknown, never pending.
pub fn classify(installed: Option<&str>, latest: Option<&str>) -> Status {
    match (present(installed), present(latest)) {
        (_, None) => Status::Unknown,
        (None, Some(_)) => Status::Missing,
        (Some(i), Some(l)) => match compare_versions(i, l) {
            Some(Ordering::Less) => Status::Outdated,
            Some(_) => Status::Current,
            None if i == l => Status::Current,
            None => Status::Unknown,
        },
    }
}

/// The `go install` line for gentle-ai: Go puts the major in the module path (`/vN`) from v2 on, so a fixed path can
/// never reach a newer major. Pins the exact tag when known; with no tag it targets `@latest` on `/v5`.
fn go_install_gentle_ai(latest: Option<&str>) -> String {
    let tag = latest
        .map(|v| v.trim().trim_start_matches(['v', 'V']))
        .filter(|v| !v.is_empty());
    let major = tag
        .and_then(|v| v.split('.').next())
        .and_then(|m| m.parse::<u32>().ok());
    let suffix = match major {
        Some(m) if m >= 2 => format!("/v{m}"),
        Some(_) => String::new(),
        None => "/v5".into(),
    };
    let at = tag
        .filter(|_| major.is_some())
        .map_or("latest".to_string(), |v| format!("v{v}"));
    format!("go install -v github.com/gentleman-programming/gentle-ai{suffix}/cmd/gentle-ai@{at}")
}

/// PowerShell command lines that update `component`. Empty when it is manual (Dots), handled by the app (Gpui) or
/// there is nothing to run. The Windows `go install` line is used for gentle-ai.
pub fn commands_for(component: &Component, latest: Option<&str>) -> Vec<String> {
    commands_on(component, latest, true)
}

fn commands_on(component: &Component, latest: Option<&str>, windows: bool) -> Vec<String> {
    match component {
        Component::GentleShell | Component::GentleDesign => vec!["gentle-shell upgrade".into()],
        Component::GentleAi if windows => vec![go_install_gentle_ai(latest)],
        Component::GentleAi | Component::Engram => vec!["gentle-ai upgrade".into()],
        Component::Skills => vec!["gentle-ai sync".into()],
        Component::Gga => match latest.map(|v| v.trim().trim_start_matches(['v', 'V'])).filter(|v| !v.is_empty()) {
            Some(tag) => vec![
                "$d = Join-Path $env:TEMP 'gga-update'; if (Test-Path $d) { Remove-Item -Recurse -Force $d }".into(),
                format!("git clone --depth 1 --branch v{tag} {ORG}/gentleman-guardian-angel.git $d"),
                "& (Join-Path (Split-Path (Split-Path (Get-Command git).Source)) 'bin/bash.exe') \"$d/install.sh\"".into(),
            ],
            None => vec![],
        },
        Component::Packages(rows) => {
            let behind: Vec<&PackageRow> = rows.iter().filter(|p| package_behind(p)).collect();
            let mut commands: Vec<String> = behind
                .iter()
                .filter(|p| p.pin.is_some())
                .map(|p| format!("pi install npm:{}@{}", p.name, p.latest.as_deref().unwrap_or("latest")))
                .collect();
            if behind.iter().any(|p| p.pin.is_none()) {
                commands.push("pi update --extensions -na".into());
            }
            commands
        }
        Component::Git { path, ahead, .. } => {
            let p = path.replace('\'', "''");
            if *ahead == 0 {
                vec![format!("git -C '{p}' pull --ff-only")]
            } else {
                // Own unpushed commits: merge the upstream in (own side wins), backup branch first, abort if it fails.
                vec![
                    format!("git -C '{p}' branch -f gt-pre-update HEAD"),
                    format!("git -C '{p}' pull --no-rebase --no-edit --autostash -X ours"),
                    format!("if ($LASTEXITCODE -ne 0) {{ git -C '{p}' merge --abort; $global:LASTEXITCODE=1 }}"),
                ]
            }
        }
        Component::Dots | Component::Gpui => vec![],
    }
}

/// One thing to run: the components it brings up to date (several when their command is identical) and the lines.
/// `commands` is empty only for the GPUI self-update, which the app performs itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub components: Vec<Component>,
    pub commands: Vec<String>,
}

impl Step {
    pub fn is_self_update(&self) -> bool {
        self.components.contains(&Component::Gpui)
    }
}

/// "Actualizar todo": the pending rows in dependency order, identical commands once. Dots and rows with nothing to
/// run are left out; Unknown rows are never pending.
pub fn plan_all(rows: &[Row]) -> Vec<Step> {
    plan_on(rows, cfg!(windows))
}

fn plan_on(rows: &[Row], windows: bool) -> Vec<Step> {
    let mut pending: Vec<&Row> = rows.iter().filter(|r| r.status.is_pending()).collect();
    pending.sort_by_key(|r| r.component.rank());
    let mut steps: Vec<Step> = Vec::new();
    for row in pending {
        let commands = commands_on(&row.component, row.latest.as_deref(), windows);
        if commands.is_empty() && row.component != Component::Gpui {
            continue;
        }
        match steps
            .iter_mut()
            .find(|s| !commands.is_empty() && s.commands == commands)
        {
            Some(step) => step.components.push(row.component.clone()),
            None => steps.push(Step {
                components: vec![row.component.clone()],
                commands,
            }),
        }
    }
    // The self-update restarts the app, so it runs after every other step.
    steps.sort_by_key(|s| s.is_self_update());
    steps
}

/// What a run did, decided from the installed version after it, not from the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Updated {
        from: Option<String>,
        to: String,
    },
    /// Nothing newer exists and nothing changed.
    NoChange,
    /// The version could not be read, or it is still behind the latest.
    Failed,
}

pub fn verdict(before: Option<&str>, after: Option<&str>, latest: Option<&str>) -> Verdict {
    let Some(after) = after.map(str::trim).filter(|v| !v.is_empty()) else {
        return Verdict::Failed;
    };
    let before = before.map(str::trim).filter(|v| !v.is_empty());
    if before.is_none_or(|b| !same_version(b, after)) {
        return Verdict::Updated {
            from: before.map(str::to_string),
            to: after.to_string(),
        };
    }
    match latest {
        Some(l) if compare_versions(after, l) == Some(Ordering::Less) => Verdict::Failed,
        _ => Verdict::NoChange,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indicator {
    AllCurrent,
    Pending(usize),
}

/// The rows that count as pending for the badge, the notice and "Actualizar todo (N)": outdated or missing.
/// Unknown rows do not count, and neither does Dots, which is only ever updated by hand.
pub fn pending_rows(rows: &[Row]) -> Vec<&Row> {
    rows.iter()
        .filter(|r| r.status.is_pending() && r.component != Component::Dots)
        .collect()
}

pub fn indicator(rows: &[Row]) -> Indicator {
    match pending_rows(rows).len() {
        0 => Indicator::AllCurrent,
        n => Indicator::Pending(n),
    }
}

impl Indicator {
    pub fn label(self) -> String {
        match self {
            Indicator::AllCurrent => "al día".into(),
            Indicator::Pending(1) => "↑ 1 actualización".into(),
            Indicator::Pending(n) => format!("↑ {n} actualizaciones"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(c: Component, installed: Option<&str>, latest: Option<&str>) -> Row {
        Row::new(c, installed, latest)
    }

    fn ids(steps: &[Step]) -> Vec<Vec<String>> {
        steps
            .iter()
            .map(|s| s.components.iter().map(Component::id).collect())
            .collect()
    }

    fn git(name: &str, ahead: u32) -> Component {
        Component::Git {
            name: name.into(),
            path: format!("C:/p/{name}"),
            ahead,
        }
    }

    fn pkg(name: &str, pin: Option<&str>, installed: &str, latest: &str) -> PackageRow {
        PackageRow {
            name: name.into(),
            pin: pin.map(str::to_string),
            installed: Some(installed.into()),
            latest: Some(latest.into()),
        }
    }

    #[test]
    fn component_ids() {
        let ids: Vec<String> = [
            Component::GentleShell,
            Component::Packages(vec![]),
            git("Pi-Free-Bridge", 0),
            Component::GentleDesign,
            Component::GentleAi,
            Component::Skills,
            Component::Engram,
            Component::Gga,
            Component::Dots,
            Component::Gpui,
        ]
        .iter()
        .map(Component::id)
        .collect();
        assert_eq!(
            ids,
            [
                "gentle-shell",
                "packages",
                "git-pi-free-bridge",
                "gentle-design",
                "gentle-ai",
                "skills",
                "engram",
                "gga",
                "dots",
                "gpui"
            ]
        );
    }

    #[test]
    fn versions_compare_numerically_tolerating_prefix_and_prerelease() {
        use Ordering::*;
        assert_eq!(compare_versions("2.10.1", "2.9.9"), Some(Greater));
        assert_eq!(compare_versions("v4.4.0", "4.4"), Some(Equal));
        assert_eq!(compare_versions("5.0.0-rc.1", "5.0.0"), Some(Less));
        assert_eq!(compare_versions("5.0.0-rc.2", "5.0.0-rc.10"), Some(Less));
        assert_eq!(compare_versions("5.0.0-alpha", "5.0.0-1"), Some(Greater));
        assert_eq!(compare_versions("1.0.0+build7", "1.0.0"), Some(Equal));
        assert_eq!(compare_versions("abcdef1", "1.0.0"), None);
    }

    #[test]
    fn classify_covers_every_combination_and_unknown_is_never_pending() {
        assert_eq!(classify(Some("4.4.0"), Some("4.5.0")), Status::Outdated);
        assert_eq!(classify(Some("v4.5.0"), Some("4.5.0")), Status::Current);
        assert_eq!(classify(Some("4.6.0"), Some("4.5.0")), Status::Current);
        assert_eq!(classify(None, Some("4.5.0")), Status::Missing);
        assert_eq!(classify(Some("4.4.0"), None), Status::Unknown);
        assert_eq!(classify(None, None), Status::Unknown);
        assert_eq!(classify(Some("garbage"), Some("1.0.0")), Status::Unknown);
        assert!(!Status::Unknown.is_pending() && !Status::Current.is_pending());
        assert!(Status::Outdated.is_pending() && Status::Missing.is_pending());
    }

    #[test]
    fn unknown_rows_are_never_planned_nor_counted() {
        let rows = vec![
            row(Component::GentleAi, Some("4.0.0"), None),
            row(Component::Engram, None, None),
        ];
        assert!(plan_on(&rows, true).is_empty());
        assert_eq!(indicator(&rows), Indicator::AllCurrent);
    }

    #[test]
    fn plan_is_in_dependency_order_with_gpui_last_and_dots_excluded() {
        // Rows given in a scrambled order.
        let rows = vec![
            row(Component::Gpui, Some("0.1.0"), Some("0.2.0")),
            row(Component::Dots, Some("1.0.0"), Some("2.0.0")),
            row(Component::Gga, Some("1.0.0"), Some("1.1.0")),
            row(Component::Engram, Some("1.0.0"), Some("1.1.0")),
            row(Component::Skills, Some("1"), Some("2")),
            row(Component::GentleAi, Some("4.0.0"), Some("5.0.0")),
            row(Component::GentleDesign, Some("1.0"), Some("1.1")),
            row(git("fisi-dock", 0), Some("abc"), Some("def")),
            row(
                Component::Packages(vec![pkg("pi-btw", None, "0.8.0", "0.8.1")]),
                None,
                None,
            ),
            row(Component::GentleShell, Some("4.7.0"), Some("4.8.0")),
        ]
        .into_iter()
        .map(|mut r| {
            if matches!(r.component, Component::Packages(_)) {
                r.status = Status::Outdated;
            }
            if matches!(r.component, Component::Skills) {
                r.status = Status::Outdated;
            }
            if matches!(r.component, Component::Git { .. }) {
                r.status = Status::Outdated;
            }
            r
        })
        .collect::<Vec<_>>();
        let steps = plan_on(&rows, true);
        assert_eq!(
            ids(&steps),
            vec![
                vec!["gentle-shell", "gentle-design"],
                vec!["packages"],
                vec!["git-fisi-dock"],
                vec!["gentle-ai"],
                vec!["skills"],
                vec!["engram"],
                vec!["gga"],
                vec!["gpui"],
            ]
        );
        assert!(
            steps.last().unwrap().is_self_update() && steps.last().unwrap().commands.is_empty()
        );
        assert!(
            steps
                .iter()
                .all(|s| !s.components.contains(&Component::Dots))
        );
    }

    #[test]
    fn identical_commands_run_once() {
        let rows = vec![
            row(Component::GentleDesign, Some("1.0"), Some("1.1")),
            row(Component::GentleShell, Some("4.7.0"), Some("4.8.0")),
        ];
        let steps = plan_on(&rows, true);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].commands, vec!["gentle-shell upgrade"]);
        assert_eq!(
            steps[0].components,
            vec![Component::GentleShell, Component::GentleDesign]
        );
        // Outside Windows gentle-ai and Engram share `gentle-ai upgrade`: one step, gentle-ai still ahead of skills.
        let rows = vec![
            row(Component::Engram, Some("1.0.0"), Some("1.1.0")),
            Row::with_status(Component::Skills, None, None, Status::Outdated),
            row(Component::GentleAi, Some("4.0.0"), Some("4.1.0")),
        ];
        let steps = plan_on(&rows, false);
        assert_eq!(
            ids(&steps),
            vec![vec!["gentle-ai", "engram"], vec!["skills"]]
        );
    }

    #[test]
    fn only_pending_rows_are_planned() {
        let rows = vec![
            row(Component::GentleShell, Some("4.8.0"), Some("4.8.0")),
            row(Component::Engram, None, Some("1.0.0")),
        ];
        assert_eq!(ids(&plan_on(&rows, true)), vec![vec!["engram"]]);
    }

    #[test]
    fn skills_run_after_gentle_ai_even_when_listed_first() {
        let rows = vec![
            Row::with_status(Component::Skills, None, None, Status::Outdated),
            row(Component::GentleAi, Some("4.0.0"), Some("4.1.0")),
        ];
        assert_eq!(
            ids(&plan_on(&rows, true)),
            vec![vec!["gentle-ai"], vec!["skills"]]
        );
    }

    #[test]
    fn gentle_ai_go_install_follows_the_latest_major() {
        let g = |l| commands_for(&Component::GentleAi, l);
        assert_eq!(
            g(Some("5.0.0")),
            vec![
                "go install -v github.com/gentleman-programming/gentle-ai/v5/cmd/gentle-ai@v5.0.0"
            ]
        );
        assert_eq!(
            g(Some("v6.1.2")),
            vec![
                "go install -v github.com/gentleman-programming/gentle-ai/v6/cmd/gentle-ai@v6.1.2"
            ]
        );
        assert_eq!(
            g(Some("2.0.0")),
            vec![
                "go install -v github.com/gentleman-programming/gentle-ai/v2/cmd/gentle-ai@v2.0.0"
            ]
        );
        assert_eq!(
            g(Some("1.2.0")),
            vec!["go install -v github.com/gentleman-programming/gentle-ai/cmd/gentle-ai@v1.2.0"]
        );
        assert_eq!(
            g(Some("0.9.0")),
            vec!["go install -v github.com/gentleman-programming/gentle-ai/cmd/gentle-ai@v0.9.0"]
        );
        assert_eq!(
            g(None),
            vec![
                "go install -v github.com/gentleman-programming/gentle-ai/v5/cmd/gentle-ai@latest"
            ]
        );
        assert_eq!(
            commands_on(&Component::GentleAi, Some("5.0.0"), false),
            vec!["gentle-ai upgrade"]
        );
    }

    #[test]
    fn commands_match_the_reference() {
        assert_eq!(
            commands_for(&Component::GentleShell, None),
            vec!["gentle-shell upgrade"]
        );
        assert_eq!(
            commands_for(&Component::Engram, Some("1.0.0")),
            vec!["gentle-ai upgrade"]
        );
        assert_eq!(
            commands_for(&Component::Skills, None),
            vec!["gentle-ai sync"]
        );
        assert!(commands_for(&Component::Dots, Some("2.0.0")).is_empty());
        assert!(commands_for(&Component::Gpui, Some("2.0.0")).is_empty());
        let gga = commands_for(&Component::Gga, Some("2.10.2")).join(" ; ");
        assert!(
            gga.contains("--branch v2.10.2")
                && gga.contains("gentleman-guardian-angel.git")
                && gga.contains("install.sh"),
            "{gga}"
        );
        assert!(commands_for(&Component::Gga, None).is_empty());
        assert_eq!(
            commands_for(&git("x", 0), None),
            vec!["git -C 'C:/p/x' pull --ff-only"]
        );
        let own = commands_for(&git("x", 3), None);
        assert!(
            own[0].ends_with("branch -f gt-pre-update HEAD")
                && own[1].contains("-X ours")
                && own[2].contains("merge --abort")
        );
        assert_eq!(own.len(), 3);
        let quoted = Component::Git {
            name: "q".into(),
            path: "C:/it's".into(),
            ahead: 0,
        };
        assert_eq!(
            commands_for(&quoted, None),
            vec!["git -C 'C:/it''s' pull --ff-only"]
        );
    }

    #[test]
    fn packages_re_pin_pinned_ones_and_update_the_rest_together() {
        let rows = vec![
            pkg("gentle-engram", Some("0.4.2"), "0.4.2", "0.8.0"),
            pkg("pi-btw", None, "0.8.0", "0.8.1"),
            pkg("pi-web-access", None, "0.48.0", "0.48.0"),
        ];
        assert_eq!(packages_status(&rows), Status::Outdated);
        assert_eq!(
            commands_for(&Component::Packages(rows.clone()), None),
            vec![
                "pi install npm:gentle-engram@0.8.0",
                "pi update --extensions -na"
            ]
        );
        assert_eq!(packages_status(&rows[2..]), Status::Current);
        assert!(commands_for(&Component::Packages(rows[2..].to_vec()), None).is_empty());
    }

    #[test]
    fn git_status_is_current_when_upstream_commit_is_held() {
        assert_eq!(git_status(Some("a"), Some("a"), false), Status::Current);
        assert_eq!(git_status(Some("a"), Some("b"), true), Status::Current);
        assert_eq!(git_status(Some("a"), Some("b"), false), Status::Outdated);
        assert_eq!(git_status(Some("a"), None, false), Status::Unknown);
        assert_eq!(git_status(None, Some("b"), false), Status::Missing);
    }

    #[test]
    fn verdict_is_decided_from_the_installed_version() {
        assert_eq!(
            verdict(Some("1.0.0"), Some("1.1.0"), Some("1.1.0")),
            Verdict::Updated {
                from: Some("1.0.0".into()),
                to: "1.1.0".into()
            }
        );
        assert_eq!(
            verdict(None, Some("1.1.0"), Some("1.1.0")),
            Verdict::Updated {
                from: None,
                to: "1.1.0".into()
            }
        );
        // Exit 0 but same version and nothing newer: no change, not a failure.
        assert_eq!(
            verdict(Some("1.1.0"), Some("v1.1.0"), Some("1.1.0")),
            Verdict::NoChange
        );
        assert_eq!(
            verdict(Some("1.1.0"), Some("1.1.0"), None),
            Verdict::NoChange
        );
        // Same version while a newer one exists: the run did not work.
        assert_eq!(
            verdict(Some("1.0.0"), Some("1.0.0"), Some("1.1.0")),
            Verdict::Failed
        );
        // Version unreadable afterwards.
        assert_eq!(verdict(Some("1.0.0"), None, Some("1.1.0")), Verdict::Failed);
        // Commit hashes (git rows) compare by text.
        assert_eq!(
            verdict(Some("abcdef1"), Some("1234567"), Some("1234567")),
            Verdict::Updated {
                from: Some("abcdef1".into()),
                to: "1234567".into()
            }
        );
    }

    #[test]
    fn indicator_counts_pending_and_labels_it() {
        let rows = vec![
            row(Component::GentleShell, Some("4.7.0"), Some("4.8.0")),
            row(Component::Engram, None, Some("1.0.0")),
            row(Component::Skills, Some("1"), Some("1")),
            row(Component::Gga, Some("1.0.0"), None),
        ];
        let i = indicator(&rows);
        assert_eq!(i, Indicator::Pending(2));
        assert_eq!(i.label(), "↑ 2 actualizaciones");
        assert_eq!(Indicator::Pending(1).label(), "↑ 1 actualización");
        assert_eq!(indicator(&rows[2..]), Indicator::AllCurrent);
        assert_eq!(Indicator::AllCurrent.label(), "al día");
    }

    #[test]
    fn dots_is_never_counted_as_pending() {
        let rows = vec![
            row(Component::Dots, Some("1.0.0"), Some("2.0.0")),
            row(Component::Dots, None, Some("2.0.0")),
            row(Component::Gga, Some("1.0.0"), Some("1.1.0")),
        ];
        assert_eq!(indicator(&rows), Indicator::Pending(1));
        assert_eq!(indicator(&rows[..2]), Indicator::AllCurrent);
        assert_eq!(pending_rows(&rows).len(), 1);
    }
}
