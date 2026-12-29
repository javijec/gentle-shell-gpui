//! Runs the command lines of an update step and decides what they did from the installed version afterwards.

use std::io::{BufRead as _, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;

use gentle_core::ecosystem_updates::{Component, Row, Step, Verdict, verdict};

/// What one component's step did: the versions read around it and the verdict they give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub component: Component,
    pub before: Option<String>,
    pub after: Option<String>,
    pub verdict: Verdict,
}

/// Runs `step` (never the GPUI self-update, which the app performs itself: it yields nothing). The installed version
/// of each covered component is read with `installed` before and after, and the verdict comes from those and the
/// row's latest, not from the exit code. `progress` receives each output line.
pub fn run(
    step: &Step,
    rows: &[Row],
    installed: &dyn Fn(&Component) -> Option<String>,
    progress: &mut dyn FnMut(String),
) -> Vec<Ran> {
    if step.is_self_update() {
        return vec![];
    }
    let before: Vec<Option<String>> = step.components.iter().map(installed).collect();
    match run_lines(&step.commands, progress) {
        Ok(Some(0)) | Ok(None) => {}
        Ok(Some(code)) => progress(format!("(código de salida {code})")),
        Err(why) => progress(format!("No se pudo ejecutar: {why}")),
    }
    step.components
        .iter()
        .zip(before)
        .map(|(component, before)| {
            let after = installed(component);
            let latest = rows
                .iter()
                .find(|r| r.component.id() == component.id())
                .and_then(|r| r.latest.as_deref());
            Ran {
                verdict: verdict(before.as_deref(), after.as_deref(), latest),
                component: component.clone(),
                before,
                after,
            }
        })
        .collect()
}

/// Runs `commands` as one script and streams its output (stdout and stderr) line by line to `progress`.
/// The exit code (`None` when a signal ended it) or why it could not start.
pub fn run_lines(
    commands: &[String],
    progress: &mut dyn FnMut(String),
) -> Result<Option<i32>, String> {
    if commands.is_empty() {
        return Ok(Some(0));
    }
    for line in commands {
        progress(format!("> {line}"));
    }
    let mut child = shell(commands)
        .env("PATH", pi_rpc::child_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Whatever it starts ends with the app at the latest.
    pi_rpc::contain(&child);
    let (tx, rx) = mpsc::channel::<String>();
    let readers: Vec<_> = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .map(|stream| {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut stream = BufReader::new(stream);
            let mut buf = Vec::new();
            while stream.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                if !line.is_empty() && tx.send(line).is_err() {
                    break;
                }
            }
        })
    })
    .collect();
    drop(tx);
    for line in rx {
        progress(line);
    }
    for reader in readers {
        let _ = reader.join();
    }
    child
        .wait()
        .map(|status| status.code())
        .map_err(|e| e.to_string())
}

/// The command lines are PowerShell (they come from core's `commands_for`): Windows runs them with it. Elsewhere
/// they run in `sh`, which cannot parse core's PowerShell-only guard line, so that one is left out.
fn shell(commands: &[String]) -> Command {
    if cfg!(windows) {
        let mut command = pi_rpc::command("powershell");
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
            ])
            .arg(commands.join("\n"));
        command
    } else {
        let script: Vec<&str> = commands
            .iter()
            .map(String::as_str)
            .filter(|l| !l.starts_with("if ($LASTEXITCODE"))
            .collect();
        let mut command = pi_rpc::command("sh");
        command
            .arg("-c")
            .arg(format!("set -e\n{}", script.join("\n")));
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn step(components: Vec<Component>, command: &str) -> Step {
        Step {
            components,
            commands: vec![command.to_string()],
        }
    }

    fn rows(latest: &str) -> Vec<Row> {
        vec![Row::new(Component::Gga, Some("1.0.0"), Some(latest))]
    }

    fn run_with(step: &Step, rows: &[Row], versions: &[Option<&str>]) -> (Vec<Ran>, Vec<String>) {
        let calls = Cell::new(0usize);
        let installed = |_: &Component| {
            let i = calls.get();
            calls.set(i + 1);
            versions[i.min(versions.len() - 1)].map(str::to_string)
        };
        let mut lines = Vec::new();
        let ran = run(step, rows, &installed, &mut |l| lines.push(l));
        (ran, lines)
    }

    #[test]
    fn a_command_that_changes_no_version_is_no_change_and_its_output_is_streamed() {
        let s = step(vec![Component::Gga], "echo ecosystem-fake-ok");
        let (ran, lines) = run_with(&s, &rows("1.0.0"), &[Some("1.0.0")]);
        assert_eq!(ran.len(), 1);
        assert_eq!(ran[0].verdict, Verdict::NoChange);
        assert!(lines.iter().any(|l| l == "ecosystem-fake-ok"), "{lines:?}");
        assert!(lines[0].starts_with("> echo"), "{lines:?}");
    }

    #[test]
    fn a_version_that_moved_is_updated_whatever_the_exit_code() {
        let s = step(vec![Component::Gga], "echo hi; exit 3");
        let (ran, lines) = run_with(&s, &rows("1.1.0"), &[Some("1.0.0"), Some("1.1.0")]);
        assert_eq!(
            ran[0].verdict,
            Verdict::Updated {
                from: Some("1.0.0".into()),
                to: "1.1.0".into()
            }
        );
        assert_eq!(
            (ran[0].before.as_deref(), ran[0].after.as_deref()),
            (Some("1.0.0"), Some("1.1.0"))
        );
        assert!(
            lines.iter().any(|l| l.contains("código de salida 3")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_version_still_behind_or_unreadable_is_failed() {
        let s = step(vec![Component::Gga], "echo hi");
        let (behind, _) = run_with(&s, &rows("1.1.0"), &[Some("1.0.0")]);
        assert_eq!(behind[0].verdict, Verdict::Failed);
        let (unreadable, _) = run_with(&s, &rows("1.1.0"), &[Some("1.0.0"), None]);
        assert_eq!(unreadable[0].verdict, Verdict::Failed);
    }

    #[test]
    fn every_component_of_a_shared_step_gets_its_own_verdict() {
        let s = step(vec![Component::Gga, Component::Engram], "echo hi");
        let rows = vec![
            Row::new(Component::Gga, Some("1.0.0"), Some("1.0.0")),
            Row::new(Component::Engram, Some("1.0.0"), Some("2.0.0")),
        ];
        // before: gga 1.0.0, engram 1.0.0; after: gga 1.0.0, engram 2.0.0
        let (ran, _) = run_with(
            &s,
            &rows,
            &[Some("1.0.0"), Some("1.0.0"), Some("1.0.0"), Some("2.0.0")],
        );
        assert_eq!(ran[0].verdict, Verdict::NoChange);
        assert!(matches!(ran[1].verdict, Verdict::Updated { .. }));
    }

    #[test]
    fn the_self_update_is_left_to_the_app() {
        let s = Step {
            components: vec![Component::Gpui],
            commands: vec![],
        };
        let (ran, lines) = run_with(&s, &[], &[Some("0.1.0")]);
        assert!(ran.is_empty() && lines.is_empty());
    }
}
