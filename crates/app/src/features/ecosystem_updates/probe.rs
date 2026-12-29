//! Probes: what is installed and what is the latest of each component of the ecosystem, as core `Row`s.
//! Plain blocking functions that return owned data, so they run from `cx.background_executor()`.
//! Ported from the Gentleman-Terminal `updates.rs` `check()`; a probe that fails leaves the row `Unknown`
//! (no latest) or `Missing` (no installed version), never an error.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread::ScopedJoinHandle;
use std::time::Duration;

use gentle_core::ecosystem_updates::{
    Component, PackageRow, Row, Status, compare_versions, git_status, packages_status,
};
use serde_json::Value;

const ORG: &str = "https://github.com/Gentleman-Programming";
/// How long one external command may take.
const LIMIT: Duration = Duration::from_secs(25);
const HTTP_LIMIT: Duration = Duration::from_secs(15);
const USER_AGENT: &str = concat!("gentle-shell-gpui/", env!("CARGO_PKG_VERSION"));
const SKILLS_CATALOG: &str =
    "https://api.github.com/repos/Gentleman-Programming/gentle-ai/contents/internal/assets/skills";
const DESIGN_SKILL: &str = "https://unpkg.com/gentle-pi@latest/skills/design/SKILL.md";
/// Skills of the upstream catalog that `gentle-ai sync` installs only for another agent, never for Gentle Shell.
const OTHER_AGENT_PREFIXES: &[&str] = &["hermes-"];

/// Every row, in the order the update plan uses (Gentle Shell first, this app last). Each probe runs on its own thread.
pub fn probe_all() -> Vec<Row> {
    let agent = pi_rpc::resolve_homes().agent;
    let agent = agent.as_path();
    std::thread::scope(|scope| {
        let shell = scope.spawn(|| vec![shell_row()]);
        let packages = scope.spawn(|| packages_row(agent));
        let gits = scope.spawn(|| git_rows(agent));
        let design = scope.spawn(|| vec![design_row()]);
        let ai = scope.spawn(|| vec![cli_row(Component::GentleAi, "gentle-ai", &["version"])]);
        let skills = scope.spawn(|| vec![skills_row()]);
        let engram = scope.spawn(|| vec![cli_row(Component::Engram, "engram", &["version"])]);
        let gga = scope.spawn(|| vec![cli_row(Component::Gga, "gga", &["version"])]);
        let dots = scope.spawn(|| vec![cli_row(Component::Dots, "gentleman-dots", &["--version"])]);
        let gpui = scope.spawn(|| vec![gpui_row()]);
        let handles: [ScopedJoinHandle<'_, Vec<Row>>; 10] = [
            shell, packages, gits, design, ai, skills, engram, gga, dots, gpui,
        ];
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    })
}

/// The installed version `component` reports now, in the same terms its row shows (`Row::installed`).
/// What the executor reads before and after a step.
pub fn installed_of(component: &Component) -> Option<String> {
    let agent = pi_rpc::resolve_homes().agent;
    match component {
        Component::GentleShell => shell_installed(),
        Component::Packages(rows) => {
            let now = fresh_packages(&agent, rows);
            Some(current_count(&now).to_string())
        }
        Component::Git { path, .. } => {
            git_out(Path::new(path), &["rev-parse", "HEAD"]).map(|h| short(&h))
        }
        Component::GentleDesign => design_installed(),
        Component::GentleAi => cli_version("gentle-ai", &["version"]),
        Component::Engram => cli_version("engram", &["version"]),
        Component::Gga => cli_version("gga", &["version"]),
        Component::Dots => cli_version("gentleman-dots", &["--version"]),
        Component::Skills => local_skills().ok().map(|skills| skills.len().to_string()),
        Component::Gpui => Some(crate::features::app_update::CURRENT.to_string()),
    }
}

/// The installed version of every `npm:` package named in `names`, from the agent folder.
pub fn package_versions(names: &[String]) -> std::collections::BTreeMap<String, String> {
    let agent = pi_rpc::resolve_homes().agent;
    names
        .iter()
        .filter_map(|n| package_installed(&agent, n).map(|v| (n.clone(), v)))
        .collect()
}

/// `name@version` pairs, comma separated: how the packages are written in the history. `None` when there are none.
pub fn join_versions(versions: &std::collections::BTreeMap<String, String>) -> Option<String> {
    (!versions.is_empty()).then(|| {
        versions
            .iter()
            .map(|(name, version)| format!("{name}@{version}"))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

// ── tools ─────────────────────────────────────────────────────────────────

/// Runs a prepared command and returns its stdout when it exits 0 within `LIMIT`.
fn run(mut command: std::process::Command) -> Option<String> {
    command
        .env("PATH", pi_rpc::child_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let (ok, out) = pi_rpc::output_within(&mut command, LIMIT)?;
    ok.then_some(out)
}

fn cli_version(bin: &str, args: &[&str]) -> Option<String> {
    let mut command = pi_rpc::command(pi_rpc::find_program(bin)?);
    command.args(args);
    parse_version(&run(command)?)
}

fn cli_row(component: Component, bin: &str, args: &[&str]) -> Row {
    let repo = match component {
        Component::GentleAi => "gentle-ai",
        Component::Engram => "engram",
        Component::Gga => "gentleman-guardian-angel",
        _ => "Gentleman.Dots",
    };
    let (installed, latest) = std::thread::scope(|s| {
        let installed = s.spawn(|| cli_version(bin, args));
        let latest = remote_tag(repo);
        (installed.join().ok().flatten(), latest)
    });
    Row::new(component, installed.as_deref(), latest.as_deref())
}

fn remote_tag(repo: &str) -> Option<String> {
    let mut command = pi_rpc::command(pi_rpc::find_program("git")?);
    command.args(["ls-remote", "--tags", &format!("{ORG}/{repo}.git")]);
    latest_tag(&run(command)?)
}

fn git_out(path: &Path, args: &[&str]) -> Option<String> {
    let mut command = pi_rpc::command(pi_rpc::find_program("git")?);
    command.arg("-C").arg(path).args(args);
    Some(run(command)?.trim().to_string()).filter(|o| !o.is_empty())
}

/// True when the git command exits 0 even if it prints nothing (`git_out` maps empty output to `None`).
fn git_ok(path: &Path, args: &[&str]) -> bool {
    let Some(git) = pi_rpc::find_program("git") else {
        return false;
    };
    let mut command = pi_rpc::command(git);
    command.arg("-C").arg(path).args(args);
    run(command).is_some()
}

fn http_get(url: &str, bearer: Option<&str>) -> Option<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(HTTP_LIMIT))
        .build()
        .into();
    let mut request = agent
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json, text/plain, */*");
    if let Some(token) = bearer {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut response = request.call().ok()?;
    if !(200..300).contains(&response.status().as_u16()) {
        return None;
    }
    response.body_mut().read_to_string().ok()
}

/// The latest stable version of an npm package, from the registry.
fn npm_latest(name: &str) -> Option<String> {
    let body = http_get(&format!("https://registry.npmjs.org/{name}/latest"), None)?;
    let json: Value = serde_json::from_str(&body).ok()?;
    parse_version(json.get("version")?.as_str()?)
}

// ── rows ──────────────────────────────────────────────────────────────────

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(std::env::temp_dir)
}

fn shell_installed() -> Option<String> {
    let spec = pi_rpc::resolve_backend(&home()).ok()?;
    pi_rpc::backend_version(&spec)
}

/// Gentle Shell ships as the npm package `gentle-pi`; the registry is what `gentle-shell upgrade` installs from.
fn shell_row() -> Row {
    let (installed, latest) = std::thread::scope(|s| {
        let installed = s.spawn(shell_installed);
        let latest = npm_latest("gentle-pi");
        (installed.join().ok().flatten(), latest)
    });
    Row::new(
        Component::GentleShell,
        installed.as_deref(),
        latest.as_deref(),
    )
}

fn package_installed(agent: &Path, name: &str) -> Option<String> {
    let file = agent
        .join("npm")
        .join("node_modules")
        .join(name)
        .join("package.json");
    serde_json::from_str::<Value>(&std::fs::read_to_string(file).ok()?)
        .ok()?
        .get("version")?
        .as_str()
        .map(str::to_string)
}

/// How many packages are not behind their latest (the row shows `current/total`).
fn current_count(rows: &[PackageRow]) -> usize {
    rows.iter()
        .filter(|p| packages_status(std::slice::from_ref(p)) != Status::Outdated)
        .count()
}

/// `rows` with the installed version read again from disk (the latest stays as probed).
fn fresh_packages(agent: &Path, rows: &[PackageRow]) -> Vec<PackageRow> {
    rows.iter()
        .map(|p| PackageRow {
            installed: package_installed(agent, &p.name),
            ..p.clone()
        })
        .collect()
}

/// The `npm:` packages of the Gentle Shell settings, each against the registry (in parallel).
fn packages_row(agent: &Path) -> Vec<Row> {
    let Some(settings) = std::fs::read_to_string(agent.join("settings.json")).ok() else {
        return vec![];
    };
    let found = parse_npm_packages(&settings);
    if found.is_empty() {
        return vec![];
    }
    let rows: Vec<PackageRow> = std::thread::scope(|scope| {
        let handles: Vec<_> = found
            .iter()
            .map(|(name, pin)| {
                scope.spawn(move || PackageRow {
                    name: name.clone(),
                    pin: pin.clone(),
                    installed: package_installed(agent, name),
                    latest: npm_latest(name),
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let status = packages_status(&rows);
    let (current, total) = (current_count(&rows).to_string(), rows.len().to_string());
    vec![Row::with_status(
        Component::Packages(rows),
        Some(&current),
        Some(&total),
        status,
    )]
}

/// The package Gentle Shell runs from: its `skills/design/SKILL.md` carries the Gentle Design version.
fn design_installed() -> Option<String> {
    let spec = pi_rpc::resolve_backend(&home()).ok()?;
    let root = pi_rpc::gentle_pi_root(&spec)?;
    parse_skill_version(
        &std::fs::read_to_string(root.join("skills").join("design").join("SKILL.md")).ok()?,
    )
}

/// Gentle Design ships inside Gentle Shell (`gentle-pi`): its version is the design skill's, as published in the latest
/// package (the registry has no separate package for it).
fn design_row() -> Row {
    let (installed, latest) = std::thread::scope(|s| {
        let installed = s.spawn(design_installed);
        let latest = http_get(DESIGN_SKILL, None).and_then(|t| parse_skill_version(&t));
        (installed.join().ok().flatten(), latest)
    });
    Row::new(
        Component::GentleDesign,
        installed.as_deref(),
        latest.as_deref(),
    )
}

fn short(hash: &str) -> String {
    hash.chars().take(7).collect()
}

/// The local git clones listed in the Gentle Shell settings, each against its upstream.
fn git_rows(agent: &Path) -> Vec<Row> {
    let Some(settings) = std::fs::read_to_string(agent.join("settings.json")).ok() else {
        return vec![];
    };
    let clones: Vec<(String, PathBuf)> = parse_local_packages(&settings, agent)
        .into_iter()
        .filter_map(|(name, path)| {
            let path = dunce::canonicalize(path).ok()?;
            path.join(".git").exists().then_some((name, path))
        })
        .collect();
    std::thread::scope(|scope| {
        let handles: Vec<_> = clones
            .iter()
            .map(|(name, path)| scope.spawn(move || git_row(name, path)))
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

/// A clone is current when it contains the upstream commit (own commits on top do not make it outdated).
fn git_row(name: &str, path: &Path) -> Row {
    let head = git_out(path, &["rev-parse", "HEAD"]);
    let upstream = git_out(
        path,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    );
    let remote = upstream
        .as_deref()
        .and_then(|u| u.split_once('/'))
        .and_then(|(remote, branch)| {
            let line = git_out(
                path,
                &["ls-remote", remote, &format!("refs/heads/{branch}")],
            )?;
            line.split_whitespace().next().map(str::to_string)
        });
    let ahead = git_out(path, &["rev-list", "--count", "@{u}..HEAD"])
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    // The upstream commit may not be fetched yet (ls-remote only reads it): then it is not an ancestor.
    let has_remote = remote
        .as_deref()
        .is_some_and(|r| git_ok(path, &["merge-base", "--is-ancestor", r, "HEAD"]));
    let status = git_status(head.as_deref(), remote.as_deref(), has_remote);
    Row::with_status(
        Component::Git {
            name: name.to_string(),
            path: path.display().to_string(),
            ahead,
        },
        head.as_deref().map(short).as_deref(),
        remote.as_deref().map(short).as_deref(),
        status,
    )
}

fn local_skills() -> std::io::Result<Vec<String>> {
    local_skills_at(&home().join(".agents").join("skills"))
}

fn local_skills_at(path: &Path) -> std::io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry?;
        if std::fs::metadata(entry.path())?.is_dir()
            && let Ok(name) = entry.file_name().into_string()
            && !other_agent_skill(&name)
        {
            skills.push(name);
        }
    }
    Ok(skills)
}

fn github_token() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"]
        .iter()
        .find_map(|k| std::env::var(k).ok())
        .filter(|t| !t.trim().is_empty())
}

/// The gentle-ai skills row: new skills in the upstream catalog, or managed assets older than the binary.
/// `installed` is how many skills are installed, `latest` how many the catalog has.
fn skills_row() -> Row {
    let remote =
        http_get(SKILLS_CATALOG, github_token().as_deref()).and_then(|t| parse_skill_dirs(&t).ok());
    let Some(remote) = remote else {
        return Row::with_status(Component::Skills, None, None, Status::Unknown);
    };
    let Ok(local) = local_skills() else {
        return Row::with_status(Component::Skills, None, None, Status::Unknown);
    };
    let stale = pi_rpc::find_program("gentle-ai")
        .and_then(|bin| {
            let mut command = pi_rpc::command(bin);
            command.arg("doctor");
            run(command)
        })
        .is_some_and(|out| assets_outdated(&out));
    skills_status_row(&remote, &local, stale)
}

fn skills_status_row(remote: &[String], local: &[String], stale: bool) -> Row {
    let remote: Vec<String> = remote
        .iter()
        .filter(|s| !other_agent_skill(s))
        .cloned()
        .collect();
    let outdated = !new_skills(&remote, local).is_empty() || stale;
    Row::with_status(
        Component::Skills,
        Some(&local.len().to_string()),
        Some(&remote.len().to_string()),
        if outdated {
            Status::Outdated
        } else {
            Status::Current
        },
    )
}

/// This app: installed is the running version, latest is what the app-update check last found
/// (`app-update.json`, which `app_update` owns and refreshes). A development build is never offered a release.
fn gpui_row() -> Row {
    use crate::features::app_update::{CURRENT, is_dev};
    let latest = crate::shared::data_dir::app()
        .and_then(|dir| std::fs::read_to_string(dir.join("app-update.json")).ok())
        .and_then(|text| gpui_latest(&text));
    if is_dev(CURRENT) {
        return Row::with_status(
            Component::Gpui,
            Some(CURRENT),
            latest.as_deref(),
            Status::Unknown,
        );
    }
    Row::new(Component::Gpui, Some(CURRENT), latest.as_deref())
}

// ── parsers (pure) ────────────────────────────────────────────────────────

/// The `latest.version` the app-update cache holds.
fn gpui_latest(store: &str) -> Option<String> {
    let json: Value = serde_json::from_str(store).ok()?;
    json.get("latest")?
        .get("version")?
        .as_str()
        .map(str::to_string)
}

/// First `x.y.z` (or `x.y`) number found in a CLI banner such as `engram v3.7.1`.
fn parse_version(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let starts = chars[i].is_ascii_digit()
            && (i == 0
                || !chars[i - 1].is_ascii_alphanumeric()
                || matches!(chars[i - 1], 'v' | 'V'));
        if !starts {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '.') {
            j += 1;
        }
        let candidate: String = chars[i..j].iter().collect();
        let candidate = candidate.trim_end_matches('.');
        if candidate.contains('.') && candidate.split('.').all(|p| !p.is_empty()) {
            return Some(candidate.to_string());
        }
        i = j.max(i + 1);
    }
    None
}

/// Highest stable `vX.Y.Z` tag in `git ls-remote --tags` output (peeled `^{}` refs and prereleases ignored).
fn latest_tag(ls_remote: &str) -> Option<String> {
    ls_remote
        .lines()
        .filter_map(|l| l.split('\t').nth(1))
        .filter_map(|r| r.strip_prefix("refs/tags/"))
        .filter(|t| !t.ends_with("^{}"))
        .filter_map(|t| {
            let v = t.strip_prefix('v').unwrap_or(t);
            (v.contains('.') && v.chars().all(|c| c.is_ascii_digit() || c == '.'))
                .then(|| v.to_string())
        })
        .max_by(|a, b| compare_versions(a, b).unwrap_or(Ordering::Equal))
}

/// `metadata.version` of a skill file ("1.0"): the first `version:` line of its front matter.
fn parse_skill_version(text: &str) -> Option<String> {
    let front = text.strip_prefix("---")?.split("\n---").next()?;
    let line = front
        .lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("version:"))?;
    let v = line.trim().trim_matches(['"', '\'']);
    (!v.is_empty()).then(|| v.to_string())
}

/// Directory names in a GitHub "contents" API listing.
fn parse_skill_dirs(json: &str) -> Result<Vec<String>, String> {
    let value: Value =
        serde_json::from_str(json).map_err(|e| format!("respuesta de GitHub ilegible: {e}"))?;
    match value.as_array() {
        Some(entries) => Ok(entries
            .iter()
            .filter(|e| e["type"] == "dir")
            .filter_map(|e| e["name"].as_str().map(str::to_string))
            .collect()),
        None => Err(value["message"]
            .as_str()
            .unwrap_or("respuesta inesperada de GitHub")
            .to_string()),
    }
}

fn other_agent_skill(name: &str) -> bool {
    OTHER_AGENT_PREFIXES.iter().any(|p| name.starts_with(p))
}

fn new_skills(remote: &[String], installed: &[String]) -> Vec<String> {
    let mut missing: Vec<String> = remote
        .iter()
        .filter(|s| !installed.contains(s))
        .cloned()
        .collect();
    missing.sort();
    missing
}

/// `gentle-ai doctor` warns on `installed:asset_version` when the managed skills are older than the binary.
fn assets_outdated(doctor: &str) -> bool {
    doctor
        .lines()
        .any(|l| l.contains("installed:asset_version") && l.contains("[!!]"))
}

/// The `npm:` entries of the settings `packages` list, as `(name, pin)`; local paths and malformed JSON are ignored.
fn parse_npm_packages(settings: &str) -> Vec<(String, Option<String>)> {
    let Ok(json) = serde_json::from_str::<Value>(settings) else {
        return vec![];
    };
    json.get("packages")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str()?.strip_prefix("npm:"))
                .map(|spec| match spec.get(1..).and_then(|rest| rest.find('@')) {
                    Some(at) => (spec[..at + 1].to_string(), Some(spec[at + 2..].to_string())),
                    None => (spec.to_string(), None),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The local-path entries of `packages` resolved against `base` (relative paths are relative to the agent folder).
/// Gentle Shell itself (`gentle-pi`) is left out: it has its own row.
fn parse_local_packages(settings: &str, base: &Path) -> Vec<(String, PathBuf)> {
    let Ok(json) = serde_json::from_str::<Value>(settings) else {
        return vec![];
    };
    json.get("packages")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .filter(|p| !p.starts_with("npm:") && !p.starts_with("git:") && !p.contains("://"))
                .filter_map(|p| {
                    let path = base.join(p);
                    let name = path.file_name()?.to_string_lossy().to_string();
                    (name != "gentle-pi").then_some((name, path))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_read_from_a_banner() {
        assert_eq!(parse_version("engram v3.7.1").as_deref(), Some("3.7.1"));
        assert_eq!(
            parse_version("gentle-shell 5.0.2\nnode 22").as_deref(),
            Some("5.0.2")
        );
        assert_eq!(parse_version("dev"), None);
    }

    #[test]
    fn latest_tag_ignores_peeled_refs_and_prereleases() {
        let out = "aaa\trefs/tags/v1.2.0\nbbb\trefs/tags/v1.10.0\nccc\trefs/tags/v1.10.0^{}\n\
                   ddd\trefs/tags/v2.0.0-rc1\neee\trefs/tags/nightly\n";
        assert_eq!(latest_tag(out).as_deref(), Some("1.10.0"));
        assert_eq!(latest_tag(""), None);
    }

    #[test]
    fn skill_version_comes_from_the_front_matter() {
        let text = "---\nname: design\nmetadata:\n  version: \"1.4\"\n---\nbody version: 9";
        assert_eq!(parse_skill_version(text).as_deref(), Some("1.4"));
        assert_eq!(parse_skill_version("no front matter"), None);
    }

    #[test]
    fn npm_packages_split_name_and_pin() {
        let settings =
            r#"{"packages":["npm:pi-intercom","npm:@scope/pkg@1.2.3","../local","git:x/y"]}"#;
        assert_eq!(
            parse_npm_packages(settings),
            vec![
                ("pi-intercom".to_string(), None),
                ("@scope/pkg".to_string(), Some("1.2.3".to_string())),
            ]
        );
        assert!(parse_npm_packages("not json").is_empty());
    }

    #[test]
    fn local_packages_skip_npm_git_urls_and_gentle_pi() {
        let settings =
            r#"{"packages":["npm:a","git:x/y","https://h/z","../clone","/abs/gentle-pi"]}"#;
        let found = parse_local_packages(settings, Path::new("/agent"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "clone");
    }

    #[test]
    fn an_unreadable_skills_directory_is_not_an_empty_installation() {
        // A file instead of a directory produces a deterministic read failure, without permissions or user data.
        let not_a_directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(local_skills_at(&not_a_directory).is_err());
    }

    #[test]
    fn skills_are_outdated_when_the_catalog_has_more_or_assets_are_stale() {
        let names = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let remote = names(&["a", "b", "hermes-x"]);
        let status =
            |local: &[&str], stale| skills_status_row(&remote, &names(local), stale).status;
        assert_eq!(status(&["a", "b"], false), Status::Current);
        assert_eq!(status(&["a"], false), Status::Outdated);
        assert_eq!(status(&["a", "b"], true), Status::Outdated);
        let row = skills_status_row(&remote, &names(&["a"]), false);
        assert_eq!(
            (row.installed.as_deref(), row.latest.as_deref()),
            (Some("1"), Some("2"))
        );
        assert!(assets_outdated("x installed:asset_version [!!] old"));
        assert!(!assets_outdated("installed:asset_version [ok]"));
    }

    #[test]
    fn catalog_listing_keeps_only_directories() {
        let json = r#"[{"type":"dir","name":"a"},{"type":"file","name":"README"}]"#;
        assert_eq!(parse_skill_dirs(json), Ok(vec!["a".to_string()]));
        assert!(parse_skill_dirs(r#"{"message":"rate limited"}"#).is_err());
    }

    #[test]
    fn gpui_latest_reads_the_app_update_cache() {
        let store = r#"{"checkedAt":1,"latest":{"version":"0.4.0","notesUrl":"u","assets":[]}}"#;
        assert_eq!(gpui_latest(store).as_deref(), Some("0.4.0"));
        assert_eq!(gpui_latest(r#"{"checkedAt":1}"#), None);
    }

    #[test]
    fn packages_count_only_those_not_behind() {
        let pkg = |i: Option<&str>, l: &str| PackageRow {
            name: "p".into(),
            pin: None,
            installed: i.map(str::to_string),
            latest: Some(l.into()),
        };
        let rows = [
            pkg(Some("1.0.0"), "1.0.0"),
            pkg(Some("1.0.0"), "1.1.0"),
            pkg(None, "1.0.0"),
        ];
        assert_eq!(current_count(&rows), 2);
    }
}
