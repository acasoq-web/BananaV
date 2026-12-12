//! Barras acima das faixas: região de loop, régua e marcadores/regiões,
//! e a caixa de timecode no canto.

use crate::i18n::tr;
use bv_core::{FrameRate, Tick, TimeRange};
use bv_timeline::{MarkerId, Project};

use super::{Layout, TimelineView};
use crate::app::BananaApp;
use crate::cursors::{self, Cursor};
use crate::egui::{self, Align2, FontId, Rect, Sense, Shape, Stroke, pos2};
use crate::theme;

/// How near the loop region's start or end (points) a press takes that
/// edge.
const LOOP_EDGE: f32 = 5.0;

/// What the pointer is over in the bars above the tracks (the loop
/// region's, the ruler, the marker bar, the CD layout and command bars),
/// or what a drag there holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BarSpot {
    /// The loop region's start or end: the time selection's edges.
    LoopEdge,
    /// What a drag moves along the bar: a marker's or a region's flag, a
    /// CD layout or command tag, the loop region by its middle.
    Movable,
    /// Anything else: an empty spot, the ruler.
    Other,
}

/// The pointer over `spot` (`None`: the arrow), as VEGAS's marker and loop
/// bars show it: ↔ on the loop region's edges, the arrow with ↔ on what a
/// drag moves, the arrow elsewhere and on the ruler.
fn bar_pointer(spot: BarSpot) -> Option<Cursor> {
    match spot {
        BarSpot::LoopEdge => Some(Cursor::ResizeEw),
        BarSpot::Movable => Some(Cursor::ArrowLeftRight),
        BarSpot::Other => None,
    }
}

/// Shows the pointer over `spot` this frame (the arrow needs nothing).
pub(crate) fn show(ctx: &egui::Context, spot: BarSpot) {
    if let Some(c) = bar_pointer(spot) {
        cursors::set(ctx, c);
    }
}

/// What `drag` holds: while it lasts the pointer it began with stays, as
/// VEGAS's.
fn drag_spot(drag: &BarDrag) -> BarSpot {
    match drag {
        BarDrag::LoopStart | BarDrag::LoopEnd => BarSpot::LoopEdge,
        BarDrag::LoopMove { .. }
        | BarDrag::Marker { .. }
        | BarDrag::Cd { .. }
        | BarDrag::Command { .. }
        | BarDrag::Picked => BarSpot::Movable,
        BarDrag::LoopCreate { .. } | BarDrag::Scrub => BarSpot::Other,
    }
}

/// Where `x` is on the loop region's bar, the region spanning `x0..x1` on
/// the screen: on its start or end (as a press there takes them), within
/// it, or outside it (or there is none).
fn loop_spot(x: f32, region: Option<(f32, f32)>) -> BarSpot {
    let Some((x0, x1)) = region else {
        return BarSpot::Other;
    };
    if (x - x0).abs() <= LOOP_EDGE || (x - x1).abs() <= LOOP_EDGE {
        BarSpot::LoopEdge
    } else if x > x0 && x < x1 {
        BarSpot::Movable
    } else {
        BarSpot::Other
    }
}

pub(crate) enum BarDrag {
    LoopCreate {
        anchor: Tick,
    },
    LoopMove {
        grab: Tick,
        len: Tick,
    },
    LoopStart,
    LoopEnd,
    Scrub,
    Marker {
        id: MarkerId,
        region_end: bool,
    },
    /// A tag of the CD layout bar (`whole`: Alt moves the whole track);
    /// `grab`: how far from its time it was taken.
    Cd {
        tag: super::marker_bars::CdTag,
        whole: bool,
        grab: Tick,
    },
    /// A command marker's flag.
    Command {
        id: MarkerId,
        grab: Tick,
    },
    /// The Marker Tool's picked tags, together.
    Picked,
}

/// Marcador ou borda de região sob o ponteiro na barra de marcadores.
fn marker_at(view: &TimelineView, l: &Layout, p: &Project, x: f32) -> Option<(MarkerId, bool)> {
    let near = |t: Tick| (view.x_of(l, t) - x).abs() <= 6.0;
    p.markers
        .iter()
        .find(|m| near(m.time) || (x > view.x_of(l, m.time) && x < view.x_of(l, m.time) + 19.0))
        .map(|m| (m.id, false))
        .or_else(|| {
            p.regions.iter().find_map(|r| {
                if near(r.range.start) {
                    Some((r.id, false))
                } else if near(r.range.end()) {
                    Some((r.id, true))
                } else {
                    None
                }
            })
        })
}

/// Whether `x` is on the loop region spanning `x0..x1` on the screen (its
/// handles included).
fn on_region(x: f32, (x0, x1): (f32, f32)) -> bool {
    x >= x0 - LOOP_EDGE && x <= x1 + LOOP_EDGE
}

/// The loop region a double-click on its bar leaves: none when there is
/// one (the maintainer's rule: a double-click takes it away, always), the
/// whole project when there is none.
fn after_double_click(project: &Project) -> Option<TimeRange> {
    if project.loop_region.is_some_and(|r| r.duration > Tick::ZERO) {
        return None;
    }
    let all = TimeRange::new(Tick::ZERO, project.duration());
    (all.duration > Tick::ZERO).then_some(all)
}

/// The time between the markers and the regions' ends around `t` — the
/// project's start and end where there is none on a side —, as a
/// double-click on VEGAS's marker bar selects it (with no marker at all,
/// the whole project). `None` when there is no time there.
fn between_markers(project: &Project, t: Tick) -> Option<TimeRange> {
    let points = project.markers.iter().map(|m| m.time).chain(
        project
            .regions
            .iter()
            .flat_map(|r| [r.range.start, r.range.end()]),
    );
    let mut before = Tick::ZERO;
    let mut after: Option<Tick> = None;
    for p in points {
        if p <= t {
            before = before.max(p);
        } else {
            after = Some(after.map_or(p, |a| a.min(p)));
        }
    }
    let end = after.unwrap_or_else(|| project.duration());
    (end > before).then(|| TimeRange::from_bounds(before, end))
}

/// Whether `drag` makes or changes the loop region.
fn on_loop(drag: &Option<BarDrag>) -> bool {
    matches!(
        drag,
        Some(
            BarDrag::LoopCreate { .. }
                | BarDrag::LoopMove { .. }
                | BarDrag::LoopStart
                | BarDrag::LoopEnd
        )
    )
}

pub(crate) fn interact(
    view: &mut TimelineView,
    ui: &mut egui::Ui,
    app: &mut BananaApp,
    l: &Layout,
) {
    let project = app.project_snapshot();
    let pointer = ui.input(|i| i.pointer.latest_pos());

    // The time display's menu: what it shows.
    let tc = ui.interact(l.tc_box, ui.id().with("caixa-tempo-menu"), Sense::click());
    tc.context_menu(|ui| {
        use crate::sync::TimeDisplay;
        for (mode, label) in [
            (TimeDisplay::Cursor, tr("Time at Cursor")),
            (TimeDisplay::MtcIn, tr("MIDI Timecode In")),
            (TimeDisplay::MtcOut, tr("MIDI Timecode Out")),
            (TimeDisplay::ClockOut, tr("MIDI Clock Out")),
        ] {
            if crate::widgets::radio(ui, app.time_display == mode, label).clicked() {
                app.time_display = mode;
                ui.close();
            }
        }
        ui.separator();
        // The ruler's formats, as Options › Ruler Time Format.
        crate::menus::sub(ui, tr("Time Format"), true, |ui| {
            use crate::timefmt::RulerFormatExt;
            for r in crate::timefmt::RulerFormat::ALL {
                if crate::widgets::radio(ui, app.effective_ruler_format() == r, r.label()).clicked()
                {
                    app.modify(|p| p.settings.ruler_format = Some(r));
                    ui.close();
                }
            }
        });
        // Colors of their own, for the interface type in use.
        let key = format!("{:?}", theme::interface());
        let colors = app
            .settings
            .time_display_colors
            .get(&key)
            .copied()
            .unwrap_or_default();
        for (background, label, now) in [
            (false, tr("Text Color"), colors.text),
            (true, tr("Background Color"), colors.background),
        ] {
            crate::menus::sub(ui, label, true, |ui| {
                if crate::widgets::radio(ui, now.is_none(), tr("Default")).clicked() {
                    let c = app
                        .settings
                        .time_display_colors
                        .entry(key.clone())
                        .or_default();
                    if background {
                        c.background = None;
                    } else {
                        c.text = None;
                    }
                    let _ = app.settings.save();
                    ui.close();
                }
                if crate::widgets::radio(ui, now.is_some(), tr("Custom…")).clicked() {
                    let start = now.unwrap_or(if background {
                        theme::panel_dark().to_array()
                    } else {
                        theme::text().to_array()
                    });
                    app.time_display_color = Some((
                        background,
                        crate::color_picker::ColorPicker::new(label, start),
                    ));
                    ui.close();
                }
            });
        }
    });

    // The loop region's bar; and the marker bar over it, where a drag
    // from a spot with no flag makes the time selection too, as VEGAS's.
    let lb = ui.interact(
        l.loop_bar,
        ui.id().with("barra-loop"),
        Sense::click_and_drag(),
    );
    let mb = ui.interact(
        l.marker_bar,
        ui.id().with("barra-marcadores"),
        Sense::click_and_drag(),
    );
    let region = project.loop_region;
    let edge_hit = |x: f32, t: Tick| (view.x_of(l, t) - x).abs() <= LOOP_EDGE;
    let loop_hovered = lb.hovered();
    if lb.drag_started()
        && let Some(o) = ui.input(|i| i.pointer.press_origin())
    {
        let t = view.time_at(l, o.x).max(Tick::ZERO);
        view.bar_drag = Some(match region {
            Some(r) if edge_hit(o.x, r.start) => BarDrag::LoopStart,
            Some(r) if edge_hit(o.x, r.end()) => BarDrag::LoopEnd,
            Some(r) if r.contains(t) => BarDrag::LoopMove {
                grab: t - r.start,
                len: r.duration,
            },
            _ => {
                let anchor = view.snap(app, &project, t, &[Tick::ZERO], &[]);
                BarDrag::LoopCreate { anchor }
            }
        });
    }
    if mb.drag_started()
        && !view.marker_tool.active
        && let Some(o) = ui.input(|i| i.pointer.press_origin())
        && marker_at(view, l, &project, o.x).is_none()
    {
        let t = view.time_at(l, o.x).max(Tick::ZERO);
        let anchor = view.snap(app, &project, t, &[Tick::ZERO], &[]);
        view.bar_drag = Some(BarDrag::LoopCreate { anchor });
    }
    if (lb.dragged() || mb.dragged())
        && let Some(p) = pointer
        && on_loop(&view.bar_drag)
    {
        let x = view.edge_scroll_x(ui, l, p.x);
        let Some(drag) = &view.bar_drag else {
            return;
        };
        let t = view.time_at(l, x).max(Tick::ZERO);
        let new = match *drag {
            BarDrag::LoopCreate { anchor } => {
                let t = view.snap(app, &project, t, &[Tick::ZERO], &[]);
                Some(TimeRange::from_bounds(anchor.min(t), anchor.max(t)))
            }
            BarDrag::LoopMove { grab, len } => {
                let s = view.snap(
                    app,
                    &project,
                    (t - grab).max(Tick::ZERO),
                    &[Tick::ZERO, len],
                    &[],
                );
                Some(TimeRange::new(s, len))
            }
            BarDrag::LoopStart => region.map(|r| {
                let s = view.snap(app, &project, t, &[Tick::ZERO], &[]).min(r.end());
                TimeRange::from_bounds(s, r.end())
            }),
            BarDrag::LoopEnd => region.map(|r| {
                let e = view.snap(app, &project, t, &[Tick::ZERO], &[]).max(r.start);
                TimeRange::from_bounds(r.start, e)
            }),
            _ => None,
        };
        if let Some(r) = new {
            let r = (r.duration > Tick::ZERO).then_some(r);
            app.modify_merged(lb.id, |p| p.loop_region = r);
            app.hidden_selection = None;
        }
    }
    if lb.drag_stopped() || (mb.drag_stopped() && on_loop(&view.bar_drag)) {
        view.bar_drag = None;
        view.snap_line = None;
        app.restart_if_playing();
    }
    // Clicks counted in pairs and as slow as the system's double-click
    // (egui's own missed some).
    if crate::widgets::double_click(ui, &lb) {
        app.set_loop_region(after_double_click(&project));
    }
    // A right-click on the loop region, in its bar, removes it.
    if lb.secondary_clicked()
        && let Some(r) = region.filter(|r| r.duration > Tick::ZERO)
        && let Some(p) = lb.interact_pointer_pos()
        && on_region(p.x, (view.x_of(l, r.start), view.x_of(l, r.end())))
    {
        app.set_loop_region(None);
    }
    lb.on_hover_text(tr(
        "Drag to create the loop region · double-click: remove it (with none, the whole project) · right-click on it: remove it",
    ));

    // Ruler: a click or a drag moves the cursor, and playback with it.
    // Dragging holds playback; it goes on from where the mouse is let go,
    // like VEGAS's. While playing, each needle's head can be grabbed on its
    // own: the playback position's triangle, the edit cursor's flag. The
    // pointer stays the arrow there, as on VEGAS's ruler.
    let ruler = ui.interact(l.ruler, ui.id().with("regua"), Sense::click_and_drag());
    // From the press on, as VEGAS's: the needle comes to the mouse at once
    // and follows every move (egui's drag starts only some pixels away,
    // which left it behind, then made it jump). A click is a press let go
    // where it was: both needles go there, playback going on from there.
    let held = ruler.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
    if held && view.needle.is_none() {
        let which = ui
            .input(|i| i.pointer.press_origin())
            .and_then(|o| view.needle_head(app, l, o.x))
            .unwrap_or(super::Needle::Both);
        view.needle = Some(which);
        if which != super::Needle::Cursor {
            app.hold_playback();
        }
    }
    if held && let Some(p) = pointer {
        // Onto event edges and markers, like VEGAS's (Shift: free); at the
        // tracks' edge the view runs on.
        let x = view.edge_scroll_x(ui, l, p.x);
        let t = view.snap_cursor(app, &project, view.time_at(l, x).max(Tick::ZERO));
        match view.needle {
            Some(super::Needle::Cursor) => app.seek(t),
            Some(super::Needle::Playhead) => app.move_playhead(t),
            _ => {
                app.seek(t);
                app.move_playhead(t);
            }
        }
        view.bar_drag = Some(BarDrag::Scrub);
    }
    if !held && view.needle.is_some() && matches!(view.bar_drag, Some(BarDrag::Scrub)) {
        app.release_playback();
        view.needle = None;
        view.bar_drag = None;
        view.snap_line = None;
    }
    // Its shortcut menu, as VEGAS's: the formats and the ruler's times.
    ruler.context_menu(|ui| {
        use crate::commands::Cmd;
        for r in crate::timefmt::RulerFormat::ALL {
            crate::menus::cmd(ui, app, Cmd::Ruler(r));
        }
        ui.separator();
        crate::menus::cmd(ui, app, Cmd::SetTimeAtCursor);
        crate::menus::cmd(ui, app, Cmd::SetProjectTime);
        crate::menus::cmd(ui, app, Cmd::SetProjectTempo);
    });

    // The marker bar's flags.
    if mb.drag_started()
        && let Some(o) = ui.input(|i| i.pointer.press_origin())
        && let Some((id, region_end)) = marker_at(view, l, &project, o.x)
    {
        if view.marker_tool.active {
            // The Marker Tool moves its picked tags together.
            let at = view.time_at(l, o.x);
            super::marker_tool::start_drag(
                view,
                &project,
                super::marker_tool::MarkerBar::Markers,
                id,
                at,
            );
        } else {
            view.bar_drag = Some(BarDrag::Marker { id, region_end });
        }
    }
    if mb.dragged()
        && let Some(p) = pointer
        && matches!(view.bar_drag, Some(BarDrag::Picked))
    {
        let x = view.edge_scroll_x(ui, l, p.x);
        let now = view.time_at(l, x);
        super::marker_tool::drag(view, app, &project, now, mb.id);
    }
    if mb.dragged()
        && let Some(p) = pointer
        && let Some(BarDrag::Marker { id, region_end }) = view.bar_drag
    {
        let x = view.edge_scroll_x(ui, l, p.x);
        let t = view.snap(
            app,
            &project,
            view.time_at(l, x).max(Tick::ZERO),
            &[Tick::ZERO],
            &[],
        );
        app.modify_merged(mb.id, |p| {
            if let Some(r) = p.regions.iter_mut().find(|r| r.id == id) {
                r.range = if region_end {
                    TimeRange::from_bounds(r.range.start, t.max(r.range.start))
                } else {
                    TimeRange::from_bounds(t.min(r.range.end()), r.range.end())
                };
            } else {
                p.move_marker(id, t);
            }
        });
    }
    if mb.drag_stopped() {
        super::marker_tool::end_drag(view);
        view.bar_drag = None;
        view.snap_line = None;
    }
    if let Some(p) = pointer {
        let hit = marker_at(view, l, &project, p.x);
        if mb.clicked() {
            super::marker_bars::pick(
                view,
                ui,
                &project,
                super::marker_tool::MarkerBar::Markers,
                hit.map(|h| h.0),
            );
        }
        if mb.clicked()
            && let Some((id, end)) = hit
        {
            let t = project
                .markers
                .iter()
                .find(|m| m.id == id)
                .map(|m| m.time)
                .or_else(|| {
                    project
                        .regions
                        .iter()
                        .find(|r| r.id == id)
                        .map(|r| if end { r.range.end() } else { r.range.start })
                });
            if let Some(t) = t {
                app.seek(t);
            }
        }
        // Clicks counted in pairs, as the loop bar's.
        if crate::widgets::double_click(ui, &mb) {
            match hit {
                Some((id, _)) => {
                    let name = project
                        .markers
                        .iter()
                        .find(|m| m.id == id)
                        .map(|m| m.name.clone())
                        .or_else(|| {
                            project
                                .regions
                                .iter()
                                .find(|r| r.id == id)
                                .map(|r| r.name.clone())
                        })
                        .unwrap_or_default();
                    app.dialogs.rename = Some((id, name));
                }
                // Between flags, as VEGAS's: the time between the two
                // markers around the click selected (the whole project
                // with none).
                None => {
                    let t = view.time_at(l, p.x).max(Tick::ZERO);
                    if let Some(r) = between_markers(&project, t) {
                        app.set_loop_region(Some(r));
                    }
                }
            }
        }
        if mb.secondary_clicked() {
            view.context =
                super::lanes::ContextTarget::Marker(hit.map(|h| h.0), view.time_at(l, p.x));
        }
    }
    // The pointer, as VEGAS's bars show it: what a press does where it is,
    // and while a drag lasts (its button held) what the drag does.
    let held = ui.input(|i| i.pointer.any_down());
    let spot = match &view.bar_drag {
        Some(d) if held => Some(drag_spot(d)),
        _ => pointer.and_then(|p| {
            if loop_hovered {
                let x = |t: Tick| view.x_of(l, t);
                Some(loop_spot(p.x, region.map(|r| (x(r.start), x(r.end())))))
            } else if mb.hovered() {
                Some(if marker_at(view, l, &project, p.x).is_some() {
                    BarSpot::Movable
                } else {
                    BarSpot::Other
                })
            } else {
                None
            }
        }),
    };
    if let Some(s) = spot {
        show(ui.ctx(), s);
    }
    mb.on_hover_text(tr(
        "Markers (M) and regions (R) · drag: time selection · double-click: selects between two markers (on a flag, renames it) · drag a flag to move it",
    ))
    .context_menu(|ui| {
        if let super::lanes::ContextTarget::Marker(hit, t) = view.context {
            match hit {
                Some(id) => {
                    if ui.button(tr("Rename…")).clicked() {
                        let name = project
                            .markers
                            .iter()
                            .find(|m| m.id == id)
                            .map(|m| m.name.clone())
                            .or_else(|| {
                                project
                                    .regions
                                    .iter()
                                    .find(|r| r.id == id)
                                    .map(|r| r.name.clone())
                            })
                            .unwrap_or_default();
                        app.dialogs.rename = Some((id, name));
                        ui.close();
                    }
                    if ui.button(tr("Delete")).clicked() {
                        app.remove_marker(id);
                        ui.close();
                    }
                }
                None => {
                    if ui.button(tr("Insert Marker Here")).clicked() {
                        let t = project.settings.frame_rate.snap_floor(t.max(Tick::ZERO));
                        app.modify(|p| p.add_marker(t));
                        ui.close();
                    }
                }
            }
        } else {
            ui.close();
        }
    });
}

/// Passo das marcas da régua em quadros (maior, menor).
pub(crate) fn ruler_step(view: &TimelineView, rate: FrameRate) -> (i64, i64) {
    let base = rate.timecode_base() as i64;
    let candidates = [
        1,
        2,
        5,
        10,
        base,
        2 * base,
        5 * base,
        10 * base,
        15 * base,
        30 * base,
        60 * base,
        120 * base,
        300 * base,
        600 * base,
        1800 * base,
        3600 * base,
    ];
    let frame_px = rate.frame_duration().0 as f64 / view.ticks_per_px;
    let major = candidates
        .iter()
        .copied()
        .find(|&c| c as f64 * frame_px >= 95.0)
        .unwrap_or(3600 * base);
    let minor = match major {
        m if m <= 2 => 1,
        m if m == base => (base / 6).max(1),
        m => m / 5,
    };
    (major, minor.max(1))
}

/// Steps of a Measures & Beats ruler, in beats (major, minor): majors a
/// whole number of measures apart, minors on beats when they fit.
pub(crate) fn beat_steps(view: &TimelineView, tempo: &bv_timeline::Tempo) -> (i64, i64) {
    let per_measure = tempo.beats_per_measure.max(1) as i64;
    let beat_px = tempo.beat().0 as f64 / view.ticks_per_px;
    let mut measures = 1i64;
    while (measures * per_measure) as f64 * beat_px < 95.0 && measures < 1 << 20 {
        measures *= 2;
    }
    let major = measures * per_measure;
    let minor = if beat_px >= 8.0 {
        1
    } else if per_measure as f64 * beat_px >= 8.0 {
        per_measure
    } else {
        (major / 4).max(1)
    };
    (major, minor)
}

pub(crate) fn paint(
    view: &TimelineView,
    ui: &egui::Ui,
    app: &BananaApp,
    l: &Layout,
    project: &Project,
    prerendered: &[TimeRange],
) {
    let painter = ui.painter();
    let rate = project.settings.frame_rate;

    // The time display, like VEGAS's: white, on the right, with the grip
    // dots on the left.
    let own = app
        .settings
        .time_display_colors
        .get(&format!("{:?}", theme::interface()))
        .copied()
        .unwrap_or_default();
    let rgba = |c: [u8; 4]| egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]);
    let tc_back = own.background.map_or_else(theme::panel_dark, rgba);
    let tc_text = own.text.map_or_else(theme::text, rgba);
    painter.rect_filled(l.tc_box, 0.0, tc_back);
    for i in 0..5 {
        painter.circle_filled(
            pos2(l.tc_box.left() + 6.0, l.tc_box.top() + 8.0 + i as f32 * 4.0),
            1.0,
            theme::text_dim(),
        );
    }
    // What it shows (its right-click menu): the time, or MIDI timecode
    // coming in or going out.
    use crate::sync::{MtcStatus, TimeDisplay, timecode_text};
    let shown = match app.time_display {
        TimeDisplay::Cursor
            if app.effective_ruler_format() == crate::timefmt::RulerFormat::AudioCd =>
        {
            crate::timefmt::cd_track_time(project, app.display_time())
                .unwrap_or_else(|| app.ruler_text(app.display_time()))
        }
        TimeDisplay::Cursor => app.ruler_text(app.display_time()),
        TimeDisplay::MtcIn => match &app.chase.status {
            _ if !app.trigger_mtc => tr("MIDI Timecode In").to_string(),
            Some(MtcStatus::Locked(tc)) => timecode_text(*tc, app.settings.prefs.mtc_input_rate),
            Some(MtcStatus::WrongFormat) => tr("Wrong format").to_string(),
            _ => tr("Listening…").to_string(),
        },
        TimeDisplay::MtcOut => app
            .midi
            .generator
            .as_ref()
            .and_then(|g| g.sent.lock().ok().and_then(|s| *s))
            .map_or_else(
                || tr("MIDI Timecode Out").to_string(),
                |(tc, rate)| timecode_text(tc, rate),
            ),
        // MIDI clock counts beats: where it is, as measures and beats.
        TimeDisplay::ClockOut if app.generate_clock => {
            use crate::timefmt::RulerFormatExt;
            crate::timefmt::RulerFormat::MeasuresBeats.format(app.display_time(), project)
        }
        TimeDisplay::ClockOut => tr("MIDI Clock Out").to_string(),
    };
    // As VEGAS's: smaller when the track list is narrow, none at the color
    // bars' width.
    let full = if app.time_display == TimeDisplay::Cursor {
        22.0
    } else {
        16.0
    };
    let room = l.tc_box.width() - 16.0;
    let fits = |size: f32| {
        painter
            .layout_no_wrap(shown.clone(), FontId::proportional(size), tc_text)
            .size()
            .x
            <= room
    };
    if let Some(size) = [full, 13.0, 11.0].into_iter().find(|&s| fits(s)) {
        crate::widgets::fit_text(
            painter,
            pos2(l.tc_box.right() - 8.0, l.tc_box.center().y),
            Align2::RIGHT_CENTER,
            shown,
            FontId::proportional(size),
            tc_text,
            room,
        );
    }
    ui.interact(l.tc_box, ui.id().with("caixa-tempo"), egui::Sense::hover())
        .on_hover_text(trf!(
            "frame {} · {}",
            rate.frame_at(app.display_time()),
            crate::fmt::fps(rate)
        ));

    // The loop region's bar: a grey of its own, lighter under the pointer
    // (a drag there makes the loop region). The region as VEGAS's: a
    // lighter strip between yellow handles (fainter while Loop Playback is
    // off); while the timeline shows the selection, a yellow line with a
    // dark one beside it from each handle down to the timeline's bottom
    // (the tracks' tint within it is `lanes::paint`'s).
    let band = if ui.rect_contains_pointer(l.loop_bar) {
        theme::loop_band_hover()
    } else {
        theme::loop_band()
    };
    painter.rect_filled(l.loop_bar, 0.0, band);
    if let Some(r) = project.loop_region.filter(|r| r.duration > Tick::ZERO) {
        let (x0, x1) = (view.x_of(l, r.start), view.x_of(l, r.end()));
        let shown = |x: f32| x >= l.loop_bar.left() - 0.5 && x <= l.loop_bar.right() + 0.5;
        let strip = if app.loop_enabled {
            theme::loop_strip()
        } else {
            theme::loop_strip().gamma_multiply(0.7)
        };
        let handle = theme::loop_handle();
        let shade = theme::panel_dark();
        let lines = app.shown_selection().is_some();
        let bar = Rect::from_min_max(
            pos2(x0.max(l.loop_bar.left()), l.loop_bar.top()),
            pos2(x1.min(l.loop_bar.right()), l.loop_bar.bottom()),
        );
        if bar.width() > 0.0 {
            painter.rect_filled(bar, 0.0, strip);
        }
        // The lines from the bar's top to the tracks' bottom, over all.
        let down = painter.with_clip_rect(Rect::from_min_max(
            pos2(l.loop_bar.left(), l.loop_bar.top()),
            pos2(l.loop_bar.right(), l.lanes.bottom()),
        ));
        let top = l.loop_bar.top();
        let size = (l.loop_bar.height() - 2.0).round().max(5.0);
        for (x, toward) in [(x0, 1.0), (x1, -1.0)] {
            if !shown(x) {
                continue;
            }
            let x = x.round() + 0.5;
            if lines {
                // The dark line on the region's side, as VEGAS's.
                down.line_segment(
                    [pos2(x + toward, top), pos2(x + toward, l.lanes.bottom())],
                    Stroke::new(1.0, shade),
                );
                down.line_segment(
                    [pos2(x, top), pos2(x, l.lanes.bottom())],
                    Stroke::new(1.0, handle),
                );
            }
            // The handle: a right triangle a point under the bar's top,
            // toward the region's middle, its long side outlined dark.
            let top = top + 1.0;
            down.add(Shape::convex_polygon(
                vec![
                    pos2(x, top),
                    pos2(x + toward * size, top),
                    pos2(x, top + size),
                ],
                handle,
                Stroke::NONE,
            ));
            down.line_segment(
                [pos2(x + toward * size, top), pos2(x, top + size)],
                Stroke::new(1.0, shade),
            );
        }
    }
    // The marker bar's ground (its flags come last, over the bars).
    painter.rect_filled(l.marker_bar, 0.0, theme::panel());
    // Tools › Selectively Prerender Video: a bar at the top over each part
    // that plays from its file.
    for r in prerendered {
        let x0 = view.x_of(l, r.start).max(l.marker_bar.left());
        let x1 = view.x_of(l, r.end()).min(l.marker_bar.right());
        if x1 > x0 {
            let bar = Rect::from_min_max(
                pos2(x0, l.marker_bar.top()),
                pos2(x1, l.marker_bar.top() + 3.0),
            );
            painter.rect_filled(bar, 0.0, theme::prerendered());
        }
    }

    // Régua.
    painter.rect_filled(l.ruler, 0.0, theme::panel());
    let rp = painter.with_clip_rect(l.ruler);
    let end = view.time_at(l, l.ruler.right());
    if app.effective_ruler_format() == crate::timefmt::RulerFormat::MeasuresBeats {
        // Marks on beats and measures of the project tempo, counted from
        // the ruler's start time.
        let tempo = project.settings.tempo;
        let (major, minor) = beat_steps(view, &tempo);
        let beat = tempo.beat().0 as f64;
        let offset = project.ruler_offset;
        let at = |k: i64| Tick((k as f64 * beat).round() as i64) - offset;
        let first = ((view.view_start + offset).0 as f64 / beat).floor() as i64;
        let mut k = first.div_euclid(minor) * minor;
        while at(k) <= end {
            let t = at(k);
            let x = view.x_of(l, t);
            let is_major = k.rem_euclid(major) == 0;
            let h = if is_major { 9.0 } else { 4.0 };
            rp.line_segment(
                [pos2(x, l.ruler.bottom() - h), pos2(x, l.ruler.bottom())],
                Stroke::new(1.0, theme::text_dim()),
            );
            if is_major {
                rp.text(
                    pos2(x + 3.0, l.ruler.top() + 2.0),
                    Align2::LEFT_TOP,
                    app.ruler_text(t),
                    crate::interface_fonts::digits(10.5),
                    theme::text_dim(),
                );
            }
            k += minor;
        }
    }
    let rate = if app.effective_ruler_format() == crate::timefmt::RulerFormat::AudioCd {
        crate::timefmt::CD_FRAMES
    } else {
        rate
    };
    let (major, minor) = ruler_step(view, rate);
    let mut frame = rate.frame_at(view.view_start).div_euclid(minor) * minor;
    while app.effective_ruler_format() != crate::timefmt::RulerFormat::MeasuresBeats {
        let t = rate.frame_start(frame);
        if t > end {
            break;
        }
        let x = view.x_of(l, t);
        let is_major = frame % major == 0;
        let h = if is_major { 9.0 } else { 4.0 };
        rp.line_segment(
            [pos2(x, l.ruler.bottom() - h), pos2(x, l.ruler.bottom())],
            Stroke::new(1.0, theme::text_dim()),
        );
        if is_major {
            rp.text(
                pos2(x + 3.0, l.ruler.top() + 2.0),
                Align2::LEFT_TOP,
                app.ruler_text(t),
                crate::interface_fonts::digits(10.5),
                theme::text_dim(),
            );
        }
        frame += minor;
    }

    // Markers and regions, as VEGAS's (measured on the user's print): their
    // flags in the marker bar, at the top, each one's tail ending in the
    // loop region's bar under it; their lines — the flag's color between
    // two dark ones — down the ruler, and down the tracks always or only
    // while snapping is on (Options › Preferences › General: "Always draw
    // marker lines").
    let lines = app.settings.prefs.marker_lines || app.snapping;
    let across = |top: f32, bottom: f32| {
        Rect::from_min_max(
            pos2(l.marker_bar.left(), top),
            pos2(l.marker_bar.right(), bottom),
        )
    };
    let mp = painter.with_clip_rect(across(l.marker_bar.top(), l.loop_bar.bottom()));
    let down = painter.with_clip_rect(across(
        l.loop_bar.top(),
        if lines {
            l.lanes.bottom()
        } else {
            l.lanes.top()
        },
    ));
    // A region's flag at both its ends, a marker's at it, each with its
    // number (a name that is one, else its place), a name that is not one
    // after it.
    use crate::marker_flag::{self as flag, Kind};
    let size = flag::TIMELINE;
    // The flag's rectangle ends on the loop bar's first row, its tail on
    // its last.
    let top = l.loop_bar.top() - size.body() + 0.5;
    let tip = top + size.height - 1.0;
    let one = |x: f32, kind: Kind, number: &str, name: &str, picked: bool| {
        flag::paint_pole(&down, x, tip, l.lanes.bottom(), kind, size);
        // Its edge a point outside its pole, toward the pole's other side.
        let edge = if kind == Kind::RegionEnd { 1.0 } else { -1.0 };
        let f = flag::paint(&mp, x + edge, top, number, kind, size, picked);
        if kind != Kind::RegionEnd {
            flag::paint_name(&mp, f, name, size, kind);
        }
    };
    for (i, r) in project.regions.iter().enumerate() {
        let (x0, x1) = (view.x_of(l, r.range.start), view.x_of(l, r.range.end()));
        let picked = super::marker_tool::picked(view, super::marker_tool::MarkerBar::Markers, r.id);
        let (number, name) = flag_texts(&r.name, i);
        one(x0, Kind::RegionStart, &number, name, picked);
        one(x1, Kind::RegionEnd, &number, name, picked);
    }
    for (i, m) in project.markers.iter().enumerate() {
        let x = view.x_of(l, m.time);
        let picked = super::marker_tool::picked(view, super::marker_tool::MarkerBar::Markers, m.id);
        let (number, name) = flag_texts(&m.name, i);
        one(x, Kind::Marker, &number, name, picked);
    }
}

/// A flag's number and the name shown after it: a name that is a number
/// is the flag's (VEGAS's numbered markers), else the flag takes the
/// marker's place (`index`, from 0) and the name follows it.
fn flag_texts(name: &str, index: usize) -> (String, &str) {
    let name = name.trim();
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
        (name.to_string(), "")
    } else {
        ((index + 1).to_string(), name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bars' pointers, as VEGAS's marker and loop bars show them: ↔ on
    /// the loop region's edges (where a press takes them, either side),
    /// the arrow with ↔ on what a drag moves, the arrow elsewhere and on the
    /// ruler; a drag keeps the pointer it began with.
    #[test]
    fn the_bars_point_as_vegas_does() {
        let region = Some((100.0, 300.0));
        for x in [95.0, 100.0, 105.0, 295.0, 300.0, 305.0] {
            assert_eq!(
                bar_pointer(loop_spot(x, region)),
                Some(Cursor::ResizeEw),
                "{x}"
            );
        }
        assert_eq!(
            bar_pointer(loop_spot(200.0, region)),
            Some(Cursor::ArrowLeftRight),
            "the region's middle moves it"
        );
        for x in [50.0, 94.0, 306.0, 400.0] {
            assert_eq!(bar_pointer(loop_spot(x, region)), None, "{x}");
        }
        assert_eq!(bar_pointer(loop_spot(200.0, None)), None, "no region");
        // A region a few points long is all edges.
        assert_eq!(loop_spot(102.0, Some((100.0, 104.0))), BarSpot::LoopEdge);
        assert_eq!(bar_pointer(BarSpot::Other), None, "the ruler");
        // Drags.
        for d in [BarDrag::LoopStart, BarDrag::LoopEnd] {
            assert_eq!(bar_pointer(drag_spot(&d)), Some(Cursor::ResizeEw));
        }
        let id = MarkerId(1);
        for d in [
            BarDrag::LoopMove {
                grab: Tick::ZERO,
                len: Tick(1),
            },
            BarDrag::Marker {
                id,
                region_end: true,
            },
            BarDrag::Cd {
                tag: super::super::marker_bars::CdTag::Index(id),
                whole: false,
                grab: Tick::ZERO,
            },
            BarDrag::Command {
                id,
                grab: Tick::ZERO,
            },
            BarDrag::Picked,
        ] {
            assert_eq!(bar_pointer(drag_spot(&d)), Some(Cursor::ArrowLeftRight));
        }
        for d in [BarDrag::LoopCreate { anchor: Tick::ZERO }, BarDrag::Scrub] {
            assert_eq!(bar_pointer(drag_spot(&d)), None);
        }
    }

    #[test]
    fn a_right_click_on_the_loop_region_is_on_it() {
        // Its handles count, a little past each end.
        assert!(on_region(100.0, (100.0, 200.0)));
        assert!(on_region(150.0, (100.0, 200.0)));
        assert!(on_region(200.0 + LOOP_EDGE, (100.0, 200.0)));
        assert!(!on_region(90.0 - LOOP_EDGE, (100.0, 200.0)));
        assert!(!on_region(260.0, (100.0, 200.0)));
    }

    #[test]
    fn a_double_click_on_the_loop_bar_takes_the_region_away() {
        let mut app = BananaApp::new(egui::Context::default());
        app.load_demo();
        let all = TimeRange::new(Tick::ZERO, app.project().duration());
        // Any region goes, the whole project's too.
        let some = TimeRange::new(Tick::from_seconds(1), Tick::from_seconds(2));
        app.set_loop_region(Some(some));
        assert_eq!(after_double_click(app.project()), None);
        app.set_loop_region(Some(all));
        assert_eq!(after_double_click(app.project()), None);
        // With none, the whole project.
        app.set_loop_region(None);
        assert_eq!(after_double_click(app.project()), Some(all));
        assert_eq!(
            after_double_click(&Project::default()),
            None,
            "nothing to take"
        );
    }

    /// The demonstration project in a window, its timeline drawn.
    fn demo() -> egui_kittest::Harness<'static, BananaApp> {
        crate::i18n::set_language(crate::i18n::Language::English);
        let mut app = BananaApp::new(crate::egui::Context::default());
        app.welcome_for_review("closed");
        app.load_demo();
        let mut h = egui_kittest::Harness::builder()
            .with_size(crate::egui::vec2(1600.0, 960.0))
            .with_step_dt(1.0 / 60.0)
            .build_ui_state(
                |ui, app: &mut BananaApp| {
                    crate::apply_theme(ui.ctx());
                    app.frame(ui);
                },
                app,
            );
        h.run_steps(4);
        h
    }

    fn button(h: &egui_kittest::Harness<'_, BananaApp>, pos: egui::Pos2, pressed: bool) {
        h.event(crate::egui::Event::PointerButton {
            pos,
            button: crate::egui::PointerButton::Primary,
            pressed,
            modifiers: crate::egui::Modifiers::default(),
        });
    }

    fn double_click(h: &mut egui_kittest::Harness<'_, BananaApp>, at: egui::Pos2) {
        h.event(crate::egui::Event::PointerMoved(at));
        for _ in 0..2 {
            button(h, at, true);
            h.step();
            button(h, at, false);
            h.step();
        }
        h.step();
    }

    #[test]
    fn the_time_between_two_markers_is_what_a_double_click_selects() {
        let s = Tick::from_seconds;
        let mut p = Project::default();
        // No marker: nothing without a project, the whole of one.
        assert_eq!(between_markers(&p, s(3)), None);
        let mut app = BananaApp::new(egui::Context::default());
        app.load_demo();
        let mut demo = app.project().clone();
        demo.markers.clear();
        demo.regions.clear();
        let end = demo.duration();
        assert_eq!(
            between_markers(&demo, s(3)),
            Some(TimeRange::from_bounds(Tick::ZERO, end))
        );
        // Markers and a region's ends bound it; the project's start and
        // end where there is none on a side.
        demo.add_marker(s(2));
        demo.add_marker(s(6));
        assert_eq!(
            between_markers(&demo, s(1)),
            Some(TimeRange::from_bounds(Tick::ZERO, s(2)))
        );
        assert_eq!(
            between_markers(&demo, s(3)),
            Some(TimeRange::from_bounds(s(2), s(6)))
        );
        assert_eq!(
            between_markers(&demo, s(7)),
            Some(TimeRange::from_bounds(s(6), end))
        );
        // Past the project's end and its last marker: no time there.
        p.add_marker(s(2));
        assert_eq!(between_markers(&p, s(5)), None);
    }

    #[test]
    fn the_marker_bar_is_over_the_loop_bar_and_the_ruler() {
        let h = demo();
        let app = h.state();
        let l = app.timeline.layout(app.timeline.last_rect, app.project());
        // As VEGAS's: the flags' bar, the loop region's under it (where
        // their tails end), then the ruler and the tracks.
        assert_eq!(l.marker_bar.bottom(), l.loop_bar.top());
        assert_eq!(l.loop_bar.bottom(), l.ruler.top());
        assert_eq!(l.ruler.bottom(), l.lanes.top());
        assert_eq!(l.marker_bar.height(), 24.0);
        assert_eq!(l.loop_bar.height(), 7.0);
        // A flag's tail ends on the loop bar's last row.
        let size = crate::marker_flag::TIMELINE;
        let top = l.loop_bar.top() - size.body();
        assert_eq!(top + size.height, l.loop_bar.bottom() - 1.0);
        assert!(top > l.marker_bar.top());
    }

    #[test]
    fn a_double_click_on_the_marker_bar_selects_between_two_markers() {
        let mut h = demo();
        let before = h.state().project().clone();
        let mut points: Vec<Tick> = before
            .markers
            .iter()
            .map(|m| m.time)
            .chain(
                before
                    .regions
                    .iter()
                    .flat_map(|r| [r.range.start, r.range.end()]),
            )
            .collect();
        points.sort();
        points.dedup();
        assert!(points.len() >= 2, "the demo has markers: {points:?}");
        h.state_mut().set_loop_region(None);
        h.step();
        // Between the first two flags.
        let (a, b) = (points[0], points[1]);
        let middle = (a.as_seconds_f64() + b.as_seconds_f64()) / 2.0;
        let at = h.state().bar_spot_for_review("markers", middle);
        double_click(&mut h, at);
        assert_eq!(
            h.state().project().loop_region,
            Some(TimeRange::from_bounds(a, b))
        );
        // No marker came of it (BananaV's double-click made one before).
        assert_eq!(h.state().project().markers.len(), before.markers.len());
        // Before the first flag: from the project's start.
        if a > Tick::from_seconds_f64(0.6) {
            let at = h
                .state()
                .bar_spot_for_review("markers", a.as_seconds_f64() / 2.0);
            double_click(&mut h, at);
            assert_eq!(
                h.state().project().loop_region,
                Some(TimeRange::from_bounds(Tick::ZERO, a))
            );
        }
    }

    #[test]
    fn a_drag_along_the_marker_bar_makes_the_time_selection() {
        let mut h = demo();
        h.state_mut().set_loop_region(None);
        h.step();
        let before = h.state().project().clone();
        // From a spot with no flag to another.
        let free = |t: f64| {
            before
                .markers
                .iter()
                .map(|m| m.time)
                .chain(
                    before
                        .regions
                        .iter()
                        .flat_map(|r| [r.range.start, r.range.end()]),
                )
                .all(|m| {
                    (m.as_seconds_f64() - t).abs() > 0.5
                        && !(t > m.as_seconds_f64() && t < m.as_seconds_f64() + 0.5)
                })
        };
        let from_s = (10..80)
            .map(|k| f64::from(k) / 10.0)
            .find(|&t| free(t))
            .expect("a free spot");
        let to_s = from_s + 1.0;
        let from = h.state().bar_spot_for_review("markers", from_s);
        let to = h.state().bar_spot_for_review("markers", to_s);
        h.event(crate::egui::Event::PointerMoved(from));
        button(&h, from, true);
        h.step();
        for k in 1..=10 {
            let at = from + (to - from) * (k as f32 / 10.0);
            h.event(crate::egui::Event::PointerMoved(at));
            h.step();
        }
        button(&h, to, false);
        h.step();
        let made = h.state().project().loop_region.expect("a time selection");
        assert!(
            (made.start.as_seconds_f64() - from_s).abs() < 0.3
                && (made.end().as_seconds_f64() - to_s).abs() < 0.3,
            "{from_s}..{to_s}: {made:?}"
        );
        assert_eq!(h.state().project().markers, before.markers, "no flag moved");
    }

    #[test]
    fn a_press_on_the_ruler_brings_the_needle_at_once() {
        use egui_kittest::Harness;
        crate::i18n::set_language(crate::i18n::Language::English);
        let mut app = BananaApp::new(crate::egui::Context::default());
        app.welcome_for_review("closed");
        app.load_demo();
        let mut h = Harness::builder()
            .with_size(crate::egui::vec2(1600.0, 960.0))
            .with_step_dt(1.0 / 60.0)
            .build_ui_state(
                |ui, app: &mut BananaApp| {
                    crate::apply_theme(ui.ctx());
                    app.frame(ui);
                },
                app,
            );
        h.run_steps(4);
        let before = h.state().cursor_seconds();
        // The ruler, about 6.7 s in.
        let at = h.state().ruler_spot_for_review(6.7);
        h.event(crate::egui::Event::PointerMoved(at));
        h.event(crate::egui::Event::PointerButton {
            pos: at,
            button: crate::egui::PointerButton::Primary,
            pressed: true,
            modifiers: crate::egui::Modifiers::default(),
        });
        h.step();
        let pressed = h.state().cursor_seconds();
        assert!(
            (pressed - before).abs() > 0.5,
            "the press moved it: {before} to {pressed}"
        );
        // A small move follows at once (no drag threshold to pass).
        let next = at + crate::egui::vec2(3.0, 0.0);
        h.event(crate::egui::Event::PointerMoved(next));
        h.step();
        assert!(h.state().cursor_seconds() > pressed, "it followed");
        h.event(crate::egui::Event::PointerButton {
            pos: next,
            button: crate::egui::PointerButton::Primary,
            pressed: false,
            modifiers: crate::egui::Modifiers::default(),
        });
        h.step();
        assert!(h.state().timeline.needle.is_none(), "let go");
    }
}
