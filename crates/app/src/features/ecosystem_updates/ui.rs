//! Native ecosystem radar. Its retained model outlives the dialog; blocking
//! probes, history reads and ordered commands never run on the UI thread.

use std::collections::{BTreeMap, VecDeque};

use gentle_core::ecosystem_updates::{
    Component, Row, Status, Step, Verdict, pending_rows, plan_all,
};
use gpui_kit::component::Disableable;
use gpui_kit::component::{
    Sizable, WindowExt,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::Snapshot;
use crate::features::app_update;
use crate::shared::ui;

struct Ecosystem(Entity<Radar>);
impl Global for Ecosystem {}

#[derive(Default)]
struct Detail {
    undoable: bool,
    last: Option<String>,
}

pub(crate) struct Radar {
    snapshot: Option<Snapshot>,
    details: BTreeMap<String, Detail>,
    busy: bool,
    activity: String,
    output: VecDeque<String>,
    results: BTreeMap<String, String>,
    awaiting_gpui: bool,
    _job: Task<()>,
    _updater: Subscription,
}

enum Event {
    Output(String),
    Result(Component, String),
}

fn details(rows: &[Row]) -> BTreeMap<String, Detail> {
    rows.iter()
        .map(|row| {
            (
                row.component.id(),
                Detail {
                    undoable: super::can_undo(&row.component),
                    last: super::last_result(&row.component),
                },
            )
        })
        .collect()
}

pub fn init(cx: &mut App) {
    let radar = cx.new(|cx| Radar {
        snapshot: None,
        details: BTreeMap::new(),
        busy: false,
        activity: String::new(),
        output: VecDeque::new(),
        results: BTreeMap::new(),
        awaiting_gpui: false,
        _job: Task::ready(()),
        _updater: cx.observe_global::<app_update::AppUpdate>(|_, cx| cx.notify()),
    });
    cx.set_global(Ecosystem(radar.clone()));
    radar.update(cx, |radar, cx| radar.refresh(false, cx));
}

pub(crate) fn model(cx: &App) -> Entity<Radar> {
    cx.global::<Ecosystem>().0.clone()
}

/// Keep the pending indicator separate from the release updater's own status.
pub fn badge(cx: &App) -> Option<String> {
    let radar = model(cx);
    let count = radar.read(cx).pending();
    (count > 0).then(|| format!("↑ {count} actualizaciones"))
}

pub fn open(window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let radar = model(cx);
    let focus = window.focused(cx);
    window.open_dialog(cx, move |dialog, window, _| {
        let width = (window.viewport_size().width - px(32.)).min(window.rem_size() * 47.5);
        let focus = focus.clone();
        dialog
            .title("Actualizaciones del ecosistema")
            .width(width)
            .max_w(width)
            .close_button(true)
            .keyboard(true)
            .on_close(move |_, window, cx| {
                if let Some(focus) = &focus {
                    window.focus(focus, cx);
                }
            })
            .child(radar.clone())
    });
}

impl Radar {
    pub(crate) fn notice(&self) -> Option<String> {
        super::pending_notice(self.rows())
    }

    fn rows(&self) -> &[Row] {
        self.snapshot
            .as_ref()
            .map_or(&[], |snapshot| snapshot.rows.as_slice())
    }

    fn pending(&self) -> usize {
        pending_rows(self.rows()).len()
    }

    fn refresh(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.activity = "Buscando actualizaciones…".into();
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            if !force {
                let cached = cx
                    .background_executor()
                    .spawn(async { super::cached() })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        this.snapshot = cached;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let (snapshot, details) = cx
                .background_executor()
                .spawn(async move {
                    let snapshot = super::check(force);
                    let details = details(&snapshot.rows);
                    (snapshot, details)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.snapshot = Some(snapshot);
                this.details = details;
                this.busy = false;
                this.activity.clear();
                cx.notify();
            });
        });
    }

    fn updater_busy(cx: &App) -> bool {
        app_update::status(cx).busy()
    }

    fn run(&mut self, steps: Vec<Step>, undo: Option<Component>, cx: &mut Context<Self>) {
        if self.busy || Self::updater_busy(cx) || (steps.is_empty() && undo.is_none()) {
            return;
        }
        self.busy = true;
        self.awaiting_gpui = false;
        self.output.clear();
        self.results.clear();
        self.activity = if undo.is_some() {
            "Deshaciendo…"
        } else {
            "Actualizando…"
        }
        .into();
        let rows = self.rows().to_vec();
        let (tx, rx) = smol::channel::bounded(64);
        let work = cx.background_executor().spawn(async move {
            let mut progress = |line: String| {
                let _ = tx.send_blocking(Event::Output(line));
            };
            let mut gpui = false;
            if let Some(component) = undo {
                let result = super::undo(&component, &mut progress)
                    .map(|verdict| result_label(&verdict))
                    .unwrap_or_else(|error| error);
                let _ = tx.send_blocking(Event::Result(component, result));
            } else {
                for step in steps {
                    if step.is_self_update() {
                        gpui = true;
                        break;
                    }
                    let title = step
                        .components
                        .iter()
                        .map(super::component_name)
                        .collect::<Vec<_>>()
                        .join(", ");
                    progress(format!("Actualizando {title}…"));
                    let results = super::run_step(&step, &rows, &mut progress);
                    let failed = results
                        .iter()
                        .any(|(_, verdict)| matches!(verdict, Verdict::Failed));
                    for (component, verdict) in results {
                        let _ = tx.send_blocking(Event::Result(component, result_label(&verdict)));
                    }
                    if failed {
                        progress("Lote detenido: revisá el resultado antes de continuar.".into());
                        break;
                    }
                }
            }
            drop(tx);
            let snapshot = super::check(true);
            let details = details(&snapshot.rows);
            (snapshot, details, gpui)
        });
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this
                    .update(cx, |this, cx| {
                        match event {
                            Event::Output(line) => {
                                this.output.push_back(line.chars().take(1200).collect());
                                if this.output.len() > 32 {
                                    this.output.pop_front();
                                }
                            }
                            Event::Result(component, result) => {
                                this.results.insert(component.id(), result);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let (snapshot, details, gpui) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.snapshot = Some(snapshot);
                this.details = details;
                this.busy = false;
                this.activity.clear();
                this.awaiting_gpui = gpui;
                // Results remain on screen. Only the explicit GPUI action below
                // may install/restart (or rebuild a source working tree).
                if gpui && !app_update::status(cx).busy() {
                    app_update::check(true, cx);
                }
                cx.notify();
            });
        });
    }

    fn update_gpui(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if matches!(app_update::status(cx), app_update::Status::Ready { .. }) {
            app_update::restart(cx);
        } else if app_update::status(cx).installable().is_some() {
            app_update::install(cx);
        } else {
            app_update::check(true, cx);
        }
    }

    fn row(&self, row: &Row, cx: &mut Context<Self>) -> Div {
        let component = row.component.clone();
        let id = component.id();
        let detail = self.details.get(&id);
        let manual = matches!(component, Component::Dots);
        let gpui = matches!(component, Component::Gpui);
        let blocked = self.busy || Self::updater_busy(cx);
        let undoable = detail.is_some_and(|detail| detail.undoable);
        let result = self
            .results
            .get(&id)
            .cloned()
            .or_else(|| detail.and_then(|detail| detail.last.clone()));
        let mut content = v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(ui::surface())
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(ui::fg())
                            .child(super::component_name(&component)),
                    )
                    .child(ui::chip(
                        if manual {
                            "Manual"
                        } else {
                            status_label(row.status)
                        },
                        if row.status.is_pending() {
                            ui::accent()
                        } else {
                            ui::muted()
                        },
                    )),
            )
            .child(
                div()
                    .min_w_0()
                    .text_sm()
                    .text_color(ui::muted())
                    .child(format!(
                        "{} → {}",
                        row.installed.as_deref().unwrap_or("No instalado"),
                        row.latest.as_deref().unwrap_or("Sin verificar")
                    )),
            );
        if let Some(result) = result {
            content = content.child(div().text_sm().text_color(ui::fg()).child(result));
        }
        let label = if gpui { gpui_action(cx) } else { "Actualizar" };
        let can_update = if gpui {
            !self.busy && !gpui_action_busy(cx)
        } else {
            !blocked && row.status.is_pending() && !plan_all(std::slice::from_ref(row)).is_empty()
        };
        let undo_component = component.clone();
        content.child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new(SharedString::from(format!("update-{id}")))
                        .small()
                        .label(if manual { "Abrir instrucciones" } else { label })
                        .disabled(if manual { false } else { !can_update })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if manual {
                                cx.open_url(
                                    "https://github.com/Gentleman-Programming/Gentleman.Dots",
                                );
                            } else if gpui {
                                this.update_gpui(cx);
                            } else if let Some(row) = this
                                .rows()
                                .iter()
                                .find(|row| row.component.id() == component.id())
                            {
                                this.run(plan_all(std::slice::from_ref(row)), None, cx);
                            }
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("undo-{id}")))
                        .ghost()
                        .small()
                        .label("Deshacer")
                        .disabled(blocked || !undoable)
                        .tooltip(if undoable {
                            "Restaurar la versión anterior registrada"
                        } else {
                            "No hay una restauración segura disponible para la última ejecución"
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run(Vec::new(), Some(undo_component.clone()), cx)
                        })),
                ),
        )
    }
}

impl Render for Radar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows().to_vec();
        let count = self.pending();
        let age = self.snapshot.as_ref().map_or_else(
            || "Todavía sin buscar".into(),
            |snapshot| {
                let minutes = super::now_ms().saturating_sub(snapshot.checked_at_ms) / 60_000;
                let label = if minutes == 0 {
                    "Última búsqueda: recién".into()
                } else {
                    format!("Última búsqueda: hace {minutes} min")
                };
                if snapshot.is_fresh(super::now_ms()) {
                    label
                } else {
                    format!("{label} · caché anterior")
                }
            },
        );
        let height = (window.viewport_size().height - window.rem_size() * 12.).max(px(80.));
        v_flex().w_full().min_w_0().gap_3().max_h(height)
            .child(h_flex().w_full().flex_wrap().gap_2()
                .child(Button::new("ecosystem-check").small().label("Buscar ahora")
                    .disabled(self.busy || Self::updater_busy(cx))
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(true, cx))))
                .child(Button::new("ecosystem-all").primary().small().label(format!("Actualizar todo ({count})"))
                    .disabled(self.busy || Self::updater_busy(cx) || plan_all(&rows).is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.run(plan_all(this.rows()), None, cx)))))
            .child(div().text_sm().text_color(ui::muted()).child(age))
            .when(!self.activity.is_empty(), |view| view.child(div().text_sm().text_color(ui::fg()).child(self.activity.clone())))
            .child(v_flex().id("ecosystem-scroll").w_full().min_w_0().min_h_0().flex_1().overflow_y_scroll().gap_2()
                .when(rows.is_empty(), |view| view.child(div().text_color(ui::muted()).child(if self.busy { "Leyendo componentes…" } else { "No se pudieron obtener componentes. Volvé a buscar." })))
                .children(rows.iter().map(|row| self.row(row, cx)))
                .when(self.awaiting_gpui, |view| view.child(div().text_sm().text_color(ui::fg()).child("El lote terminó. Revisá los resultados arriba y continuá con GPUI al final. Reconstruir GPUI reinicia la app.")))
                .child(div().text_sm().text_color(ui::muted()).child(gpui_status(cx)))
                .when(!self.output.is_empty(), |view| view.child(v_flex().min_w_0().gap_1().p_3().rounded_lg().bg(ui::well())
                    .child(div().text_sm().text_color(ui::fg()).child("Salida reciente"))
                    .children(self.output.iter().map(|line| div().text_sm().text_color(ui::muted()).child(line.clone()))))))
    }
}

fn status_label(status: Status) -> &'static str {
    match status {
        Status::Current => "Al día",
        Status::Outdated => "Actualización disponible",
        Status::Missing => "No instalado",
        Status::Unknown => "Sin verificar",
    }
}

fn result_label(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Updated { from, to } => {
            format!("{} → {to}", from.as_deref().unwrap_or("No instalado"))
        }
        Verdict::NoChange => "Sin cambios".into(),
        Verdict::Failed => "No se pudo verificar la actualización".into(),
    }
}

fn gpui_action_busy(cx: &App) -> bool {
    matches!(
        app_update::status(cx),
        app_update::Status::Checking
            | app_update::Status::Downloading { .. }
            | app_update::Status::Installing(_)
    )
}

fn gpui_action(cx: &App) -> &'static str {
    if matches!(app_update::status(cx), app_update::Status::Ready { .. }) {
        "Reiniciar GPUI"
    } else if app_update::status(cx).installable().is_some() {
        "Actualizar GPUI"
    } else {
        "Buscar versión de GPUI"
    }
}

fn gpui_status(cx: &App) -> String {
    match app_update::status(cx) {
        app_update::Status::Checking => "GPUI: buscando versión…".into(),
        app_update::Status::Available(release) => format!("GPUI {} disponible", release.version),
        app_update::Status::Downloading { done, total, .. } => format!(
            "GPUI: descargando {done} / {} bytes",
            total.map_or_else(|| "?".into(), |total| total.to_string())
        ),
        app_update::Status::Installing(_) => "GPUI: instalando…".into(),
        app_update::Status::Ready { .. } => {
            "GPUI instalado. Reiniciá cuando hayas revisado los resultados.".into()
        }
        app_update::Status::Failed { problem, .. } => format!("GPUI: {}", problem.message),
        app_update::Status::UpToDate => "GPUI está al día.".into(),
        app_update::Status::Skipped(version) => {
            format!("GPUI {version}: versión omitida. Buscar ahora permite revisarla.")
        }
        app_update::Status::Idle => "GPUI: sin verificar.".into(),
    }
}

#[cfg(test)]
mod tests {
    use gentle_core::ecosystem_updates::{Status, Verdict};

    #[test]
    fn ecosystem_unknown_is_not_reported_as_current() {
        assert_eq!(super::status_label(Status::Unknown), "Sin verificar");
        assert_eq!(super::status_label(Status::Missing), "No instalado");
        assert_eq!(super::status_label(Status::Current), "Al día");
    }

    #[test]
    fn ecosystem_results_describe_observed_versions_not_successful_exit() {
        assert_eq!(
            super::result_label(&Verdict::Failed),
            "No se pudo verificar la actualización"
        );
        assert_eq!(super::result_label(&Verdict::NoChange), "Sin cambios");
        assert_eq!(
            super::result_label(&Verdict::Updated {
                from: Some("1.0".into()),
                to: "2.0".into()
            }),
            "1.0 → 2.0"
        );
        assert_eq!(
            super::result_label(&Verdict::Updated {
                from: None,
                to: "2.0".into()
            }),
            "No instalado → 2.0"
        );
    }
}
